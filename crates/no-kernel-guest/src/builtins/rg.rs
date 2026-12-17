use crate::builtins::{CmdOutput, ExecState};
use crate::vfs;
use regex::bytes::RegexBuilder;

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
        return CmdOutput::err(2, "rg: missing pattern");
    }

    let re = if let Some(ref pat) = pattern {
        let pat_str = if fixed_strings {
            regex::escape(pat)
        } else {
            pat.clone()
        };
        match RegexBuilder::new(&pat_str)
            .case_insensitive(ignore_case)
            .multi_line(true)
            .build()
        {
            Ok(r) => Some(r),
            Err(e) => return CmdOutput::err(2, format!("rg: invalid regex: {e}")),
        }
    } else {
        None
    };

    if paths.is_empty() {
        if !list_files_only && !stdin.is_empty() {
            let re = re.as_ref().unwrap();
            let mut out = String::new();
            let matched = search_buffer(re, stdin, None, false, count_only, &mut out);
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
        if let Ok(st) = vfs::stat(&abs) {
            if st.kind == "file" {
                let base = abs.rsplit('/').next().unwrap_or("");
                if match_globs(base, &globs) {
                    all_files.push((abs, p.clone()));
                }
            } else {
                collect_dir(&abs, p, hidden, &globs, &mut all_files);
            }
        }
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
    // Reuse a single buffer across all files to avoid repeated heap allocations
    let mut buf = Vec::with_capacity(64 * 1024);

    for (abs, disp) in &all_files {
        if vfs::read_file_into(abs, &mut buf).is_err() {
            continue;
        }
        // Fast skip binary files (check NUL byte in first 8KB)
        let check_len = buf.len().min(8192);
        if buf[..check_len].contains(&0) {
            continue;
        }
        if search_buffer(
            re,
            &buf,
            Some(disp.as_str()),
            files_with_matches,
            count_only,
            &mut out,
        ) {
            matched_any = true;
        }
    }

    CmdOutput {
        stdout: out.into_bytes(),
        stderr: Vec::new(),
        exit_code: if matched_any { 0 } else { 1 },
    }
}

/// Whole-buffer SIMD-accelerated search (same strategy as native ripgrep's grep-searcher).
/// Only computes line numbers and slices lines when a match actually occurs.
fn search_buffer(
    re: &regex::bytes::Regex,
    bytes: &[u8],
    label: Option<&str>,
    files_with_matches: bool,
    count_only: bool,
    out: &mut String,
) -> bool {
    if files_with_matches {
        if re.is_match(bytes) {
            if let Some(l) = label {
                out.push_str(l);
                out.push('\n');
            }
            return true;
        }
        return false;
    }

    let mut matched = false;
    let mut match_count = 0usize;
    let mut last_line_end = 0usize;
    let mut last_line_num = 1usize;
    let mut search_pos = 0usize;

    while let Some(m) = re.find_at(bytes, search_pos) {
        matched = true;
        let match_start = m.start();

        // Find start and end of the containing line
        let line_start = bytes[..match_start]
            .iter()
            .rposition(|&b| b == b'\n')
            .map(|p| p + 1)
            .unwrap_or(0);
        let line_end = bytes[m.end()..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| m.end() + p)
            .unwrap_or(bytes.len());

        // Count newlines incrementally from last_line_end to line_start
        if line_start > last_line_end {
            last_line_num += bytes[last_line_end..line_start]
                .iter()
                .filter(|&&b| b == b'\n')
                .count();
        }
        match_count += 1;

        if !count_only {
            let line_slice = &bytes[line_start..line_end];
            let line_trimmed = line_slice.strip_suffix(b"\r").unwrap_or(line_slice);
            if let Some(l) = label {
                out.push_str(l);
                out.push(':');
            }
            out.push_str(&last_line_num.to_string());
            out.push(':');
            out.push_str(&String::from_utf8_lossy(line_trimmed));
            out.push('\n');
        }

        last_line_end = line_start;
        if line_end >= bytes.len() {
            break;
        }
        search_pos = line_end + 1;
    }

    if count_only && match_count > 0 {
        if let Some(l) = label {
            out.push_str(&format!("{l}:{match_count}\n"));
        } else {
            out.push_str(&format!("{match_count}\n"));
        }
    }

    matched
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

fn collect_dir(
    abs: &str,
    disp: &str,
    hidden: bool,
    globs: &[String],
    out: &mut Vec<(String, String)>,
) {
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
            collect_dir(&child_abs, &child_disp, hidden, globs, out);
        } else if match_globs(&e.name, globs) {
            out.push((child_abs, child_disp));
        }
    }
}
