use crate::builtins::{CmdOutput, ExecState};
use crate::vfs;
use regex::RegexBuilder;

pub fn run(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut ignore_case = false;
    let mut fixed_strings = false;
    let mut files_with_matches = false;
    let mut count_only = false;
    let mut list_files_only = false;
    let mut hidden = false;
    let mut globs: Vec<String> = Vec::new();
    let mut pattern: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-i" | "--ignore-case" => {
                ignore_case = true;
                i += 1;
            }
            "-F" | "--fixed-strings" => {
                fixed_strings = true;
                i += 1;
            }
            "-l" | "--files-with-matches" => {
                files_with_matches = true;
                i += 1;
            }
            "-c" | "--count" => {
                count_only = true;
                i += 1;
            }
            "--files" => {
                list_files_only = true;
                i += 1;
            }
            "--hidden" => {
                hidden = true;
                i += 1;
            }
            "-n" | "--line-number" => {
                i += 1;
            }
            "-g" | "--glob" if i + 1 < args.len() => {
                globs.push(args[i + 1].clone());
                i += 2;
            }
            _ if a.starts_with('-') && a.len() > 1 && pattern.is_none() && !list_files_only => {
                for ch in a[1..].chars() {
                    match ch {
                        'i' => ignore_case = true,
                        'F' => fixed_strings = true,
                        'l' => files_with_matches = true,
                        'c' => count_only = true,
                        'n' => {}
                        _ => {}
                    }
                }
                i += 1;
            }
            _ => {
                if !list_files_only && pattern.is_none() {
                    pattern = Some(a.clone());
                } else {
                    paths.push(a.clone());
                }
                i += 1;
            }
        }
    }

    if !list_files_only && pattern.is_none() {
        if !stdin.is_empty() {
            return CmdOutput::err(2, "rg: missing pattern");
        }
        return CmdOutput::err(2, "rg: missing pattern");
    }

    let re = if let Some(ref pat) = pattern {
        let pat_str = if fixed_strings {
            regex::escape(pat)
        } else {
            pat.clone()
        };
        match RegexBuilder::new(&pat_str).case_insensitive(ignore_case).build() {
            Ok(r) => Some(r),
            Err(e) => return CmdOutput::err(2, format!("rg: invalid regex: {e}")),
        }
    } else {
        None
    };

    if paths.is_empty() {
        if !list_files_only && !stdin.is_empty() {
            let text = String::from_utf8_lossy(stdin);
            let re = re.as_ref().unwrap();
            let mut out = String::new();
            let mut matched = false;
            for (idx, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    matched = true;
                    out.push_str(&format!("{}:{line}\n", idx + 1));
                }
            }
            return CmdOutput {
                stdout: out.into_bytes(),
                stderr: Vec::new(),
                exit_code: if matched { 0 } else { 1 },
            };
        }
        paths.push(".".to_string());
    }

    let mut all_files: Vec<(String, String)> = Vec::new();
    for p in &paths {
        let abs = vfs::normalize_path(&state.cwd, p);
        collect_files(&abs, p, hidden, &globs, &mut all_files);
    }

    if list_files_only {
        let mut out = String::new();
        for (_, disp) in &all_files {
            out.push_str(disp);
            out.push('\n');
        }
        return CmdOutput::ok_str(out);
    }

    let re = re.as_ref().unwrap();
    let mut out = String::new();
    let mut matched_any = false;

    for (abs, disp) in &all_files {
        let Ok(bytes) = vfs::read_file(abs) else {
            continue;
        };
        // Skip binary files (contains NUL in first 8KB)
        if bytes.iter().take(8192).any(|&b| b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut cnt = 0usize;
        for (idx, line) in text.lines().enumerate() {
            if re.is_match(line) {
                matched_any = true;
                cnt += 1;
                if files_with_matches {
                    out.push_str(disp);
                    out.push('\n');
                    break;
                } else if !count_only {
                    out.push_str(&format!("{disp}:{}:{line}\n", idx + 1));
                }
            }
        }
        if count_only && cnt > 0 {
            out.push_str(&format!("{disp}:{cnt}\n"));
        }
    }

    CmdOutput {
        stdout: out.into_bytes(),
        stderr: Vec::new(),
        exit_code: if matched_any { 0 } else { 1 },
    }
}

fn match_globs(name: &str, globs: &[String]) -> bool {
    if globs.is_empty() {
        return true;
    }
    let mut positive = false;
    let mut any_positive = false;
    for g in globs {
        if let Some(neg) = g.strip_prefix('!') {
            if simple_glob(neg, name) {
                return false;
            }
        } else {
            any_positive = true;
            if simple_glob(g, name) {
                positive = true;
            }
        }
    }
    if any_positive { positive } else { true }
}

fn simple_glob(pat: &str, text: &str) -> bool {
    let mut re = String::from("^");
    for ch in pat.chars() {
        match ch {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            '.' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | '[' | ']' | '\\' => {
                re.push('\\');
                re.push(ch);
            }
            c => re.push(c),
        }
    }
    re.push('$');
    regex::Regex::new(&re).map(|r| r.is_match(text)).unwrap_or(false)
}

fn collect_files(
    abs: &str,
    disp: &str,
    hidden: bool,
    globs: &[String],
    out: &mut Vec<(String, String)>,
) {
    let Ok(st) = vfs::stat(abs) else { return };
    if st.kind == "file" {
        let base = abs.rsplit('/').next().unwrap_or("");
        if match_globs(base, globs) {
            out.push((abs.to_string(), disp.to_string()));
        }
        return;
    }
    let Ok(mut entries) = vfs::list_dir(abs) else {
        return;
    };
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for e in entries {
        if !hidden && e.name.starts_with('.') {
            continue;
        }
        if e.kind == "dir" && matches!(e.name.as_str(), ".git" | "node_modules" | "target") {
            continue;
        }
        let child_abs = if abs == "/" {
            format!("/{}", e.name)
        } else {
            format!("{abs}/{}", e.name)
        };
        let child_disp = if disp == "." {
            e.name.clone()
        } else if disp == "/" {
            format!("/{}", e.name)
        } else {
            format!("{disp}/{}", e.name)
        };
        if e.kind == "dir" {
            collect_files(&child_abs, &child_disp, hidden, globs, out);
        } else if match_globs(&e.name, globs) {
            out.push((child_abs, child_disp));
        }
    }
}
