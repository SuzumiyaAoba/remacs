//! Operations exported in emacs_env. Each ordinary operation preserves an
//! existing nonlocal exit and reports new Lisp failures through the environment.

use super::abi::{Entry, Environment, Finalizer, Handle};
use super::{Call, ForeignData, ModuleFunction, UserPointer};
use crate::lisp::{Flow, Interp, Value, builtins, sym};
use libc::{c_char, c_int, c_void, timespec};
use num_bigint::{BigInt, Sign};
use num_traits::{ToPrimitive, Zero};
use std::cell::RefCell;
use std::ffi::CStr;
use std::ptr;
use std::rc::Rc;

type Env = *mut Environment;
const NO_HANDLE: Handle = ptr::null_mut();

// The caller is a native module using the environment passed to its active
// invocation. No borrow of the handle maps is held across a Lisp call.
unsafe fn state<'a>(env: Env) -> &'a Call {
    super::assertions::check_environment(env);
    unsafe { &*(*env).private }
}

fn catch_lisp(
    i: &mut Interp,
    action: impl FnOnce(&mut Interp) -> crate::lisp::EvalResult,
) -> crate::lisp::EvalResult {
    // Native callers can inspect and clear an exit before handlers farther
    // out on the Lisp stack get to see it. Lisp frames inside action take
    // precedence over this catch-all.
    i.case_handlers
        .push(crate::lisp::error::CaseHandler::single(Value::t()));
    i.module_catch_depth += 1;
    let result = action(i);
    let result = i.offer_flow(result);
    i.module_catch_depth -= 1;
    i.case_handlers.pop();
    if result.is_err() {
        i.finish_quit_unwind();
    }
    result
}

unsafe fn operation<T>(
    env: Env,
    fallback: T,
    body: impl FnOnce(&Call, &mut Interp) -> Result<T, Flow>,
) -> T {
    let call = unsafe { state(env) };
    if call.pending.borrow().is_some() {
        return fallback;
    }
    let i = unsafe { &mut *call.interp };
    match body(call, i) {
        Ok(value) => value,
        Err(flow) => {
            let pending = if matches!(&flow, Flow::Signal(signal) if !signal.offered) {
                // Errors from a primitive conversion also run the ordinary
                // signal hook inside the native environment.
                catch_lisp(i, |_| Err(flow)).err()
            } else {
                Some(flow)
            };
            *call.pending.borrow_mut() = pending;
            fallback
        }
    }
}

unsafe fn object(env: Env, body: impl FnOnce(&Call, &mut Interp) -> Result<Value, Flow>) -> Handle {
    unsafe {
        operation(env, NO_HANDLE, |call, i| {
            body(call, i).map(|value| call.local(value))
        })
    }
}

pub(super) unsafe extern "C-unwind" fn make_global_ref(env: Env, arg: Handle) -> Handle {
    unsafe {
        operation(env, NO_HANDLE, |call, i| {
            let value = call.value(i, arg)?;
            call.handles.global.borrow_mut().acquire(i, value)
        })
    }
}

pub(super) unsafe extern "C-unwind" fn free_global_ref(env: Env, arg: Handle) {
    unsafe {
        operation(env, (), |call, i| {
            if super::assertions::enabled() {
                super::assertions::check_value(&call.handles, arg as usize);
            }
            if !arg.is_null() && !call.handles.global.borrow_mut().release(arg as usize) {
                if super::assertions::enabled() {
                    super::assertions::missing_global(&call.handles);
                }
                return Err(i.error("Invalid module global reference"));
            }
            Ok(())
        })
    }
}

pub(super) unsafe extern "C-unwind" fn non_local_exit_check(env: Env) -> c_int {
    match &*unsafe { state(env) }.pending.borrow() {
        None => 0,
        Some(Flow::Throw(..)) => 2,
        Some(_) => 1,
    }
}

pub(super) unsafe extern "C-unwind" fn non_local_exit_clear(env: Env) {
    let mut pending = unsafe { state(env) }.pending.borrow_mut();
    if !matches!(*pending, Some(Flow::Exit(_))) {
        *pending = None;
    }
}

pub(super) unsafe extern "C-unwind" fn non_local_exit_get(
    env: Env,
    symbol: *mut Handle,
    data: *mut Handle,
) -> c_int {
    let call = unsafe { state(env) };
    let (kind, sym, val) = match &*call.pending.borrow() {
        None => return 0,
        Some(Flow::Signal(signal)) => (1, signal.symbol(), signal.data()),
        Some(Flow::Throw(tag, val)) => (2, tag.clone(), val.clone()),
        Some(Flow::Quit) => (1, Value::Sym(sym::QUIT), Value::Nil),
        Some(Flow::Exit(_)) => (1, Value::Sym(sym::ERROR), Value::Nil),
    };
    unsafe {
        symbol.write(call.local(sym));
        data.write(call.local(val));
    }
    kind
}

pub(super) unsafe extern "C-unwind" fn non_local_exit_signal(
    env: Env,
    symbol: Handle,
    data: Handle,
) {
    unsafe { set_exit(env, symbol, data, Flow::signal) }
}

pub(super) unsafe extern "C-unwind" fn non_local_exit_throw(env: Env, tag: Handle, value: Handle) {
    unsafe { set_exit(env, tag, value, Flow::Throw) }
}

unsafe fn set_exit(env: Env, a: Handle, b: Handle, make: fn(Value, Value) -> Flow) {
    let call = unsafe { state(env) };
    if call.pending.borrow().is_none() {
        let i = unsafe { &mut *call.interp };
        let flow = match (call.value(i, a), call.value(i, b)) {
            (Ok(a), Ok(b)) => make(a, b),
            (Err(flow), _) | (_, Err(flow)) => flow,
        };
        *call.pending.borrow_mut() = Some(flow);
    }
}

fn string(i: &mut Interp, text: crate::lisp::text::EmacsText, multibyte: bool) -> Value {
    let reference = Value::string_ref_with_kind(text, multibyte);
    if multibyte {
        i.mark_multibyte(&reference);
    } else {
        i.mark_unibyte(&reference);
    }
    Value::Str(reference)
}

fn utf8(i: &mut Interp, bytes: &[u8]) -> Result<Value, Flow> {
    // GNU accepts surrogate code points here and rejects byte8 and
    // extended Mule codes. Preserve the logical characters directly.
    let text = crate::lisp::text::EmacsText::from_internal_bytes(bytes, true)
        .ok()
        .filter(|text| text.chars().all(|ch| ch.code() <= 0x10ffff))
        .ok_or_else(|| {
            let invalid = string(i, crate::lisp::value::multibyte_string_bytes(bytes), true);
            i.wrong_type_mut("utf-8-string-p", &invalid)
        })?;
    Ok(string(i, text, true))
}

pub(super) unsafe extern "C-unwind" fn make_function(
    env: Env,
    min: isize,
    max: isize,
    entry: Entry,
    doc: *const c_char,
    data: *mut c_void,
) -> Handle {
    unsafe {
        object(env, |_, i| {
            if min < 0
                || min as i128 > crate::lisp::value::FIXNUM_MAX
                || max != -2 && (max < min || max as i128 > crate::lisp::value::FIXNUM_MAX)
            {
                let symbol = i.q("invalid-arity");
                return Err(i.signal_data(
                    symbol,
                    vec![Value::integer(min as i128), Value::integer(max as i128)],
                ));
            }
            let documentation = if doc.is_null() {
                Value::Nil
            } else {
                utf8(i, CStr::from_ptr(doc).to_bytes())?
            };
            let function = Value::ModuleFunction(Rc::new(ModuleFunction {
                entry,
                min,
                max,
                documentation,
                interactive: RefCell::new(Value::Nil),
                data: ForeignData::new(i, data, None),
            }));
            crate::lisp::memory::allocated(&function);
            Ok(function)
        })
    }
}

pub(super) unsafe extern "C-unwind" fn funcall(
    env: Env,
    function: Handle,
    n: isize,
    args: *mut Handle,
) -> Handle {
    unsafe {
        object(env, |call, i| {
            let function = call.value(i, function)?;
            let n = usize::try_from(n)
                .ok()
                .filter(|&n| n <= isize::MAX as usize / size_of::<Handle>())
                .ok_or_else(|| {
                    let condition = i.q("overflow-error");
                    i.signal_data(condition, vec![])
                })?;
            let mut values = Vec::new();
            if n != 0 {
                if args.is_null() {
                    return Err(i.error("Missing module arguments"));
                }
                values
                    .try_reserve(n)
                    .map_err(|_| i.error("Cannot allocate module arguments"))?;
                for &handle in std::slice::from_raw_parts(args, n) {
                    values.push(call.value(i, handle)?);
                }
            }
            catch_lisp(i, |i| i.apply(&function, values))
        })
    }
}

pub(super) unsafe extern "C-unwind" fn intern(env: Env, name: *const c_char) -> Handle {
    unsafe {
        object(env, |_, i| {
            // GNU intern_1 uses the current obarray and the literal bytes
            // of the C name. Lisp reader shorthands do not apply here.
            let obarray = builtins::data::resolve_obarray(i, None)?;
            let text = crate::lisp::text::EmacsText::from_internal_bytes(
                CStr::from_ptr(name).to_bytes(),
                false,
            )
            .unwrap();
            let name = Value::string_ref_with_kind(text, false);
            i.mark_unibyte(&name);
            let id = builtins::data::intern_in_obarray(i, &name, &obarray)?;
            Ok(i.sym(id))
        })
    }
}

pub(super) unsafe extern "C-unwind" fn type_of(env: Env, value: Handle) -> Handle {
    unsafe {
        object(env, |call, i| {
            let value = call.value(i, value)?;
            builtins::data::f_type_of(i, vec![value].into())
        })
    }
}

pub(super) unsafe extern "C-unwind" fn is_not_nil(env: Env, arg: Handle) -> bool {
    unsafe { operation(env, false, |call, i| Ok(call.value(i, arg)?.truthy())) }
}

pub(super) unsafe extern "C-unwind" fn eq(env: Env, a: Handle, b: Handle) -> bool {
    unsafe {
        operation(env, false, |call, i| {
            let a = call.value(i, a)?;
            let b = call.value(i, b)?;
            Ok(builtins::eq_values_with_interp(i, &a, &b))
        })
    }
}

pub(super) unsafe extern "C-unwind" fn extract_integer(env: Env, arg: Handle) -> i64 {
    unsafe {
        operation(env, 0, |call, i| {
            let value = call.value(i, arg)?;
            let integer = value
                .as_bigint()
                .ok_or_else(|| i.wrong_type_mut("integerp", &value))?;
            integer.to_i64().ok_or_else(|| {
                let symbol = i.q("overflow-error");
                i.signal_data(symbol, vec![value])
            })
        })
    }
}

pub(super) unsafe extern "C-unwind" fn make_integer(env: Env, n: i64) -> Handle {
    unsafe { object(env, |_, _| Ok(Value::integer(n.into()))) }
}

pub(super) unsafe extern "C-unwind" fn extract_float(env: Env, arg: Handle) -> f64 {
    unsafe {
        operation(env, 0.0, |call, i| match call.value(i, arg)? {
            Value::Float(n) => Ok(*n),
            value => Err(i.wrong_type_mut("floatp", &value)),
        })
    }
}

pub(super) unsafe extern "C-unwind" fn make_float(env: Env, n: f64) -> Handle {
    unsafe { object(env, |_, _| Ok(Value::float(n))) }
}

fn short_buffer(i: &mut Interp, actual: isize, required: isize) -> Flow {
    let condition = i.q("memory-buffer-too-small");
    i.signal_data(
        condition,
        vec![
            Value::integer(actual as i128),
            Value::integer(required as i128),
        ],
    )
}

pub(super) unsafe extern "C-unwind" fn copy_string_contents(
    env: Env,
    arg: Handle,
    buffer: *mut c_char,
    length: *mut isize,
) -> bool {
    unsafe {
        operation(env, false, |call, i| {
            let value = call.value(i, arg)?;
            let string = builtins::want_string(i, &value)?;
            let multi = builtins::strfn::string_multibyte_p(i, &value);
            if multi && string.chars().any(|ch| ch.code() > 0x10ffff) {
                return Err(i.wrong_type_mut("unicode-string-p", &value));
            }
            let mut bytes = string
                .to_internal_bytes(multi)
                .map_err(|_| i.wrong_type_mut("unicode-string-p", &value))?;
            bytes.push(0);
            let required = bytes.len() as isize;
            if !buffer.is_null() {
                let actual = length.read();
                if actual < required {
                    length.write(required);
                    return Err(short_buffer(i, actual, required));
                }
                ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.cast(), bytes.len());
            }
            length.write(required);
            Ok(true)
        })
    }
}

unsafe fn bytes<'a>(i: &mut Interp, data: *const c_char, length: isize) -> Result<&'a [u8], Flow> {
    let n = usize::try_from(length).map_err(|_| {
        let symbol = i.q("overflow-error");
        i.signal_data(symbol, vec![])
    })?;
    if n == 0 {
        return Ok(&[]);
    }
    Ok(unsafe { std::slice::from_raw_parts(data.cast(), n) })
}

pub(super) unsafe extern "C-unwind" fn make_string(
    env: Env,
    data: *const c_char,
    n: isize,
) -> Handle {
    unsafe {
        object(env, |_, i| {
            let data = bytes(i, data, n)?;
            utf8(i, data)
        })
    }
}

pub(super) unsafe extern "C-unwind" fn make_unibyte_string(
    env: Env,
    data: *const c_char,
    n: isize,
) -> Handle {
    unsafe {
        object(env, |_, i| {
            let text = crate::lisp::text::EmacsText::from_internal_bytes(bytes(i, data, n)?, false)
                .unwrap();
            Ok(string(i, text, false))
        })
    }
}

pub(super) unsafe extern "C-unwind" fn make_user_ptr(
    env: Env,
    finalizer: Option<Finalizer>,
    data: *mut c_void,
) -> Handle {
    unsafe {
        object(env, |_, i| {
            let value = Value::UserPtr(Rc::new(UserPointer(ForeignData::new(i, data, finalizer))));
            crate::lisp::memory::allocated(&value);
            Ok(value)
        })
    }
}

fn user_ptr(call: &Call, i: &mut Interp, handle: Handle) -> Result<Rc<UserPointer>, Flow> {
    match call.value(i, handle)? {
        Value::UserPtr(p) => Ok(p),
        other => Err(i.wrong_type_mut("user-ptrp", &other)),
    }
}

fn module_fn(call: &Call, i: &mut Interp, handle: Handle) -> Result<Rc<ModuleFunction>, Flow> {
    match call.value(i, handle)? {
        Value::ModuleFunction(f) => Ok(f),
        other => Err(i.wrong_type_mut("module-function-p", &other)),
    }
}

pub(super) unsafe extern "C-unwind" fn get_user_ptr(env: Env, arg: Handle) -> *mut c_void {
    unsafe {
        operation(env, ptr::null_mut(), |c, i| {
            Ok(user_ptr(c, i, arg)?.0.data.get())
        })
    }
}

pub(super) unsafe extern "C-unwind" fn set_user_ptr(env: Env, arg: Handle, data: *mut c_void) {
    unsafe { operation(env, (), |c, i| Ok(user_ptr(c, i, arg)?.0.data.set(data))) }
}

pub(super) unsafe extern "C-unwind" fn get_user_finalizer(
    env: Env,
    arg: Handle,
) -> Option<Finalizer> {
    unsafe { operation(env, None, |c, i| Ok(user_ptr(c, i, arg)?.0.finalizer.get())) }
}

pub(super) unsafe extern "C-unwind" fn set_user_finalizer(
    env: Env,
    arg: Handle,
    f: Option<Finalizer>,
) {
    unsafe { operation(env, (), |c, i| Ok(user_ptr(c, i, arg)?.0.finalizer.set(f))) }
}

pub(super) unsafe extern "C-unwind" fn get_function_finalizer(
    env: Env,
    arg: Handle,
) -> Option<Finalizer> {
    unsafe {
        operation(env, None, |c, i| {
            Ok(module_fn(c, i, arg)?.data.finalizer.get())
        })
    }
}

pub(super) unsafe extern "C-unwind" fn set_function_finalizer(
    env: Env,
    arg: Handle,
    f: Option<Finalizer>,
) {
    unsafe {
        operation(env, (), |c, i| {
            Ok(module_fn(c, i, arg)?.data.finalizer.set(f))
        })
    }
}

pub(super) unsafe extern "C-unwind" fn make_interactive(env: Env, arg: Handle, spec: Handle) {
    unsafe {
        operation(env, (), |call, i| {
            let function = module_fn(call, i, arg)?;
            let spec = call.value(i, spec)?;
            let mut form = vec![Value::Sym(i.q("interactive"))];
            if !spec.is_nil() {
                form.push(spec);
            }
            *function.interactive.borrow_mut() = Value::list(form);
            Ok(())
        })
    }
}

fn vector(call: &Call, i: &mut Interp, arg: Handle) -> Result<crate::lisp::value::VecRef, Flow> {
    match call.value(i, arg)? {
        Value::Vec(v) if !i.is_overlay(&Value::Vec(v.clone())) => Ok(v),
        other => Err(i.wrong_type_mut("vectorp", &other)),
    }
}

fn index(
    i: &mut Interp,
    vector: &crate::lisp::value::VecRef,
    len: usize,
    at: isize,
) -> Result<usize, Flow> {
    if at < 0 || at as usize >= len {
        return Err(i.signal_data(
            sym::ARGS_OUT_OF_RANGE,
            vec![Value::Vec(vector.clone()), Value::integer(at as i128)],
        ));
    }
    Ok(at as usize)
}

pub(super) unsafe extern "C-unwind" fn vec_get(env: Env, arg: Handle, at: isize) -> Handle {
    unsafe {
        object(env, |call, i| {
            let v = vector(call, i, arg)?;
            let items = v
                .try_borrow()
                .map_err(|_| i.error("Cannot inspect a mutably borrowed vector"))?;
            let index = index(i, &v, items.len(), at)?;
            Ok(items[index].clone())
        })
    }
}

pub(super) unsafe extern "C-unwind" fn vec_set(env: Env, arg: Handle, at: isize, value: Handle) {
    unsafe {
        operation(env, (), |call, i| {
            let v = vector(call, i, arg)?;
            let mut items = v
                .try_borrow_mut()
                .map_err(|_| i.error("Cannot modify a borrowed vector"))?;
            let index = index(i, &v, items.len(), at)?;
            items[index] = call.value(i, value)?;
            Ok(())
        })
    }
}

pub(super) unsafe extern "C-unwind" fn vec_size(env: Env, arg: Handle) -> isize {
    unsafe {
        operation(env, 0, |call, i| {
            let v = vector(call, i, arg)?;
            let items = v
                .try_borrow()
                .map_err(|_| i.error("Cannot inspect a mutably borrowed vector"))?;
            Ok(items.len() as isize)
        })
    }
}

pub(super) unsafe extern "C-unwind" fn should_quit(env: Env) -> bool {
    unsafe {
        operation(env, false, |_, i| {
            if i.quit_request
                .as_ref()
                .is_some_and(|request| request.take_for_eval())
            {
                i.quit_flag = true;
            }
            i.synchronize_quit_request();
            let flag = i.q("quit-flag");
            let inhibited = i.q("inhibit-quit");
            Ok(i.symbol_value(flag).truthy() && i.symbol_value(inhibited).is_nil())
        })
    }
}

pub(super) unsafe extern "C-unwind" fn process_input(env: Env) -> c_int {
    unsafe {
        operation(env, 1, |_, i| {
            catch_lisp(i, |i| i.maybe_quit().map(|_| Value::Nil))?;
            Ok(0)
        })
    }
}

pub(super) unsafe extern "C-unwind" fn extract_time(env: Env, arg: Handle) -> timespec {
    unsafe {
        operation(
            env,
            timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            |c, i| {
                let value = c.value(i, arg)?;
                let ns = builtins::misc::lisp_time_to_ns(i, &value)?;
                Ok(timespec {
                    tv_sec: ns
                        .div_euclid(1_000_000_000)
                        .try_into()
                        .map_err(|_| i.error("Specified time is not representable"))?,
                    tv_nsec: ns.rem_euclid(1_000_000_000) as _,
                })
            },
        )
    }
}

pub(super) unsafe extern "C-unwind" fn make_time(env: Env, value: timespec) -> Handle {
    unsafe {
        object(env, |_, i| {
            Ok(builtins::misc::ns_to_lisp_time_i(
                i,
                i128::from(value.tv_sec) * 1_000_000_000 + i128::from(value.tv_nsec),
            ))
        })
    }
}

pub(super) unsafe extern "C-unwind" fn extract_big_integer(
    env: Env,
    arg: Handle,
    sign: *mut c_int,
    count: *mut isize,
    magnitude: *mut usize,
) -> bool {
    unsafe {
        operation(env, false, |call, i| {
            let value = call.value(i, arg)?;
            let integer = value
                .as_bigint()
                .ok_or_else(|| i.wrong_type_mut("integerp", &value))?;
            let direction = match integer.sign() {
                Sign::Minus => -1,
                Sign::NoSign => 0,
                Sign::Plus => 1,
            };
            if !sign.is_null() {
                sign.write(direction);
            }
            if integer.is_zero() || count.is_null() {
                return Ok(true);
            }
            let bytes = integer.magnitude().to_bytes_le();
            let required = bytes.len().div_ceil(size_of::<usize>()) as isize;
            if magnitude.is_null() {
                count.write(required);
            } else {
                let actual = count.read();
                if actual < required {
                    count.write(required);
                    return Err(short_buffer(i, actual, required));
                }
                for (n, chunk) in bytes.chunks(size_of::<usize>()).enumerate() {
                    let mut limb = [0; size_of::<usize>()];
                    limb[..chunk.len()].copy_from_slice(chunk);
                    magnitude.add(n).write(usize::from_le_bytes(limb));
                }
            }
            Ok(true)
        })
    }
}

pub(super) unsafe extern "C-unwind" fn make_big_integer(
    env: Env,
    sign: c_int,
    count: isize,
    magnitude: *const usize,
) -> Handle {
    unsafe {
        object(env, |_, i| {
            if sign == 0 {
                return Ok(Value::Int(0));
            }
            let count = usize::try_from(count)
                .ok()
                .filter(|&n| n <= isize::MAX as usize / size_of::<usize>())
                .ok_or_else(|| i.error("Invalid module integer limb count"))?;
            let mut bytes = Vec::new();
            if count > 0 {
                if magnitude.is_null() {
                    return Err(i.error("Missing module integer magnitude"));
                }
                for limb in std::slice::from_raw_parts(magnitude, count) {
                    bytes.extend_from_slice(&limb.to_le_bytes());
                }
            }
            Ok(Value::from_bigint(BigInt::from_bytes_le(
                if sign < 0 { Sign::Minus } else { Sign::Plus },
                &bytes,
            )))
        })
    }
}

pub(super) unsafe extern "C-unwind" fn open_channel(env: Env, arg: Handle) -> c_int {
    unsafe {
        operation(env, -1, |call, i| {
            let value = call.value(i, arg)?;
            let Value::Process(process) = &value else {
                return Err(i.wrong_type_mut("processp", &value));
            };
            let process = process
                .try_borrow()
                .map_err(|_| i.error("Cannot inspect a mutably borrowed process"))?;
            if process.kind != "pipe" {
                return Err(i.wrong_type_mut("pipe-process-p", &value));
            }
            let fd = match &process.io {
                crate::lisp::process::ProcIo::Pipe { child_wfd, .. } => *child_wfd,
                _ => -1,
            };
            let copy = libc::dup(fd);
            if copy >= 0 {
                Ok(copy)
            } else {
                let error = std::io::Error::last_os_error();
                let symbol = i.q("file-error");
                Err(i.signal_data(
                    symbol,
                    vec![
                        Value::string("Cannot duplicate file descriptor"),
                        Value::string(crate::editor::file_error_string(&error)),
                    ],
                ))
            }
        })
    }
}
