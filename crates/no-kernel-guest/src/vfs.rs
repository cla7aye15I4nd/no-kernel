use serde::Deserialize;

#[link(wasm_import_module = "no_kernel")]
extern "C" {
    fn host_get_request(buf_ptr: i32, buf_len: i32) -> i32;
    fn host_write_stdout(ptr: i32, len: i32) -> i32;
    fn host_write_stderr(ptr: i32, len: i32) -> i32;
    fn host_set_exit_code(code: i32);
    fn host_vfs_read(path_ptr: i32, path_len: i32, offset: i64, buf_ptr: i32, buf_len: i32) -> i64;
    fn host_vfs_write(path_ptr: i32, path_len: i32, data_ptr: i32, data_len: i32, append: i32) -> i64;
    fn host_vfs_stat(path_ptr: i32, path_len: i32, out_ptr: i32, out_len: i32) -> i32;
    fn host_vfs_list(path_ptr: i32, path_len: i32, out_ptr: i32, out_len: i32) -> i32;
    fn host_vfs_mkdir(path_ptr: i32, path_len: i32, recursive: i32) -> i32;
    fn host_vfs_remove(path_ptr: i32, path_len: i32, recursive: i32) -> i32;
}

#[derive(Debug, Clone, Deserialize)]
pub struct StatInfo {
    pub kind: String, // "file" | "dir"
    pub size: u64,
    pub readonly: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub kind: String, // "file" | "dir"
    pub size: u64,
}

pub fn get_request_json() -> Result<String, String> {
    let mut cap = 64 * 1024;
    loop {
        let mut buf = vec![0u8; cap];
        let n = unsafe { host_get_request(buf.as_mut_ptr() as i32, buf.len() as i32) };
        if n >= 0 {
            buf.truncate(n as usize);
            return String::from_utf8(buf).map_err(|e| format!("invalid utf8 request: {e}"));
        }
        if n == -34 && cap < 16 * 1024 * 1024 {
            cap *= 4;
            continue;
        }
        return Err(format!("host_get_request failed: {n}"));
    }
}

pub fn write_stdout(data: &[u8]) {
    if !data.is_empty() {
        unsafe {
            host_write_stdout(data.as_ptr() as i32, data.len() as i32);
        }
    }
}

pub fn write_stderr(data: &[u8]) {
    if !data.is_empty() {
        unsafe {
            host_write_stderr(data.as_ptr() as i32, data.len() as i32);
        }
    }
}

pub fn set_exit_code(code: i32) {
    unsafe {
        host_set_exit_code(code);
    }
}

pub fn err_code_to_msg(code: i64) -> &'static str {
    match code {
        -2 => "No such file or directory",
        -13 => "Permission denied",
        -17 => "File exists",
        -20 => "Not a directory",
        -21 => "Is a directory",
        -22 => "Invalid argument",
        -28 => "No space left on device (memory quota exceeded)",
        -30 => "Read-only file system",
        -34 => "Buffer too small",
        _ => "I/O error",
    }
}

pub fn normalize_path(cwd: &str, input: &str) -> String {
    let raw = if input.starts_with('/') {
        input.to_string()
    } else if cwd == "/" {
        format!("/{input}")
    } else {
        format!("{cwd}/{input}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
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

pub fn read_file_into(path: &str, out: &mut Vec<u8>) -> Result<(), String> {
    out.clear();
    let mut offset: i64 = 0;
    const CHUNK_SIZE: usize = 512 * 1024;
    loop {
        let old_len = out.len();
        out.resize(old_len + CHUNK_SIZE, 0);
        let n = unsafe {
            host_vfs_read(
                path.as_ptr() as i32,
                path.len() as i32,
                offset,
                out.as_mut_ptr().add(old_len) as i32,
                CHUNK_SIZE as i32,
            )
        };
        if n < 0 {
            out.truncate(old_len);
            return Err(format!("{path}: {}", err_code_to_msg(n)));
        }
        let read_n = n as usize;
        out.truncate(old_len + read_n);
        if read_n < CHUNK_SIZE {
            break;
        }
        offset += n;
    }
    Ok(())
}

pub fn read_file(path: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    read_file_into(path, &mut out)?;
    Ok(out)
}

pub fn read_file_string(path: &str) -> Result<String, String> {
    let bytes = read_file(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn write_file(path: &str, data: &[u8], append: bool) -> Result<(), String> {
    let n = unsafe {
        host_vfs_write(
            path.as_ptr() as i32,
            path.len() as i32,
            data.as_ptr() as i32,
            data.len() as i32,
            if append { 1 } else { 0 },
        )
    };
    if n < 0 {
        return Err(format!("{path}: {}", err_code_to_msg(n)));
    }
    Ok(())
}

pub fn stat(path: &str) -> Result<StatInfo, String> {
    let mut buf = vec![0u8; 1024];
    let n = unsafe {
        host_vfs_stat(
            path.as_ptr() as i32,
            path.len() as i32,
            buf.as_mut_ptr() as i32,
            buf.len() as i32,
        )
    };
    if n < 0 {
        return Err(format!("{path}: {}", err_code_to_msg(n as i64)));
    }
    buf.truncate(n as usize);
    serde_json::from_slice(&buf).map_err(|e| format!("stat decode error: {e}"))
}

pub fn list_dir(path: &str) -> Result<Vec<DirEntry>, String> {
    let mut cap = 64 * 1024;
    loop {
        let mut buf = vec![0u8; cap];
        let n = unsafe {
            host_vfs_list(
                path.as_ptr() as i32,
                path.len() as i32,
                buf.as_mut_ptr() as i32,
                buf.len() as i32,
            )
        };
        if n >= 0 {
            buf.truncate(n as usize);
            return serde_json::from_slice(&buf).map_err(|e| format!("list decode error: {e}"));
        }
        if n == -34 && cap < 16 * 1024 * 1024 {
            cap *= 4;
            continue;
        }
        return Err(format!("{path}: {}", err_code_to_msg(n as i64)));
    }
}

pub fn mkdir(path: &str, recursive: bool) -> Result<(), String> {
    let n = unsafe {
        host_vfs_mkdir(
            path.as_ptr() as i32,
            path.len() as i32,
            if recursive { 1 } else { 0 },
        )
    };
    if n < 0 {
        return Err(format!("{path}: {}", err_code_to_msg(n as i64)));
    }
    Ok(())
}

pub fn remove(path: &str, recursive: bool) -> Result<(), String> {
    let n = unsafe {
        host_vfs_remove(
            path.as_ptr() as i32,
            path.len() as i32,
            if recursive { 1 } else { 0 },
        )
    };
    if n < 0 {
        return Err(format!("{path}: {}", err_code_to_msg(n as i64)));
    }
    Ok(())
}
