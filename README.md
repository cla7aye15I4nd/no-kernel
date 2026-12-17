<p align="center">
  <img src="assets/banner.svg" alt="no-kernel banner" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/cla7aye15I4nd/no-kernel/actions/workflows/ci.yml">
    <img src="https://github.com/cla7aye15I4nd/no-kernel/actions/workflows/ci.yml/badge.svg" alt="CI" />
  </a>
  <img src="https://img.shields.io/badge/wasm-2.4%20MB-654ff0?logo=webassembly&logoColor=white" alt="Wasm 2.4MB" />
  <img src="https://img.shields.io/badge/cold%20start-~1.4%20ms-0ea5e9" alt="Cold start 1.4ms" />
  <img src="https://img.shields.io/badge/JS-QuickJS--NG-f59e0b?logo=javascript&logoColor=white" alt="QuickJS-NG" />
  <img src="https://img.shields.io/badge/SDK-TypeScript-3178c6?logo=typescript&logoColor=white" alt="TypeScript SDK" />
</p>

<p align="center">
  <b>Give your AI agent a repo, a scratchpad, shell pipes, read-only Git, and QuickJS — without booting a Linux kernel.</b>
</p>

<p align="center">
  <img src="assets/linux-in-cage.svg" alt="Linux kernel locked in a cage while no-kernel Wasm runs free" width="88%" />
</p>

---

## Why `no-kernel`?

Most coding-agent tasks don't need a full Linux kernel, Docker daemon, or micro-VM. They just need to read a repository, search with `rg`, inspect recent `git` commits, run lightweight JS scripts, and write temporary files — safely and in milliseconds.

Instead of taking a full POSIX kernel and trying to lock it down by subtraction, **`no-kernel` builds by addition**:

- **Zero kernel, zero containers, zero ambient authority** — no host env passthrough, no network, no `fork()`/`exec()`, and **zero symlinks** in the VFS.
- **Hybrid VFS** — mount large repositories directly from host disk as **read-only** (zero-copy, shared via OS Page Cache, `O_NOFOLLOW` + per-segment symlink rejection) while keeping all writes in a **quota-enforced in-memory layer** (or Copy-on-Write overlay).
- **Single-module Wasm (`2.4 MB`) with in-Wasm pipes** — shell pipelines (`rg | sort | head`, `cat | jq`), coreutils, `rg`, `jq`, read-only `git`, and **native QuickJS-NG** all run inside a single AOT-compiled Wasm module. Pipe buffers live inside Wasm linear memory and can never escape `StoreLimits` or `Epoch` timeouts.
- **Composable & toggleable** — disable `git`, `js`, `rg`, `jq`, or individual coreutils commands per sandbox instance.

---

## Benchmarks (vs Native Tools)

Measured on a **1,000-file (~15 MB) repository with 41 packed Git commits (`git gc --aggressive`)** and a **1 MB JSON** workload (`examples/benchmark-vs-native.ts`):

| Workload | Native CLI | `no-kernel` (Wasm) | Ratio |
| :--- | ---: | ---: | :---: |
| **`rg NEEDLE`** *(1,000 files, 15 MB)* | `5.39 ms` | **`8.70 ms`** | `1.61x` *(~1.7 GB/s, single-threaded Wasm)* |
| **`git log --oneline -n 20`** *(packed)* | `1.10 ms` | **`0.53 ms`** | **`0.48x` (2x faster)** |
| **`git status`** *(1,000 files, packed)* | `1.73 ms` | **`2.67 ms`** | `1.54x` |
| **`git show HEAD~25:file_0.ts`** | `0.98 ms` | **`1.33 ms`** | `1.36x` |
| **`JS`: 1 MB JSON + 10k loop** *(QuickJS-NG)* | `16.13 ms` | **`8.80 ms`** | **`0.55x` (1.8x faster)** |
| **`JS`: 100k arithmetic loop** *(QuickJS-NG)* | `13.73 ms` | **`5.00 ms`** | **`0.36x` (2.7x faster)** |

Micro-benchmarks (`examples/benchmark.ts`):
- `Sandbox.create() + exec("echo ok") + close()`: **`~1.4 ms`**
- Persistent `exec("echo hello")`: **`0.03 ms`** (30 µs)

---

## TypeScript API

Inspired by Vercel's Sandbox / `just-bash` ergonomics:

```ts
import { Sandbox } from "no-kernel";

const sandbox = await Sandbox.create({
  mounts: {
    // Zero-copy read-only disk mount + in-memory Copy-on-Write layer
    "/repo": { type: "overlay", path: "/path/to/repo", maxBytes: 32 * 1024 * 1024 },
    // Pure in-memory scratchpad with strict byte/entry quotas
    "/tmp": { type: "memory", maxBytes: 64 * 1024 * 1024 },
  },
  cwd: "/repo",
  tools: {
    coreutils: true, // or an explicit allowlist: ["ls", "cat", "head", "wc"]
    rg: true,
    jq: true,
    git: true,       // read-only (rev-parse, branch, log, show, ls-files, status, diff)
    js: true,        // QuickJS-NG inside Wasm with console + fs bindings
  },
  limits: {
    memoryBytes: 128 * 1024 * 1024,
    timeoutMs: 10_000,
    maxOutputBytes: 2 * 1024 * 1024,
  },
});

// 100% in-Wasm pipeline
const res = await sandbox.exec("rg 'TODO' | sort | head -n 5");
console.log(res.stdout);

// Embedded QuickJS-NG reading /repo and writing /tmp
await sandbox.exec(`js -e '
  const pkg = JSON.parse(fs.readFileSync("/repo/package.json"));
  fs.writeFileSync("/tmp/meta.json", JSON.stringify({ name: pkg.name }));
' && jq -r .name /tmp/meta.json`);

// Read-only git works out of the box
const log = await sandbox.exec("git log --oneline -n 5");

// Inspect all CoW changes — host disk is never touched
const changes = await sandbox.diff();

await sandbox.close();
```

---

## Connect with π-agent (Pi)

Keep **Pi** on the outside (control plane with LLM API access & credentials) while routing all file and shell tools (`read`, `write`, `edit`, `bash`, `ls`) into `no-kernel`:

```bash
cd /path/to/your/project
pi -e /path/to/no-kernel/examples/pi-agent/index.ts
```

Inside Pi, use `/no-kernel-diff` at any time to inspect every file added, modified, or deleted in the in-memory Copy-on-Write overlay. See [`examples/pi-agent/`](examples/pi-agent/) for the full extension.

---

## Architecture

```text
┌────────────────────────────────────────────────────────────────┐
│                  Host (Rust + Wasmtime + AOT)                  │
│  ┌──────────────────────────┐   ┌───────────────────────────┐  │
│  │       Hybrid VFS         │   │      Resource Guards      │  │
│  │ • /repo  host-ro / CoW   │   │ • StoreLimits (Memory)    │  │
│  │ • /tmp   MemFs (quotas)  │   │ • Epoch (Timeout kill)    │  │
│  │ • Zero symlinks, O_NOFOLLOW  │ • Output truncation       │  │
│  └────────────┬─────────────┘   └─────────────┬─────────────┘  │
└───────────────┼───────────────────────────────┼────────────────┘
                │  6 minimal VFS hostcalls      │
┌───────────────▼───────────────────────────────▼────────────────┐
│            no-kernel-guest.wasm (2.4 MB, +simd128)             │
│                                                                │
│   Shell & In-Wasm Pipes (| > >> < && || ;)                     │
│   ├── coreutils (allowlist-configurable)                       │
│   ├── rg        (whole-buffer SIMD regex::bytes)               │
│   ├── jq        (JSON filter & formatter)                      │
│   ├── git       (pure-Rust read-only + PackCache + index)      │
│   └── js / node (native QuickJS-NG compiled to Wasm)           │
└────────────────────────────────────────────────────────────────┘
```

---

## Build & Test

### 1. Build the Wasm Guest

With **QuickJS-NG** (default, requires [`wasi-sdk`](https://github.com/WebAssembly/wasi-sdk/releases)):
```bash
CC_wasm32_wasip1=/path/to/wasi-sdk/bin/clang \
AR_wasm32_wasip1=/path/to/wasi-sdk/bin/llvm-ar \
CFLAGS_wasm32_wasip1="--sysroot=/path/to/wasi-sdk/share/wasi-sysroot" \
  cargo build -p no-kernel-guest --target wasm32-wasip1 --release
```

*(Zero-C fallback using pure-Rust `boa_engine`: `cargo build -p no-kernel-guest --target wasm32-wasip1 --release --no-default-features --features boa`)*

### 2. Build the Host Runtime & Run Tests

```bash
cargo build -p no-kernel-host --release

cd packages/no-kernel
npm ci
npm test
```

### 3. Run Examples & Benchmarks

```bash
node --experimental-strip-types examples/basic-repo.ts
node --experimental-strip-types examples/cow-overlay.ts
node --experimental-strip-types examples/locked-down-tools.ts
node --experimental-strip-types examples/benchmark.ts
node --experimental-strip-types examples/benchmark-vs-native.ts
```

## Examples

- [`examples/basic-repo.ts`](examples/basic-repo.ts) — Read-only `/repo` + in-memory `/tmp`, in-Wasm `rg | sort | head`, read-only `git log`, QuickJS + `jq`.
- [`examples/cow-overlay.ts`](examples/cow-overlay.ts) — Copy-on-Write overlay editing `/repo` in memory, inspecting `git status` and `sandbox.diff()`.
- [`examples/locked-down-tools.ts`](examples/locked-down-tools.ts) — Fine-grained tool allowlisting (disabling `git`, `js`, `jq`, and write coreutils).
- [`examples/pi-agent/index.ts`](examples/pi-agent/index.ts) — Full π-agent (Pi) extension routing `read`/`write`/`edit`/`bash`/`ls` into `no-kernel`.
- [`examples/benchmark.ts`](examples/benchmark.ts) & [`examples/benchmark-vs-native.ts`](examples/benchmark-vs-native.ts) — Latency & native comparison benchmarks.
