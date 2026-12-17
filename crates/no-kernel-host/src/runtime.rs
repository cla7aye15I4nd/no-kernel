use crate::vfs::{HybridVfs, EINVAL, EIO};
use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wasmtime::{
    Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap,
};
use wasmtime_wasi::preview1::{self, WasiP1Ctx};
use wasmtime_wasi::WasiCtxBuilder;

const ERANGE: i32 = -34;
const MAX_HOST_PATH_LEN: usize = 4096;
const MAX_HOST_RW_CHUNK: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RuntimeLimits {
    pub memory_bytes: usize,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub max_pipe_bytes: usize,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 128 * 1024 * 1024,
            timeout_ms: 10_000,
            max_output_bytes: 2 * 1024 * 1024,
            max_pipe_bytes: 16 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub timed_out: bool,
    pub truncated: bool,
}

#[derive(Serialize)]
struct GuestRequest<'a> {
    command: &'a str,
    cwd: &'a str,
    env: &'a BTreeMap<String, String>,
    enabled_tools: &'a Option<Vec<String>>,
    max_pipe_bytes: usize,
}

struct HostState {
    wasi: WasiP1Ctx,
    limits: StoreLimits,
    vfs: Arc<Mutex<HybridVfs>>,
    request_json: Vec<u8>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit_code: i32,
    max_output_bytes: usize,
    truncated: bool,
}

pub struct WasmRuntime {
    engine: Engine,
    module: Module,
    linker: Linker<HostState>,
}

impl WasmRuntime {
    pub fn from_wasm_file(wasm_path: &Path) -> Result<Self> {
        let mut cfg = Config::new();
        cfg.epoch_interruption(true);
        let engine = Engine::new(&cfg)?;

        // Spawn a lightweight background epoch ticker (10ms resolution)
        let ticker_engine = engine.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(10));
            ticker_engine.increment_epoch();
        });

        let cwasm_path = wasm_path.with_extension("cwasm");
        let wasm_mtime = std::fs::metadata(wasm_path).and_then(|m| m.modified()).ok();
        let cwasm_mtime = std::fs::metadata(&cwasm_path).and_then(|m| m.modified()).ok();

        let module = if let (Some(wm), Some(cm)) = (wasm_mtime, cwasm_mtime) {
            if cm >= wm {
                unsafe { Module::deserialize_file(&engine, &cwasm_path) }.ok()
            } else {
                None
            }
        } else {
            None
        };

        let module = match module {
            Some(m) => m,
            None => {
                let bytes = std::fs::read(wasm_path).with_context(|| {
                    format!("failed to read guest wasm at {}", wasm_path.display())
                })?;
                let m = Module::new(&engine, &bytes).with_context(|| {
                    format!("failed to compile guest wasm at {}", wasm_path.display())
                })?;
                if let Ok(serialized) = m.serialize() {
                    let _ = std::fs::write(&cwasm_path, serialized);
                }
                m
            }
        };

        let mut linker: Linker<HostState> = Linker::new(&engine);
        preview1::add_to_linker_sync(&mut linker, |s: &mut HostState| &mut s.wasi)?;
        register_hostcalls(&mut linker)?;

        Ok(Self {
            engine,
            module,
            linker,
        })
    }

    pub fn exec(
        &self,
        vfs: Arc<Mutex<HybridVfs>>,
        command: &str,
        cwd: &str,
        env: &BTreeMap<String, String>,
        enabled_tools: &Option<Vec<String>>,
        limits: &RuntimeLimits,
    ) -> Result<ExecResult> {
        let req = GuestRequest {
            command,
            cwd,
            env,
            enabled_tools,
            max_pipe_bytes: limits.max_pipe_bytes,
        };
        let request_json = serde_json::to_vec(&req)?;

        // Zero ambient authority WASI context: no host env, no preopened host dirs
        let wasi = WasiCtxBuilder::new().build_p1();

        let store_limits = StoreLimitsBuilder::new()
            .memory_size(limits.memory_bytes)
            .table_elements(100_000)
            .instances(4)
            .build();

        let state = HostState {
            wasi,
            limits: store_limits,
            vfs,
            request_json,
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit_code: 0,
            max_output_bytes: limits.max_output_bytes,
            truncated: false,
        };

        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);

        // Epoch deadline: 10ms per tick
        let ticks = (limits.timeout_ms / 10).max(1);
        store.set_epoch_deadline(ticks);

        let instance = self.linker.instantiate(&mut store, &self.module)?;
        let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;

        let mut exit_code_override: Option<i32> = None;
        let mut timed_out = false;

        if let Err(err) = start.call(&mut store, ()) {
            if let Some(exit) = err
                .downcast_ref::<wasmtime_wasi::I32Exit>()
                .or_else(|| err.root_cause().downcast_ref::<wasmtime_wasi::I32Exit>())
            {
                exit_code_override = Some(exit.0);
            } else if let Some(trap) = err
                .downcast_ref::<Trap>()
                .or_else(|| err.root_cause().downcast_ref::<Trap>())
            {
                if *trap == Trap::Interrupt {
                    timed_out = true;
                    exit_code_override = Some(124);
                    store
                        .data_mut()
                        .stderr
                        .extend_from_slice(b"no-kernel: execution timed out\n");
                } else {
                    exit_code_override = Some(139);
                    let msg = format!("no-kernel: wasm trap ({trap})\n");
                    store.data_mut().stderr.extend_from_slice(msg.as_bytes());
                }
            } else {
                exit_code_override = Some(1);
                let msg = format!("no-kernel: runtime error: {err}\n");
                store.data_mut().stderr.extend_from_slice(msg.as_bytes());
            }
        }

        let data = store.into_data();
        Ok(ExecResult {
            stdout: String::from_utf8_lossy(&data.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&data.stderr).into_owned(),
            exit_code: exit_code_override.unwrap_or(data.exit_code),
            timed_out,
            truncated: data.truncated,
        })
    }
}

fn read_guest_str(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32, max_len: usize) -> Option<String> {
    if ptr < 0 || len < 0 || (len as usize) > max_len {
        return None;
    }
    let mem = caller.get_export("memory")?.into_memory()?;
    let mut buf = vec![0u8; len as usize];
    mem.read(&caller, ptr as usize, &mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn read_guest_bytes(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32, max_len: usize) -> Option<Vec<u8>> {
    if ptr < 0 || len < 0 || (len as usize) > max_len {
        return None;
    }
    let mem = caller.get_export("memory")?.into_memory()?;
    let mut buf = vec![0u8; len as usize];
    mem.read(&caller, ptr as usize, &mut buf).ok()?;
    Some(buf)
}

fn write_guest_bytes(caller: &mut Caller<'_, HostState>, ptr: i32, max_len: i32, data: &[u8]) -> i32 {
    if ptr < 0 || max_len < 0 {
        return EINVAL as i32;
    }
    if data.len() > max_len as usize {
        return ERANGE;
    }
    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return EIO as i32;
    };
    if mem.write(caller, ptr as usize, data).is_err() {
        return EIO as i32;
    }
    data.len() as i32
}

fn register_hostcalls(linker: &mut Linker<HostState>) -> Result<()> {
    linker.func_wrap(
        "no_kernel",
        "host_get_request",
        |mut caller: Caller<'_, HostState>, buf_ptr: i32, buf_len: i32| -> i32 {
            let data = caller.data().request_json.clone();
            write_guest_bytes(&mut caller, buf_ptr, buf_len, &data)
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_write_stdout",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
            let Some(bytes) = read_guest_bytes(&mut caller, ptr, len, MAX_HOST_RW_CHUNK) else {
                return EINVAL as i32;
            };
            let state = caller.data_mut();
            let remaining = state.max_output_bytes.saturating_sub(state.stdout.len());
            if bytes.len() > remaining {
                state.stdout.extend_from_slice(&bytes[..remaining]);
                state.truncated = true;
                return remaining as i32;
            }
            state.stdout.extend_from_slice(&bytes);
            bytes.len() as i32
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_write_stderr",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
            let Some(bytes) = read_guest_bytes(&mut caller, ptr, len, MAX_HOST_RW_CHUNK) else {
                return EINVAL as i32;
            };
            let state = caller.data_mut();
            let remaining = state.max_output_bytes.saturating_sub(state.stderr.len());
            if bytes.len() > remaining {
                state.stderr.extend_from_slice(&bytes[..remaining]);
                state.truncated = true;
                return remaining as i32;
            }
            state.stderr.extend_from_slice(&bytes);
            bytes.len() as i32
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_set_exit_code",
        |mut caller: Caller<'_, HostState>, code: i32| {
            caller.data_mut().exit_code = code;
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_vfs_read",
        |mut caller: Caller<'_, HostState>,
         path_ptr: i32,
         path_len: i32,
         offset: i64,
         buf_ptr: i32,
         buf_len: i32|
         -> i64 {
            if offset < 0 || buf_len < 0 {
                return EINVAL;
            }
            let Some(path) = read_guest_str(&mut caller, path_ptr, path_len, MAX_HOST_PATH_LEN) else {
                return EINVAL;
            };
            let max_read = (buf_len as usize).min(MAX_HOST_RW_CHUNK);
            let res = {
                let vfs = caller.data().vfs.lock().unwrap();
                vfs.read(&path, offset as u64, max_read)
            };
            match res {
                Ok(chunk) => write_guest_bytes(&mut caller, buf_ptr, buf_len, &chunk) as i64,
                Err(code) => code,
            }
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_vfs_write",
        |mut caller: Caller<'_, HostState>,
         path_ptr: i32,
         path_len: i32,
         data_ptr: i32,
         data_len: i32,
         append: i32|
         -> i64 {
            let Some(path) = read_guest_str(&mut caller, path_ptr, path_len, MAX_HOST_PATH_LEN) else {
                return EINVAL;
            };
            let Some(data) = read_guest_bytes(&mut caller, data_ptr, data_len, MAX_HOST_RW_CHUNK) else {
                return EINVAL;
            };
            let mut vfs = caller.data().vfs.lock().unwrap();
            match vfs.write(&path, &data, append != 0) {
                Ok(()) => 0,
                Err(code) => code,
            }
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_vfs_stat",
        |mut caller: Caller<'_, HostState>,
         path_ptr: i32,
         path_len: i32,
         out_ptr: i32,
         out_len: i32|
         -> i32 {
            let Some(path) = read_guest_str(&mut caller, path_ptr, path_len, MAX_HOST_PATH_LEN) else {
                return EINVAL as i32;
            };
            let res = {
                let vfs = caller.data().vfs.lock().unwrap();
                vfs.stat(&path)
            };
            match res {
                Ok(st) => {
                    let json = serde_json::to_vec(&st).unwrap_or_default();
                    write_guest_bytes(&mut caller, out_ptr, out_len, &json)
                }
                Err(code) => code as i32,
            }
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_vfs_list",
        |mut caller: Caller<'_, HostState>,
         path_ptr: i32,
         path_len: i32,
         out_ptr: i32,
         out_len: i32|
         -> i32 {
            let Some(path) = read_guest_str(&mut caller, path_ptr, path_len, MAX_HOST_PATH_LEN) else {
                return EINVAL as i32;
            };
            let res = {
                let vfs = caller.data().vfs.lock().unwrap();
                vfs.list(&path)
            };
            match res {
                Ok(list) => {
                    let json = serde_json::to_vec(&list).unwrap_or_default();
                    write_guest_bytes(&mut caller, out_ptr, out_len, &json)
                }
                Err(code) => code as i32,
            }
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_vfs_mkdir",
        |mut caller: Caller<'_, HostState>, path_ptr: i32, path_len: i32, recursive: i32| -> i32 {
            let Some(path) = read_guest_str(&mut caller, path_ptr, path_len, MAX_HOST_PATH_LEN) else {
                return EINVAL as i32;
            };
            let mut vfs = caller.data().vfs.lock().unwrap();
            match vfs.mkdir(&path, recursive != 0) {
                Ok(()) => 0,
                Err(code) => code as i32,
            }
        },
    )?;

    linker.func_wrap(
        "no_kernel",
        "host_vfs_remove",
        |mut caller: Caller<'_, HostState>, path_ptr: i32, path_len: i32, recursive: i32| -> i32 {
            let Some(path) = read_guest_str(&mut caller, path_ptr, path_len, MAX_HOST_PATH_LEN) else {
                return EINVAL as i32;
            };
            let mut vfs = caller.data().vfs.lock().unwrap();
            match vfs.remove(&path, recursive != 0) {
                Ok(()) => 0,
                Err(code) => code as i32,
            }
        },
    )?;

    Ok(())
}
