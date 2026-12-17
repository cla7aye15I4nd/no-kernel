pub mod coreutils;
pub mod git;
#[cfg(any(feature = "quickjs", feature = "boa"))]
pub mod js;
pub mod jq;
pub mod rg;

use std::collections::{BTreeMap, BTreeSet};

pub struct ExecState {
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub enabled_tools: Option<BTreeSet<String>>, // None => all enabled
    pub max_pipe_bytes: usize,
}

impl ExecState {
    pub fn is_tool_enabled(&self, name: &str) -> bool {
        match &self.enabled_tools {
            None => true,
            Some(set) => set.contains(name),
        }
    }
}

pub struct CmdOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: i32,
}

impl CmdOutput {
    pub fn ok(stdout: Vec<u8>) -> Self {
        Self {
            stdout,
            stderr: Vec::new(),
            exit_code: 0,
        }
    }

    pub fn ok_str(s: impl Into<String>) -> Self {
        Self::ok(s.into().into_bytes())
    }

    pub fn err(code: i32, msg: impl Into<String>) -> Self {
        let mut s = msg.into();
        if !s.ends_with('\n') {
            s.push('\n');
        }
        Self {
            stdout: Vec::new(),
            stderr: s.into_bytes(),
            exit_code: code,
        }
    }
}

pub fn dispatch(
    cmd: &str,
    args: &[String],
    stdin: &[u8],
    state: &mut ExecState,
) -> CmdOutput {
    // Shell-level built-ins always allowed for basic navigation/control
    match cmd {
        "cd" => {
            let target = args.first().map(|s| s.as_str()).unwrap_or("/");
            let resolved = crate::vfs::normalize_path(&state.cwd, target);
            match crate::vfs::stat(&resolved) {
                Ok(st) if st.kind == "dir" => {
                    state.cwd = resolved;
                    return CmdOutput::ok(Vec::new());
                }
                Ok(_) => return CmdOutput::err(1, format!("cd: {target}: Not a directory")),
                Err(e) => return CmdOutput::err(1, format!("cd: {e}")),
            }
        }
        "export" => {
            for arg in args {
                if let Some((k, v)) = arg.split_once('=') {
                    state.env.insert(k.to_string(), v.to_string());
                }
            }
            return CmdOutput::ok(Vec::new());
        }
        "unset" => {
            for arg in args {
                state.env.remove(arg);
            }
            return CmdOutput::ok(Vec::new());
        }
        "true" | ":" => return CmdOutput::ok(Vec::new()),
        "false" => {
            return CmdOutput {
                stdout: Vec::new(),
                stderr: Vec::new(),
                exit_code: 1,
            };
        }
        _ => {}
    }

    // Check allowlist
    if !state.is_tool_enabled(cmd) {
        return CmdOutput::err(127, format!("{cmd}: command not enabled in this sandbox"));
    }

    match cmd {
        "rg" => rg::run(args, stdin, state),
        "jq" => jq::run(args, stdin, state),
        "git" => git::run(args, stdin, state),
        "js" | "node" => {
            #[cfg(any(feature = "quickjs", feature = "boa"))]
            {
                js::run(args, stdin, state)
            }
            #[cfg(not(any(feature = "quickjs", feature = "boa")))]
            {
                let _ = (args, stdin);
                CmdOutput::err(127, format!("{cmd}: js feature not compiled in"))
            }
        }
        _ => coreutils::run(cmd, args, stdin, state),
    }
}
