use crate::builtins::{CmdOutput, ExecState};
use crate::vfs;
use serde_json::Value;

pub fn run(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut raw = false;
    let mut compact = false;
    let mut filter: Option<String> = None;
    let mut files = Vec::new();

    for a in args {
        match a.as_str() {
            "-r" | "--raw-output" => raw = true,
            "-c" | "--compact-output" => compact = true,
            _ if a.starts_with('-') && filter.is_none() => {
                for ch in a[1..].chars() {
                    match ch {
                        'r' => raw = true,
                        'c' => compact = true,
                        _ => {}
                    }
                }
            }
            _ => {
                if filter.is_none() {
                    filter = Some(a.clone());
                } else {
                    files.push(a.clone());
                }
            }
        }
    }

    let filter = filter.unwrap_or_else(|| ".".to_string());
    let input = if files.is_empty() {
        String::from_utf8_lossy(stdin).into_owned()
    } else {
        let p = vfs::normalize_path(&state.cwd, &files[0]);
        match vfs::read_file_string(&p) {
            Ok(s) => s,
            Err(e) => return CmdOutput::err(2, format!("jq: {e}")),
        }
    };

    let val: Value = match serde_json::from_str(&input) {
        Ok(v) => v,
        Err(e) => return CmdOutput::err(4, format!("jq: parse error: {e}")),
    };

    let mut results = vec![val];
    for stage in filter.split('|') {
        let stage = stage.trim();
        let mut next = Vec::new();
        for item in results {
            match eval_stage(&item, stage) {
                Ok(vs) => next.extend(vs),
                Err(e) => return CmdOutput::err(5, format!("jq: {e}")),
            }
        }
        results = next;
    }

    let mut out = String::new();
    for v in results {
        if raw {
            if let Value::String(s) = v {
                out.push_str(&s);
                out.push('\n');
                continue;
            }
        }
        let s = if compact {
            serde_json::to_string(&v).unwrap_or_default()
        } else {
            serde_json::to_string_pretty(&v).unwrap_or_default()
        };
        out.push_str(&s);
        out.push('\n');
    }
    CmdOutput::ok_str(out)
}

fn eval_stage(val: &Value, expr: &str) -> Result<Vec<Value>, String> {
    match expr {
        "" | "." => Ok(vec![val.clone()]),
        "keys" => match val {
            Value::Object(map) => {
                let mut ks: Vec<Value> = map.keys().map(|k| Value::String(k.clone())).collect();
                ks.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                Ok(vec![Value::Array(ks)])
            }
            Value::Array(arr) => Ok(vec![Value::Array(
                (0..arr.len()).map(|i| Value::from(i as u64)).collect(),
            )]),
            _ => Err("cannot get keys of non-container".into()),
        },
        "length" => {
            let len = match val {
                Value::Array(a) => a.len(),
                Value::Object(m) => m.len(),
                Value::String(s) => s.chars().count(),
                Value::Null => 0,
                _ => return Err("cannot get length".into()),
            };
            Ok(vec![Value::from(len as u64)])
        }
        "type" => {
            let t = match val {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            };
            Ok(vec![Value::String(t.to_string())])
        }
        _ if expr.starts_with('.') => eval_path(val, &expr[1..]),
        _ => Err(format!("unsupported jq filter: {expr}")),
    }
}

fn eval_path(val: &Value, rest: &str) -> Result<Vec<Value>, String> {
    let mut cur = vec![val.clone()];
    let mut s = rest;
    while !s.is_empty() {
        if let Some(after) = s.strip_prefix("[]") {
            let mut next = Vec::new();
            for v in cur {
                match v {
                    Value::Array(arr) => next.extend(arr),
                    Value::Object(map) => next.extend(map.into_values()),
                    _ => return Err("cannot iterate over scalar".into()),
                }
            }
            cur = next;
            s = after.trim_start_matches('.');
        } else if s.starts_with('[') {
            let Some(end) = s.find(']') else {
                return Err("unclosed '['".into());
            };
            let inside = &s[1..end];
            let mut next = Vec::new();
            if let Ok(idx) = inside.parse::<usize>() {
                for v in cur {
                    next.push(v.get(idx).cloned().unwrap_or(Value::Null));
                }
            } else {
                let key = inside.trim_matches('"').trim_matches('\'');
                for v in cur {
                    next.push(v.get(key).cloned().unwrap_or(Value::Null));
                }
            }
            cur = next;
            s = s[end + 1..].trim_start_matches('.');
        } else {
            let end = s.find(['.', '[']).unwrap_or(s.len());
            let key = &s[..end];
            let mut next = Vec::new();
            for v in cur {
                next.push(v.get(key).cloned().unwrap_or(Value::Null));
            }
            cur = next;
            s = &s[end..];
            if let Some(after) = s.strip_prefix('.') {
                s = after;
            }
        }
    }
    Ok(cur)
}
