use crate::builtins::{self, CmdOutput, ExecState};
use crate::vfs;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Pipe,       // |
    And,        // &&
    Or,         // ||
    Semi,       // ;
    RedirOut,   // >
    RedirApp,   // >>
    RedirIn,    // <
}

#[derive(Debug)]
struct SimpleCmd {
    assignments: Vec<(String, String)>,
    argv: Vec<String>,
    redir_in: Option<String>,
    redir_out: Option<(String, bool)>, // (path, append)
}

#[derive(Debug)]
enum ListOp {
    Always, // ;
    And,    // &&
    Or,     // ||
}

struct Pipeline {
    op_before: ListOp,
    cmds: Vec<SimpleCmd>,
}

pub fn eval(input: &str, state: &mut ExecState) -> CmdOutput {
    let tokens = match tokenize(input, state, 0) {
        Ok(t) => t,
        Err(e) => return CmdOutput::err(2, format!("shell syntax error: {e}")),
    };
    let pipelines = match parse(tokens) {
        Ok(p) => p,
        Err(e) => return CmdOutput::err(2, format!("shell parse error: {e}")),
    };

    let mut total_stdout = Vec::new();
    let mut total_stderr = Vec::new();
    let mut last_exit = 0i32;

    for pipe in pipelines {
        let should_run = match pipe.op_before {
            ListOp::Always => true,
            ListOp::And => last_exit == 0,
            ListOp::Or => last_exit != 0,
        };
        if !should_run {
            continue;
        }
        let res = run_pipeline(&pipe.cmds, state);
        total_stdout.extend_from_slice(&res.stdout);
        total_stderr.extend_from_slice(&res.stderr);
        last_exit = res.exit_code;
        state.env.insert("?".to_string(), last_exit.to_string());
    }

    CmdOutput {
        stdout: total_stdout,
        stderr: total_stderr,
        exit_code: last_exit,
    }
}

fn run_pipeline(cmds: &[SimpleCmd], state: &mut ExecState) -> CmdOutput {
    if cmds.is_empty() {
        return CmdOutput::ok(Vec::new());
    }

    let mut pipe_stdin: Vec<u8> = Vec::new();
    let mut all_stderr: Vec<u8> = Vec::new();
    let mut last_exit = 0i32;

    for (idx, cmd) in cmds.iter().enumerate() {
        let is_last = idx + 1 == cmds.len();

        // Pure variable assignment without command
        if cmd.argv.is_empty() {
            for (k, v) in &cmd.assignments {
                state.env.insert(k.clone(), v.clone());
            }
            continue;
        }

        // Handle input redirection
        let current_stdin = if let Some(ref in_path) = cmd.redir_in {
            let p = vfs::normalize_path(&state.cwd, in_path);
            match vfs::read_file(&p) {
                Ok(b) => b,
                Err(e) => return CmdOutput::err(1, format!("shell: {e}")),
            }
        } else {
            std::mem::take(&mut pipe_stdin)
        };

        // Temporarily apply inline assignments
        let mut saved_env = Vec::new();
        for (k, v) in &cmd.assignments {
            saved_env.push((k.clone(), state.env.insert(k.clone(), v.clone())));
        }

        let name = &cmd.argv[0];
        let args = &cmd.argv[1..];
        let mut res = builtins::dispatch(name, args, &current_stdin, state);

        // Restore inline assignments
        for (k, old) in saved_env {
            match old {
                Some(v) => {
                    state.env.insert(k, v);
                }
                None => {
                    state.env.remove(&k);
                }
            }
        }

        all_stderr.extend_from_slice(&res.stderr);
        last_exit = res.exit_code;

        // Handle output redirection
        if let Some((ref out_path, append)) = cmd.redir_out {
            let p = vfs::normalize_path(&state.cwd, out_path);
            if let Err(e) = vfs::write_file(&p, &res.stdout, append) {
                all_stderr.extend_from_slice(format!("shell: {e}\n").as_bytes());
                return CmdOutput {
                    stdout: Vec::new(),
                    stderr: all_stderr,
                    exit_code: 1,
                };
            }
            res.stdout.clear();
        }

        if !is_last {
            if res.stdout.len() > state.max_pipe_bytes {
                all_stderr.extend_from_slice(b"shell: pipe buffer limit exceeded\n");
                return CmdOutput {
                    stdout: Vec::new(),
                    stderr: all_stderr,
                    exit_code: 1,
                };
            }
            pipe_stdin = res.stdout;
        } else {
            return CmdOutput {
                stdout: res.stdout,
                stderr: all_stderr,
                exit_code: last_exit,
            };
        }
    }

    CmdOutput {
        stdout: pipe_stdin,
        stderr: all_stderr,
        exit_code: last_exit,
    }
}

fn tokenize(input: &str, state: &ExecState, last_exit: i32) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;

    let flush = |cur: &mut String, in_word: &mut bool, tokens: &mut Vec<Token>| {
        if *in_word {
            tokens.push(Token::Word(std::mem::take(cur)));
            *in_word = false;
        }
    };

    while i < chars.len() {
        let ch = chars[i];
        match ch {
            ' ' | '\t' | '\r' => {
                flush(&mut cur, &mut in_word, &mut tokens);
                i += 1;
            }
            '\n' => {
                flush(&mut cur, &mut in_word, &mut tokens);
                tokens.push(Token::Semi);
                i += 1;
            }
            '#' if !in_word => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ';' => {
                flush(&mut cur, &mut in_word, &mut tokens);
                tokens.push(Token::Semi);
                i += 1;
            }
            '|' => {
                flush(&mut cur, &mut in_word, &mut tokens);
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    tokens.push(Token::Or);
                    i += 2;
                } else {
                    tokens.push(Token::Pipe);
                    i += 1;
                }
            }
            '&' if i + 1 < chars.len() && chars[i + 1] == '&' => {
                flush(&mut cur, &mut in_word, &mut tokens);
                tokens.push(Token::And);
                i += 2;
            }
            '>' => {
                flush(&mut cur, &mut in_word, &mut tokens);
                if i + 1 < chars.len() && chars[i + 1] == '>' {
                    tokens.push(Token::RedirApp);
                    i += 2;
                } else {
                    tokens.push(Token::RedirOut);
                    i += 1;
                }
            }
            '<' => {
                flush(&mut cur, &mut in_word, &mut tokens);
                tokens.push(Token::RedirIn);
                i += 1;
            }
            '\'' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    cur.push(chars[i]);
                    i += 1;
                }
                if i >= chars.len() {
                    return Err("unclosed single quote".into());
                }
                i += 1;
            }
            '"' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        match chars[i + 1] {
                            '"' | '\\' | '$' | '`' => {
                                cur.push(chars[i + 1]);
                                i += 2;
                            }
                            _ => {
                                cur.push('\\');
                                i += 1;
                            }
                        }
                    } else if chars[i] == '$' {
                        i += 1;
                        expand_var(&chars, &mut i, state, last_exit, &mut cur);
                    } else {
                        cur.push(chars[i]);
                        i += 1;
                    }
                }
                if i >= chars.len() {
                    return Err("unclosed double quote".into());
                }
                i += 1;
            }
            '\\' => {
                in_word = true;
                if i + 1 < chars.len() {
                    cur.push(chars[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '$' => {
                in_word = true;
                i += 1;
                expand_var(&chars, &mut i, state, last_exit, &mut cur);
            }
            c => {
                in_word = true;
                cur.push(c);
                i += 1;
            }
        }
    }
    flush(&mut cur, &mut in_word, &mut tokens);
    Ok(tokens)
}

fn expand_var(chars: &[char], i: &mut usize, state: &ExecState, last_exit: i32, out: &mut String) {
    if *i >= chars.len() {
        out.push('$');
        return;
    }
    if chars[*i] == '?' {
        *i += 1;
        out.push_str(
            state
                .env
                .get("?")
                .map(|s| s.as_str())
                .unwrap_or(&last_exit.to_string()),
        );
        return;
    }
    let name = if chars[*i] == '{' {
        *i += 1;
        let start = *i;
        while *i < chars.len() && chars[*i] != '}' {
            *i += 1;
        }
        let n: String = chars[start..*i].iter().collect();
        if *i < chars.len() && chars[*i] == '}' {
            *i += 1;
        }
        n
    } else {
        let start = *i;
        while *i < chars.len() && (chars[*i].is_ascii_alphanumeric() || chars[*i] == '_') {
            *i += 1;
        }
        chars[start..*i].iter().collect()
    };
    if name.is_empty() {
        out.push('$');
    } else if let Some(val) = state.env.get(&name) {
        out.push_str(val);
    }
}

fn parse(tokens: Vec<Token>) -> Result<Vec<Pipeline>, String> {
    let mut pipelines = Vec::new();
    let mut cur_op = ListOp::Always;
    let mut cur_cmds: Vec<SimpleCmd> = Vec::new();
    let mut cur_cmd = SimpleCmd {
        assignments: Vec::new(),
        argv: Vec::new(),
        redir_in: None,
        redir_out: None,
    };

    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Word(w) => {
                if cur_cmd.argv.is_empty() {
                    if let Some((k, v)) = w.split_once('=') {
                        if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                            cur_cmd.assignments.push((k.to_string(), v.to_string()));
                            i += 1;
                            continue;
                        }
                    }
                }
                cur_cmd.argv.push(w.clone());
                i += 1;
            }
            Token::RedirOut | Token::RedirApp => {
                let append = matches!(tokens[i], Token::RedirApp);
                i += 1;
                match tokens.get(i) {
                    Some(Token::Word(path)) => {
                        cur_cmd.redir_out = Some((path.clone(), append));
                        i += 1;
                    }
                    _ => return Err("expected filename after redirection".into()),
                }
            }
            Token::RedirIn => {
                i += 1;
                match tokens.get(i) {
                    Some(Token::Word(path)) => {
                        cur_cmd.redir_in = Some(path.clone());
                        i += 1;
                    }
                    _ => return Err("expected filename after '<'".into()),
                }
            }
            Token::Pipe => {
                cur_cmds.push(cur_cmd);
                cur_cmd = SimpleCmd {
                    assignments: Vec::new(),
                    argv: Vec::new(),
                    redir_in: None,
                    redir_out: None,
                };
                i += 1;
            }
            Token::Semi | Token::And | Token::Or => {
                if !cur_cmd.argv.is_empty() || !cur_cmd.assignments.is_empty() {
                    cur_cmds.push(cur_cmd);
                }
                if !cur_cmds.is_empty() {
                    pipelines.push(Pipeline {
                        op_before: cur_op,
                        cmds: std::mem::take(&mut cur_cmds),
                    });
                }
                cur_op = match tokens[i] {
                    Token::Semi => ListOp::Always,
                    Token::And => ListOp::And,
                    Token::Or => ListOp::Or,
                    _ => ListOp::Always,
                };
                cur_cmd = SimpleCmd {
                    assignments: Vec::new(),
                    argv: Vec::new(),
                    redir_in: None,
                    redir_out: None,
                };
                i += 1;
            }
        }
    }

    if !cur_cmd.argv.is_empty() || !cur_cmd.assignments.is_empty() {
        cur_cmds.push(cur_cmd);
    }
    if !cur_cmds.is_empty() {
        pipelines.push(Pipeline {
            op_before: cur_op,
            cmds: cur_cmds,
        });
    }

    Ok(pipelines)
}
