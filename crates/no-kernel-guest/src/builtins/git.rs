use crate::builtins::{CmdOutput, ExecState};
use crate::vfs;
use flate2::read::ZlibDecoder;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

pub fn run(args: &[String], _stdin: &[u8], state: &ExecState) -> CmdOutput {
    if args.is_empty() {
        return CmdOutput::err(1, "usage: git <rev-parse|branch|log|show|ls-files|status|diff>");
    }

    // Handle optional -C <dir>
    let mut workdir = state.cwd.clone();
    let mut idx = 0;
    while idx + 1 < args.len() && args[idx] == "-C" {
        workdir = vfs::normalize_path(&workdir, &args[idx + 1]);
        idx += 2;
    }
    if idx >= args.len() {
        return CmdOutput::err(1, "git: missing subcommand");
    }

    let sub = args[idx].as_str();
    let sub_args = &args[idx + 1..];

    let Some((repo_root, git_dir)) = find_git_dir(&workdir) else {
        return CmdOutput::err(128, "fatal: not a git repository");
    };

    match sub {
        "rev-parse" => cmd_rev_parse(&repo_root, &git_dir, sub_args),
        "branch" => cmd_branch(&git_dir),
        "log" => cmd_log(&git_dir, sub_args),
        "show" => cmd_show(&git_dir, sub_args),
        "ls-files" => cmd_ls_files(&git_dir),
        "status" => cmd_status(&repo_root, &git_dir),
        "diff" => cmd_diff(&repo_root, &git_dir, sub_args),
        other => CmdOutput::err(
            1,
            format!("git: read-only sandbox — subcommand '{other}' is disabled"),
        ),
    }
}

fn find_git_dir(start: &str) -> Option<(String, String)> {
    let mut cur = start.to_string();
    loop {
        let candidate = if cur == "/" {
            "/.git".to_string()
        } else {
            format!("{cur}/.git")
        };
        if let Ok(st) = vfs::stat(&candidate) {
            if st.kind == "dir" {
                return Some((cur, candidate));
            }
        }
        if cur == "/" {
            return None;
        }
        match cur.rfind('/') {
            Some(0) => cur = "/".to_string(),
            Some(pos) => cur.truncate(pos),
            None => return None,
        }
    }
}

fn read_head(git_dir: &str) -> Result<(Option<String>, String), String> {
    let head = vfs::read_file_string(&format!("{git_dir}/HEAD"))?;
    let head = head.trim();
    if let Some(ref_path) = head.strip_prefix("ref: ") {
        let oid = resolve_ref(git_dir, ref_path)?;
        let branch = ref_path
            .strip_prefix("refs/heads/")
            .map(|s| s.to_string());
        Ok((branch, oid))
    } else {
        Ok((None, head.to_string()))
    }
}

fn resolve_ref(git_dir: &str, ref_name: &str) -> Result<String, String> {
    if let Ok(s) = vfs::read_file_string(&format!("{git_dir}/{ref_name}")) {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Ok(packed) = vfs::read_file_string(&format!("{git_dir}/packed-refs")) {
        for line in packed.lines() {
            let line = line.trim();
            if line.starts_with('#') || line.starts_with('^') || line.is_empty() {
                continue;
            }
            if let Some((oid, name)) = line.split_once(' ') {
                if name.trim() == ref_name {
                    return Ok(oid.trim().to_string());
                }
            }
        }
    }
    Err(format!("cannot resolve ref {ref_name}"))
}

fn resolve_rev(git_dir: &str, rev: &str) -> Result<String, String> {
    if rev == "HEAD" {
        return Ok(read_head(git_dir)?.1);
    }
    if let Some(rest) = rev.strip_prefix("HEAD~") {
        let n: usize = rest.parse().unwrap_or(1);
        let mut oid = read_head(git_dir)?.1;
        for _ in 0..n {
            let commit = parse_commit(git_dir, &oid)?;
            oid = commit
                .parents
                .first()
                .cloned()
                .ok_or_else(|| format!("invalid revision {rev}"))?;
        }
        return Ok(oid);
    }
    if let Ok(oid) = resolve_ref(git_dir, &format!("refs/heads/{rev}")) {
        return Ok(oid);
    }
    if let Ok(oid) = resolve_ref(git_dir, &format!("refs/tags/{rev}")) {
        return Ok(oid);
    }
    if rev.len() == 40 && rev.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(rev.to_lowercase());
    }
    // Prefix match in loose objects
    if rev.len() >= 4 && rev.chars().all(|c| c.is_ascii_hexdigit()) {
        let dir = format!("{git_dir}/objects/{}", &rev[..2]);
        let prefix = &rev[2..];
        if let Ok(entries) = vfs::list_dir(&dir) {
            for e in entries {
                if e.name.starts_with(prefix) {
                    return Ok(format!("{}{}", &rev[..2], e.name));
                }
            }
        }
    }
    Err(format!("unknown revision '{rev}'"))
}

#[derive(Debug, Clone)]
struct GitObject {
    kind: String, // "commit" | "tree" | "blob" | "tag"
    data: Vec<u8>,
}

fn read_object(git_dir: &str, oid: &str) -> Result<GitObject, String> {
    if oid.len() < 4 {
        return Err(format!("invalid oid: {oid}"));
    }
    let loose_path = format!("{git_dir}/objects/{}/{}", &oid[..2], &oid[2..]);
    if let Ok(compressed) = vfs::read_file(&loose_path) {
        let mut decoder = ZlibDecoder::new(&compressed[..]);
        let mut raw = Vec::new();
        decoder
            .read_to_end(&mut raw)
            .map_err(|e| format!("zlib error: {e}"))?;
        let nul = raw
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| "corrupt git object".to_string())?;
        let header = String::from_utf8_lossy(&raw[..nul]);
        let kind = header.split(' ').next().unwrap_or("blob").to_string();
        return Ok(GitObject {
            kind,
            data: raw[nul + 1..].to_vec(),
        });
    }

    // Fallback: search packfiles (.idx + .pack)
    read_object_from_packs(git_dir, oid)
}

fn hex_to_bytes20(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for i in 0..20 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn bytes20_to_hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(40);
    for &byte in b.iter().take(20) {
        s.push_str(&format!("{byte:02x}"));
    }
    s
}

fn read_object_from_packs(git_dir: &str, oid: &str) -> Result<GitObject, String> {
    let target = hex_to_bytes20(oid).ok_or_else(|| format!("invalid oid {oid}"))?;
    let pack_dir = format!("{git_dir}/objects/pack");
    let entries = vfs::list_dir(&pack_dir).map_err(|_| format!("object {oid} not found"))?;
    for e in entries {
        if !e.name.ends_with(".idx") {
            continue;
        }
        let idx_path = format!("{pack_dir}/{}", e.name);
        let Ok(idx_bytes) = vfs::read_file(&idx_path) else {
            continue;
        };
        if let Some(offset) = find_in_idx_v2(&idx_bytes, &target) {
            let pack_name = e.name.trim_end_matches(".idx");
            let pack_path = format!("{pack_dir}/{pack_name}.pack");
            let pack_bytes = vfs::read_file(&pack_path)?;
            return read_pack_entry(git_dir, &pack_bytes, offset as usize);
        }
    }
    Err(format!("git object {oid} not found"))
}

fn find_in_idx_v2(idx: &[u8], target: &[u8; 20]) -> Option<u64> {
    if idx.len() < 8 + 256 * 4 || &idx[0..4] != b"\xfftOc" {
        return None;
    }
    let fanout_off = 8;
    let total = u32::from_be_bytes(idx[fanout_off + 255 * 4..fanout_off + 256 * 4].try_into().ok()?) as usize;
    let first = target[0] as usize;
    let lo = if first == 0 {
        0
    } else {
        u32::from_be_bytes(idx[fanout_off + (first - 1) * 4..fanout_off + first * 4].try_into().ok()?) as usize
    };
    let hi = u32::from_be_bytes(idx[fanout_off + first * 4..fanout_off + (first + 1) * 4].try_into().ok()?) as usize;

    let names_off = fanout_off + 256 * 4;
    let crc_off = names_off + total * 20;
    let offsets_off = crc_off + total * 4;
    let large_off = offsets_off + total * 4;

    // Binary search in [lo, hi)
    let mut left = lo;
    let mut right = hi;
    while left < right {
        let mid = left + (right - left) / 2;
        let name = &idx[names_off + mid * 20..names_off + (mid + 1) * 20];
        match name.cmp(&target[..]) {
            std::cmp::Ordering::Equal => {
                let raw_off = u32::from_be_bytes(
                    idx[offsets_off + mid * 4..offsets_off + (mid + 1) * 4].try_into().ok()?,
                );
                if raw_off & 0x8000_0000 != 0 {
                    let lidx = (raw_off & 0x7fff_ffff) as usize;
                    let off64 = u64::from_be_bytes(
                        idx[large_off + lidx * 8..large_off + (lidx + 1) * 8].try_into().ok()?,
                    );
                    return Some(off64);
                }
                return Some(raw_off as u64);
            }
            std::cmp::Ordering::Less => left = mid + 1,
            std::cmp::Ordering::Greater => right = mid,
        }
    }
    None
}

fn read_pack_entry(git_dir: &str, pack: &[u8], offset: usize) -> Result<GitObject, String> {
    if offset >= pack.len() {
        return Err("pack offset out of bounds".into());
    }
    let mut pos = offset;
    let b = pack[pos];
    pos += 1;
    let obj_type = (b >> 4) & 0x07;
    let mut _size: usize = (b & 0x0f) as usize;
    let mut shift = 4;
    let mut cont = (b & 0x80) != 0;
    while cont && pos < pack.len() {
        let nb = pack[pos];
        pos += 1;
        _size |= ((nb & 0x7f) as usize) << shift;
        shift += 7;
        cont = (nb & 0x80) != 0;
    }

    match obj_type {
        1 | 2 | 3 | 4 => {
            let kind = match obj_type {
                1 => "commit",
                2 => "tree",
                3 => "blob",
                _ => "tag",
            }
            .to_string();
            let mut dec = ZlibDecoder::new(&pack[pos..]);
            let mut data = Vec::new();
            dec.read_to_end(&mut data)
                .map_err(|e| format!("pack zlib error: {e}"))?;
            Ok(GitObject { kind, data })
        }
        6 => {
            // OBJ_OFS_DELTA
            let mut nb = pack[pos];
            pos += 1;
            let mut neg_off: usize = (nb & 0x7f) as usize;
            while (nb & 0x80) != 0 && pos < pack.len() {
                nb = pack[pos];
                pos += 1;
                neg_off = ((neg_off + 1) << 7) | ((nb & 0x7f) as usize);
            }
            let mut dec = ZlibDecoder::new(&pack[pos..]);
            let mut delta = Vec::new();
            dec.read_to_end(&mut delta)
                .map_err(|e| format!("pack delta zlib error: {e}"))?;
            let base = read_pack_entry(git_dir, pack, offset.saturating_sub(neg_off))?;
            let applied = apply_delta(&base.data, &delta)?;
            Ok(GitObject {
                kind: base.kind,
                data: applied,
            })
        }
        7 => {
            // OBJ_REF_DELTA
            if pos + 20 > pack.len() {
                return Err("truncated ref delta".into());
            }
            let base_oid = bytes20_to_hex(&pack[pos..pos + 20]);
            pos += 20;
            let mut dec = ZlibDecoder::new(&pack[pos..]);
            let mut delta = Vec::new();
            dec.read_to_end(&mut delta)
                .map_err(|e| format!("pack ref delta zlib error: {e}"))?;
            let base = read_object(git_dir, &base_oid)?;
            let applied = apply_delta(&base.data, &delta)?;
            Ok(GitObject {
                kind: base.kind,
                data: applied,
            })
        }
        _ => Err(format!("unsupported pack object type {obj_type}")),
    }
}

fn read_varint(buf: &[u8], pos: &mut usize) -> usize {
    let mut val = 0usize;
    let mut shift = 0;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        val |= ((b & 0x7f) as usize) << shift;
        if (b & 0x80) == 0 {
            break;
        }
        shift += 7;
    }
    val
}

fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, String> {
    let mut pos = 0;
    let _base_size = read_varint(delta, &mut pos);
    let result_size = read_varint(delta, &mut pos);
    let mut out = Vec::with_capacity(result_size);
    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if (cmd & 0x80) != 0 {
            let mut cp_off = 0usize;
            let mut cp_size = 0usize;
            if (cmd & 0x01) != 0 { cp_off |= delta[pos] as usize; pos += 1; }
            if (cmd & 0x02) != 0 { cp_off |= (delta[pos] as usize) << 8; pos += 1; }
            if (cmd & 0x04) != 0 { cp_off |= (delta[pos] as usize) << 16; pos += 1; }
            if (cmd & 0x08) != 0 { cp_off |= (delta[pos] as usize) << 24; pos += 1; }
            if (cmd & 0x10) != 0 { cp_size |= delta[pos] as usize; pos += 1; }
            if (cmd & 0x20) != 0 { cp_size |= (delta[pos] as usize) << 8; pos += 1; }
            if (cmd & 0x40) != 0 { cp_size |= (delta[pos] as usize) << 16; pos += 1; }
            if cp_size == 0 {
                cp_size = 0x10000;
            }
            if cp_off + cp_size > base.len() {
                return Err("delta copy out of bounds".into());
            }
            out.extend_from_slice(&base[cp_off..cp_off + cp_size]);
        } else if cmd > 0 {
            let len = cmd as usize;
            if pos + len > delta.len() {
                return Err("delta insert out of bounds".into());
            }
            out.extend_from_slice(&delta[pos..pos + len]);
            pos += len;
        } else {
            return Err("invalid delta opcode 0".into());
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct Commit {
    oid: String,
    tree: String,
    parents: Vec<String>,
    author: String,
    message: String,
}

fn parse_commit(git_dir: &str, oid: &str) -> Result<Commit, String> {
    let obj = read_object(git_dir, oid)?;
    if obj.kind != "commit" {
        return Err(format!("{oid} is a {}, not a commit", obj.kind));
    }
    let text = String::from_utf8_lossy(&obj.data);
    let (headers, msg) = text.split_once("\n\n").unwrap_or((&text, ""));
    let mut tree = String::new();
    let mut parents = Vec::new();
    let mut author = String::new();
    for line in headers.lines() {
        if let Some(t) = line.strip_prefix("tree ") {
            tree = t.trim().to_string();
        } else if let Some(p) = line.strip_prefix("parent ") {
            parents.push(p.trim().to_string());
        } else if let Some(a) = line.strip_prefix("author ") {
            author = a.trim().to_string();
        }
    }
    Ok(Commit {
        oid: oid.to_string(),
        tree,
        parents,
        author,
        message: msg.to_string(),
    })
}

fn parse_tree(data: &[u8]) -> Vec<(String, String, String)> {
    // Returns Vec<(mode, name, oid_hex)>
    let mut entries = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let Some(sp) = data[pos..].iter().position(|&b| b == b' ') else {
            break;
        };
        let mode = String::from_utf8_lossy(&data[pos..pos + sp]).into_owned();
        pos += sp + 1;
        let Some(nul) = data[pos..].iter().position(|&b| b == 0) else {
            break;
        };
        let name = String::from_utf8_lossy(&data[pos..pos + nul]).into_owned();
        pos += nul + 1;
        if pos + 20 > data.len() {
            break;
        }
        let oid = bytes20_to_hex(&data[pos..pos + 20]);
        pos += 20;
        entries.push((mode, name, oid));
    }
    entries
}

fn collect_tree_files(
    git_dir: &str,
    tree_oid: &str,
    prefix: &str,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let obj = read_object(git_dir, tree_oid)?;
    for (mode, name, oid) in parse_tree(&obj.data) {
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if mode == "40000" || mode == "040000" {
            collect_tree_files(git_dir, &oid, &path, out)?;
        } else {
            out.insert(path, oid);
        }
    }
    Ok(())
}

fn cmd_rev_parse(repo_root: &str, git_dir: &str, args: &[String]) -> CmdOutput {
    if args.iter().any(|a| a == "--show-toplevel") {
        return CmdOutput::ok_str(format!("{repo_root}\n"));
    }
    if args.iter().any(|a| a == "--abbrev-ref") {
        return match read_head(git_dir) {
            Ok((Some(b), _)) => CmdOutput::ok_str(format!("{b}\n")),
            Ok((None, oid)) => CmdOutput::ok_str(format!("{oid}\n")),
            Err(e) => CmdOutput::err(128, format!("fatal: {e}")),
        };
    }
    let rev = args.first().map(|s| s.as_str()).unwrap_or("HEAD");
    match resolve_rev(git_dir, rev) {
        Ok(oid) => CmdOutput::ok_str(format!("{oid}\n")),
        Err(e) => CmdOutput::err(128, format!("fatal: {e}")),
    }
}

fn cmd_branch(git_dir: &str) -> CmdOutput {
    let current = read_head(git_dir).ok().and_then(|(b, _)| b);
    let mut branches = BTreeSet::new();
    if let Ok(entries) = vfs::list_dir(&format!("{git_dir}/refs/heads")) {
        for e in entries {
            if e.kind == "file" {
                branches.insert(e.name);
            }
        }
    }
    if let Ok(packed) = vfs::read_file_string(&format!("{git_dir}/packed-refs")) {
        for line in packed.lines() {
            if let Some((_, name)) = line.trim().split_once(' ') {
                if let Some(b) = name.trim().strip_prefix("refs/heads/") {
                    branches.insert(b.to_string());
                }
            }
        }
    }
    let mut out = String::new();
    for b in branches {
        if current.as_deref() == Some(b.as_str()) {
            out.push_str(&format!("* {b}\n"));
        } else {
            out.push_str(&format!("  {b}\n"));
        }
    }
    CmdOutput::ok_str(out)
}

fn cmd_log(git_dir: &str, args: &[String]) -> CmdOutput {
    let mut limit = 10usize;
    let mut oneline = false;
    let mut rev = "HEAD".to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--oneline" => {
                oneline = true;
                i += 1;
            }
            "-n" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse() {
                    limit = n;
                }
                i += 2;
            }
            s if s.starts_with('-') && s[1..].chars().all(|c| c.is_ascii_digit()) => {
                if let Ok(n) = s[1..].parse() {
                    limit = n;
                }
                i += 1;
            }
            s if !s.starts_with('-') => {
                rev = s.to_string();
                i += 1;
            }
            _ => i += 1,
        }
    }

    let mut cur = match resolve_rev(git_dir, &rev) {
        Ok(oid) => oid,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let mut out = String::new();
    for _ in 0..limit {
        let Ok(c) = parse_commit(git_dir, &cur) else {
            break;
        };
        if oneline {
            let first_line = c.message.lines().next().unwrap_or("");
            out.push_str(&format!("{} {first_line}\n", &c.oid[..7.min(c.oid.len())]));
        } else {
            out.push_str(&format!("commit {}\nAuthor: {}\n\n", c.oid, c.author));
            for line in c.message.lines() {
                out.push_str(&format!("    {line}\n"));
            }
            out.push('\n');
        }
        match c.parents.first() {
            Some(p) => cur = p.clone(),
            None => break,
        }
    }
    CmdOutput::ok_str(out)
}

fn cmd_show(git_dir: &str, args: &[String]) -> CmdOutput {
    let spec = args.first().map(|s| s.as_str()).unwrap_or("HEAD");
    if let Some((rev, path)) = spec.split_once(':') {
        let oid = match resolve_rev(git_dir, if rev.is_empty() { "HEAD" } else { rev }) {
            Ok(o) => o,
            Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
        };
        let commit = match parse_commit(git_dir, &oid) {
            Ok(c) => c,
            Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
        };
        let mut files = BTreeMap::new();
        if let Err(e) = collect_tree_files(git_dir, &commit.tree, "", &mut files) {
            return CmdOutput::err(128, format!("fatal: {e}"));
        }
        let clean = path.trim_start_matches('/');
        let Some(blob_oid) = files.get(clean) else {
            return CmdOutput::err(128, format!("fatal: path '{path}' does not exist in '{rev}'"));
        };
        return match read_object(git_dir, blob_oid) {
            Ok(obj) => CmdOutput::ok(obj.data),
            Err(e) => CmdOutput::err(128, format!("fatal: {e}")),
        };
    }

    let oid = match resolve_rev(git_dir, spec) {
        Ok(o) => o,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    match parse_commit(git_dir, &oid) {
        Ok(c) => {
            let mut out = format!("commit {}\nAuthor: {}\n\n", c.oid, c.author);
            for line in c.message.lines() {
                out.push_str(&format!("    {line}\n"));
            }
            CmdOutput::ok_str(out)
        }
        Err(e) => CmdOutput::err(128, format!("fatal: {e}")),
    }
}

fn cmd_ls_files(git_dir: &str) -> CmdOutput {
    let (_, head_oid) = match read_head(git_dir) {
        Ok(h) => h,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let commit = match parse_commit(git_dir, &head_oid) {
        Ok(c) => c,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let mut files = BTreeMap::new();
    if let Err(e) = collect_tree_files(git_dir, &commit.tree, "", &mut files) {
        return CmdOutput::err(128, format!("fatal: {e}"));
    }
    let mut out = String::new();
    for path in files.keys() {
        out.push_str(path);
        out.push('\n');
    }
    CmdOutput::ok_str(out)
}

fn collect_worktree_files(root: &str, prefix: &str, out: &mut BTreeSet<String>) {
    let dir = if prefix.is_empty() {
        root.to_string()
    } else if root == "/" {
        format!("/{prefix}")
    } else {
        format!("{root}/{prefix}")
    };
    let Ok(entries) = vfs::list_dir(&dir) else {
        return;
    };
    for e in entries {
        if e.kind == "dir" && matches!(e.name.as_str(), ".git" | "target" | "node_modules" | "dist") {
            continue;
        }
        let rel = if prefix.is_empty() {
            e.name.clone()
        } else {
            format!("{prefix}/{}", e.name)
        };
        if e.kind == "dir" {
            collect_worktree_files(root, &rel, out);
        } else {
            out.insert(rel);
        }
    }
}

fn cmd_status(repo_root: &str, git_dir: &str) -> CmdOutput {
    let (branch, head_oid) = match read_head(git_dir) {
        Ok(h) => h,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let commit = match parse_commit(git_dir, &head_oid) {
        Ok(c) => c,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let mut head_files = BTreeMap::new();
    let _ = collect_tree_files(git_dir, &commit.tree, "", &mut head_files);

    let mut work_files = BTreeSet::new();
    collect_worktree_files(repo_root, "", &mut work_files);

    let mut modified = Vec::new();
    let mut deleted = Vec::new();
    let mut untracked = Vec::new();

    for (rel, oid) in &head_files {
        if !work_files.contains(rel) {
            deleted.push(rel.clone());
        } else {
            let full = vfs::normalize_path(repo_root, rel);
            if let (Ok(cur), Ok(orig)) = (vfs::read_file(&full), read_object(git_dir, oid)) {
                if cur != orig.data {
                    modified.push(rel.clone());
                }
            }
        }
    }
    for rel in &work_files {
        if !head_files.contains_key(rel) {
            untracked.push(rel.clone());
        }
    }

    let mut out = String::new();
    match branch {
        Some(b) => out.push_str(&format!("On branch {b}\n")),
        None => out.push_str(&format!("HEAD detached at {}\n", &head_oid[..7.min(head_oid.len())])),
    }
    if modified.is_empty() && deleted.is_empty() && untracked.is_empty() {
        out.push_str("nothing to commit, working tree clean\n");
    } else {
        for m in modified {
            out.push_str(&format!("\tmodified:   {m}\n"));
        }
        for d in deleted {
            out.push_str(&format!("\tdeleted:    {d}\n"));
        }
        for u in untracked {
            out.push_str(&format!("\tuntracked:  {u}\n"));
        }
    }
    CmdOutput::ok_str(out)
}

fn cmd_diff(repo_root: &str, git_dir: &str, _args: &[String]) -> CmdOutput {
    let (_, head_oid) = match read_head(git_dir) {
        Ok(h) => h,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let commit = match parse_commit(git_dir, &head_oid) {
        Ok(c) => c,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let mut head_files = BTreeMap::new();
    let _ = collect_tree_files(git_dir, &commit.tree, "", &mut head_files);

    let mut out = String::new();
    for (rel, oid) in &head_files {
        let full = vfs::normalize_path(repo_root, rel);
        let Ok(orig) = read_object(git_dir, oid) else {
            continue;
        };
        let Ok(cur) = vfs::read_file(&full) else {
            continue;
        };
        if cur == orig.data {
            continue;
        }
        out.push_str(&format!("diff --git a/{rel} b/{rel}\n--- a/{rel}\n+++ b/{rel}\n"));
        let old_s = String::from_utf8_lossy(&orig.data);
        let new_s = String::from_utf8_lossy(&cur);
        let old_lines: Vec<&str> = old_s.lines().collect();
        let new_lines: Vec<&str> = new_s.lines().collect();
        let max_len = old_lines.len().max(new_lines.len());
        for i in 0..max_len {
            match (old_lines.get(i), new_lines.get(i)) {
                (Some(a), Some(b)) if a == b => out.push_str(&format!(" {a}\n")),
                (Some(a), Some(b)) => {
                    out.push_str(&format!("-{a}\n+{b}\n"));
                }
                (Some(a), None) => out.push_str(&format!("-{a}\n")),
                (None, Some(b)) => out.push_str(&format!("+{b}\n")),
                (None, None) => {}
            }
        }
    }
    CmdOutput::ok_str(out)
}
