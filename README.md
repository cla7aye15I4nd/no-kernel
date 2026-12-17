# no-kernel

[![CI](https://github.com/cla7aye15I4nd/no-kernel/actions/workflows/ci.yml/badge.svg)](https://github.com/cla7aye15I4nd/no-kernel/actions/workflows/ci.yml)

A lightweight, kernel-less WebAssembly sandbox for AI agents.

## Features

- **Hybrid VFS** — zero-copy read-only host mounts (`host-ro`), quota-enforced in-memory mounts (`memory`), and Copy-on-Write overlays (`overlay` with `sandbox.diff()`). No symlinks, no host env passthrough, no network.
- **Single-module Wasm (`~2.4 MB`)** — shell & in-Wasm pipes (`|`, `>`, `>>`, `<`, `&&`, `||`, `;`), coreutils, `rg`, `jq`, read-only `git`, and embedded `QuickJS-NG` (`js`).
- **Composable** — individually toggle `git`, `js`, `rg`, `jq`, or specific coreutils commands per sandbox instance.
- **Resource Guards** — Wasmtime `StoreLimits` (memory cap), `Epoch` interruption (timeout kill), and automatic AOT `.cwasm` caching.

## Quick Start

### 1. Build

```bash
# Build Wasm guest with QuickJS-NG (requires wasi-sdk)
CC_wasm32_wasip1=/path/to/wasi-sdk/bin/clang \
AR_wasm32_wasip1=/path/to/wasi-sdk/bin/llvm-ar \
CFLAGS_wasm32_wasip1="--sysroot=/path/to/wasi-sdk/share/wasi-sysroot" \
  cargo build -p no-kernel-guest --target wasm32-wasip1 --release

# (Optional zero-C fallback using pure-Rust boa_engine)
# cargo build -p no-kernel-guest --target wasm32-wasip1 --release --no-default-features --features boa

# Build host runtime & TypeScript SDK
cargo build -p no-kernel-host --release
cd packages/no-kernel && npm ci && npm test
```

### 2. TypeScript Usage

```ts
import { Sandbox } from "no-kernel";

const sandbox = await Sandbox.create({
  mounts: {
    "/repo": { type: "overlay", path: "/path/to/repo", maxBytes: 32 * 1024 * 1024 },
    "/tmp": { type: "memory", maxBytes: 64 * 1024 * 1024 },
  },
  cwd: "/repo",
  tools: {
    coreutils: true, // or an allowlist like ["ls", "cat", "head"]
    rg: true,
    jq: true,
    git: true,       // read-only
    js: true,        // QuickJS-NG
  },
  limits: {
    memoryBytes: 128 * 1024 * 1024,
    timeoutMs: 10_000,
  },
});

const res = await sandbox.exec("rg 'TODO' | sort | head -n 5");
console.log(res.stdout);

await sandbox.exec(`js -e 'fs.writeFileSync("/tmp/out.txt", "hello")'`);
const log = await sandbox.exec("git log --oneline -n 5");
const changes = await sandbox.diff();

await sandbox.close();
```

## Use with π-agent (Pi)

Route Pi's file and shell tools (`read`, `write`, `edit`, `bash`, `ls`) into `no-kernel` while keeping Pi on the host:

```bash
cd /path/to/your/project
pi -e /path/to/no-kernel/examples/pi-agent/index.ts
```

## Examples

- [`examples/basic-repo.ts`](examples/basic-repo.ts) — read-only `/repo` + memory `/tmp`, pipelines, `git`, `js`
- [`examples/cow-overlay.ts`](examples/cow-overlay.ts) — Copy-on-Write overlay & `sandbox.diff()`
- [`examples/locked-down-tools.ts`](examples/locked-down-tools.ts) — per-tool allowlisting
- [`examples/pi-agent/index.ts`](examples/pi-agent/index.ts) — π-agent (Pi) extension
- [`examples/benchmark.ts`](examples/benchmark.ts) & [`examples/benchmark-vs-native.ts`](examples/benchmark-vs-native.ts) — benchmarks
