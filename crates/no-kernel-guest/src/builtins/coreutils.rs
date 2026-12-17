use crate::builtins::{CmdOutput, ExecState};
use crate::vfs;
use regex::RegexBuilder;

pub fn run(cmd: &str, args: &[String], stdin: &[u8], state: &mut ExecState) -> CmdOutput {
    match cmd {
        "echo" => cmd_echo(args),
        "pwd" => CmdOutput::ok_str(format!("{}\n", state.cwd)),
        "env" => {
            let mut out = String::new();
            for (k, v) in &state.env {
                out.push_str(&format!("{k}={v}\n"));
            }
            CmdOutput::ok_str(out)
        }
        "ls" => cmd_ls(args, state),
        "cat" => cmd_cat(args, stdin, state),
        "head" => cmd_head(args, stdin, state),
        "tail" => cmd_tail(args, stdin, state),
        "wc" => cmd_wc(args, stdin, state),
        "sort" => cmd_sort(args, stdin, state),
        "uniq" => cmd_uniq(args, stdin, state),
        "cut" => cmd_cut(args, stdin, state),
        "tr" => cmd_tr(args, stdin),
        "mkdir" => cmd_mkdir(args, state),
        "rm" => cmd_rm(args, state),
        "cp" => cmd_cp(args, state),
        "mv" => cmd_mv(args, state),
        "touch" => cmd_touch(args, state),
        "stat" => cmd_stat(args, state),
        "tee" => cmd_tee(args, stdin, state),
        "find" => cmd_find(args, state),
        "grep" => cmd_grep(args, stdin, state),
        "sed" => cmd_sed(args, stdin, state),
        "basename" => cmd_basename(args),
        "dirname" => cmd_dirname(args),
        "test" | "[" => cmd_test(args, state),
        _ => CmdOutput::err(127, format!("{cmd}: command not found")),
    }
}

fn cmd_echo(args: &[String]) -> CmdOutput {
    let mut no_newline = false;
    let mut interpret_escapes = false;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-n" => {
                no_newline = true;
                idx += 1;
            }
            "-e" => {
                interpret_escapes = true;
                idx += 1;
            }
            _ => break,
        }
    }
    let joined = args[idx..].join(" ");
    let mut out = if interpret_escapes {
        joined
            .replace("\\n", "\n")
            .replace("\\t", "\t")
            .replace("\\r", "\r")
            .replace("\\\\", "\\")
    } else {
        joined
    };
    if !no_newline {
        out.push('\n');
    }
    CmdOutput::ok_str(out)
}

fn cmd_ls(args: &[String], state: &ExecState) -> CmdOutput {
    let mut show_all = false;
    let mut long_fmt = false;
    let mut paths: Vec<String> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'a' | 'A' => show_all = true,
                    'l' => long_fmt = true,
                    '1' => {}
                    _ => {}
                }
            }
        } else {
            paths.push(a.clone());
        }
    }
    if paths.is_empty() {
        paths.push(".".to_string());
    }

    let mut out = String::new();
    let multi = paths.len() > 1;
    for (i, p) in paths.iter().enumerate() {
        let resolved = vfs::normalize_path(&state.cwd, p);
        match vfs::stat(&resolved) {
            Ok(st) if st.kind == "file" => {
                if long_fmt {
                    out.push_str(&format!("-rw-r--r-- {:>8} {p}\n", st.size));
                } else {
                    out.push_str(&format!("{p}\n"));
                }
            }
            Ok(_) => {
                if multi {
                    if i > 0 {
                        out.push('\n');
                    }
                    out.push_str(&format!("{p}:\n"));
                }
                match vfs::list_dir(&resolved) {
                    Ok(mut entries) => {
                        entries.sort_by(|a, b| a.name.cmp(&b.name));
                        for e in entries {
                            if !show_all && e.name.starts_with('.') {
                                continue;
                            }
                            if long_fmt {
                                let prefix = if e.kind == "dir" { "drwxr-xr-x" } else { "-rw-r--r--" };
                                out.push_str(&format!("{prefix} {:>8} {}\n", e.size, e.name));
                            } else {
                                out.push_str(&format!("{}\n", e.name));
                            }
                        }
                    }
                    Err(e) => return CmdOutput::err(1, format!("ls: {e}")),
                }
            }
            Err(e) => return CmdOutput::err(1, format!("ls: {e}")),
        }
    }
    CmdOutput::ok_str(out)
}

fn read_input_or_files(files: &[String], stdin: &[u8], state: &ExecState) -> Result<Vec<u8>, String> {
    if files.is_empty() {
        return Ok(stdin.to_vec());
    }
    let mut out = Vec::new();
    for f in files {
        if f == "-" {
            out.extend_from_slice(stdin);
        } else {
            let p = vfs::normalize_path(&state.cwd, f);
            out.extend_from_slice(&vfs::read_file(&p)?);
        }
    }
    Ok(out)
}

fn cmd_cat(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut number_lines = false;
    let mut files = Vec::new();
    for a in args {
        if a == "-n" {
            number_lines = true;
        } else {
            files.push(a.clone());
        }
    }
    match read_input_or_files(&files, stdin, state) {
        Ok(data) => {
            if !number_lines {
                CmdOutput::ok(data)
            } else {
                let s = String::from_utf8_lossy(&data);
                let mut out = String::new();
                for (i, line) in s.lines().enumerate() {
                    out.push_str(&format!("{:>6}\t{line}\n", i + 1));
                }
                CmdOutput::ok_str(out)
            }
        }
        Err(e) => CmdOutput::err(1, format!("cat: {e}")),
    }
}

fn parse_n_arg(args: &[String], default_n: usize) -> (usize, Vec<String>) {
    let mut n = default_n;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-n" && i + 1 < args.len() {
            if let Ok(v) = args[i + 1].parse::<usize>() {
                n = v;
            }
            i += 2;
        } else if let Some(rest) = args[i].strip_prefix("-n") {
            if let Ok(v) = rest.parse::<usize>() {
                n = v;
            }
            i += 1;
        } else if args[i].starts_with('-') && args[i][1..].chars().all(|c| c.is_ascii_digit()) {
            if let Ok(v) = args[i][1..].parse::<usize>() {
                n = v;
            }
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }
    (n, files)
}

fn cmd_head(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let (n, files) = parse_n_arg(args, 10);
    match read_input_or_files(&files, stdin, state) {
        Ok(data) => {
            let s = String::from_utf8_lossy(&data);
            let mut out = String::new();
            for line in s.lines().take(n) {
                out.push_str(line);
                out.push('\n');
            }
            CmdOutput::ok_str(out)
        }
        Err(e) => CmdOutput::err(1, format!("head: {e}")),
    }
}

fn cmd_tail(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let (n, files) = parse_n_arg(args, 10);
    match read_input_or_files(&files, stdin, state) {
        Ok(data) => {
            let s = String::from_utf8_lossy(&data);
            let lines: Vec<&str> = s.lines().collect();
            let start = lines.len().saturating_sub(n);
            let mut out = String::new();
            for line in &lines[start..] {
                out.push_str(line);
                out.push('\n');
            }
            CmdOutput::ok_str(out)
        }
        Err(e) => CmdOutput::err(1, format!("tail: {e}")),
    }
}

fn cmd_wc(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut show_l = false;
    let mut show_w = false;
    let mut show_c = false;
    let mut files = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'l' => show_l = true,
                    'w' => show_w = true,
                    'c' | 'm' => show_c = true,
                    _ => {}
                }
            }
        } else {
            files.push(a.clone());
        }
    }
    if !show_l && !show_w && !show_c {
        show_l = true;
        show_w = true;
        show_c = true;
    }

    let format_counts = |data: &[u8], name: Option<&str>| -> String {
        let lines = data.iter().filter(|&&b| b == b'\n').count();
        let s = String::from_utf8_lossy(data);
        let words = s.split_whitespace().count();
        let bytes = data.len();
        let mut parts = Vec::new();
        if show_l {
            parts.push(lines.to_string());
        }
        if show_w {
            parts.push(words.to_string());
        }
        if show_c {
            parts.push(bytes.to_string());
        }
        if let Some(n) = name {
            format!("{} {n}\n", parts.join(" "))
        } else {
            format!("{}\n", parts.join(" "))
        }
    };

    if files.is_empty() {
        return CmdOutput::ok_str(format_counts(stdin, None));
    }
    let mut out = String::new();
    for f in &files {
        let p = vfs::normalize_path(&state.cwd, f);
        match vfs::read_file(&p) {
            Ok(data) => out.push_str(&format_counts(&data, Some(f))),
            Err(e) => return CmdOutput::err(1, format!("wc: {e}")),
        }
    }
    CmdOutput::ok_str(out)
}

fn cmd_sort(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut reverse = false;
    let mut numeric = false;
    let mut unique = false;
    let mut files = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'r' => reverse = true,
                    'n' => numeric = true,
                    'u' => unique = true,
                    _ => {}
                }
            }
        } else {
            files.push(a.clone());
        }
    }
    match read_input_or_files(&files, stdin, state) {
        Ok(data) => {
            let s = String::from_utf8_lossy(&data);
            let mut lines: Vec<String> = s.lines().map(|l| l.to_string()).collect();
            if numeric {
                lines.sort_by(|a, b| {
                    let fa = a.trim().parse::<f64>().unwrap_or(0.0);
                    let fb = b.trim().parse::<f64>().unwrap_or(0.0);
                    fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
                });
            } else {
                lines.sort();
            }
            if reverse {
                lines.reverse();
            }
            if unique {
                lines.dedup();
            }
            let mut out = lines.join("\n");
            if !out.is_empty() {
                out.push('\n');
            }
            CmdOutput::ok_str(out)
        }
        Err(e) => CmdOutput::err(1, format!("sort: {e}")),
    }
}

fn cmd_uniq(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut count = false;
    let mut files = Vec::new();
    for a in args {
        if a == "-c" {
            count = true;
        } else {
            files.push(a.clone());
        }
    }
    match read_input_or_files(&files, stdin, state) {
        Ok(data) => {
            let s = String::from_utf8_lossy(&data);
            let mut out = String::new();
            let mut prev: Option<&str> = None;
            let mut cnt = 0usize;
            for line in s.lines() {
                if prev == Some(line) {
                    cnt += 1;
                } else {
                    if let Some(p) = prev {
                        if count {
                            out.push_str(&format!("{cnt:>7} {p}\n"));
                        } else {
                            out.push_str(&format!("{p}\n"));
                        }
                    }
                    prev = Some(line);
                    cnt = 1;
                }
            }
            if let Some(p) = prev {
                if count {
                    out.push_str(&format!("{cnt:>7} {p}\n"));
                } else {
                    out.push_str(&format!("{p}\n"));
                }
            }
            CmdOutput::ok_str(out)
        }
        Err(e) => CmdOutput::err(1, format!("uniq: {e}")),
    }
}

fn cmd_cut(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut delim = '\t';
    let mut field: Option<usize> = None;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-d" && i + 1 < args.len() {
            delim = args[i + 1].chars().next().unwrap_or('\t');
            i += 2;
        } else if let Some(d) = args[i].strip_prefix("-d") {
            delim = d.chars().next().unwrap_or('\t');
            i += 1;
        } else if args[i] == "-f" && i + 1 < args.len() {
            field = args[i + 1].parse::<usize>().ok();
            i += 2;
        } else if let Some(f) = args[i].strip_prefix("-f") {
            field = f.parse::<usize>().ok();
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }
    let fidx = field.unwrap_or(1).saturating_sub(1);
    match read_input_or_files(&files, stdin, state) {
        Ok(data) => {
            let s = String::from_utf8_lossy(&data);
            let mut out = String::new();
            for line in s.lines() {
                let parts: Vec<&str> = line.split(delim).collect();
                out.push_str(parts.get(fidx).copied().unwrap_or(""));
                out.push('\n');
            }
            CmdOutput::ok_str(out)
        }
        Err(e) => CmdOutput::err(1, format!("cut: {e}")),
    }
}

fn cmd_tr(args: &[String], stdin: &[u8]) -> CmdOutput {
    let mut delete = false;
    let mut sets = Vec::new();
    for a in args {
        if a == "-d" {
            delete = true;
        } else {
            sets.push(a.clone());
        }
    }
    let s = String::from_utf8_lossy(stdin);
    if delete && !sets.is_empty() {
        let del: Vec<char> = sets[0].chars().collect();
        let out: String = s.chars().filter(|c| !del.contains(c)).collect();
        return CmdOutput::ok_str(out);
    }
    if sets.len() >= 2 {
        let from: Vec<char> = sets[0].chars().collect();
        let to: Vec<char> = sets[1].chars().collect();
        let out: String = s
            .chars()
            .map(|c| {
                if let Some(pos) = from.iter().position(|&x| x == c) {
                    *to.get(pos).or_else(|| to.last()).unwrap_or(&c)
                } else {
                    c
                }
            })
            .collect();
        return CmdOutput::ok_str(out);
    }
    CmdOutput::ok(stdin.to_vec())
}

fn cmd_mkdir(args: &[String], state: &ExecState) -> CmdOutput {
    let mut recursive = false;
    let mut dirs = Vec::new();
    for a in args {
        if a == "-p" {
            recursive = true;
        } else {
            dirs.push(a.clone());
        }
    }
    for d in dirs {
        let p = vfs::normalize_path(&state.cwd, &d);
        if let Err(e) = vfs::mkdir(&p, recursive) {
            return CmdOutput::err(1, format!("mkdir: {e}"));
        }
    }
    CmdOutput::ok(Vec::new())
}

fn cmd_rm(args: &[String], state: &ExecState) -> CmdOutput {
    let mut recursive = false;
    let mut force = false;
    let mut targets = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'r' | 'R' => recursive = true,
                    'f' => force = true,
                    _ => {}
                }
            }
        } else {
            targets.push(a.clone());
        }
    }
    for t in targets {
        let p = vfs::normalize_path(&state.cwd, &t);
        if let Err(e) = vfs::remove(&p, recursive) {
            if !force {
                return CmdOutput::err(1, format!("rm: {e}"));
            }
        }
    }
    CmdOutput::ok(Vec::new())
}

fn cmd_cp(args: &[String], state: &ExecState) -> CmdOutput {
    let files: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if files.len() < 2 {
        return CmdOutput::err(1, "cp: missing file operand");
    }
    let src = vfs::normalize_path(&state.cwd, files[0]);
    let dst = vfs::normalize_path(&state.cwd, files[1]);
    let data = match vfs::read_file(&src) {
        Ok(d) => d,
        Err(e) => return CmdOutput::err(1, format!("cp: {e}")),
    };
    let final_dst = match vfs::stat(&dst) {
        Ok(st) if st.kind == "dir" => {
            let name = src.rsplit('/').next().unwrap_or("file");
            vfs::normalize_path(&dst, name)
        }
        _ => dst,
    };
    if let Err(e) = vfs::write_file(&final_dst, &data, false) {
        return CmdOutput::err(1, format!("cp: {e}"));
    }
    CmdOutput::ok(Vec::new())
}

fn cmd_mv(args: &[String], state: &ExecState) -> CmdOutput {
    let res = cmd_cp(args, state);
    if res.exit_code != 0 {
        return res;
    }
    let files: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let src = vfs::normalize_path(&state.cwd, files[0]);
    if let Err(e) = vfs::remove(&src, false) {
        return CmdOutput::err(1, format!("mv: {e}"));
    }
    CmdOutput::ok(Vec::new())
}

fn cmd_touch(args: &[String], state: &ExecState) -> CmdOutput {
    for a in args {
        if a.starts_with('-') {
            continue;
        }
        let p = vfs::normalize_path(&state.cwd, a);
        if vfs::stat(&p).is_err() {
            if let Err(e) = vfs::write_file(&p, &[], false) {
                return CmdOutput::err(1, format!("touch: {e}"));
            }
        }
    }
    CmdOutput::ok(Vec::new())
}

fn cmd_stat(args: &[String], state: &ExecState) -> CmdOutput {
    let mut out = String::new();
    for a in args {
        if a.starts_with('-') {
            continue;
        }
        let p = vfs::normalize_path(&state.cwd, a);
        match vfs::stat(&p) {
            Ok(st) => {
                out.push_str(&format!(
                    "File: {a}\nType: {}\nSize: {}\nReadOnly: {}\n",
                    st.kind, st.size, st.readonly
                ));
            }
            Err(e) => return CmdOutput::err(1, format!("stat: {e}")),
        }
    }
    CmdOutput::ok_str(out)
}

fn cmd_tee(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut append = false;
    let mut files = Vec::new();
    for a in args {
        if a == "-a" {
            append = true;
        } else {
            files.push(a.clone());
        }
    }
    for f in files {
        let p = vfs::normalize_path(&state.cwd, &f);
        if let Err(e) = vfs::write_file(&p, stdin, append) {
            return CmdOutput::err(1, format!("tee: {e}"));
        }
    }
    CmdOutput::ok(stdin.to_vec())
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let mut regex_str = String::from("^");
    for ch in pattern.chars() {
        match ch {
            '*' => regex_str.push_str(".*"),
            '?' => regex_str.push('.'),
            '.' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | '[' | ']' | '\\' => {
                regex_str.push('\\');
                regex_str.push(ch);
            }
            c => regex_str.push(c),
        }
    }
    regex_str.push('$');
    regex::Regex::new(&regex_str).map(|r| r.is_match(text)).unwrap_or(false)
}

fn cmd_find(args: &[String], state: &ExecState) -> CmdOutput {
    let mut root = ".".to_string();
    let mut name_pat: Option<String> = None;
    let mut type_filter: Option<String> = None;
    let mut max_depth: Option<usize> = None;

    let mut i = 0;
    if i < args.len() && !args[i].starts_with('-') {
        root = args[i].clone();
        i += 1;
    }
    while i < args.len() {
        match args[i].as_str() {
            "-name" if i + 1 < args.len() => {
                name_pat = Some(args[i + 1].clone());
                i += 2;
            }
            "-type" if i + 1 < args.len() => {
                type_filter = Some(args[i + 1].clone());
                i += 2;
            }
            "-maxdepth" if i + 1 < args.len() => {
                max_depth = args[i + 1].parse().ok();
                i += 2;
            }
            _ => i += 1,
        }
    }

    let resolved_root = vfs::normalize_path(&state.cwd, &root);
    let mut out = String::new();
    fn walk(
        abs: &str,
        display: &str,
        depth: usize,
        max_depth: Option<usize>,
        name_pat: &Option<String>,
        type_filter: &Option<String>,
        out: &mut String,
    ) {
        let Ok(st) = vfs::stat(abs) else { return };
        let base = abs.rsplit('/').next().unwrap_or("");
        let type_ok = match type_filter.as_deref() {
            Some("f") => st.kind == "file",
            Some("d") => st.kind == "dir",
            _ => true,
        };
        let name_ok = match name_pat {
            Some(pat) => glob_match(pat, base),
            None => true,
        };
        if type_ok && name_ok {
            out.push_str(display);
            out.push('\n');
        }
        if st.kind == "dir" {
            if let Some(md) = max_depth {
                if depth >= md {
                    return;
                }
            }
            if let Ok(mut entries) = vfs::list_dir(abs) {
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                for e in entries {
                    let child_abs = if abs == "/" {
                        format!("/{}", e.name)
                    } else {
                        format!("{abs}/{}", e.name)
                    };
                    let child_disp = if display == "/" {
                        format!("/{}", e.name)
                    } else {
                        format!("{display}/{}", e.name)
                    };
                    walk(&child_abs, &child_disp, depth + 1, max_depth, name_pat, type_filter, out);
                }
            }
        }
    }

    walk(&resolved_root, &root, 0, max_depth, &name_pat, &type_filter, &mut out);
    CmdOutput::ok_str(out)
}

fn cmd_grep(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut ignore_case = false;
    let mut line_number = false;
    let mut invert = false;
    let mut count_only = false;
    let mut pattern: Option<String> = None;
    let mut files = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 && pattern.is_none() {
            for ch in a[1..].chars() {
                match ch {
                    'i' => ignore_case = true,
                    'n' => line_number = true,
                    'v' => invert = true,
                    'c' => count_only = true,
                    'E' | 'r' | 'R' => {}
                    _ => {}
                }
            }
        } else if pattern.is_none() {
            pattern = Some(a.clone());
        } else {
            files.push(a.clone());
        }
    }

    let Some(pat) = pattern else {
        return CmdOutput::err(2, "grep: missing pattern");
    };
    let re = match RegexBuilder::new(&pat).case_insensitive(ignore_case).build() {
        Ok(r) => r,
        Err(e) => return CmdOutput::err(2, format!("grep: invalid regex: {e}")),
    };

    let mut out = String::new();
    let mut matched_any = false;
    let multi = files.len() > 1;

    let mut process = |label: Option<&str>, text: &str| {
        let mut cnt = 0usize;
        for (idx, line) in text.lines().enumerate() {
            let is_match = re.is_match(line) ^ invert;
            if is_match {
                matched_any = true;
                cnt += 1;
                if !count_only {
                    if let Some(l) = label {
                        out.push_str(l);
                        out.push(':');
                    }
                    if line_number {
                        out.push_str(&format!("{}:", idx + 1));
                    }
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        if count_only {
            if let Some(l) = label {
                out.push_str(&format!("{l}:{cnt}\n"));
            } else {
                out.push_str(&format!("{cnt}\n"));
            }
        }
    };

    if files.is_empty() {
        let s = String::from_utf8_lossy(stdin);
        process(None, &s);
    } else {
        for f in &files {
            let p = vfs::normalize_path(&state.cwd, f);
            match vfs::read_file_string(&p) {
                Ok(s) => process(if multi { Some(f.as_str()) } else { None }, &s),
                Err(e) => return CmdOutput::err(2, format!("grep: {e}")),
            }
        }
    }

    CmdOutput {
        stdout: out.into_bytes(),
        stderr: Vec::new(),
        exit_code: if matched_any { 0 } else { 1 },
    }
}

fn cmd_sed(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut in_place = false;
    let mut expr: Option<String> = None;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-i" {
            in_place = true;
            i += 1;
        } else if args[i] == "-e" && i + 1 < args.len() {
            expr = Some(args[i + 1].clone());
            i += 2;
        } else if expr.is_none() {
            expr = Some(args[i].clone());
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }
    let Some(e) = expr else {
        return CmdOutput::err(1, "sed: missing expression");
    };
    // Support s/pat/rep/[g]
    if !e.starts_with('s') || e.len() < 4 {
        return CmdOutput::err(1, format!("sed: unsupported expression: {e}"));
    }
    let delim = e.chars().nth(1).unwrap();
    let parts: Vec<&str> = e[2..].split(delim).collect();
    if parts.len() < 2 {
        return CmdOutput::err(1, format!("sed: invalid substitution: {e}"));
    }
    let pat = parts[0];
    let rep = parts[1];
    let global = parts.get(2).map(|f| f.contains('g')).unwrap_or(false);
    let re = match regex::Regex::new(pat) {
        Ok(r) => r,
        Err(err) => return CmdOutput::err(1, format!("sed: invalid regex: {err}")),
    };

    let transform = |text: &str| -> String {
        let mut out = String::new();
        for line in text.lines() {
            let replaced = if global {
                re.replace_all(line, rep)
            } else {
                re.replace(line, rep)
            };
            out.push_str(&replaced);
            out.push('\n');
        }
        out
    };

    if files.is_empty() {
        let s = String::from_utf8_lossy(stdin);
        return CmdOutput::ok_str(transform(&s));
    }
    let mut out = String::new();
    for f in &files {
        let p = vfs::normalize_path(&state.cwd, f);
        let text = match vfs::read_file_string(&p) {
            Ok(t) => t,
            Err(err) => return CmdOutput::err(1, format!("sed: {err}")),
        };
        let transformed = transform(&text);
        if in_place {
            if let Err(err) = vfs::write_file(&p, transformed.as_bytes(), false) {
                return CmdOutput::err(1, format!("sed: {err}"));
            }
        } else {
            out.push_str(&transformed);
        }
    }
    CmdOutput::ok_str(out)
}

fn cmd_basename(args: &[String]) -> CmdOutput {
    let Some(p) = args.first() else {
        return CmdOutput::err(1, "basename: missing operand");
    };
    let trimmed = p.trim_end_matches('/');
    let mut base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if let Some(suffix) = args.get(1) {
        if let Some(stripped) = base.strip_suffix(suffix.as_str()) {
            base = stripped;
        }
    }
    CmdOutput::ok_str(format!("{base}\n"))
}

fn cmd_dirname(args: &[String]) -> CmdOutput {
    let Some(p) = args.first() else {
        return CmdOutput::err(1, "dirname: missing operand");
    };
    let trimmed = p.trim_end_matches('/');
    let dir = match trimmed.rfind('/') {
        Some(0) => "/",
        Some(idx) => &trimmed[..idx],
        None => ".",
    };
    CmdOutput::ok_str(format!("{dir}\n"))
}

fn cmd_test(args: &[String], state: &ExecState) -> CmdOutput {
    let slice = if args.last().map(|s| s.as_str()) == Some("]") {
        &args[..args.len() - 1]
    } else {
        args
    };
    let ok = match slice {
        [flag, path] if flag == "-f" => {
            let p = vfs::normalize_path(&state.cwd, path);
            vfs::stat(&p).map(|s| s.kind == "file").unwrap_or(false)
        }
        [flag, path] if flag == "-d" => {
            let p = vfs::normalize_path(&state.cwd, path);
            vfs::stat(&p).map(|s| s.kind == "dir").unwrap_or(false)
        }
        [flag, path] if flag == "-e" => {
            let p = vfs::normalize_path(&state.cwd, path);
            vfs::stat(&p).is_ok()
        }
        [flag, s] if flag == "-z" => s.is_empty(),
        [flag, s] if flag == "-n" => !s.is_empty(),
        [a, op, b] if op == "=" || op == "==" => a == b,
        [a, op, b] if op == "!=" => a != b,
        _ => false,
    };
    CmdOutput {
        stdout: Vec::new(),
        stderr: Vec::new(),
        exit_code: if ok { 0 } else { 1 },
    }
}
