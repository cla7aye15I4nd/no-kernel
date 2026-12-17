import assert from "node:assert/strict";
import { dirname, resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { fileURLToPath } from "node:url";
import { Sandbox } from "../packages/no-kernel/dist/src/index.js";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

function stats(samples: number[]) {
  const sorted = [...samples].sort((a, b) => a - b);
  const avg = sorted.reduce((a, b) => a + b, 0) / sorted.length;
  const p50 = sorted[Math.floor(sorted.length * 0.5)];
  const p95 = sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95))];
  return { avg, p50, p95 };
}

async function bench(name: string, iterations: number, fn: () => Promise<void>, maxAvgMs: number) {
  // Warmup
  await fn();
  const samples: number[] = [];
  for (let i = 0; i < iterations; i++) {
    const t0 = performance.now();
    await fn();
    samples.push(performance.now() - t0);
  }
  const s = stats(samples);
  console.log(
    `${name.padEnd(36)} | iters=${String(iterations).padStart(3)} | avg=${s.avg.toFixed(2)}ms | p50=${s.p50.toFixed(2)}ms | p95=${s.p95.toFixed(2)}ms`
  );
  assert.ok(
    s.avg <= maxAvgMs,
    `Performance regression in '${name}': avg ${s.avg.toFixed(2)}ms exceeded threshold ${maxAvgMs}ms`
  );
}

async function main() {
  console.log("Running no-kernel benchmarks...\n");

  // 1. Sandbox cold-start (with AOT .cwasm cache)
  await bench(
    "sandbox create + exec + close",
    10,
    async () => {
      const sb = await Sandbox.create({
        mounts: {
          "/repo": { type: "host-ro", path: repoRoot },
          "/tmp": { type: "memory" },
        },
        cwd: "/repo",
      });
      const r = await sb.exec("echo ok");
      assert.equal(r.exitCode, 0);
      await sb.close();
    },
    100
  );

  // 2. Persistent sandbox command execution benchmarks
  const sb = await Sandbox.create({
    mounts: {
      "/repo": { type: "host-ro", path: repoRoot },
      "/tmp": { type: "memory", maxBytes: 16 * 1024 * 1024 },
    },
    cwd: "/repo",
  });

  try {
    await bench(
      "exec: echo hello",
      50,
      async () => {
        const r = await sb.exec("echo hello");
        assert.equal(r.exitCode, 0);
      },
      25
    );

    await bench(
      "exec: in-Wasm pipe (rg | sort | head)",
      30,
      async () => {
        const r = await sb.exec("rg 'WasmRuntime' crates | sort | head -n 5");
        assert.equal(r.exitCode, 0);
      },
      50
    );

    await bench(
      "exec: read-only git log",
      30,
      async () => {
        const r = await sb.exec("git log --oneline -n 5");
        assert.equal(r.exitCode, 0);
      },
      50
    );

    await bench(
      "exec: embedded JS + VFS write",
      30,
      async () => {
        const r = await sb.exec(
          `js -e 'const x = 40 + 2; fs.writeFileSync("/tmp/bench.txt", String(x)); console.log(x);'`
        );
        assert.equal(r.exitCode, 0);
        assert.equal(r.stdout.trim(), "42");
      },
      60
    );
  } finally {
    await sb.close();
  }

  console.log("\nAll performance benchmarks passed!");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
