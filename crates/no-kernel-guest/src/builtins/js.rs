use crate::builtins::{CmdOutput, ExecState};
use crate::vfs;
use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::{js_string, Context, JsArgs, JsError, JsValue, NativeFunction, Source};
use std::cell::RefCell;
use std::rc::Rc;

pub fn run(args: &[String], stdin: &[u8], state: &ExecState) -> CmdOutput {
    let mut code: Option<String> = None;
    let mut script_args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-e" | "--eval" if i + 1 < args.len() => {
                code = Some(args[i + 1].clone());
                script_args = args[i + 2..].to_vec();
                break;
            }
            a if !a.starts_with('-') => {
                let p = vfs::normalize_path(&state.cwd, a);
                match vfs::read_file_string(&p) {
                    Ok(s) => {
                        code = Some(s);
                        script_args = args[i + 1..].to_vec();
                        break;
                    }
                    Err(e) => return CmdOutput::err(1, format!("js: {e}")),
                }
            }
            _ => i += 1,
        }
    }

    let source_code = match code {
        Some(c) => c,
        None if !stdin.is_empty() => String::from_utf8_lossy(stdin).into_owned(),
        None => return CmdOutput::err(1, "usage: js -e <code> | js <file.js>"),
    };

    let stdout_buf = Rc::new(RefCell::new(String::new()));
    let stderr_buf = Rc::new(RefCell::new(String::new()));
    let cwd = Rc::new(state.cwd.clone());

    let mut ctx = Context::default();

    // console.{log, error}
    let out_log = stdout_buf.clone();
    let log_fn = unsafe {
        NativeFunction::from_closure(move |_this, args, ctx| {
            let mut parts = Vec::with_capacity(args.len());
            for a in args {
                parts.push(a.to_string(ctx)?.to_std_string_escaped());
            }
            let mut b = out_log.borrow_mut();
            b.push_str(&parts.join(" "));
            b.push('\n');
            Ok(JsValue::undefined())
        })
    };

    let err_log = stderr_buf.clone();
    let err_fn = unsafe {
        NativeFunction::from_closure(move |_this, args, ctx| {
            let mut parts = Vec::with_capacity(args.len());
            for a in args {
                parts.push(a.to_string(ctx)?.to_std_string_escaped());
            }
            let mut b = err_log.borrow_mut();
            b.push_str(&parts.join(" "));
            b.push('\n');
            Ok(JsValue::undefined())
        })
    };

    let console_obj = ObjectInitializer::new(&mut ctx)
        .function(log_fn, js_string!("log"), 0)
        .function(err_fn, js_string!("error"), 0)
        .build();
    let _ = ctx.register_global_property(js_string!("console"), console_obj, Attribute::all());

    // fs.{readFileSync, writeFileSync, readdirSync, existsSync, mkdirSync}
    let cwd_r = cwd.clone();
    let read_fn = unsafe {
        NativeFunction::from_closure(move |_this, args, ctx| {
            let raw = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let path = vfs::normalize_path(&cwd_r, &raw);
            match vfs::read_file_string(&path) {
                Ok(s) => Ok(JsValue::from(js_string!(s))),
                Err(e) => Err(JsError::from_opaque(JsValue::from(js_string!(e)))),
            }
        })
    };

    let cwd_w = cwd.clone();
    let write_fn = unsafe {
        NativeFunction::from_closure(move |_this, args, ctx| {
            let raw = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let content = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let path = vfs::normalize_path(&cwd_w, &raw);
            match vfs::write_file(&path, content.as_bytes(), false) {
                Ok(()) => Ok(JsValue::undefined()),
                Err(e) => Err(JsError::from_opaque(JsValue::from(js_string!(e)))),
            }
        })
    };

    let cwd_l = cwd.clone();
    let list_fn = unsafe {
        NativeFunction::from_closure(move |_this, args, ctx| {
            let raw = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let path = vfs::normalize_path(&cwd_l, &raw);
            match vfs::list_dir(&path) {
                Ok(entries) => {
                    let arr = boa_engine::object::builtins::JsArray::new(ctx);
                    for e in entries {
                        let _ = arr.push(JsValue::from(js_string!(e.name)), ctx);
                    }
                    Ok(arr.into())
                }
                Err(e) => Err(JsError::from_opaque(JsValue::from(js_string!(e)))),
            }
        })
    };

    let cwd_e = cwd.clone();
    let exists_fn = unsafe {
        NativeFunction::from_closure(move |_this, args, ctx| {
            let raw = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let path = vfs::normalize_path(&cwd_e, &raw);
            Ok(JsValue::from(vfs::stat(&path).is_ok()))
        })
    };

    let cwd_m = cwd.clone();
    let mkdir_fn = unsafe {
        NativeFunction::from_closure(move |_this, args, ctx| {
            let raw = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let path = vfs::normalize_path(&cwd_m, &raw);
            match vfs::mkdir(&path, true) {
                Ok(()) => Ok(JsValue::undefined()),
                Err(e) => Err(JsError::from_opaque(JsValue::from(js_string!(e)))),
            }
        })
    };

    let fs_obj = ObjectInitializer::new(&mut ctx)
        .function(read_fn, js_string!("readFileSync"), 1)
        .function(write_fn, js_string!("writeFileSync"), 2)
        .function(list_fn, js_string!("readdirSync"), 1)
        .function(exists_fn, js_string!("existsSync"), 1)
        .function(mkdir_fn, js_string!("mkdirSync"), 1)
        .build();
    let _ = ctx.register_global_property(js_string!("fs"), fs_obj, Attribute::all());

    // process.{cwd, argv}
    let cwd_p = cwd.clone();
    let cwd_fn = unsafe {
        NativeFunction::from_closure(move |_this, _args, _ctx| {
            Ok(JsValue::from(js_string!(cwd_p.as_str())))
        })
    };
    let argv_arr = boa_engine::object::builtins::JsArray::new(&mut ctx);
    for a in &script_args {
        let _ = argv_arr.push(JsValue::from(js_string!(a.as_str())), &mut ctx);
    }
    let process_obj = ObjectInitializer::new(&mut ctx)
        .function(cwd_fn, js_string!("cwd"), 0)
        .property(js_string!("argv"), argv_arr, Attribute::all())
        .build();
    let _ = ctx.register_global_property(js_string!("process"), process_obj, Attribute::all());

    match ctx.eval(Source::from_bytes(&source_code)) {
        Ok(val) => {
            let mut out = stdout_buf.borrow().clone();
            if out.is_empty() && !val.is_undefined() {
                if let Ok(s) = val.to_string(&mut ctx) {
                    out.push_str(&s.to_std_string_escaped());
                    out.push('\n');
                }
            }
            CmdOutput {
                stdout: out.into_bytes(),
                stderr: stderr_buf.borrow().clone().into_bytes(),
                exit_code: 0,
            }
        }
        Err(err) => {
            let mut err_out = stderr_buf.borrow().clone();
            err_out.push_str(&format!("Uncaught {err}\n"));
            CmdOutput {
                stdout: stdout_buf.borrow().clone().into_bytes(),
                stderr: err_out.into_bytes(),
                exit_code: 1,
            }
        }
    }
}
