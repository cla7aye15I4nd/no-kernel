mod builtins;
mod shell;
mod vfs;

use builtins::ExecState;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct ExecRequest {
    command: String,
    #[serde(default = "default_cwd")]
    cwd: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    enabled_tools: Option<Vec<String>>,
    #[serde(default = "default_pipe_bytes")]
    max_pipe_bytes: usize,
}

fn default_cwd() -> String {
    "/".to_string()
}

fn default_pipe_bytes() -> usize {
    16 * 1024 * 1024
}

fn main() {
    let req_json = match vfs::get_request_json() {
        Ok(s) => s,
        Err(e) => {
            vfs::write_stderr(format!("no-kernel-guest: {e}\n").as_bytes());
            std::process::exit(1);
        }
    };

    let req: ExecRequest = match serde_json::from_str(&req_json) {
        Ok(r) => r,
        Err(e) => {
            vfs::write_stderr(format!("no-kernel-guest: invalid request json: {e}\n").as_bytes());
            std::process::exit(1);
        }
    };

    let enabled_tools = req
        .enabled_tools
        .map(|list| list.into_iter().collect::<BTreeSet<String>>());

    let mut state = ExecState {
        cwd: req.cwd,
        env: req.env,
        enabled_tools,
        max_pipe_bytes: req.max_pipe_bytes,
    };

    let res = shell::eval(&req.command, &mut state);
    vfs::write_stdout(&res.stdout);
    vfs::write_stderr(&res.stderr);
    vfs::set_exit_code(res.exit_code);
}
