/**
 * π-agent (Pi) + no-kernel Extension
 *
 * Keeps Pi on the outside (control plane with LLM API access) while routing
 * all file and shell tools (`read`, `write`, `edit`, `bash`, `ls`) into a
 * kernel-less `no-kernel` WebAssembly sandbox:
 *
 *   - Host project directory is mounted at `/repo` as a Copy-on-Write overlay
 *     (zero-copy read from disk, all writes stay in memory — host disk is never touched!)
 *   - `/tmp` is a quota-enforced in-memory filesystem
 *   - Zero network, zero host env leakage, millisecond startup
 *
 * Usage:
 *   cd /path/to/your/project
 *   pi -e /path/to/no-kernel/examples/pi-agent/index.ts
 */

import path from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import {
  type BashOperations,
  createBashTool,
  createEditTool,
  createLsTool,
  createReadTool,
  createWriteTool,
  type EditOperations,
  type LsOperations,
  type ReadOperations,
  type WriteOperations,
} from "@earendil-works/pi-coding-agent";
import { Sandbox } from "../../packages/no-kernel/dist/src/index.js";

const GUEST_REPO = "/repo";

function toPosix(p: string): string {
  return p.split(path.sep).join(path.posix.sep);
}

function toGuestPath(hostCwd: string, inputPath: string): string {
  const trimmed = inputPath.replace(/^@/, "").trim();
  if (!trimmed) return GUEST_REPO;
  if (path.isAbsolute(trimmed)) {
    const rel = path.relative(hostCwd, trimmed);
    if (rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel))) {
      return rel ? path.posix.join(GUEST_REPO, toPosix(rel)) : GUEST_REPO;
    }
    return path.posix.resolve("/", toPosix(trimmed));
  }
  return path.posix.resolve(GUEST_REPO, toPosix(trimmed));
}

function createReadOps(sandbox: Sandbox, hostCwd: string): ReadOperations {
  return {
    readFile: async (filePath) => {
      const text = await sandbox.readFile(toGuestPath(hostCwd, filePath));
      return Buffer.from(text, "utf8");
    },
    access: async (filePath) => {
      await sandbox.stat(toGuestPath(hostCwd, filePath));
    },
    detectImageMimeType: async () => null,
  };
}

function createWriteOps(sandbox: Sandbox, hostCwd: string): WriteOperations {
  return {
    writeFile: async (filePath, content) => {
      await sandbox.writeFile(toGuestPath(hostCwd, filePath), content);
    },
    mkdir: async (dirPath) => {
      const guest = toGuestPath(hostCwd, dirPath);
      const res = await sandbox.exec(`mkdir -p '${guest.replace(/'/g, "'\\''")}'`);
      if (res.exitCode !== 0) {
        throw new Error(res.stderr || `mkdir failed for ${guest}`);
      }
    },
  };
}

function createEditOps(sandbox: Sandbox, hostCwd: string): EditOperations {
  const readOps = createReadOps(sandbox, hostCwd);
  const writeOps = createWriteOps(sandbox, hostCwd);
  return {
    readFile: readOps.readFile,
    writeFile: writeOps.writeFile,
    access: readOps.access,
  };
}

function createLsOps(sandbox: Sandbox, hostCwd: string): LsOperations {
  return {
    exists: async (filePath) => {
      try {
        await sandbox.stat(toGuestPath(hostCwd, filePath));
        return true;
      } catch {
        return false;
      }
    },
    stat: async (filePath) => {
      const st = await sandbox.stat(toGuestPath(hostCwd, filePath));
      return {
        isDirectory: () => st.kind === "dir",
        isFile: () => st.kind === "file",
        size: st.size,
      } as any;
    },
    readdir: async (dirPath) => {
      const entries = await sandbox.listDir(toGuestPath(hostCwd, dirPath));
      return entries.map((e) => e.name);
    },
  };
}

function createBashOps(sandbox: Sandbox, hostCwd: string): BashOperations {
  return {
    exec: async (command, cwd, { onData, timeout }) => {
      const guestCwd = toGuestPath(hostCwd, cwd);
      const res = await sandbox.exec(command, {
        cwd: guestCwd,
        timeoutMs: timeout ? timeout * 1000 : 15_000,
      });
      if (res.stdout) onData(Buffer.from(res.stdout, "utf8"));
      if (res.stderr) onData(Buffer.from(res.stderr, "utf8"));
      return { exitCode: res.exitCode };
    },
  };
}

export default function noKernelPiExtension(pi: ExtensionAPI) {
  const hostCwd = process.cwd();
  const localRead = createReadTool(hostCwd);
  const localWrite = createWriteTool(hostCwd);
  const localEdit = createEditTool(hostCwd);
  const localBash = createBashTool(hostCwd);
  const localLs = createLsTool(hostCwd);

  let sandbox: Sandbox | undefined;
  let starting: Promise<Sandbox> | undefined;

  async function ensureSandbox(ctx?: ExtensionContext): Promise<Sandbox> {
    if (sandbox) return sandbox;
    if (!starting) {
      starting = Sandbox.create({
        mounts: {
          [GUEST_REPO]: { type: "overlay", path: hostCwd, maxBytes: 32 * 1024 * 1024 },
          "/tmp": { type: "memory", maxBytes: 64 * 1024 * 1024 },
        },
        cwd: GUEST_REPO,
        tools: {
          coreutils: true,
          rg: true,
          jq: true,
          git: true,
          js: true,
        },
        limits: {
          memoryBytes: 128 * 1024 * 1024,
          timeoutMs: 15_000,
        },
      })
        .then((sb) => {
          sandbox = sb;
          ctx?.ui.setStatus(
            "no-kernel",
            ctx.ui.theme.fg("accent", `no-kernel Wasm (${GUEST_REPO} CoW)`)
          );
          ctx?.ui.notify(
            `no-kernel Wasm sandbox ready. ${hostCwd} mounted at ${GUEST_REPO} (CoW overlay).`,
            "info"
          );
          return sb;
        })
        .finally(() => {
          starting = undefined;
        });
    }
    return starting;
  }

  pi.on("session_start", async (_event, ctx) => {
    await ensureSandbox(ctx);
  });

  pi.on("session_shutdown", async (_event, ctx) => {
    const active = sandbox;
    sandbox = undefined;
    if (!active) return;
    await active.close();
    ctx.ui.setStatus("no-kernel", undefined);
  });

  pi.on("before_agent_start", async (event, ctx) => {
    await ensureSandbox(ctx);
    const note =
      `You are operating inside a kernel-less no-kernel WebAssembly sandbox. ` +
      `The project is mounted at ${GUEST_REPO} (Copy-on-Write in-memory overlay; host disk is untouched) ` +
      `and /tmp is an in-memory scratch directory. Available tools include coreutils, rg, jq, read-only git, and QuickJS (js).`;
    return { systemPrompt: `${event.systemPrompt}\n\n${note}` };
  });

  // Route built-in tools into the Wasm sandbox
  pi.registerTool({
    ...localRead,
    async execute(id, params, signal, onUpdate, ctx) {
      const sb = await ensureSandbox(ctx);
      return createReadTool(GUEST_REPO, { operations: createReadOps(sb, hostCwd) }).execute(
        id,
        params,
        signal,
        onUpdate
      );
    },
  });

  pi.registerTool({
    ...localWrite,
    async execute(id, params, signal, onUpdate, ctx) {
      const sb = await ensureSandbox(ctx);
      return createWriteTool(GUEST_REPO, { operations: createWriteOps(sb, hostCwd) }).execute(
        id,
        params,
        signal,
        onUpdate
      );
    },
  });

  pi.registerTool({
    ...localEdit,
    async execute(id, params, signal, onUpdate, ctx) {
      const sb = await ensureSandbox(ctx);
      return createEditTool(GUEST_REPO, { operations: createEditOps(sb, hostCwd) }).execute(
        id,
        params,
        signal,
        onUpdate
      );
    },
  });

  pi.registerTool({
    ...localBash,
    async execute(id, params, signal, onUpdate, ctx) {
      const sb = await ensureSandbox(ctx);
      return createBashTool(GUEST_REPO, { operations: createBashOps(sb, hostCwd) }).execute(
        id,
        params,
        signal,
        onUpdate
      );
    },
  });

  pi.registerTool({
    ...localLs,
    async execute(id, params, signal, onUpdate, ctx) {
      const sb = await ensureSandbox(ctx);
      return createLsTool(GUEST_REPO, { operations: createLsOps(sb, hostCwd) }).execute(
        id,
        params,
        signal,
        onUpdate
      );
    },
  });

  pi.on("user_bash", async (_event, ctx) => {
    const sb = await ensureSandbox(ctx);
    return { operations: createBashOps(sb, hostCwd) };
  });

  // Slash command to inspect all in-memory CoW changes made by the agent
  pi.registerCommand("no-kernel-diff", {
    description: "Show files modified in the no-kernel in-memory CoW overlay",
    handler: async (_args, ctx) => {
      const sb = await ensureSandbox(ctx);
      const changes = await sb.diff();
      if (changes.length === 0) {
        ctx.ui.notify("no-kernel overlay is clean (no modifications).", "info");
        return;
      }
      const lines = changes.map((c) => `[${c.kind}] ${c.path}`).join("\n");
      ctx.ui.notify(`no-kernel overlay changes:\n${lines}`, "info");
    },
  });
}
