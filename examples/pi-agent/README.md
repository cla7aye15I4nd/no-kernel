# π-agent (Pi) + `no-kernel` Extension

Run [Pi](https://github.com/badlogic/pi-mono) on the host (control plane with LLM API access) while routing all file and shell operations (`read`, `write`, `edit`, `bash`, `ls`) into a kernel-less `no-kernel` WebAssembly sandbox.

## Quick Start

1. Build `no-kernel` from the repository root:
   ```bash
   cargo build -p no-kernel-guest --target wasm32-wasip1 --release
   cargo build -p no-kernel-host --release
   cd packages/no-kernel && npm ci && npm run build
   ```

2. Launch Pi in any project directory with the extension:
   ```bash
   cd /path/to/your/project
   pi -e /path/to/no-kernel/examples/pi-agent/index.ts
   ```

3. Inside Pi, run `/no-kernel-diff` at any time to see every file the agent added, modified, or deleted in the in-memory Copy-on-Write overlay (your real files on disk remain completely untouched).
