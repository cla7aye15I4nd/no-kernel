use crate::builtins::{CmdOutput, ExecState};
use crate::vfs;
use flate2::read::ZlibDecoder;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;

pub fn run(args: &[String], _stdin: &[u8], state: &ExecState) -> CmdOutput {
    if args.is_empty() {
        return CmdOutput::err(1, "usage: git <rev-parse|branch|log|show|ls-files|status|diff>");
    }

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

    let mut store = GitStore::new(git_dir);

    match sub {
        "rev-parse" => cmd_rev_parse(&repo_root, &mut store, sub_args),
        "branch" => cmd_branch(&store),
        "log" => cmd_log(&mut store, sub_args),
        "show" => cmd_show(&mut store, sub_args),
        "ls-files" => cmd_ls_files(&mut store),
        "status" => cmd_status(&repo_root, &mut store),
        "diff" => cmd_diff(&repo_root, &mut store, sub_args),
        other => CmdOutput::err(
            1,
            format!("git: read-only sandbox — subcommand '{other}' is disabled"),
        ),
    }
}

struct PackFile {
    idx: Vec<u8>,
    pack: Vec<u8>,
    /// Cache decompressed entries by pack byte offset (accelerates OFS_DELTA chains)
    offset_cache: HashMap<usize, GitObject>,
}

struct GitStore {
    git_dir: String,
    packs_loaded: bool,
    packs: Vec<PackFile>,
}

impl GitStore {
    fn new(git_dir: String) -> Self {
        Self {
            git_dir,
            packs_loaded: false,
            packs: Vec::new(),
        }
    }

    fn ensure_packs_loaded(&mut self) {
        if self.packs_loaded {
            return;
        }
        self.packs_loaded = true;
        let pack_dir = format!("{}/objects/pack", self.git_dir);
        let Ok(entries) = vfs::list_dir(&pack_dir) else {
            return;
        };
        for e in entries {
            if !e.name.ends_with(".idx") {
                continue;
            }
            let idx_path = format!("{pack_dir}/{}", e.name);
            let pack_name = e.name.trim_end_matches(".idx");
            let pack_path = format!("{pack_dir}/{pack_name}.pack");
            if let (Ok(idx), Ok(pack)) = (vfs::read_file(&idx_path), vfs::read_file(&pack_path)) {
                self.packs.push(PackFile {
                    idx,
                    pack,
                    offset_cache: HashMap::new(),
                });
            }
        }
    }

    fn read_head(&self) -> Result<(Option<String>, String), String> {
        let head = vfs::read_file_string(&format!("{}/HEAD", self.git_dir))?;
        let head = head.trim();
        if let Some(ref_path) = head.strip_prefix("ref: ") {
            let oid = self.resolve_ref(ref_path)?;
            let branch = ref_path.strip_prefix("refs/heads/").map(|s| s.to_string());
            Ok((branch, oid))
        } else {
            Ok((None, head.to_string()))
        }
    }

    fn resolve_ref(&self, ref_name: &str) -> Result<String, String> {
        if let Ok(s) = vfs::read_file_string(&format!("{}/{ref_name}", self.git_dir)) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
        if let Ok(packed) = vfs::read_file_string(&format!("{}/packed-refs", self.git_dir)) {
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

    fn resolve_rev(&mut self, rev: &str) -> Result<String, String> {
        if rev == "HEAD" {
            return Ok(self.read_head()?.1);
        }
        if let Some(rest) = rev.strip_prefix("HEAD~") {
            let n: usize = rest.parse().unwrap_or(1);
            let mut oid = self.read_head()?.1;
            for _ in 0..n {
                let commit = self.parse_commit(&oid)?;
                oid = commit
                    .parents
                    .first()
                    .cloned()
                    .ok_or_else(|| format!("invalid revision {rev}"))?;
            }
            return Ok(oid);
        }
        if let Ok(oid) = self.resolve_ref(&format!("refs/heads/{rev}")) {
            return Ok(oid);
        }
        if let Ok(oid) = self.resolve_ref(&format!("refs/tags/{rev}")) {
            return Ok(oid);
        }
        if rev.len() == 40 && rev.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(rev.to_lowercase());
        }
        if rev.len() >= 4 && rev.chars().all(|c| c.is_ascii_hexdigit()) {
            let dir = format!("{}/objects/{}", self.git_dir, &rev[..2]);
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

    fn read_object(&mut self, oid: &str) -> Result<GitObject, String> {
        if oid.len() < 4 {
            return Err(format!("invalid oid: {oid}"));
        }
        let loose_path = format!("{}/objects/{}/{}", self.git_dir, &oid[..2], &oid[2..]);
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

        self.read_object_from_packs(oid)
    }

    fn read_object_from_packs(&mut self, oid: &str) -> Result<GitObject, String> {
        let target = hex_to_bytes20(oid).ok_or_else(|| format!("invalid oid {oid}"))?;
        self.ensure_packs_loaded();

        let mut found: Option<(usize, usize)> = None;
        for (pi, pf) in self.packs.iter().enumerate() {
            if let Some(offset) = find_in_idx_v2(&pf.idx, &target) {
                found = Some((pi, offset as usize));
                break;
            }
        }
        if let Some((pi, offset)) = found {
            return self.read_pack_entry(pi, offset);
        }
        Err(format!("git object {oid} not found"))
    }

    fn read_pack_entry(&mut self, pack_idx: usize, offset: usize) -> Result<GitObject, String> {
        if let Some(cached) = self.packs[pack_idx].offset_cache.get(&offset) {
            return Ok(cached.clone());
        }

        let pack_len = self.packs[pack_idx].pack.len();
        if offset >= pack_len {
            return Err("pack offset out of bounds".into());
        }

        // Parse header without holding borrow across recursive calls
        let (obj_type, data_pos, neg_off_or_ref) = {
            let pack = &self.packs[pack_idx].pack;
            let mut pos = offset;
            let b = pack[pos];
            pos += 1;
            let obj_type = (b >> 4) & 0x07;
            let mut cont = (b & 0x80) != 0;
            while cont && pos < pack.len() {
                let nb = pack[pos];
                pos += 1;
                cont = (nb & 0x80) != 0;
            }
            match obj_type {
                6 => {
                    let mut nb = pack[pos];
                    pos += 1;
                    let mut neg_off: usize = (nb & 0x7f) as usize;
                    while (nb & 0x80) != 0 && pos < pack.len() {
                        nb = pack[pos];
                        pos += 1;
                        neg_off = ((neg_off + 1) << 7) | ((nb & 0x7f) as usize);
                    }
                    (obj_type, pos, Some((neg_off, None)))
                }
                7 => {
                    if pos + 20 > pack.len() {
                        return Err("truncated ref delta".into());
                    }
                    let base_oid = bytes20_to_hex(&pack[pos..pos + 20]);
                    pos += 20;
                    (obj_type, pos, Some((0, Some(base_oid))))
                }
                _ => (obj_type, pos, None),
            }
        };

        let obj = match obj_type {
            1 | 2 | 3 | 4 => {
                let kind = match obj_type {
                    1 => "commit",
                    2 => "tree",
                    3 => "blob",
                    _ => "tag",
                }
                .to_string();
                let mut dec = ZlibDecoder::new(&self.packs[pack_idx].pack[data_pos..]);
                let mut data = Vec::new();
                dec.read_to_end(&mut data)
                    .map_err(|e| format!("pack zlib error: {e}"))?;
                GitObject { kind, data }
            }
            6 => {
                let (neg_off, _) = neg_off_or_ref.unwrap();
                let delta = {
                    let mut dec = ZlibDecoder::new(&self.packs[pack_idx].pack[data_pos..]);
                    let mut d = Vec::new();
                    dec.read_to_end(&mut d)
                        .map_err(|e| format!("pack delta zlib error: {e}"))?;
                    d
                };
                let base = self.read_pack_entry(pack_idx, offset.saturating_sub(neg_off))?;
                let applied = apply_delta(&base.data, &delta)?;
                GitObject {
                    kind: base.kind,
                    data: applied,
                }
            }
            7 => {
                let (_, base_oid) = neg_off_or_ref.unwrap();
                let delta = {
                    let mut dec = ZlibDecoder::new(&self.packs[pack_idx].pack[data_pos..]);
                    let mut d = Vec::new();
                    dec.read_to_end(&mut d)
                        .map_err(|e| format!("pack ref delta zlib error: {e}"))?;
                    d
                };
                let base = self.read_object(&base_oid.unwrap())?;
                let applied = apply_delta(&base.data, &delta)?;
                GitObject {
                    kind: base.kind,
                    data: applied,
                }
            }
            _ => return Err(format!("unsupported pack object type {obj_type}")),
        };

        // Cache commits, trees, and small blobs (avoid blowing memory on huge blobs)
        if obj.kind != "blob" || obj.data.len() <= 64 * 1024 {
            self.packs[pack_idx].offset_cache.insert(offset, obj.clone());
        }
        Ok(obj)
    }

    fn parse_commit(&mut self, oid: &str) -> Result<Commit, String> {
        let obj = self.read_object(oid)?;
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

    fn collect_tree_files(
        &mut self,
        tree_oid: &str,
        prefix: &str,
        out: &mut BTreeMap<String, String>,
    ) -> Result<(), String> {
        let obj = self.read_object(tree_oid)?;
        for (mode, name, oid) in parse_tree(&obj.data) {
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if mode == "40000" || mode == "040000" {
                self.collect_tree_files(&oid, &path, out)?;
            } else {
                out.insert(path, oid);
            }
        }
        Ok(())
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

#[derive(Debug, Clone)]
struct GitObject {
    kind: String,
    data: Vec<u8>,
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
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(40);
    for &byte in b.iter().take(20) {
        s.push(HEX[(byte >> 4) as usize] as char);
        s.push(HEX[(byte & 0x0f) as usize] as char);
    }
    s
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

fn parse_tree(data: &[u8]) -> Vec<(String, String, String)> {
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

fn cmd_rev_parse(repo_root: &str, store: &mut GitStore, args: &[String]) -> CmdOutput {
    if args.iter().any(|a| a == "--show-toplevel") {
        return CmdOutput::ok_str(format!("{repo_root}\n"));
    }
    if args.iter().any(|a| a == "--abbrev-ref") {
        return match store.read_head() {
            Ok((Some(b), _)) => CmdOutput::ok_str(format!("{b}\n")),
            Ok((None, oid)) => CmdOutput::ok_str(format!("{oid}\n")),
            Err(e) => CmdOutput::err(128, format!("fatal: {e}")),
        };
    }
    let rev = args.first().map(|s| s.as_str()).unwrap_or("HEAD");
    match store.resolve_rev(rev) {
        Ok(oid) => CmdOutput::ok_str(format!("{oid}\n")),
        Err(e) => CmdOutput::err(128, format!("fatal: {e}")),
    }
}

fn cmd_branch(store: &GitStore) -> CmdOutput {
    let current = store.read_head().ok().and_then(|(b, _)| b);
    let mut branches = BTreeSet::new();
    if let Ok(entries) = vfs::list_dir(&format!("{}/refs/heads", store.git_dir)) {
        for e in entries {
            if e.kind == "file" {
                branches.insert(e.name);
            }
        }
    }
    if let Ok(packed) = vfs::read_file_string(&format!("{}/packed-refs", store.git_dir)) {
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

fn cmd_log(store: &mut GitStore, args: &[String]) -> CmdOutput {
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

    let mut cur = match store.resolve_rev(&rev) {
        Ok(oid) => oid,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let mut out = String::new();
    for _ in 0..limit {
        let Ok(c) = store.parse_commit(&cur) else {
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

fn cmd_show(store: &mut GitStore, args: &[String]) -> CmdOutput {
    let spec = args.first().map(|s| s.as_str()).unwrap_or("HEAD");
    if let Some((rev, path)) = spec.split_once(':') {
        let oid = match store.resolve_rev(if rev.is_empty() { "HEAD" } else { rev }) {
            Ok(o) => o,
            Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
        };
        let commit = match store.parse_commit(&oid) {
            Ok(c) => c,
            Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
        };
        let mut files = BTreeMap::new();
        if let Err(e) = store.collect_tree_files(&commit.tree, "", &mut files) {
            return CmdOutput::err(128, format!("fatal: {e}"));
        }
        let clean = path.trim_start_matches('/');
        let Some(blob_oid) = files.get(clean) else {
            return CmdOutput::err(128, format!("fatal: path '{path}' does not exist in '{rev}'"));
        };
        return match store.read_object(blob_oid) {
            Ok(obj) => CmdOutput::ok(obj.data),
            Err(e) => CmdOutput::err(128, format!("fatal: {e}")),
        };
    }

    let oid = match store.resolve_rev(spec) {
        Ok(o) => o,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    match store.parse_commit(&oid) {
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

fn cmd_ls_files(store: &mut GitStore) -> CmdOutput {
    let (_, head_oid) = match store.read_head() {
        Ok(h) => h,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let commit = match store.parse_commit(&head_oid) {
        Ok(c) => c,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let mut files = BTreeMap::new();
    if let Err(e) = store.collect_tree_files(&commit.tree, "", &mut files) {
        return CmdOutput::err(128, format!("fatal: {e}"));
    }
    let mut out = String::new();
    for path in files.keys() {
        out.push_str(path);
        out.push('\n');
    }
    CmdOutput::ok_str(out)
}

fn collect_worktree_files(root: &str, prefix: &str, out: &mut BTreeMap<String, u64>) {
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
            out.insert(rel, e.size);
        }
    }
}

/// Fast-path: parse `.git/index` (v2/v3) to get cached (path -> (oid_hex, file_size)).
/// Allows `git status` to avoid decompressing unchanged blobs when file size & OID match HEAD.
fn parse_git_index(git_dir: &str) -> HashMap<String, (String, u32)> {
    let mut map = HashMap::new();
    let Ok(data) = vfs::read_file(&format!("{git_dir}/index")) else {
        return map;
    };
    if data.len() < 12 || &data[0..4] != b"DIRC" {
        return map;
    }
    let version = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    if version != 2 && version != 3 {
        return map;
    }
    let count = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let mut pos = 12usize;
    for _ in 0..count {
        let entry_start = pos;
        if pos + 62 > data.len() {
            break;
        }
        let file_size = u32::from_be_bytes([data[pos + 36], data[pos + 37], data[pos + 38], data[pos + 39]]);
        let oid = bytes20_to_hex(&data[pos + 40..pos + 60]);
        let flags = u16::from_be_bytes([data[pos + 60], data[pos + 61]]);
        pos += 62;
        if version == 3 && (flags & 0x4000) != 0 {
            pos += 2;
        }
        let Some(nul) = data[pos..].iter().position(|&b| b == 0) else {
            break;
        };
        let path = String::from_utf8_lossy(&data[pos..pos + nul]).into_owned();
        pos += nul + 1;
        // Entries are padded to 8-byte boundary relative to entry_start
        let entry_len = pos - entry_start;
        let pad = (8 - (entry_len % 8)) % 8;
        pos += pad;
        map.insert(path, (oid, file_size));
    }
    map
}

fn cmd_status(repo_root: &str, store: &mut GitStore) -> CmdOutput {
    let (branch, head_oid) = match store.read_head() {
        Ok(h) => h,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let commit = match store.parse_commit(&head_oid) {
        Ok(c) => c,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let mut head_files = BTreeMap::new();
    let _ = store.collect_tree_files(&commit.tree, "", &mut head_files);

    let mut work_files = BTreeMap::new();
    collect_worktree_files(repo_root, "", &mut work_files);

    // Check if mount is read-only; if read-only and `.git/index` matches HEAD + size, skip decompressing blobs
    let repo_ro = vfs::stat(repo_root).map(|s| s.readonly).unwrap_or(false);
    let index_cache = if repo_ro {
        parse_git_index(&store.git_dir)
    } else {
        HashMap::new()
    };

    let mut modified = Vec::new();
    let mut deleted = Vec::new();
    let mut untracked = Vec::new();
    let mut file_buf = Vec::with_capacity(64 * 1024);

    for (rel, oid) in &head_files {
        let Some(&work_size) = work_files.get(rel) else {
            deleted.push(rel.clone());
            continue;
        };
        if repo_ro {
            if let Some((idx_oid, idx_size)) = index_cache.get(rel) {
                if idx_oid == oid && (*idx_size as u64) == work_size {
                    continue;
                }
            }
        }
        let full = vfs::normalize_path(repo_root, rel);
        if vfs::read_file_into(&full, &mut file_buf).is_ok() {
            if let Ok(orig) = store.read_object(oid) {
                if file_buf != orig.data {
                    modified.push(rel.clone());
                }
            }
        }
    }
    for rel in work_files.keys() {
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

fn cmd_diff(repo_root: &str, store: &mut GitStore, _args: &[String]) -> CmdOutput {
    let (_, head_oid) = match store.read_head() {
        Ok(h) => h,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let commit = match store.parse_commit(&head_oid) {
        Ok(c) => c,
        Err(e) => return CmdOutput::err(128, format!("fatal: {e}")),
    };
    let mut head_files = BTreeMap::new();
    let _ = store.collect_tree_files(&commit.tree, "", &mut head_files);

    let mut out = String::new();
    let mut file_buf = Vec::with_capacity(64 * 1024);
    for (rel, oid) in &head_files {
        let full = vfs::normalize_path(repo_root, rel);
        if vfs::read_file_into(&full, &mut file_buf).is_err() {
            continue;
        }
        let Ok(orig) = store.read_object(oid) else {
            continue;
        };
        if file_buf == orig.data {
            continue;
        }
        out.push_str(&format!("diff --git a/{rel} b/{rel}\n--- a/{rel}\n+++ b/{rel}\n"));
        let old_s = String::from_utf8_lossy(&orig.data);
        let new_s = String::from_utf8_lossy(&file_buf);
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
