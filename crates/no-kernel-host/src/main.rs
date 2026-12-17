mod runtime;
mod vfs;

use anyhow::{anyhow, Result};
use runtime::{RuntimeLimits, WasmRuntime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use vfs::{DiskRoMount, HybridVfs, MemFs, MemQuota, MountBackend, OverlayMount};

#[derive(Deserialize)]
struct RpcRequest {
    id: u64,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Serialize)]
struct RpcResponse {
    id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum MountSpec {
    #[serde(rename = "host-ro")]
    HostRo { path: String },
    #[serde(rename = "memory")]
    Memory {
        #[serde(default = "default_mem_bytes")]
        max_bytes: usize,
        #[serde(default = "default_mem_entries")]
        max_entries: usize,
        #[serde(default = "default_path_len")]
        max_path_len: usize,
    },
    #[serde(rename = "overlay")]
    Overlay {
        path: String,
        #[serde(default = "default_mem_bytes")]
        max_bytes: usize,
        #[serde(default = "default_mem_entries")]
        max_entries: usize,
        #[serde(default = "default_path_len")]
        max_path_len: usize,
    },
}

fn default_mem_bytes() -> usize {
    64 * 1024 * 1024
}
fn default_mem_entries() -> usize {
    4096
}
fn default_path_len() -> usize {
    1024
}

#[derive(Deserialize)]
struct InitParams {
    #[serde(default)]
    mounts: BTreeMap<String, MountSpec>,
    #[serde(default)]
    initial_files: BTreeMap<String, String>,
    #[serde(default = "default_cwd")]
    cwd: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    enabled_tools: Option<Vec<String>>,
    #[serde(default)]
    limits: LimitsParams,
}

fn default_cwd() -> String {
    "/".to_string()
}

#[derive(Deserialize, Default)]
struct LimitsParams {
    memory_bytes: Option<usize>,
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
    max_pipe_bytes: Option<usize>,
}

#[derive(Deserialize)]
struct ExecParams {
    command: String,
    cwd: Option<String>,
    env: Option<BTreeMap<String, String>>,
    timeout_ms: Option<u64>,
}

struct Session {
    vfs: Arc<Mutex<HybridVfs>>,
    cwd: String,
    env: BTreeMap<String, String>,
    enabled_tools: Option<Vec<String>>,
    limits: RuntimeLimits,
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut wasm_path: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--wasm" && i + 1 < args.len() {
            wasm_path = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            i += 1;
        }
    }

    let wasm_path = wasm_path.unwrap_or_else(|| {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
        let dir = exe.parent().unwrap_or_else(|| std::path::Path::new("."));
        dir.join("no_kernel_guest.wasm")
    });

    let runtime = WasmRuntime::from_wasm_file(&wasm_path)?;
    let mut session: Option<Session> = None;

    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: RpcRequest = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let resp = RpcResponse {
                    id: 0,
                    result: None,
                    error: Some(format!("invalid json-rpc request: {e}")),
                };
                writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
                stdout.flush()?;
                continue;
            }
        };

        let should_exit = req.method == "close";
        let resp = match handle_request(&runtime, &mut session, &req.method, req.params) {
            Ok(val) => RpcResponse {
                id: req.id,
                result: Some(val),
                error: None,
            },
            Err(e) => RpcResponse {
                id: req.id,
                result: None,
                error: Some(e.to_string()),
            },
        };

        writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
        stdout.flush()?;

        if should_exit {
            break;
        }
    }

    Ok(())
}

fn handle_request(
    runtime: &WasmRuntime,
    session: &mut Option<Session>,
    method: &str,
    params: Value,
) -> Result<Value> {
    match method {
        "init" => {
            let p: InitParams = serde_json::from_value(params)?;
            let mut vfs = HybridVfs::new();
            for (mp, spec) in p.mounts {
                let backend = match spec {
                    MountSpec::HostRo { path } => {
                        MountBackend::HostRo(DiskRoMount::new(PathBuf::from(path)).map_err(|e| anyhow!(e))?)
                    }
                    MountSpec::Memory {
                        max_bytes,
                        max_entries,
                        max_path_len,
                    } => MountBackend::Memory(MemFs::new(MemQuota {
                        max_bytes,
                        max_entries,
                        max_path_len,
                    })),
                    MountSpec::Overlay {
                        path,
                        max_bytes,
                        max_entries,
                        max_path_len,
                    } => {
                        let lower = DiskRoMount::new(PathBuf::from(path)).map_err(|e| anyhow!(e))?;
                        MountBackend::Overlay(OverlayMount::new(
                            lower,
                            MemQuota {
                                max_bytes,
                                max_entries,
                                max_path_len,
                            },
                        ))
                    }
                };
                vfs.add_mount(&mp, backend);
            }

            // Seed optional initial files into writable mounts
            for (path, content) in p.initial_files {
                if let Some(pos) = path.rfind('/') {
                    if pos > 0 {
                        let _ = vfs.mkdir(&path[..pos], true);
                    }
                }
                vfs.write(&path, content.as_bytes(), false)
                    .map_err(|c| anyhow!("failed to seed file {path} (errno {c})"))?;
            }

            let defaults = RuntimeLimits::default();
            let limits = RuntimeLimits {
                memory_bytes: p.limits.memory_bytes.unwrap_or(defaults.memory_bytes),
                timeout_ms: p.limits.timeout_ms.unwrap_or(defaults.timeout_ms),
                max_output_bytes: p.limits.max_output_bytes.unwrap_or(defaults.max_output_bytes),
                max_pipe_bytes: p.limits.max_pipe_bytes.unwrap_or(defaults.max_pipe_bytes),
            };

            *session = Some(Session {
                vfs: Arc::new(Mutex::new(vfs)),
                cwd: p.cwd,
                env: p.env,
                enabled_tools: p.enabled_tools,
                limits,
            });
            Ok(json!({ "ok": true }))
        }

        "exec" => {
            let s = session
                .as_ref()
                .ok_or_else(|| anyhow!("sandbox not initialized"))?;
            let p: ExecParams = serde_json::from_value(params)?;
            let cwd = p.cwd.as_deref().unwrap_or(&s.cwd);
            let mut env = s.env.clone();
            if let Some(extra) = p.env {
                env.extend(extra);
            }
            let mut limits = s.limits.clone();
            if let Some(t) = p.timeout_ms {
                limits.timeout_ms = t.min(s.limits.timeout_ms);
            }
            let res = runtime.exec(
                s.vfs.clone(),
                &p.command,
                cwd,
                &env,
                &s.enabled_tools,
                &limits,
            )?;
            Ok(serde_json::to_value(res)?)
        }

        "read_file" => {
            let s = session
                .as_ref()
                .ok_or_else(|| anyhow!("sandbox not initialized"))?;
            let path = params["path"]
                .as_str()
                .ok_or_else(|| anyhow!("missing path"))?;
            let vfs = s.vfs.lock().unwrap();
            let mut out = Vec::new();
            let mut off = 0u64;
            loop {
                let chunk = vfs
                    .read(path, off, 64 * 1024)
                    .map_err(|c| anyhow!("read_file {path} failed (errno {c})"))?;
                if chunk.is_empty() {
                    break;
                }
                off += chunk.len() as u64;
                out.extend_from_slice(&chunk);
            }
            Ok(json!({ "content": String::from_utf8_lossy(&out) }))
        }

        "write_file" => {
            let s = session
                .as_ref()
                .ok_or_else(|| anyhow!("sandbox not initialized"))?;
            let path = params["path"]
                .as_str()
                .ok_or_else(|| anyhow!("missing path"))?;
            let content = params["content"]
                .as_str()
                .ok_or_else(|| anyhow!("missing content"))?;
            let mut vfs = s.vfs.lock().unwrap();
            if let Some(pos) = path.rfind('/') {
                if pos > 0 {
                    let _ = vfs.mkdir(&path[..pos], true);
                }
            }
            vfs.write(path, content.as_bytes(), false)
                .map_err(|c| anyhow!("write_file {path} failed (errno {c})"))?;
            Ok(json!({ "ok": true }))
        }

        "list_dir" => {
            let s = session
                .as_ref()
                .ok_or_else(|| anyhow!("sandbox not initialized"))?;
            let path = params["path"].as_str().unwrap_or("/");
            let vfs = s.vfs.lock().unwrap();
            let entries = vfs
                .list(path)
                .map_err(|c| anyhow!("list_dir {path} failed (errno {c})"))?;
            Ok(serde_json::to_value(entries)?)
        }

        "stat" => {
            let s = session
                .as_ref()
                .ok_or_else(|| anyhow!("sandbox not initialized"))?;
            let path = params["path"]
                .as_str()
                .ok_or_else(|| anyhow!("missing path"))?;
            let vfs = s.vfs.lock().unwrap();
            let st = vfs
                .stat(path)
                .map_err(|c| anyhow!("stat {path} failed (errno {c})"))?;
            Ok(serde_json::to_value(st)?)
        }

        "diff" => {
            let s = session
                .as_ref()
                .ok_or_else(|| anyhow!("sandbox not initialized"))?;
            let vfs = s.vfs.lock().unwrap();
            Ok(serde_json::to_value(vfs.diff())?)
        }

        "close" => Ok(json!({ "ok": true })),

        other => Err(anyhow!("unknown method: {other}")),
    }
}
