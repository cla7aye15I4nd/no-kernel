import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, describe, it } from "node:test";
import { Sandbox } from "../src/index.js";

describe("no-kernel Sandbox", () => {
  let hostRepoDir: string;

  before(() => {
    hostRepoDir = mkdtempSync(join(tmpdir(), "no-kernel-test-repo-"));
    mkdirSync(join(hostRepoDir, "src"), { recursive: true });
    writeFileSync(join(hostRepoDir, "README.md"), "# Hello No-Kernel\nTODO: ship v1\n");
    writeFileSync(
      join(hostRepoDir, "src/app.ts"),
      'export const name = "no-kernel";\n// TODO: add tests\n'
    );
    writeFileSync(
      join(hostRepoDir, "data.json"),
      JSON.stringify({ project: "no-kernel", items: ["alpha", "beta", "gamma"] }, null, 2)
    );

    // Plant a malicious symlink pointing outside the repo
    symlinkSync("/etc/passwd", join(hostRepoDir, "evil_link"));

    // Initialize a real git repo with 2 commits
    const git = (args: string[]) =>
      execFileSync("git", args, {
        cwd: hostRepoDir,
        env: {
          ...process.env,
          GIT_AUTHOR_NAME: "Tester",
          GIT_AUTHOR_EMAIL: "test@example.com",
          GIT_COMMITTER_NAME: "Tester",
          GIT_COMMITTER_EMAIL: "test@example.com",
        },
        stdio: "ignore",
      });
    git(["init", "-b", "main"]);
    git(["add", "README.md", "src/app.ts", "data.json"]);
    git(["commit", "-m", "Initial commit"]);
    writeFileSync(join(hostRepoDir, "README.md"), "# Hello No-Kernel\nTODO: ship v2\n");
    git(["add", "README.md"]);
    git(["commit", "-m", "Update README to v2"]);
  });

  after(() => {
    rmSync(hostRepoDir, { recursive: true, force: true });
  });

  it("mounts host-ro /repo and in-memory /tmp, blocking writes to /repo", async () => {
    const sb = await Sandbox.create({
      mounts: {
        "/repo": { type: "host-ro", path: hostRepoDir },
        "/tmp": { type: "memory", maxBytes: 1024 * 1024 },
      },
      cwd: "/repo",
    });

    try {
      const r1 = await sb.exec("cat README.md");
      assert.equal(r1.exitCode, 0);
      assert.match(r1.stdout, /ship v2/);

      // Writing to /tmp works
      const r2 = await sb.exec('echo "hello tmp" > /tmp/note.txt && cat /tmp/note.txt');
      assert.equal(r2.exitCode, 0);
      assert.equal(r2.stdout.trim(), "hello tmp");

      // Writing to read-only /repo fails
      const r3 = await sb.exec('echo "hack" > /repo/README.md');
      assert.notEqual(r3.exitCode, 0);
      assert.match(r3.stderr, /Read-only/);
    } finally {
      await sb.close();
    }
  });

  it("blocks symlink escapes and path traversal", async () => {
    const sb = await Sandbox.create({
      mounts: {
        "/repo": { type: "host-ro", path: hostRepoDir },
        "/tmp": { type: "memory" },
      },
      cwd: "/repo",
    });

    try {
      // Symlink should be hidden from ls and rejected on read
      const ls = await sb.exec("ls /repo");
      assert.equal(ls.exitCode, 0);
      assert.ok(!ls.stdout.includes("evil_link"), "symlink must not be listed");

      const leak = await sb.exec("cat /repo/evil_link");
      assert.notEqual(leak.exitCode, 0);
      assert.ok(!leak.stdout.includes("root:"));

      // Path traversal
      const trav = await sb.exec("cat /repo/../../../../etc/passwd");
      assert.notEqual(trav.exitCode, 0);
      assert.ok(!trav.stdout.includes("root:"));
    } finally {
      await sb.close();
    }
  });

  it("enforces in-memory VFS byte quota", async () => {
    const sb = await Sandbox.create({
      mounts: {
        "/tmp": { type: "memory", maxBytes: 128 },
      },
      cwd: "/tmp",
    });

    try {
      const big = "A".repeat(256);
      const res = await sb.exec(`js -e 'fs.writeFileSync("/tmp/big.txt", "${big}")'`);
      assert.notEqual(res.exitCode, 0);
      assert.match(res.stderr, /quota|space/i);
    } finally {
      await sb.close();
    }
  });

  it("kills infinite loops deterministically via Wasm epoch timeout", async () => {
    const sb = await Sandbox.create({
      mounts: { "/tmp": { type: "memory" } },
      limits: { timeoutMs: 250 },
    });

    try {
      const start = Date.now();
      const res = await sb.exec('js -e "while(true) {}"');
      const elapsed = Date.now() - start;
      assert.equal(res.timedOut, true);
      assert.equal(res.exitCode, 124);
      assert.ok(elapsed < 3000, `expected fast timeout, took ${elapsed}ms`);
    } finally {
      await sb.close();
    }
  });

  it("caps per-exec timeouts at the session limit", async () => {
    const sb = await Sandbox.create({
      mounts: { "/tmp": { type: "memory" } },
      limits: { timeoutMs: 250 },
    });

    try {
      const start = Date.now();
      const res = await sb.exec('js -e "while(true) {}"', { timeoutMs: 10_000 });
      const elapsed = Date.now() - start;
      assert.equal(res.timedOut, true);
      assert.equal(res.exitCode, 124);
      assert.ok(elapsed < 3000, `expected session timeout, took ${elapsed}ms`);
    } finally {
      await sb.close();
    }
  });

  it("runs in-Wasm pipes with rg, jq, sort, head, and JS", async () => {
    const sb = await Sandbox.create({
      mounts: {
        "/repo": { type: "host-ro", path: hostRepoDir },
        "/tmp": { type: "memory" },
      },
      cwd: "/repo",
    });

    try {
      // rg + sort + head in-Wasm pipeline
      const r1 = await sb.exec("rg TODO | sort | head -n 1");
      assert.equal(r1.exitCode, 0);
      assert.match(r1.stdout, /README\.md:2:TODO: ship v2/);

      // jq pipeline
      const r2 = await sb.exec("cat data.json | jq -r '.items[]' | sort -r | head -n 1");
      assert.equal(r2.exitCode, 0);
      assert.equal(r2.stdout.trim(), "gamma");

      // Embedded JS reading /repo and writing /tmp, then piped to jq
      const r3 = await sb.exec(
        `js -e 'const d = JSON.parse(fs.readFileSync("/repo/data.json")); fs.writeFileSync("/tmp/out.json", JSON.stringify({ count: d.items.length, name: d.project }));' && jq -r .count /tmp/out.json`
      );
      assert.equal(r3.exitCode, 0);
      assert.equal(r3.stdout.trim(), "3");
    } finally {
      await sb.close();
    }
  });

  it("supports read-only git and blocks write git subcommands", async () => {
    const sb = await Sandbox.create({
      mounts: {
        "/repo": { type: "host-ro", path: hostRepoDir },
        "/tmp": { type: "memory" },
      },
      cwd: "/repo",
    });

    try {
      const branch = await sb.exec("git rev-parse --abbrev-ref HEAD");
      assert.equal(branch.exitCode, 0);
      assert.equal(branch.stdout.trim(), "main");

      const log = await sb.exec("git log --oneline -n 2");
      assert.equal(log.exitCode, 0);
      assert.match(log.stdout, /Update README to v2/);
      assert.match(log.stdout, /Initial commit/);

      const showPrev = await sb.exec("git show HEAD~1:README.md");
      assert.equal(showPrev.exitCode, 0);
      assert.match(showPrev.stdout, /ship v1/);

      const blocked = await sb.exec('git commit -m "nope"');
      assert.notEqual(blocked.exitCode, 0);
      assert.match(blocked.stderr, /read-only/);
    } finally {
      await sb.close();
    }
  });

  it("detects same-size tracked changes on a read-only mount", async () => {
    const readme = join(hostRepoDir, "README.md");
    const original = readFileSync(readme, "utf8");
    const changed = original.replace("ship v2", "ship v3");
    assert.notEqual(changed, original);
    assert.equal(changed.length, original.length);
    writeFileSync(readme, changed);

    try {
      const sb = await Sandbox.create({
        mounts: { "/repo": { type: "host-ro", path: hostRepoDir } },
        cwd: "/repo",
      });
      try {
        const status = await sb.exec("git status");
        assert.equal(status.exitCode, 0);
        assert.match(status.stdout, /modified:\s+README\.md/);
        assert.doesNotMatch(status.stdout, /working tree clean/);
      } finally {
        await sb.close();
      }
    } finally {
      writeFileSync(readme, original);
    }
  });

  it("supports Copy-on-Write overlay without touching host disk", async () => {
    const sb = await Sandbox.create({
      mounts: {
        "/repo": { type: "overlay", path: hostRepoDir, maxBytes: 1024 * 1024 },
      },
      cwd: "/repo",
    });

    try {
      const r1 = await sb.exec('sed -i "s/ship v2/ship v3/" /repo/README.md && cat /repo/README.md');
      assert.equal(r1.exitCode, 0);
      assert.match(r1.stdout, /ship v3/);

      const status = await sb.exec("git status");
      assert.equal(status.exitCode, 0);
      assert.match(status.stdout, /modified:\s+README\.md/);

      const diff = await sb.diff();
      assert.deepEqual(diff, [{ path: "/repo/README.md", kind: "modified" }]);

      // Verify host disk file was NEVER modified
      const hostContent = readFileSync(join(hostRepoDir, "README.md"), "utf8");
      assert.match(hostContent, /ship v2/);
    } finally {
      await sb.close();
    }
  });

  it("allows individually disabling git, js, rg, and specific coreutils", async () => {
    const sb = await Sandbox.create({
      mounts: {
        "/repo": { type: "host-ro", path: hostRepoDir },
        "/tmp": { type: "memory" },
      },
      cwd: "/repo",
      tools: {
        coreutils: ["ls", "cat"],
        rg: false,
        jq: false,
        git: false,
        js: false,
      },
    });

    try {
      assert.equal((await sb.exec("ls /repo")).exitCode, 0);
      assert.equal((await sb.exec("git log")).exitCode, 127);
      assert.equal((await sb.exec('js -e "1+1"')).exitCode, 127);
      assert.equal((await sb.exec("rg TODO")).exitCode, 127);
      assert.equal((await sb.exec("rm /tmp/a")).exitCode, 127);
    } finally {
      await sb.close();
    }
  });
});
