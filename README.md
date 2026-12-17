# no-kernel

A lightweight, kernel-less WebAssembly sandbox for AI agents — with a hybrid VFS (read-only disk mount + quota-enforced in-memory writable layer / CoW overlay), in-Wasm shell & pipes, read-only Git, embedded JavaScript runtime, and a Vercel-style TypeScript API.

## Architecture

- **Single-module Wasm Guest (`crates/no-kernel-guest`, ~3.6MB `.wasm`)**
  - **Shell & Pipes 100% inside Wasm**: pipelines (`|`), redirects (`>`, `>>`, `<`), chaining (`&&`, `||`, `;`), and env expansion run inside Wasm linear memory with zero host-side process/pipe orchestration.
  - **Built-in Tools** (individually toggleable per sandbox instance):
    - Coreutils (`ls`, `cat`, `head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `tr`, `mkdir`, `rm`, `cp`, `mv`, `touch`, `stat`, `tee`, `find`, `grep`, `sed`, `echo`, `pwd`, `env`, `basename`, `dirname`, `test`)
    - `rg` (ripgrep-style recursive regex search)
    - `jq` (JSON query & formatting)
    - `git` (pure-Rust **read-only** Git: `rev-parse`, `branch`, `log`, `show`, `ls-files`, `status`, `diff`, supporting both loose objects and packfiles)
    - `js` / `node` (embedded pure-Rust ES2023 engine via `boa_engine` with `console` + `fs` bindings)
- **Minimal Host Runtime (`crates/no-kernel-host`)**
  - **Capability-based Hybrid VFS** exposed via 6 minimal hostcalls (`read`, `write`, `stat`, `list`, `mkdir`, `remove`) — no host symlinks, no host env passthrough, no network.
    - `host-ro`: zero-copy read-only disk mount (shares OS Page Cache, rejects `..` and refuses following any symlinks via `O_NOFOLLOW` + per-segment checks).
    - `memory`: pure in-memory filesystem with hard quotas (`maxBytes`, `maxEntries`, `maxPathLen`).
    - `overlay`: Copy-on-Write in-memory layer over a read-only disk mount, with `sandbox.diff()` to inspect changes without touching host disk.
  - **Resource Guards**: Wasmtime `StoreLimits` (linear memory cap), `Epoch` interruption (deterministic infinite-loop timeout), output truncation, and automatic AOT `.cwasm` caching (~5ms per sandbox).

## TypeScript API

```ts
import { Sandbox } from "no-kernel";

const sandbox = await Sandbox.create({
  mounts: {
    "/repo": { type: "overlay", path: "/path/to/repo", maxBytes: 32 * 1024 * 1024 },
    "/tmp": { type: "memory", maxBytes: 64 * 1024 * 1024 },
  },
  cwd: "/repo",
  tools: {
    coreutils: true, // or an explicit allowlist like ["ls", "cat", "head"]
    rg: true,
    jq: true,
    git: true, // read-only
    js: true,
  },
  limits: {
    memoryBytes: 128 * 1024 * 1024,
    timeoutMs: 10_000,
    maxOutputBytes: 2 * 1024 * 1024,
  },
});

const res = await sandbox.exec("rg 'TODO' | sort | head -n 5");
console.log(res.stdout);

// Embedded JS can directly read /repo and write /tmp
await sandbox.exec(`js -e 'fs.writeFileSync("/tmp/out.txt", "hello")'`);

// Read-only git works out of the box
const log = await sandbox.exec("git log --oneline -n 5");

// Inspect Copy-on-Write changes without mutating host disk
const changes = await sandbox.diff();

await sandbox.close();
```

## Build & Test

```bash
# 1. Build the Wasm guest module
cargo build -p no-kernel-guest --target wasm32-wasip1 --release

# 2. Build the host runtime
cargo build -p no-kernel-host --release

# 3. Build & test the TypeScript SDK
cd packages/no-kernel
npm install
npm test

# 4. Run examples & performance benchmarks (from repo root)
cd ../..
node --experimental-strip-types examples/basic-repo.ts
node --experimental-strip-types examples/cow-overlay.ts
node --experimental-strip-types examples/locked-down-tools.ts
node --experimental-strip-types examples/benchmark.ts
```

## Examples

- `examples/basic-repo.ts` — Read-only `/repo` + in-memory `/tmp`, in-Wasm `rg | sort | head`, read-only `git log`, embedded JS + `jq`.
- `examples/cow-overlay.ts` — Copy-on-Write overlay editing `/repo` in memory, inspecting `git status` and `sandbox.diff()` while host disk stays untouched.
- `examples/locked-down-tools.ts` — Fine-grained tool allowlisting (disabling `git`, `js`, `jq`, and write coreutils).
- `examples/benchmark.ts` — Latency benchmarks & regression assertions for cold-start, in-Wasm pipes, read-only `git`, and embedded JS.
