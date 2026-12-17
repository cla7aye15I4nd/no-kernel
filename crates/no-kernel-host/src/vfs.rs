use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const ENOENT: i64 = -2;
pub const EACCES: i64 = -13;
pub const EEXIST: i64 = -17;
pub const ENOTDIR: i64 = -20;
pub const EISDIR: i64 = -21;
pub const EINVAL: i64 = -22;
pub const ENOSPC: i64 = -28;
pub const EROFS: i64 = -30;
pub const EIO: i64 = -1;

#[derive(Debug, Clone, Serialize)]
pub struct StatInfo {
    pub kind: &'static str, // "file" | "dir"
    pub size: u64,
    pub readonly: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirEntry {
    pub name: String,
    pub kind: &'static str, // "file" | "dir"
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffEntry {
    pub path: String,
    pub kind: &'static str, // "added" | "modified" | "deleted"
}

#[derive(Debug, Clone)]
pub struct MemQuota {
    pub max_bytes: usize,
    pub max_entries: usize,
    pub max_path_len: usize,
}

impl Default for MemQuota {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_entries: 4096,
            max_path_len: 1024,
        }
    }
}

#[derive(Debug, Clone)]
enum MemNode {
    Dir,
    File(Vec<u8>),
}

/// Pure in-memory filesystem with strict quotas and zero symlink support.
#[derive(Debug, Clone)]
pub struct MemFs {
    nodes: BTreeMap<String, MemNode>,
    used_bytes: usize,
    quota: MemQuota,
}

impl MemFs {
    pub fn new(quota: MemQuota) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert("/".to_string(), MemNode::Dir);
        Self {
            nodes,
            used_bytes: 0,
            quota,
        }
    }

    fn normalize(rel: &str) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for seg in rel.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                s => parts.push(s),
            }
        }
        if parts.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", parts.join("/"))
        }
    }

    fn parent_of(path: &str) -> Option<String> {
        if path == "/" {
            return None;
        }
        match path.rfind('/') {
            Some(0) => Some("/".to_string()),
            Some(pos) => Some(path[..pos].to_string()),
            None => None,
        }
    }

    pub fn stat(&self, rel: &str) -> Result<StatInfo, i64> {
        let p = Self::normalize(rel);
        match self.nodes.get(&p) {
            Some(MemNode::Dir) => Ok(StatInfo {
                kind: "dir",
                size: 0,
                readonly: false,
            }),
            Some(MemNode::File(data)) => Ok(StatInfo {
                kind: "file",
                size: data.len() as u64,
                readonly: false,
            }),
            None => Err(ENOENT),
        }
    }

    pub fn read(&self, rel: &str, offset: u64, max_len: usize) -> Result<Vec<u8>, i64> {
        let p = Self::normalize(rel);
        match self.nodes.get(&p) {
            Some(MemNode::File(data)) => {
                let off = offset as usize;
                if off >= data.len() {
                    return Ok(Vec::new());
                }
                let end = (off + max_len).min(data.len());
                Ok(data[off..end].to_vec())
            }
            Some(MemNode::Dir) => Err(EISDIR),
            None => Err(ENOENT),
        }
    }

    pub fn write(&mut self, rel: &str, data: &[u8], append: bool) -> Result<(), i64> {
        let p = Self::normalize(rel);
        if p == "/" {
            return Err(EISDIR);
        }
        if p.len() > self.quota.max_path_len {
            return Err(ENOSPC);
        }
        if let Some(parent) = Self::parent_of(&p) {
            match self.nodes.get(&parent) {
                Some(MemNode::Dir) => {}
                Some(MemNode::File(_)) => return Err(ENOTDIR),
                None => return Err(ENOENT),
            }
        }

        let old_len = match self.nodes.get(&p) {
            Some(MemNode::Dir) => return Err(EISDIR),
            Some(MemNode::File(existing)) => existing.len(),
            None => {
                if self.nodes.len() >= self.quota.max_entries {
                    return Err(ENOSPC);
                }
                0
            }
        };

        let new_len = if append { old_len + data.len() } else { data.len() };
        let new_total = self.used_bytes - old_len + new_len;
        if new_total > self.quota.max_bytes {
            return Err(ENOSPC);
        }

        match self.nodes.get_mut(&p) {
            Some(MemNode::File(existing)) => {
                if append {
                    existing.extend_from_slice(data);
                } else {
                    existing.clear();
                    existing.extend_from_slice(data);
                }
            }
            _ => {
                self.nodes.insert(p, MemNode::File(data.to_vec()));
            }
        }
        self.used_bytes = new_total;
        Ok(())
    }

    pub fn mkdir(&mut self, rel: &str, recursive: bool) -> Result<(), i64> {
        let p = Self::normalize(rel);
        if p == "/" {
            return Ok(());
        }
        if p.len() > self.quota.max_path_len {
            return Err(ENOSPC);
        }
        if recursive {
            let mut cur = String::new();
            for seg in p.split('/').filter(|s| !s.is_empty()) {
                cur.push('/');
                cur.push_str(seg);
                match self.nodes.get(&cur) {
                    Some(MemNode::Dir) => continue,
                    Some(MemNode::File(_)) => return Err(EEXIST),
                    None => {
                        if self.nodes.len() >= self.quota.max_entries {
                            return Err(ENOSPC);
                        }
                        self.nodes.insert(cur.clone(), MemNode::Dir);
                    }
                }
            }
            return Ok(());
        }

        if self.nodes.contains_key(&p) {
            return Err(EEXIST);
        }
        if let Some(parent) = Self::parent_of(&p) {
            match self.nodes.get(&parent) {
                Some(MemNode::Dir) => {}
                Some(MemNode::File(_)) => return Err(ENOTDIR),
                None => return Err(ENOENT),
            }
        }
        if self.nodes.len() >= self.quota.max_entries {
            return Err(ENOSPC);
        }
        self.nodes.insert(p, MemNode::Dir);
        Ok(())
    }

    pub fn list(&self, rel: &str) -> Result<Vec<DirEntry>, i64> {
        let p = Self::normalize(rel);
        match self.nodes.get(&p) {
            Some(MemNode::Dir) => {}
            Some(MemNode::File(_)) => return Err(ENOTDIR),
            None => return Err(ENOENT),
        }
        let prefix = if p == "/" {
            "/".to_string()
        } else {
            format!("{p}/")
        };
        let mut out = Vec::new();
        for (k, v) in &self.nodes {
            if let Some(rest) = k.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') {
                    let (kind, size) = match v {
                        MemNode::Dir => ("dir", 0),
                        MemNode::File(b) => ("file", b.len() as u64),
                    };
                    out.push(DirEntry {
                        name: rest.to_string(),
                        kind,
                        size,
                    });
                }
            }
        }
        Ok(out)
    }

    pub fn remove(&mut self, rel: &str, recursive: bool) -> Result<(), i64> {
        let p = Self::normalize(rel);
        if p == "/" {
            return Err(EACCES);
        }
        match self.nodes.get(&p) {
            None => return Err(ENOENT),
            Some(MemNode::File(data)) => {
                self.used_bytes -= data.len();
                self.nodes.remove(&p);
                return Ok(());
            }
            Some(MemNode::Dir) => {
                let prefix = format!("{p}/");
                let children: Vec<String> = self
                    .nodes
                    .keys()
                    .filter(|k| k.starts_with(&prefix))
                    .cloned()
                    .collect();
                if !children.is_empty() && !recursive {
                    return Err(EISDIR);
                }
                for c in children {
                    if let Some(MemNode::File(d)) = self.nodes.remove(&c) {
                        self.used_bytes -= d.len();
                    }
                }
                self.nodes.remove(&p);
                Ok(())
            }
        }
    }

    pub fn has_path(&self, rel: &str) -> bool {
        let p = Self::normalize(rel);
        self.nodes.contains_key(&p)
    }

    pub fn file_paths(&self) -> Vec<String> {
        self.nodes
            .iter()
            .filter_map(|(k, v)| match v {
                MemNode::File(_) => Some(k.clone()),
                MemNode::Dir => None,
            })
            .collect()
    }
}

/// Strictly read-only host disk mount.
/// Refuses path traversal and refuses following ANY symlinks inside the host repo.
#[derive(Debug, Clone)]
pub struct DiskRoMount {
    root: PathBuf,
}

impl DiskRoMount {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        let canonical = fs::canonicalize(&root)
            .map_err(|e| format!("failed to canonicalize {}: {e}", root.display()))?;
        if !canonical.is_dir() {
            return Err(format!("{} is not a directory", canonical.display()));
        }
        Ok(Self { root: canonical })
    }

    /// Safely resolves `rel` under `self.root` by walking segment-by-segment
    /// and rejecting any symlink component.
    fn resolve_safe(&self, rel: &str) -> Result<PathBuf, i64> {
        if rel.contains('\0') {
            return Err(EINVAL);
        }
        // Windows interprets backslashes as separators and drive prefixes as new roots.
        #[cfg(windows)]
        if rel.contains('\\') || rel.contains(':') {
            return Err(EACCES);
        }
        let mut cur = self.root.clone();
        for seg in rel.split('/') {
            match seg {
                "" | "." => continue,
                ".." => return Err(EACCES),
                s => {
                    cur.push(s);
                    let meta = fs::symlink_metadata(&cur).map_err(|e| {
                        if e.kind() == std::io::ErrorKind::NotFound {
                            ENOENT
                        } else {
                            EACCES
                        }
                    })?;
                    if meta.file_type().is_symlink() {
                        // Never follow symlinks on host disk!
                        return Err(EACCES);
                    }
                }
            }
        }
        Ok(cur)
    }

    pub fn stat(&self, rel: &str) -> Result<StatInfo, i64> {
        let p = self.resolve_safe(rel)?;
        let meta = fs::symlink_metadata(&p).map_err(|_| ENOENT)?;
        if meta.file_type().is_symlink() {
            return Err(EACCES);
        }
        Ok(StatInfo {
            kind: if meta.is_dir() { "dir" } else { "file" },
            size: if meta.is_dir() { 0 } else { meta.len() },
            readonly: true,
        })
    }

    pub fn read(&self, rel: &str, offset: u64, max_len: usize) -> Result<Vec<u8>, i64> {
        let p = self.resolve_safe(rel)?;
        let meta = fs::symlink_metadata(&p).map_err(|_| ENOENT)?;
        if meta.file_type().is_symlink() {
            return Err(EACCES);
        }
        if meta.is_dir() {
            return Err(EISDIR);
        }
        let file_len = meta.len();
        if offset >= file_len {
            return Ok(Vec::new());
        }
        let to_read = ((file_len - offset) as usize).min(max_len).min(1024 * 1024);
        let mut file = open_nofollow(&p)?;
        if offset > 0 {
            file.seek(SeekFrom::Start(offset)).map_err(|_| EIO)?;
        }
        let mut buf = vec![0u8; to_read];
        let mut total = 0;
        while total < to_read {
            let n = file.read(&mut buf[total..]).map_err(|_| EIO)?;
            if n == 0 {
                break;
            }
            total += n;
        }
        buf.truncate(total);
        Ok(buf)
    }

    pub fn list(&self, rel: &str) -> Result<Vec<DirEntry>, i64> {
        let p = self.resolve_safe(rel)?;
        let meta = fs::symlink_metadata(&p).map_err(|_| ENOENT)?;
        if !meta.is_dir() {
            return Err(ENOTDIR);
        }
        let rd = fs::read_dir(&p).map_err(|_| EIO)?;
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                // Hide symlinks completely from the guest
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let size = if ft.is_dir() {
                0
            } else {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            };
            out.push(DirEntry {
                name,
                kind: if ft.is_dir() { "dir" } else { "file" },
                size,
            });
        }
        Ok(out)
    }
}

#[cfg(all(test, windows))]
mod disk_mount_tests {
    use super::*;

    #[test]
    fn rejects_windows_traversal_and_drive_prefixes() {
        let mount = DiskRoMount {
            root: PathBuf::from(r"C:\sandbox"),
        };
        for rel in [
            r"..\..\Windows\win.ini",
            r"C:/Windows/win.ini",
            r"C:Windows/win.ini",
        ] {
            assert_eq!(mount.resolve_safe(rel), Err(EACCES), "{rel}");
        }
    }
}

#[cfg(unix)]
fn open_nofollow(path: &Path) -> Result<File, i64> {
    use std::os::unix::fs::OpenOptionsExt;
    const O_NOFOLLOW: i32 = 0o400000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(|_| EACCES)
}

#[cfg(not(unix))]
fn open_nofollow(path: &Path) -> Result<File, i64> {
    File::open(path).map_err(|_| EACCES)
}

/// Copy-on-Write in-memory overlay on top of a read-only host disk mount.
#[derive(Debug, Clone)]
pub struct OverlayMount {
    lower: DiskRoMount,
    upper: MemFs,
    whiteouts: BTreeSet<String>,
}

impl OverlayMount {
    pub fn new(lower: DiskRoMount, quota: MemQuota) -> Self {
        Self {
            lower,
            upper: MemFs::new(quota),
            whiteouts: BTreeSet::new(),
        }
    }

    fn is_whiteout(&self, norm: &str) -> bool {
        if self.whiteouts.contains(norm) {
            return true;
        }
        let mut cur = norm;
        while let Some(pos) = cur.rfind('/') {
            if pos == 0 {
                break;
            }
            cur = &cur[..pos];
            if self.whiteouts.contains(cur) {
                return true;
            }
        }
        false
    }

    fn ensure_upper_parents(&mut self, norm: &str) -> Result<(), i64> {
        if let Some(pos) = norm.rfind('/') {
            if pos > 0 {
                let parent = &norm[..pos];
                if !self.upper.has_path(parent) {
                    // Verify parent exists in lower (or was already created)
                    if !self.is_whiteout(parent) && self.lower.stat(parent).map(|s| s.kind == "dir").unwrap_or(false) {
                        self.upper.mkdir(parent, true)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn stat(&self, rel: &str) -> Result<StatInfo, i64> {
        let norm = MemFs::normalize(rel);
        if let Ok(st) = self.upper.stat(&norm) {
            return Ok(st);
        }
        if self.is_whiteout(&norm) {
            return Err(ENOENT);
        }
        let mut st = self.lower.stat(&norm)?;
        st.readonly = false; // writable via CoW
        Ok(st)
    }

    pub fn read(&self, rel: &str, offset: u64, max_len: usize) -> Result<Vec<u8>, i64> {
        let norm = MemFs::normalize(rel);
        if self.upper.has_path(&norm) {
            return self.upper.read(&norm, offset, max_len);
        }
        if self.is_whiteout(&norm) {
            return Err(ENOENT);
        }
        self.lower.read(&norm, offset, max_len)
    }

    pub fn write(&mut self, rel: &str, data: &[u8], append: bool) -> Result<(), i64> {
        let norm = MemFs::normalize(rel);
        self.ensure_upper_parents(&norm)?;
        if append && !self.upper.has_path(&norm) && !self.is_whiteout(&norm) {
            if let Ok(st) = self.lower.stat(&norm) {
                if st.kind == "file" {
                    let mut existing = Vec::new();
                    let mut off = 0u64;
                    loop {
                        let chunk = self.lower.read(&norm, off, 64 * 1024)?;
                        if chunk.is_empty() {
                            break;
                        }
                        off += chunk.len() as u64;
                        existing.extend_from_slice(&chunk);
                    }
                    self.upper.write(&norm, &existing, false)?;
                }
            }
        }
        self.whiteouts.remove(&norm);
        self.upper.write(&norm, data, append)
    }

    pub fn mkdir(&mut self, rel: &str, recursive: bool) -> Result<(), i64> {
        let norm = MemFs::normalize(rel);
        self.ensure_upper_parents(&norm)?;
        self.whiteouts.remove(&norm);
        self.upper.mkdir(&norm, recursive)
    }

    pub fn list(&self, rel: &str) -> Result<Vec<DirEntry>, i64> {
        let norm = MemFs::normalize(rel);
        let mut merged: BTreeMap<String, DirEntry> = BTreeMap::new();
        let mut found_dir = false;

        if !self.is_whiteout(&norm) {
            if let Ok(entries) = self.lower.list(&norm) {
                found_dir = true;
                for e in entries {
                    let child = if norm == "/" {
                        format!("/{}", e.name)
                    } else {
                        format!("{norm}/{}", e.name)
                    };
                    if !self.is_whiteout(&child) {
                        merged.insert(e.name.clone(), e);
                    }
                }
            }
        }
        if let Ok(entries) = self.upper.list(&norm) {
            found_dir = true;
            for e in entries {
                merged.insert(e.name.clone(), e);
            }
        }
        if !found_dir {
            return Err(ENOENT);
        }
        Ok(merged.into_values().collect())
    }

    pub fn remove(&mut self, rel: &str, recursive: bool) -> Result<(), i64> {
        let norm = MemFs::normalize(rel);
        if norm == "/" {
            return Err(EACCES);
        }
        let exists_upper = self.upper.has_path(&norm);
        let exists_lower = !self.is_whiteout(&norm) && self.lower.stat(&norm).is_ok();
        if !exists_upper && !exists_lower {
            return Err(ENOENT);
        }
        if exists_upper {
            self.upper.remove(&norm, recursive)?;
        }
        if exists_lower {
            self.whiteouts.insert(norm);
        }
        Ok(())
    }

    pub fn diff(&self, mount_prefix: &str) -> Vec<DiffEntry> {
        let mut out = Vec::new();
        for p in self.upper.file_paths() {
            let full = if mount_prefix == "/" {
                p.clone()
            } else {
                format!("{mount_prefix}{p}")
            };
            let kind = if self.lower.stat(&p).is_ok() {
                "modified"
            } else {
                "added"
            };
            out.push(DiffEntry { path: full, kind });
        }
        for w in &self.whiteouts {
            let full = if mount_prefix == "/" {
                w.clone()
            } else {
                format!("{mount_prefix}{w}")
            };
            out.push(DiffEntry {
                path: full,
                kind: "deleted",
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }
}

#[derive(Debug, Clone)]
pub enum MountBackend {
    Memory(MemFs),
    HostRo(DiskRoMount),
    Overlay(OverlayMount),
}

#[derive(Debug, Default)]
pub struct HybridVfs {
    mounts: BTreeMap<String, MountBackend>,
}

impl HybridVfs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_mount(&mut self, mount_point: &str, backend: MountBackend) {
        let norm = MemFs::normalize(mount_point);
        self.mounts.insert(norm, backend);
    }

    fn resolve_mount(&self, abs_path: &str) -> Option<(&str, String)> {
        let norm = MemFs::normalize(abs_path);
        let mut best: Option<&str> = None;
        for mp in self.mounts.keys() {
            let matched = if mp == "/" {
                true
            } else {
                norm == *mp || norm.starts_with(&format!("{mp}/"))
            };
            if matched {
                if best.map(|b| mp.len() > b.len()).unwrap_or(true) {
                    best = Some(mp.as_str());
                }
            }
        }
        best.map(|mp| {
            let rel = if mp == "/" {
                norm
            } else if norm == mp {
                "/".to_string()
            } else {
                norm[mp.len()..].to_string()
            };
            (mp, rel)
        })
    }

    pub fn stat(&self, path: &str) -> Result<StatInfo, i64> {
        let norm = MemFs::normalize(path);
        if let Some((mp, rel)) = self.resolve_mount(&norm) {
            return match self.mounts.get(mp).unwrap() {
                MountBackend::Memory(m) => m.stat(&rel),
                MountBackend::HostRo(d) => d.stat(&rel),
                MountBackend::Overlay(o) => o.stat(&rel),
            };
        }
        // Synthetic virtual ancestor directory (e.g. "/" when /repo and /tmp are mounted)
        let prefix = if norm == "/" {
            "/".to_string()
        } else {
            format!("{norm}/")
        };
        if self.mounts.keys().any(|mp| mp.starts_with(&prefix)) {
            return Ok(StatInfo {
                kind: "dir",
                size: 0,
                readonly: true,
            });
        }
        Err(ENOENT)
    }

    pub fn read(&self, path: &str, offset: u64, max_len: usize) -> Result<Vec<u8>, i64> {
        let Some((mp, rel)) = self.resolve_mount(path) else {
            return Err(ENOENT);
        };
        match self.mounts.get(mp).unwrap() {
            MountBackend::Memory(m) => m.read(&rel, offset, max_len),
            MountBackend::HostRo(d) => d.read(&rel, offset, max_len),
            MountBackend::Overlay(o) => o.read(&rel, offset, max_len),
        }
    }

    pub fn write(&mut self, path: &str, data: &[u8], append: bool) -> Result<(), i64> {
        let Some((mp, rel)) = self.resolve_mount(path).map(|(m, r)| (m.to_string(), r)) else {
            return Err(EROFS);
        };
        match self.mounts.get_mut(&mp).unwrap() {
            MountBackend::Memory(m) => m.write(&rel, data, append),
            MountBackend::HostRo(_) => Err(EROFS),
            MountBackend::Overlay(o) => o.write(&rel, data, append),
        }
    }

    pub fn mkdir(&mut self, path: &str, recursive: bool) -> Result<(), i64> {
        let Some((mp, rel)) = self.resolve_mount(path).map(|(m, r)| (m.to_string(), r)) else {
            return Err(EROFS);
        };
        match self.mounts.get_mut(&mp).unwrap() {
            MountBackend::Memory(m) => m.mkdir(&rel, recursive),
            MountBackend::HostRo(_) => Err(EROFS),
            MountBackend::Overlay(o) => o.mkdir(&rel, recursive),
        }
    }

    pub fn remove(&mut self, path: &str, recursive: bool) -> Result<(), i64> {
        let Some((mp, rel)) = self.resolve_mount(path).map(|(m, r)| (m.to_string(), r)) else {
            return Err(EROFS);
        };
        match self.mounts.get_mut(&mp).unwrap() {
            MountBackend::Memory(m) => m.remove(&rel, recursive),
            MountBackend::HostRo(_) => Err(EROFS),
            MountBackend::Overlay(o) => o.remove(&rel, recursive),
        }
    }

    pub fn list(&self, path: &str) -> Result<Vec<DirEntry>, i64> {
        let norm = MemFs::normalize(path);
        let mut merged: BTreeMap<String, DirEntry> = BTreeMap::new();
        let mut found = false;

        if let Some((mp, rel)) = self.resolve_mount(&norm) {
            let entries = match self.mounts.get(mp).unwrap() {
                MountBackend::Memory(m) => m.list(&rel),
                MountBackend::HostRo(d) => d.list(&rel),
                MountBackend::Overlay(o) => o.list(&rel),
            };
            if let Ok(list) = entries {
                found = true;
                for e in list {
                    merged.insert(e.name.clone(), e);
                }
            }
        }

        // Also inject child mount points directly under `norm`
        let prefix = if norm == "/" {
            "/".to_string()
        } else {
            format!("{norm}/")
        };
        for mp in self.mounts.keys() {
            if let Some(rest) = mp.strip_prefix(&prefix) {
                if !rest.is_empty() {
                    let child_name = rest.split('/').next().unwrap().to_string();
                    found = true;
                    merged.entry(child_name.clone()).or_insert(DirEntry {
                        name: child_name,
                        kind: "dir",
                        size: 0,
                    });
                }
            }
        }

        if !found {
            return Err(ENOENT);
        }
        Ok(merged.into_values().collect())
    }

    pub fn diff(&self) -> Vec<DiffEntry> {
        let mut out = Vec::new();
        for (mp, backend) in &self.mounts {
            match backend {
                MountBackend::Overlay(o) => out.extend(o.diff(mp)),
                MountBackend::Memory(m) => {
                    for p in m.file_paths() {
                        let full = if mp == "/" {
                            p
                        } else {
                            format!("{mp}{p}")
                        };
                        out.push(DiffEntry {
                            path: full,
                            kind: "added",
                        });
                    }
                }
                MountBackend::HostRo(_) => {}
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }
}
