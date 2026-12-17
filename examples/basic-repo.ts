import assert from "node:assert/strict";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Sandbox } from "../packages/no-kernel/dist/src/index.js";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

async function main() {
  const sandbox = await Sandbox.create({
    mounts: {
      "/repo": { type: "host-ro", path: repoRoot },
      "/tmp": { type: "memory", maxBytes: 16 * 1024 * 1024 },
    },
    cwd: "/repo",
    limits: {
      memoryBytes: 128 * 1024 * 1024,
      timeoutMs: 10_000,
    },
  });

  try {
    console.log("1. Listing /repo:");
    const ls = await sandbox.exec("ls /repo");
    assert.equal(ls.exitCode, 0);
    console.log(ls.stdout.trim());

    console.log("\n2. In-Wasm pipeline: rg + sort + head:");
    const search = await sandbox.exec("rg 'HybridVfs' crates | sort | head -n 5");
    assert.equal(search.exitCode, 0);
    assert.ok(search.stdout.includes("HybridVfs"));
    console.log(search.stdout.trim());

    console.log("\n3. Read-only git log:");
    const log = await sandbox.exec("git log --oneline -n 5");
    assert.equal(log.exitCode, 0);
    assert.ok(log.stdout.trim().length > 0);
    console.log(log.stdout.trim());

    console.log("\n4. Embedded JS reading /repo and writing /tmp, then piped to jq:");
    const jsRes = await sandbox.exec(
      `js -e '
        const pkg = JSON.parse(fs.readFileSync("/repo/packages/no-kernel/package.json"));
        fs.writeFileSync("/tmp/summary.json", JSON.stringify({ name: pkg.name, version: pkg.version }));
      ' && jq -r .name /tmp/summary.json`
    );
    assert.equal(jsRes.exitCode, 0);
    assert.equal(jsRes.stdout.trim(), "no-kernel");
    console.log("Summary package name:", jsRes.stdout.trim());

    console.log("\n5. Verifying /repo is strictly read-only:");
    const roCheck = await sandbox.exec('echo "blocked" > /repo/README.md');
    assert.notEqual(roCheck.exitCode, 0);
    console.log("Expected rejection:", roCheck.stderr.trim());
  } finally {
    await sandbox.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
