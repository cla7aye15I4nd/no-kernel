use crate::builtins::{CmdOutput, ExecState};
use crate::vfs;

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

    #[cfg(feature = "quickjs")]
    {
        run_quickjs(&source_code, &script_args, &state.cwd)
    }
    #[cfg(all(not(feature = "quickjs"), feature = "boa"))]
    {
        run_boa(&source_code, &script_args, &state.cwd)
    }
}

#[cfg(feature = "quickjs")]
fn qjs_val_to_str<'js>(ctx: &rquickjs::Ctx<'js>, v: rquickjs::Value<'js>) -> String {
    if let Some(s) = v.as_string() {
        return s.to_string().unwrap_or_default();
    }
    if v.is_undefined() {
        return "undefined".to_string();
    }
    if v.is_null() {
        return "null".to_string();
    }
    if let Ok(Some(json)) = ctx.json_stringify(v.clone()) {
        if let Ok(s) = json.to_string() {
            return s;
        }
    }
    v.get::<rquickjs::Coerced<String>>()
        .map(|c| c.0)
        .unwrap_or_else(|_| "[object]".to_string())
}

#[cfg(feature = "quickjs")]
fn run_quickjs(source_code: &str, script_args: &[String], cwd_str: &str) -> CmdOutput {
    use rquickjs::function::Rest;
    use rquickjs::{Array, CatchResultExt, Context, Ctx, Function, Object, Runtime, Value};
    use std::cell::RefCell;
    use std::rc::Rc;

    let runtime = match Runtime::new() {
        Ok(rt) => rt,
        Err(e) => return CmdOutput::err(1, format!("js: failed to init QuickJS: {e}")),
    };
    let context = match Context::full(&runtime) {
        Ok(ctx) => ctx,
        Err(e) => return CmdOutput::err(1, format!("js: failed to create context: {e}")),
    };

    let stdout_buf = Rc::new(RefCell::new(String::new()));
    let stderr_buf = Rc::new(RefCell::new(String::new()));
    let cwd = Rc::new(cwd_str.to_string());

    let mut exit_code = 0i32;

    context.with(|ctx: Ctx<'_>| {
        let globals = ctx.globals();

        // console.{log, error}
        let console_obj = Object::new(ctx.clone()).unwrap();
        let out_log = stdout_buf.clone();
        let log_fn = Function::new(
            ctx.clone(),
            move |args: Rest<rquickjs::Coerced<String>>| {
                let parts: Vec<String> = args.0.into_iter().map(|c| c.0).collect();
                let mut b = out_log.borrow_mut();
                b.push_str(&parts.join(" "));
                b.push('\n');
            },
        )
        .unwrap();
        let err_log = stderr_buf.clone();
        let err_fn = Function::new(
            ctx.clone(),
            move |args: Rest<rquickjs::Coerced<String>>| {
                let parts: Vec<String> = args.0.into_iter().map(|c| c.0).collect();
                let mut b = err_log.borrow_mut();
                b.push_str(&parts.join(" "));
                b.push('\n');
            },
        )
        .unwrap();
        let _ = console_obj.set("log", log_fn);
        let _ = console_obj.set("error", err_fn);
        let _ = globals.set("console", console_obj);

        // fs.{readFileSync, writeFileSync, readdirSync, existsSync, mkdirSync}
        let fs_obj = Object::new(ctx.clone()).unwrap();

        let cwd_r = cwd.clone();
        let read_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, raw: String| -> rquickjs::Result<String> {
                let path = vfs::normalize_path(&cwd_r, &raw);
                vfs::read_file_string(&path)
                    .map_err(|e| rquickjs::Exception::throw_message(&ctx, &e))
            },
        )
        .unwrap();

        let cwd_w = cwd.clone();
        let write_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, raw: String, content: String| -> rquickjs::Result<()> {
                let path = vfs::normalize_path(&cwd_w, &raw);
                vfs::write_file(&path, content.as_bytes(), false)
                    .map_err(|e| rquickjs::Exception::throw_message(&ctx, &e))
            },
        )
        .unwrap();

        let cwd_l = cwd.clone();
        let list_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, raw: String| -> rquickjs::Result<Vec<String>> {
                let path = vfs::normalize_path(&cwd_l, &raw);
                let entries = vfs::list_dir(&path)
                    .map_err(|e| rquickjs::Exception::throw_message(&ctx, &e))?;
                Ok(entries.into_iter().map(|e| e.name).collect())
            },
        )
        .unwrap();

        let cwd_e = cwd.clone();
        let exists_fn = Function::new(ctx.clone(), move |raw: String| -> bool {
            let path = vfs::normalize_path(&cwd_e, &raw);
            vfs::stat(&path).is_ok()
        })
        .unwrap();

        let cwd_m = cwd.clone();
        let mkdir_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, raw: String| -> rquickjs::Result<()> {
                let path = vfs::normalize_path(&cwd_m, &raw);
                vfs::mkdir(&path, true)
                    .map_err(|e| rquickjs::Exception::throw_message(&ctx, &e))
            },
        )
        .unwrap();

        let _ = fs_obj.set("readFileSync", read_fn);
        let _ = fs_obj.set("writeFileSync", write_fn);
        let _ = fs_obj.set("readdirSync", list_fn);
        let _ = fs_obj.set("existsSync", exists_fn);
        let _ = fs_obj.set("mkdirSync", mkdir_fn);
        let _ = globals.set("fs", fs_obj);

        // process.{cwd, argv}
        let process_obj = Object::new(ctx.clone()).unwrap();
        let cwd_p = cwd.clone();
        let cwd_fn =
            Function::new(ctx.clone(), move || -> String { cwd_p.as_str().to_string() }).unwrap();
        let argv_arr = Array::new(ctx.clone()).unwrap();
        for (idx, a) in script_args.iter().enumerate() {
            let _ = argv_arr.set(idx, a.as_str());
        }
        let _ = process_obj.set("cwd", cwd_fn);
        let _ = process_obj.set("argv", argv_arr);
        let _ = globals.set("process", process_obj);

        match ctx.eval::<Value, _>(source_code).catch(&ctx) {
            Ok(val) => {
                if stdout_buf.borrow().is_empty() && !val.is_undefined() {
                    let s = qjs_val_to_str(&ctx, val);
                    let mut b = stdout_buf.borrow_mut();
                    b.push_str(&s);
                    b.push('\n');
                }
            }
            Err(err) => {
                exit_code = 1;
                let mut b = stderr_buf.borrow_mut();
                b.push_str(&format!("Uncaught {err}\n"));
            }
        }
    });

    let stdout = stdout_buf.borrow().clone().into_bytes();
    let stderr = stderr_buf.borrow().clone().into_bytes();
    CmdOutput {
        stdout,
        stderr,
        exit_code,
    }
}

#[cfg(all(not(feature = "quickjs"), feature = "boa"))]
fn run_boa(source_code: &str, script_args: &[String], cwd_str: &str) -> CmdOutput {
    use boa_engine::object::ObjectInitializer;
    use boa_engine::property::Attribute;
    use boa_engine::{js_string, Context, JsArgs, JsError, JsValue, NativeFunction, Source};
    use std::cell::RefCell;
    use std::rc::Rc;

    let stdout_buf = Rc::new(RefCell::new(String::new()));
    let stderr_buf = Rc::new(RefCell::new(String::new()));
    let cwd = Rc::new(cwd_str.to_string());

    let mut ctx = Context::default();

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

    let cwd_p = cwd.clone();
    let cwd_fn = unsafe {
        NativeFunction::from_closure(move |_this, _args, _ctx| {
            Ok(JsValue::from(js_string!(cwd_p.as_str())))
        })
    };
    let argv_arr = boa_engine::object::builtins::JsArray::new(&mut ctx);
    for a in script_args {
        let _ = argv_arr.push(JsValue::from(js_string!(a.as_str())), &mut ctx);
    }
    let process_obj = ObjectInitializer::new(&mut ctx)
        .function(cwd_fn, js_string!("cwd"), 0)
        .property(js_string!("argv"), argv_arr, Attribute::all())
        .build();
    let _ = ctx.register_global_property(js_string!("process"), process_obj, Attribute::all());

    match ctx.eval(Source::from_bytes(source_code)) {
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
