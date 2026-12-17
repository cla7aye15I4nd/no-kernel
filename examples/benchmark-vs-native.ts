import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { performance } from "node:perf_hooks";
import { Sandbox } from "../packages/no-kernel/dist/src/index.js";

async function main() {
  const dir = mkdtempSync(join(tmpdir(), "no-kernel-bench-native-"));
  try {
    // Generate 1,000 source files across 20 modules (~15MB total)
    const chunk = "export function computeValue(x: number) { return x * 2 + 1; }\n".repeat(250);
    for (let d = 0; d < 20; d++) {
      const sub = join(dir, "src", `mod_${d}`);
      mkdirSync(sub, { recursive: true });
      for (let f = 0; f < 50; f++) {
        let body = `// module ${d} file ${f}\n` + chunk;
        if (d === 13 && f === 37) body += "// NEEDLE_TARGET_FOUND_HERE\n";
        writeFileSync(join(sub, `file_${f}.ts`), body);
      }
    }

    // 1MB JSON fixture for JS benchmark
    const bigJson = JSON.stringify({
      items: Array.from({ length: 10000 }, (_, i) => ({
        id: i,
        name: `item_${i}`,
        score: i % 100,
      })),
    });
    writeFileSync(join(dir, "big.json"), bigJson);

    const git = (args: string[]) =>
      execFileSync("git", args, {
        cwd: dir,
        env: {
          ...process.env,
          GIT_AUTHOR_NAME: "Bench",
          GIT_AUTHOR_EMAIL: "bench@example.com",
          GIT_COMMITTER_NAME: "Bench",
          GIT_COMMITTER_EMAIL: "bench@example.com",
        },
        stdio: "ignore",
      });
    git(["init", "-b", "main"]);
    git(["add", "."]);
    git(["commit", "-m", "initial 1000 files"]);
    for (let c = 1; c <= 40; c++) {
      writeFileSync(join(dir, "src/mod_0/file_0.ts"), `// commit ${c}\n` + chunk);
      git(["add", "src/mod_0/file_0.ts"]);
      git(["commit", "-m", `commit ${c}`]);
    }
    git(["gc", "--aggressive", "--prune=now"]);

    const sb = await Sandbox.create({
      mounts: { "/repo": { type: "host-ro", path: dir }, "/tmp": { type: "memory" } },
      cwd: "/repo",
      limits: { timeoutMs: 30_000, memoryBytes: 256 * 1024 * 1024 },
    });

    async function measure(
      label: string,
      nativeFn: () => void,
      wasmFn: () => Promise<void>,
      iters = 5
    ) {
      nativeFn();
      await wasmFn();
      let nt = 0;
      let wt = 0;
      for (let i = 0; i < iters; i++) {
        const t0 = performance.now();
        nativeFn();
        nt += performance.now() - t0;
        const t1 = performance.now();
        await wasmFn();
        wt += performance.now() - t1;
      }
      nt /= iters;
      wt /= iters;
      console.log(
        `${label.padEnd(34)} | native=${nt.toFixed(2).padStart(6)}ms | no-kernel=${wt.toFixed(2).padStart(6)}ms | ratio=${(wt / nt).toFixed(2)}x`
      );
    }

    console.log("Apple-to-Apple Benchmark (1,000 files, ~15MB, 41 packed commits):\n");

    await measure(
      "rg NEEDLE (1000 files, 15MB)",
      () => execFileSync("rg", ["NEEDLE_TARGET", "."], { cwd: dir }),
      async () => {
        const r = await sb.exec("rg NEEDLE_TARGET .");
        if (r.exitCode !== 0) throw new Error(r.stderr);
      }
    );

    await measure(
      "git log --oneline -n 20 (packed)",
      () => execFileSync("git", ["log", "--oneline", "-n", "20"], { cwd: dir }),
      async () => {
        const r = await sb.exec("git log --oneline -n 20");
        if (r.exitCode !== 0) throw new Error(r.stderr);
      }
    );

    await measure(
      "git status (1000 files, packed)",
      () => execFileSync("git", ["status"], { cwd: dir }),
      async () => {
        const r = await sb.exec("git status");
        if (r.exitCode !== 0) throw new Error(r.stderr);
      }
    );

    await measure(
      "git show HEAD~25:file_0.ts",
      () => execFileSync("git", ["show", "HEAD~25:src/mod_0/file_0.ts"], { cwd: dir }),
      async () => {
        const r = await sb.exec("git show HEAD~25:src/mod_0/file_0.ts");
        if (r.exitCode !== 0) throw new Error(r.stderr);
      }
    );

    const jsCode =
      'const d = JSON.parse(fs.readFileSync("/repo/big.json")); let s = 0; for (const x of d.items) s += x.score; console.log(s);';
    const nodeCode = `const fs = require("fs"); const d = JSON.parse(fs.readFileSync("${dir}/big.json","utf8")); let s = 0; for (const x of d.items) s += x.score; console.log(s);`;
    await measure(
      "JS: 1MB JSON + 10k loop",
      () => execFileSync("node", ["-e", nodeCode]),
      async () => {
        const r = await sb.exec(`js -e '${jsCode}'`);
        if (r.exitCode !== 0) throw new Error(r.stderr);
      }
    );

    const loopJs = "let s = 0; for (let i = 0; i < 100000; i++) s += (i * 3) % 7; console.log(s);";
    await measure(
      "JS: 100k arithmetic loop",
      () => execFileSync("node", ["-e", loopJs]),
      async () => {
        const r = await sb.exec(`js -e '${loopJs}'`);
        if (r.exitCode !== 0) throw new Error(r.stderr);
      }
    );

    await sb.close();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
