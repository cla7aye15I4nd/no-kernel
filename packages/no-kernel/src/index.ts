import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { createInterface, type Interface } from "node:readline";
import { fileURLToPath } from "node:url";
import type {
  CoreutilName,
  DiffEntry,
  DirEntry,
  ExecOptions,
  ExecResult,
  MountConfig,
  SandboxCreateOptions,
  StatInfo,
  ToolsConfig,
} from "./types.js";

export * from "./types.js";

const ALL_COREUTILS: CoreutilName[] = [
  "echo",
  "pwd",
  "env",
  "ls",
  "cat",
  "head",
  "tail",
  "wc",
  "sort",
  "uniq",
  "cut",
  "tr",
  "mkdir",
  "rm",
  "cp",
  "mv",
  "touch",
  "stat",
  "tee",
  "find",
  "grep",
  "sed",
  "basename",
  "dirname",
  "test",
  "[",
];

function resolveEnabledTools(tools?: ToolsConfig): string[] | undefined {
  if (!tools) return undefined; // all enabled
  const enabled = new Set<string>();

  if (tools.coreutils === undefined || tools.coreutils === true) {
    for (const c of ALL_COREUTILS) enabled.add(c);
  } else if (Array.isArray(tools.coreutils)) {
    for (const c of tools.coreutils) enabled.add(c);
  }

  if (tools.rg !== false) enabled.add("rg");
  if (tools.jq !== false) enabled.add("jq");
  if (tools.git !== false) enabled.add("git");
  if (tools.js !== false) {
    enabled.add("js");
    enabled.add("node");
  }

  return Array.from(enabled);
}

function serializeMount(m: MountConfig): Record<string, unknown> {
  switch (m.type) {
    case "host-ro":
      return { type: "host-ro", path: resolve(m.path) };
    case "memory":
      return {
        type: "memory",
        ...(m.maxBytes !== undefined ? { max_bytes: m.maxBytes } : {}),
        ...(m.maxEntries !== undefined ? { max_entries: m.maxEntries } : {}),
        ...(m.maxPathLen !== undefined ? { max_path_len: m.maxPathLen } : {}),
      };
    case "overlay":
      return {
        type: "overlay",
        path: resolve(m.path),
        ...(m.maxBytes !== undefined ? { max_bytes: m.maxBytes } : {}),
        ...(m.maxEntries !== undefined ? { max_entries: m.maxEntries } : {}),
        ...(m.maxPathLen !== undefined ? { max_path_len: m.maxPathLen } : {}),
      };
  }
}

function findDefaultArtifacts(): { hostBin: string; guestWasm: string } {
  const here = dirname(fileURLToPath(import.meta.url));
  const candidates = [
    resolve(here, "../../.."), // packages/no-kernel/dist -> repo root
    resolve(here, "../../../.."), // packages/no-kernel/dist/src -> repo root
    resolve(here, "../.."),
    process.cwd(),
  ];

  for (const root of candidates) {
    const hostBin = resolve(root, "target/release/no-kernel-host");
    const guestWasm = resolve(root, "target/wasm32-wasip1/release/no-kernel-guest.wasm");
    if (existsSync(hostBin) && existsSync(guestWasm)) {
      return { hostBin, guestWasm };
    }
  }

  throw new Error(
    "Could not locate `no-kernel-host` and `no-kernel-guest.wasm`. " +
      "Build them with `cargo build -p no-kernel-guest --target wasm32-wasip1 --release && cargo build -p no-kernel-host --release` " +
      "or pass `hostBinaryPath` and `guestWasmPath` explicitly."
  );
}

interface PendingRpc {
  resolve: (val: any) => void;
  reject: (err: Error) => void;
}

export class Sandbox {
  private proc: ChildProcessWithoutNullStreams;
  private rl: Interface;
  private nextId = 1;
  private pending = new Map<number, PendingRpc>();
  private closed = false;

  private constructor(proc: ChildProcessWithoutNullStreams) {
    this.proc = proc;
    this.rl = createInterface({ input: proc.stdout });

    this.rl.on("line", (line) => {
      if (!line.trim()) return;
      try {
        const msg = JSON.parse(line);
        const entry = this.pending.get(msg.id);
        if (!entry) return;
        this.pending.delete(msg.id);
        if (msg.error) {
          entry.reject(new Error(msg.error));
        } else {
          entry.resolve(msg.result);
        }
      } catch (err) {
        // ignore malformed lines
      }
    });

    proc.on("exit", (code) => {
      this.closed = true;
      for (const [, p] of this.pending) {
        p.reject(new Error(`no-kernel-host exited unexpectedly (code ${code})`));
      }
      this.pending.clear();
    });
  }

  /**
   * Create a new isolated WebAssembly sandbox instance.
   */
  static async create(options: SandboxCreateOptions = {}): Promise<Sandbox> {
    const defaults =
      options.hostBinaryPath && options.guestWasmPath
        ? { hostBin: options.hostBinaryPath, guestWasm: options.guestWasmPath }
        : findDefaultArtifacts();

    const hostBin = options.hostBinaryPath ?? defaults.hostBin;
    const guestWasm = options.guestWasmPath ?? defaults.guestWasm;

    const proc = spawn(hostBin, ["--wasm", guestWasm], {
      stdio: ["pipe", "pipe", "pipe"],
    });

    const sandbox = new Sandbox(proc);

    const mounts: Record<string, unknown> = {};
    const rawMounts = options.mounts ?? {
      "/tmp": { type: "memory" as const },
    };
    for (const [mp, cfg] of Object.entries(rawMounts)) {
      mounts[mp] = serializeMount(cfg);
    }

    await sandbox.rpc("init", {
      mounts,
      initial_files: options.files ?? {},
      cwd: options.cwd ?? "/",
      env: options.env ?? {},
      enabled_tools: resolveEnabledTools(options.tools),
      limits: {
        ...(options.limits?.memoryBytes !== undefined
          ? { memory_bytes: options.limits.memoryBytes }
          : {}),
        ...(options.limits?.timeoutMs !== undefined
          ? { timeout_ms: options.limits.timeoutMs }
          : {}),
        ...(options.limits?.maxOutputBytes !== undefined
          ? { max_output_bytes: options.limits.maxOutputBytes }
          : {}),
        ...(options.limits?.maxPipeBytes !== undefined
          ? { max_pipe_bytes: options.limits.maxPipeBytes }
          : {}),
      },
    });

    return sandbox;
  }

  private rpc<T = any>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    if (this.closed) {
      return Promise.reject(new Error("Sandbox is already closed"));
    }
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      const payload = JSON.stringify({ id, method, params }) + "\n";
      this.proc.stdin.write(payload, (err) => {
        if (err) {
          this.pending.delete(id);
          reject(err);
        }
      });
    });
  }

  /**
   * Execute a shell command (including in-Wasm pipes, redirects, rg, jq, read-only git, and JS).
   */
  async exec(command: string, options: ExecOptions = {}): Promise<ExecResult> {
    const raw = await this.rpc<{
      stdout: string;
      stderr: string;
      exit_code: number;
      timed_out: boolean;
      truncated: boolean;
    }>("exec", {
      command,
      ...(options.cwd !== undefined ? { cwd: options.cwd } : {}),
      ...(options.env !== undefined ? { env: options.env } : {}),
      ...(options.timeoutMs !== undefined ? { timeout_ms: options.timeoutMs } : {}),
    });

    return {
      stdout: raw.stdout,
      stderr: raw.stderr,
      exitCode: raw.exit_code,
      timedOut: raw.timed_out,
      truncated: raw.truncated,
    };
  }

  /** Alias for `exec` (Vercel Sandbox SDK naming style). */
  runCommand(command: string, options: ExecOptions = {}): Promise<ExecResult> {
    return this.exec(command, options);
  }

  async readFile(path: string): Promise<string> {
    const res = await this.rpc<{ content: string }>("read_file", { path });
    return res.content;
  }

  async writeFile(path: string, content: string): Promise<void> {
    await this.rpc("write_file", { path, content });
  }

  async listDir(path = "/"): Promise<DirEntry[]> {
    return this.rpc<DirEntry[]>("list_dir", { path });
  }

  async stat(path: string): Promise<StatInfo> {
    return this.rpc<StatInfo>("stat", { path });
  }

  /** Return all added, modified, and deleted paths in memory/overlay layers. */
  async diff(): Promise<DiffEntry[]> {
    return this.rpc<DiffEntry[]>("diff");
  }

  async close(): Promise<void> {
    if (this.closed) return;
    try {
      await this.rpc("close");
    } catch {
      // ignore if already exiting
    } finally {
      this.closed = true;
      this.rl.close();
      this.proc.kill();
    }
  }

  async [Symbol.asyncDispose](): Promise<void> {
    await this.close();
  }
}
