export type HostRoMount = {
  type: "host-ro";
  /** Absolute or relative path on host disk (mounted strictly read-only, no symlinks followed) */
  path: string;
};

export type MemoryMount = {
  type: "memory";
  /** Maximum total bytes stored in this in-memory mount (default: 64MB) */
  maxBytes?: number;
  /** Maximum number of files & directories (default: 4096) */
  maxEntries?: number;
  /** Maximum path length in bytes (default: 1024) */
  maxPathLen?: number;
};

export type OverlayMount = {
  type: "overlay";
  /** Host disk directory used as read-only lower layer */
  path: string;
  /** Maximum bytes for the in-memory Copy-on-Write upper layer (default: 64MB) */
  maxBytes?: number;
  maxEntries?: number;
  maxPathLen?: number;
};

export type MountConfig = HostRoMount | MemoryMount | OverlayMount;

export type CoreutilName =
  | "echo"
  | "pwd"
  | "env"
  | "ls"
  | "cat"
  | "head"
  | "tail"
  | "wc"
  | "sort"
  | "uniq"
  | "cut"
  | "tr"
  | "mkdir"
  | "rm"
  | "cp"
  | "mv"
  | "touch"
  | "stat"
  | "tee"
  | "find"
  | "grep"
  | "sed"
  | "basename"
  | "dirname"
  | "test"
  | "[";

export interface ToolsConfig {
  /** Enable all coreutils (true), none (false), or an explicit allowlist of commands */
  coreutils?: boolean | CoreutilName[];
  /** Enable ripgrep-style `rg` search (default: true) */
  rg?: boolean;
  /** Enable `jq` JSON processor (default: true) */
  jq?: boolean;
  /** Enable read-only `git` (default: true) */
  git?: boolean;
  /** Enable embedded JS runtime (`js` / `node`) (default: true) */
  js?: boolean;
}

export interface SandboxLimits {
  /** Max Wasm linear memory per command execution in bytes (default: 128MB) */
  memoryBytes?: number;
  /** Max execution time per command in ms (default: 10000) */
  timeoutMs?: number;
  /** Max stdout/stderr bytes captured per command (default: 2MB) */
  maxOutputBytes?: number;
  /** Max bytes buffered between in-Wasm pipeline stages (default: 16MB) */
  maxPipeBytes?: number;
}

export interface SandboxCreateOptions {
  /** Mount table, e.g. { "/repo": { type: "host-ro", path: "..." }, "/tmp": { type: "memory" } } */
  mounts?: Record<string, MountConfig>;
  /** Optional initial files to seed into writable mounts */
  files?: Record<string, string>;
  /** Initial working directory inside the sandbox (default: "/") */
  cwd?: string;
  /** Explicit environment variables (host env is NEVER leaked) */
  env?: Record<string, string>;
  /** Enable/disable individual tools or coreutils commands */
  tools?: ToolsConfig;
  /** Resource & timeout limits */
  limits?: SandboxLimits;
  /** Optional override for path to `no-kernel-host` binary */
  hostBinaryPath?: string;
  /** Optional override for path to `no-kernel-guest.wasm` */
  guestWasmPath?: string;
}

export interface ExecOptions {
  cwd?: string;
  env?: Record<string, string>;
  timeoutMs?: number;
}

export interface ExecResult {
  stdout: string;
  stderr: string;
  exitCode: number;
  timedOut: boolean;
  truncated: boolean;
}

export interface StatInfo {
  kind: "file" | "dir";
  size: number;
  readonly: boolean;
}

export interface DirEntry {
  name: string;
  kind: "file" | "dir";
  size: number;
}

export interface DiffEntry {
  path: string;
  kind: "added" | "modified" | "deleted";
}
