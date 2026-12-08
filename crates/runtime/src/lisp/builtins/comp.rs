//! Native compilation (comp.c / comp.el workalike).
//!
//! Remacs compiles Emacs Lisp to C source and drives the system C
//! compiler (`cc`) to produce real machine code in `.eln' shared
//! objects — our own analogue of GNU's libgccjit pipeline.  The
//! generated code calls back into the interpreter through a small
//! opaque-handle API; generic Lisp operations remain runtime calls,
//! just like the generic paths in GNU's generated code.
//!
//! Pipeline: `native-compile' → `emit_unit' (Lambda → C) → `run_cc'
//! (.eln) → `native-elisp-load' → dlopen → `remacs_eln_init' →
//! `defsubr' per function.
//!
//! Forms that need real unwind semantics (catch/throw,
//! condition-case, unwind-protect, save-*-excursion) or closures over
//! captured environments compile as a trampoline re-evaluating a
//! `(make-interpreted-closure ...)' reconstructed from the original
//! definition — a real native subr wrapper with intact semantics.

#![allow(unsafe_op_in_unsafe_fn)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::io::Write;
use std::rc::Rc;
use std::sync::Mutex;

mod cache;
mod deferred;
mod frontend;
mod limple;
use cache::{cached_eln_filename, eln_rel_filename};
pub(crate) use cache::{cached_eln_for_load, effective_eln_filename};
pub(crate) use deferred::{maybe_defer_native_compilation, run_deferred_compilations};

use super::S;
use crate::lisp::value::{Arity, HashTest, LispHash, OptParam, Subr, Value};
use crate::lisp::{EvalResult, Flow, Interp, SymId, sym};

// ---------------------------------------------------------------------------
// em_obj handle space shared with generated code
// ---------------------------------------------------------------------------

/// Opaque object reference across the FFI boundary: index+1 into
/// `OBJTAB` (0 is the error sentinel `EM_INVALID`).
type EmObj = u64;
type EmEnv = usize;
type EmEntry = unsafe extern "C-unwind" fn(*const EmApi, EmEnv, *const EmObj, i64) -> EmObj;

const EM_INVALID: EmObj = 0;
/// Remacs native units are ABI-versioned independently of GNU's libgccjit
/// hash, and all path helpers must use this same directory component.
pub(crate) const NATIVE_COMP_VERSION_DIR: &str = concat!("31.1-remacs-v4-", env!("REMACS_TARGET"));

thread_local! {
    static OBJTAB: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
    static PENDING: RefCell<Option<Flow>> = const { RefCell::new(None) };
    static ACTIVE_NATIVE: Cell<Option<usize>> = const { Cell::new(None) };
    static NATIVES: RefCell<NativeRegistry> = RefCell::new(NativeRegistry::default());
    static UNITS: RefCell<Vec<Unit>> = RefCell::new(Vec::new());
    static CTXT: RefCell<Option<String>> = RefCell::new(None);
}

/// Call-local handles belong to a Lisp stack: truncate(mark) in one native
/// call must never discard another, suspended call's handles.
#[derive(Default)]
pub(crate) struct ThreadState {
    objects: Vec<Value>,
    pending: Option<Flow>,
    active: Option<usize>,
    context: Option<String>,
}

pub(crate) fn take_thread_state() -> ThreadState {
    ThreadState {
        objects: OBJTAB.with(|v| std::mem::take(&mut *v.borrow_mut())),
        pending: PENDING.with(|v| v.borrow_mut().take()),
        active: ACTIVE_NATIVE.replace(None),
        context: CTXT.with(|v| v.borrow_mut().take()),
    }
}

pub(crate) fn restore_thread_state(state: ThreadState) {
    OBJTAB.with(|v| *v.borrow_mut() = state.objects);
    PENDING.with(|v| *v.borrow_mut() = state.pending);
    ACTIVE_NATIVE.set(state.active);
    CTXT.with(|v| *v.borrow_mut() = state.context);
}

fn reg(v: Value) -> EmObj {
    OBJTAB.with(|t| {
        let mut t = t.borrow_mut();
        t.push(v);
        t.len() as EmObj
    })
}

fn obj(h: EmObj) -> Value {
    if h == EM_INVALID {
        // A failed inner api call leaked its sentinel into an outer
        // call argument — treat as nil rather than panic so the
        // original PENDING error can surface.
        return Value::Nil;
    }
    OBJTAB.with(|t| t.borrow()[(h - 1) as usize].clone())
}

// ---------------------------------------------------------------------------
// Host API table — every callback runs inside a live Interp
// ---------------------------------------------------------------------------

unsafe fn host(e: EmEnv) -> &'static mut Interp {
    &mut *(e as *mut Interp)
}

unsafe fn outcome(e: EmEnv, r: Result<Value, Flow>) -> EmObj {
    let r = host(e).offer_flow(r);
    match r {
        Ok(v) => reg(v),
        Err(flow) => {
            // Keep non-local exits in Rust until the C frame has returned.
            PENDING.with(|p| *p.borrow_mut() = Some(flow));
            EM_INVALID
        }
    }
}

#[repr(C)]
struct EmApi {
    mk_nil: unsafe extern "C-unwind" fn(EmEnv) -> EmObj,
    mk_t: unsafe extern "C-unwind" fn(EmEnv) -> EmObj,
    mk_int: unsafe extern "C-unwind" fn(EmEnv, i64) -> EmObj,
    mk_float: unsafe extern "C-unwind" fn(EmEnv, f64) -> EmObj,
    mk_str: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize) -> EmObj,
    intern: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize) -> EmObj,
    /// Parse a printed literal (`read-from-string').
    read: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize) -> EmObj,
    /// Truth test (non-nil → 1).
    truthy: unsafe extern "C-unwind" fn(EmEnv, EmObj) -> i64,
    /// `funcall' a function object or symbol.
    call: unsafe extern "C-unwind" fn(EmEnv, EmObj, *const EmObj, i64) -> EmObj,
    /// `eval' a form.
    eval: unsafe extern "C-unwind" fn(EmEnv, EmObj) -> EmObj,
    /// Call a lambda/subr object with argv (fallback path).
    call_lambda: unsafe extern "C-unwind" fn(EmEnv, EmObj, *const EmObj, i64) -> EmObj,
    /// `set' a (dynamic/global) variable symbol.
    sym_set: unsafe extern "C-unwind" fn(EmEnv, EmObj, EmObj) -> EmObj,
    /// Record a non-local exit; always returns EM_INVALID.
    signal: unsafe extern "C-unwind" fn(EmEnv, EmObj, EmObj) -> EmObj,
    car: unsafe extern "C-unwind" fn(EmEnv, EmObj) -> EmObj,
    cdr: unsafe extern "C-unwind" fn(EmEnv, EmObj) -> EmObj,
    cons: unsafe extern "C-unwind" fn(EmEnv, EmObj, EmObj) -> EmObj,
    listn: unsafe extern "C-unwind" fn(EmEnv, *const EmObj, i64) -> EmObj,
    /// Registration entry used by generated init code.
    defsubr: unsafe extern "C-unwind" fn(*const EmApi, EmEnv, i64, *const c_void) -> i64,
    /// Read a function constant once, retaining its Value rather than a
    /// temporary OBJTAB handle. Appended to preserve the old unit ABI.
    read_constant: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize) -> EmObj,
    string_constant: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize) -> EmObj,
    float_constant: unsafe extern "C-unwind" fn(EmEnv, f64) -> EmObj,
    /// Preserve the source string's byte-kind flags; appended for old units.
    string_constant_kind: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize, i64) -> EmObj,
    binding_mark: unsafe extern "C-unwind" fn(EmEnv) -> usize,
    bind: unsafe extern "C-unwind" fn(EmEnv, EmObj, EmObj) -> EmObj,
    unbind: unsafe extern "C-unwind" fn(EmEnv, usize) -> EmObj,
    sym_value: unsafe extern "C-unwind" fn(EmEnv, EmObj) -> EmObj,
    /// Appended for symbol-name representation fidelity without shifting old ABI fields.
    intern_kind: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize, i64) -> EmObj,
    eval_bytecode: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize) -> EmObj,
    call_builtin: unsafe extern "C-unwind" fn(EmEnv, *const c_char, usize, *const EmObj, i64) -> EmObj,
}

unsafe extern "C-unwind" fn api_nil(_e: EmEnv) -> EmObj {
    reg(Value::Nil)
}
unsafe extern "C-unwind" fn api_t(_e: EmEnv) -> EmObj {
    reg(Value::t())
}
unsafe extern "C-unwind" fn api_int(_e: EmEnv, n: i64) -> EmObj {
    reg(Value::integer(n as i128))
}
unsafe extern "C-unwind" fn api_float(_e: EmEnv, f: f64) -> EmObj {
    reg(Value::float(f))
}
unsafe extern "C-unwind" fn api_str(_e: EmEnv, p: *const c_char, n: usize) -> EmObj {
    let b = unsafe { std::slice::from_raw_parts(p as *const u8, n) };
    reg(Value::string(String::from_utf8_lossy(b)))
}
unsafe extern "C-unwind" fn api_intern(e: EmEnv, p: *const c_char, n: usize) -> EmObj {
    api_intern_kind(e, p, n, 0)
}
unsafe extern "C-unwind" fn api_intern_kind(
    e: EmEnv,
    p: *const c_char,
    n: usize,
    kind: i64,
) -> EmObj {
    let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, n) };
    let i = host(e);
    let text = match crate::lisp::text::EmacsText::from_internal_bytes(bytes, true) {
        Ok(text) => text,
        Err(_) => return outcome(e, Err(i.error("Invalid native symbol name encoding"))),
    };
    let key = if kind & 1 != 0 {
        crate::lisp::obarray::InternKey::from_text_kind(&text, false)
    } else if kind & 2 != 0 {
        crate::lisp::obarray::InternKey::from_text_kind(&text, true)
    } else {
        crate::lisp::obarray::InternKey::from_text(&text)
    };
    let existing = i.obarray.lookup_key(&key).is_some();
    let symbol = i.obarray.intern_with_key(&text, key);
    if !existing && kind != 0 {
        let reference = Value::string_ref(&text);
        if kind & 1 != 0 {
            i.mark_unibyte(&reference);
        }
        if kind & 2 != 0 {
            i.mark_multibyte(&reference);
        }
        i.obarray.symbol_mut(symbol).name_string = Some(reference);
    }
    reg(i.sym(symbol))
}
unsafe extern "C-unwind" fn api_read(e: EmEnv, p: *const c_char, n: usize) -> EmObj {
    let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, n) };
    let result = read_native_text(host(e), bytes, true);
    outcome(e, result)
}

unsafe extern "C-unwind" fn api_eval_bytecode(e: EmEnv, p: *const c_char, n: usize) -> EmObj {
    let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, n) };
    let result = crate::lisp::load::eval_native_bytecode(host(e), bytes);
    outcome(e, result)
}

fn read_native_text(i: &mut Interp, bytes: &[u8], poll_quit: bool) -> EvalResult {
    let text = crate::lisp::text::EmacsText::from_internal_bytes(bytes, true)
        .map_err(|_| i.error("Invalid native Lisp constant encoding"))?;
    if poll_quit {
        i.read_from_string(&text, 0).map(|(value, _)| value)
    } else {
        crate::lisp::reader::Reader::read_native_constant(i, &text)
    }
}
#[derive(Hash, PartialEq, Eq)]
enum ConstantKey {
    Read(usize, usize),
    String(usize, usize),
    StringKind(usize, usize, i64),
    Float(u64),
}

fn native_constant(key: ConstantKey, create: impl FnOnce() -> EmObj) -> EmObj {
    let Some(native) = ACTIVE_NATIVE.get() else {
        return create();
    };
    // Static literals can share addresses, so distinguish read syntax from
    // raw string bytes. Retain Values, never call-local OBJTAB handles.
    if let Some(value) = NATIVES.with(|m| m.borrow().entries[native].constants.get(&key).cloned()) {
        return reg(value);
    }
    let handle = create();
    if handle != EM_INVALID {
        let value = obj(handle);
        NATIVES.with(|m| m.borrow_mut().entries[native].constants.insert(key, value));
    }
    handle
}

unsafe extern "C-unwind" fn api_read_constant(e: EmEnv, p: *const c_char, n: usize) -> EmObj {
    native_constant(ConstantKey::Read(p as usize, n), || {
        let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, n) };
        let result = read_native_text(host(e), bytes, false);
        outcome(e, result)
    })
}
unsafe extern "C-unwind" fn api_string_constant(e: EmEnv, p: *const c_char, n: usize) -> EmObj {
    native_constant(ConstantKey::String(p as usize, n), || api_str(e, p, n))
}
unsafe extern "C-unwind" fn api_string_constant_kind(
    e: EmEnv,
    p: *const c_char,
    n: usize,
    kind: i64,
) -> EmObj {
    native_constant(ConstantKey::StringKind(p as usize, n, kind), || {
        let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, n) };
        let text = match crate::lisp::text::EmacsText::from_internal_bytes(bytes, true) {
            Ok(text) => text,
            Err(_) => {
                let i = host(e);
                return outcome(e, Err(i.error("Invalid native string constant encoding")));
            }
        };
        let handle = reg(Value::string_with_kind(text, kind & 2 != 0));
        if let Value::Str(string) = obj(handle) {
            let i = host(e);
            if kind & 1 != 0 {
                i.mark_unibyte(&string);
            }
            if kind & 2 != 0 {
                i.mark_multibyte(&string);
            }
        }
        handle
    })
}
unsafe extern "C-unwind" fn api_float_constant(e: EmEnv, f: f64) -> EmObj {
    native_constant(ConstantKey::Float(f.to_bits()), || api_float(e, f))
}
unsafe extern "C-unwind" fn api_truthy(_e: EmEnv, h: EmObj) -> i64 {
    (!obj(h).is_nil()) as i64
}
unsafe extern "C-unwind" fn api_call(e: EmEnv, f: EmObj, argv: *const EmObj, argc: i64) -> EmObj {
    let i = host(e);
    // `call' takes already-evaluated values → `apply', not
    // `call_function' (which evals each arg as a form).
    let args: Vec<Value> = (0..argc as usize)
        .map(|k| obj(unsafe { *argv.add(k) }))
        .collect();
    let f = obj(f);
    outcome(e, i.apply(&f, args))
}
unsafe extern "C-unwind" fn api_call_builtin(
    e: EmEnv,
    name: *const c_char,
    len: usize,
    argv: *const EmObj,
    argc: i64,
) -> EmObj {
    let i = host(e);
    let name = unsafe { std::slice::from_raw_parts(name.cast::<u8>(), len) };
    let Ok(name) = std::str::from_utf8(name) else {
        return outcome(e, Err(i.error("Invalid native primitive name encoding")));
    };
    let Ok(argc) = usize::try_from(argc) else {
        return outcome(e, Err(i.error("Invalid native primitive argument count")));
    };
    let args: Vec<_> = (0..argc).map(|index| obj(unsafe { *argv.add(index) })).collect();
    outcome(e, super::call_native_builtin(i, name, args))
}
unsafe extern "C-unwind" fn api_eval(e: EmEnv, form: EmObj) -> EmObj {
    let i = host(e);
    let form = obj(form);
    outcome(e, i.eval(&form))
}
unsafe extern "C-unwind" fn api_sym_set(e: EmEnv, s: EmObj, v: EmObj) -> EmObj {
    let i = host(e);
    let (s, v) = (obj(s), obj(v));
    match s {
        Value::Sym(id) => {
            let v2 = v.clone();
            outcome(e, i.set_symbol(id, v).map(|()| v2))
        }
        other => outcome(e, Err(i.wrong_type_mut("symbolp", &other))),
    }
}
unsafe extern "C-unwind" fn api_binding_mark(e: EmEnv) -> usize {
    host(e).specbind_depth()
}
unsafe extern "C-unwind" fn api_bind(e: EmEnv, symbol: EmObj, value: EmObj) -> EmObj {
    let i = host(e);
    let symbol = obj(symbol);
    let result = match i.sym_id(&symbol) {
        Some(id) => i.specbind(id, obj(value)).map(|_| Value::Nil),
        None => Err(i.wrong_type_mut("symbolp", &symbol)),
    };
    outcome(e, result)
}
unsafe extern "C-unwind" fn api_unbind(e: EmEnv, depth: usize) -> EmObj {
    let result = host(e).unbind_to(depth).map(|_| Value::Nil);
    outcome(e, result)
}
unsafe extern "C-unwind" fn api_sym_value(e: EmEnv, symbol: EmObj) -> EmObj {
    let i = host(e);
    let name = i.q("symbol-value");
    let symbol = obj(symbol);
    let original = super::data::SUBRS
        .iter()
        .find(|subr| subr.name == "symbol-value")
        .unwrap();
    let result = if i.native_trampolines.contains("symbol-value") {
        // GNU's subr trampoline still observes a replacement function cell.
        i.apply(&Value::Sym(name), vec![symbol])
    } else {
        (original.func)(i, vec![symbol].into())
    };
    outcome(e, result)
}
unsafe extern "C-unwind" fn api_signal(e: EmEnv, s: EmObj, d: EmObj) -> EmObj {
    let result = super::evalfn::f_signal(host(e), vec![obj(s), obj(d)].into());
    outcome(e, result)
}
unsafe extern "C-unwind" fn api_car(e: EmEnv, h: EmObj) -> EmObj {
    let v = obj(h);
    match &v {
        Value::Cons(c) => reg(c.borrow().car.clone()),
        Value::Nil => reg(Value::Nil),
        _ => {
            let i = host(e);
            outcome(e, Err(i.wrong_type_mut("consp", &v)))
        }
    }
}
unsafe extern "C-unwind" fn api_cdr(e: EmEnv, h: EmObj) -> EmObj {
    let v = obj(h);
    match &v {
        Value::Cons(c) => reg(c.borrow().cdr.clone()),
        Value::Nil => reg(Value::Nil),
        _ => {
            let i = host(e);
            outcome(e, Err(i.wrong_type_mut("consp", &v)))
        }
    }
}
unsafe extern "C-unwind" fn api_cons(_e: EmEnv, a: EmObj, d: EmObj) -> EmObj {
    reg(Value::cons(obj(a), obj(d)))
}
unsafe extern "C-unwind" fn api_listn(_e: EmEnv, argv: *const EmObj, n: i64) -> EmObj {
    let items: Vec<Value> = (0..n.max(0) as usize)
        .map(|k| obj(unsafe { *argv.add(k) }))
        .collect();
    reg(Value::list(items))
}
unsafe extern "C-unwind" fn api_defsubr(
    _api: *const EmApi,
    e: EmEnv,
    unit: i64,
    desc: *const c_void,
) -> i64 {
    let d = unsafe { &*(desc as *const EmFnDesc) };
    let i = host(e);
    let name_bytes = unsafe { std::slice::from_raw_parts(d.name as *const u8, d.name_len) };
    let name = match crate::lisp::text::EmacsText::from_internal_bytes(name_bytes, true) {
        Ok(name) => name,
        Err(_) => {
            PENDING.with(|pending| {
                *pending.borrow_mut() = Some(i.error("Invalid native function name encoding"))
            });
            return 1;
        }
    };
    let late = usize::try_from(unit).ok().is_some_and(|index| {
        UNITS.with(|units| units.borrow().get(index).is_some_and(|unit| unit.late))
    });
    if late {
        if !d.sexp.is_null() && d.sexp_len > 0 {
            return 0;
        }
        let eligible = late_definition_matches(i, &name).and_then(|matches| {
            if !matches {
                remove_late_definition(i, &name)?;
            }
            Ok(matches)
        });
        match eligible {
            Ok(true) => {}
            Ok(false) => return 0,
            Err(flow) => {
                PENDING.with(|pending| *pending.borrow_mut() = Some(flow));
                return 1;
            }
        }
    }
    let doc = if d.doc.is_null() {
        crate::lisp::text::EmacsText::default()
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(d.doc as *const u8, d.doc_len) };
        match crate::lisp::text::EmacsText::from_internal_bytes(bytes, true) {
            Ok(text) => text,
            Err(_) => {
                PENDING.with(|pending| {
                    *pending.borrow_mut() = Some(i.error("Invalid native documentation encoding"))
                });
                return 1;
            }
        }
    };
    // `defmacro': evaluate the recorded `(defmacro …)' form — a
    // macro's meaning is its expander, not a callable subr.
    if !d.sexp.is_null() && d.sexp_len > 0 {
        return match unsafe { read_native_descriptor(i, d.sexp, d.sexp_len) } {
            Ok(form) => match i.eval(&form) {
                Ok(_) => 0,
                Err(Flow::Signal(signal)) => {
                    if std::env::var_os("REMACS_ELN_DBG").is_some() {
                        eprintln!(
                            "ELN defsubr sexp eval failed for {}: {} {}",
                            name,
                            i.prin1_to_string(&signal.symbol()),
                            i.prin1_to_string(&signal.data())
                        );
                    }
                    PENDING.with(|p| *p.borrow_mut() = Some(Flow::Signal(signal)));
                    1
                }
                Err(flow) => {
                    PENDING.with(|p| *p.borrow_mut() = Some(flow));
                    1
                }
            },
            Err(_) => {
                if std::env::var_os("REMACS_ELN_DBG").is_some() {
                    eprintln!("ELN defsubr sexp READ failed for {}", name);
                }
                1
            }
        };
    }
    let metadata =
        unsafe { read_native_descriptor(i, d.arglist, d.arglist_len) }.and_then(|arglist| {
            unsafe { read_native_descriptor(i, d.iform, d.iform_len) }.map(|iform| (arglist, iform))
        });
    let (arglist, iform) = match metadata {
        Ok(metadata) => metadata,
        Err(flow) => {
            PENDING.with(|pending| *pending.borrow_mut() = Some(flow));
            return 1;
        }
    };
    let function = allocate_native_subr(
        unit,
        &name,
        d.min,
        d.max,
        d.entry,
        &doc,
        (arglist, iform),
    );
    let result = define_native_subr(i, &name, function).and_then(|_| {
        if late {
            remove_late_definition(i, &name)?;
        }
        Ok(())
    });
    match result {
        Ok(()) => 0,
        Err(flow) => {
            PENDING.with(|pending| *pending.borrow_mut() = Some(flow));
            1
        }
    }
}

fn late_definition_matches(
    i: &mut Interp,
    name: &crate::lisp::text::EmacsStr,
) -> Result<bool, Flow> {
    use crate::lisp::builtins::hashfn::gethash_entry;

    let symbol = i.intern(name);
    let key = i.sym(symbol);
    let pending = i.q("comp-deferred-pending-h");
    let table = i.symbol_value(pending);
    let expected = gethash_entry(i, &key, &table)?.unwrap_or(Value::Nil);
    let current = match i.symbol_function(symbol) {
        Value::Sym(sym::UNBOUND) => Value::Nil,
        value => value,
    };
    Ok(crate::lisp::builtins::call_canonical_builtin(i, "equal", vec![current, expected])?.truthy())
}

fn remove_late_definition(i: &mut Interp, name: &crate::lisp::text::EmacsStr) -> Result<(), Flow> {
    let symbol = i.intern(name);
    let key = i.sym(symbol);
    let pending = i.q("comp-deferred-pending-h");
    let table = i.symbol_value(pending);
    crate::lisp::builtins::hashfn::f_remhash(i, vec![key, table].into()).map(|_| ())
}

unsafe fn read_native_descriptor(
    i: &mut Interp,
    pointer: *const c_char,
    length: usize,
) -> Result<Value, Flow> {
    if pointer.is_null() || length == 0 {
        return Ok(Value::Nil);
    }
    let bytes = unsafe { std::slice::from_raw_parts(pointer as *const u8, length) };
    let text = crate::lisp::text::EmacsText::from_internal_bytes(bytes, true)
        .map_err(|_| i.error("Invalid native descriptor text encoding"))?;
    i.read_from_string(&text, 0).map(|(value, _)| value)
}

static API: EmApi = EmApi {
    mk_nil: api_nil,
    mk_t: api_t,
    mk_int: api_int,
    mk_float: api_float,
    mk_str: api_str,
    intern: api_intern,
    read: api_read,
    truthy: api_truthy,
    call: api_call,
    eval: api_eval,
    call_lambda: api_call,
    sym_set: api_sym_set,
    signal: api_signal,
    car: api_car,
    cdr: api_cdr,
    cons: api_cons,
    listn: api_listn,
    defsubr: api_defsubr,
    read_constant: api_read_constant,
    string_constant: api_string_constant,
    float_constant: api_float_constant,
    string_constant_kind: api_string_constant_kind,
    binding_mark: api_binding_mark,
    bind: api_bind,
    unbind: api_unbind,
    sym_value: api_sym_value,
    intern_kind: api_intern_kind,
    eval_bytecode: api_eval_bytecode,
    call_builtin: api_call_builtin,
};

/// Mirrors the generated descriptor (repr(C), must match codegen).
#[repr(C)]
struct EmFnDesc {
    name: *const c_char,
    name_len: usize,
    min: u32,
    /// 0xFFFF_FFFF means MANY (`&rest` present).
    max: u32,
    entry: EmEntry,
    doc: *const c_char,
    doc_len: usize,
    arglist: *const c_char,
    arglist_len: usize,
    iform: *const c_char,
    iform_len: usize,
    /// For `is_macro' functions: a `(defmacro …)' form to evaluate
    /// instead of installing a subr (macros expand at read time of
    /// the caller — they can't be trampolined through apply).
    sexp: *const c_char,
    sexp_len: usize,
}

// ---------------------------------------------------------------------------
// Native subr registration
// ---------------------------------------------------------------------------

#[derive(Default)]
struct NativeRegistry {
    entries: Vec<NativeMeta>,
    indices: rustc_hash::FxHashMap<*const Subr, usize>,
}

struct NativeMeta {
    name: crate::lisp::text::EmacsText,
    documentation: crate::lisp::text::EmacsText,
    subr: &'static Subr,
    entry: EmEntry,
    unit: i64,
    arglist: Value,
    iform: Value,
    constants: HashMap<ConstantKey, Value>,
}

pub(crate) fn invoke_native(i: &mut Interp, index: usize, a: crate::lisp::Argv) -> EvalResult {
    let entry = NATIVES.with(|n| n.borrow().entries[index].entry);
    let env = i as *mut Interp as EmEnv;
    let mark = OBJTAB.with(|t| t.borrow().len());
    let args: Vec<EmObj> = a.iter().map(|v| reg(v.clone())).collect();
    let previous_native = ACTIVE_NATIVE.replace(Some(index));
    let bindings = i.specbind_depth();
    let r = unsafe { entry(&API, env, args.as_ptr(), args.len() as i64) };
    ACTIVE_NATIVE.set(previous_native);
    // A pending signal always wins, including for previously compiled units
    // that may return a valid handle after a failed callback.
    let out = match PENDING.with(|p| p.borrow_mut().take()) {
        Some(flow) => Err(flow),
        None if r == EM_INVALID => Err(i.error("native function failed")),
        None => Ok(obj(r)),
    };
    let out = i.offer_flow(out);
    let out = i.unbind_to(bindings).and(out);
    // Handles registered during this call are disposable — the result
    // was cloned out; constant caches retain Values, never these handles.
    OBJTAB.with(|t| t.borrow_mut().truncate(mark));
    out
}

// ---------------------------------------------------------------------------
// Compilation units
// ---------------------------------------------------------------------------

struct Unit {
    path: crate::lisp::text::EmacsText,
    native_path: std::path::PathBuf,
    late: bool,
    /// Kept loaded for the life of the process (like GNU's units).
    _lib: libloading::Library,
}

type UnitInit = unsafe extern "C-unwind" fn(*const EmApi, EmEnv, i64) -> i32;

enum LoadError {
    Open(String),
    Lisp(Flow),
}

impl From<String> for LoadError {
    fn from(message: String) -> Self {
        Self::Open(message)
    }
}

/// dlopen can return an old mapping for a filename that was atomically
/// replaced. A sibling link gives the new inode a distinct name while
/// preserving the directory used to resolve relative library dependencies.
fn native_reload_link(path: &std::path::Path) -> Option<TemporaryNativeFile> {
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    loop {
        let link = path.with_file_name(format!(
            ".remacs-reload-{}-{}.eln",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        match std::fs::hard_link(path, &link) {
            Ok(()) => return Some(TemporaryNativeFile(link)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            // Read-only cache or a filesystem without hard links.
            Err(_) => return None,
        }
    }
}

/// dlopen an .eln and run its ordered top-level initialization.
fn load_eln<P: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    path: &P,
    late: bool,
) -> Result<(usize, bool), LoadError> {
    let path = path.with_text(|text| crate::editor::expand_file_name_str(i, text));
    let native = crate::editor::native_path(i, &path).map_err(LoadError::Lisp)?;
    let canonical = std::fs::canonicalize(&native).unwrap_or_else(|_| native.clone());
    let previously_loaded =
        UNITS.with(|units| units.borrow().iter().any(|unit| unit.native_path == canonical));
    let reload = previously_loaded.then(|| native_reload_link(&canonical)).flatten();
    let open_path = reload.as_ref().map_or(native.as_path(), |link| link.0.as_path());
    // libloading's error is the raw dlopen(3) message — GNU stores
    // exactly that string as the second datum of
    // `native-lisp-load-failed'.
    // GNU dynlib_load passes plain RTLD_LAZY (0x0001) — no RTLD_LOCAL —
    // and dlopen(3)'s error string (which embeds the flag bits) is what
    // `native-lisp-load-failed' reports, so match the flags exactly.
    let lib = unsafe {
        libloading::os::unix::Library::open(Some(open_path), libloading::os::unix::RTLD_LAZY)
            .map(libloading::Library::from)
    }
    .map_err(|e| e.to_string())?;
    let init: UnitInit = unsafe {
        if late {
            *lib.get(b"remacs_eln_init_late_v4\0")
                .or_else(|_| lib.get(b"remacs_eln_init_late\0"))
                .map_err(|_| "Native unit does not support late loading".to_string())?
        } else {
            *lib.get(b"remacs_eln_init_v4\0")
                .or_else(|_| lib.get(b"remacs_eln_init_v3\0"))
                .or_else(|_| lib.get(b"remacs_eln_init_v2\0"))
                .or_else(|_| lib.get(b"remacs_eln_init\0"))
                .map_err(|_| "Not a remacs .eln (missing remacs_eln_init)".to_string())?
        }
    };
    // New file units carry their source's binding mode. Old units and
    // single-function units keep their existing ABI and calling context.
    let lexical = unsafe {
        lib.get::<*const i32>(b"remacs_eln_lexical\0")
            .ok()
            .map(|flag| **flag != 0)
    };
    let bytecode_only = unsafe {
        lib.get::<*const i32>(b"remacs_eln_bytecode_only\0").is_ok()
    };
    ensure_native_type_hints(i).map_err(LoadError::Lisp)?;
    // Reserve the index before executing Lisp (which may load another unit).
    // Keep the library even if initialization signals: definitions preceding
    // the failing form remain callable and must not point into unloaded code.
    let idx = UNITS.with(|u| {
        let mut units = u.borrow_mut();
        let idx = units.len();
        units.push(Unit {
            path: path.to_string(),
            native_path: canonical,
            late,
            _lib: lib,
        });
        idx
    });
    let saved_lexenv = i.lexenv.clone();
    if let Some(lexical) = lexical {
        // The file controls binding semantics, not the caller-visible value
        // of lexical-binding (native-elisp-load does not bind that variable).
        i.lexenv = if lexical {
            crate::lisp::eval::lexenv_root()
        } else {
            None
        };
    }
    let handles = OBJTAB.with(|t| t.borrow().len());
    let env = i as *mut Interp as EmEnv;
    let rc = unsafe { init(&API, env, idx as i64) };
    let pending = PENDING.with(|p| p.borrow_mut().take());
    OBJTAB.with(|t| t.borrow_mut().truncate(handles));
    i.lexenv = saved_lexenv;
    if let Some(flow) = pending {
        return Err(LoadError::Lisp(flow));
    }
    if rc != 0 {
        return Err(LoadError::Open("remacs_eln_init failed".into()));
    }
    Ok((idx, bytecode_only))
}

fn ensure_native_type_hints(i: &mut Interp) -> Result<(), Flow> {
    let hints = ["comp-hint-fixnum", "comp-hint-cons"].map(|name| i.q(name));
    // Bytecode emitted during native compilation can retain type hints.
    // Their runtime definitions return the argument and need no compiler.
    for symbol in hints {
        if !i.fbound_p(symbol) {
            let argument = Value::Sym(i.q("x"));
            let parameters = Value::list(vec![argument.clone()]);
            let body = Value::list(vec![argument]);
            let identity = crate::lisp::builtins::misc::make_interpreted_closure(
                i,
                &parameters,
                &body,
                &Value::list(vec![Value::t()]),
                false,
                None,
            )?;
            i.fset(symbol, identity);
        }
    }
    Ok(())
}

fn unit_tag(i: &mut Interp) -> SymId {
    i.q("native-comp-unit")
}

fn unit_value(i: &mut Interp, idx: usize) -> Value {
    let tag = unit_tag(i);
    Value::vector(vec![Value::Sym(tag), Value::Int(idx as i128)])
}

fn unit_index(i: &mut Interp, v: &Value) -> Result<usize, Flow> {
    if let Value::Vec(rc) = v {
        let vv = rc.borrow();
        if vv.len() == 2 {
            if let (Value::Sym(s), Value::Int(k)) = (&vv[0], &vv[1]) {
                if *s == unit_tag(i) {
                    return Ok((*k).max(0) as usize);
                }
            }
        }
    }
    Err(i.wrong_type_mut("native-comp-unit", &v))
}

/// Recognize native functions by the identity of their Lisp subr object.
pub(crate) fn is_native(subr: &Subr) -> Option<usize> {
    NATIVES.with(|n| n.borrow().indices.get(&std::ptr::from_ref(subr)).copied())
}

pub(crate) fn native_name(subr: &'static Subr) -> Option<Vec<u8>> {
    let index = is_native(subr)?;
    NATIVES.with(|metadata| {
        metadata
            .borrow()
            .entries
            .get(index)
            .map(|entry| entry.name.to_internal_bytes(true).unwrap())
    })
}

fn native_function_in_unit(unit: usize) -> Option<Value> {
    NATIVES.with(|metadata| {
        metadata
            .borrow()
            .entries
            .iter()
            .rev()
            .find(|entry| entry.unit == unit as i64)
            .map(|entry| Value::Subr(entry.subr))
    })
}

/// Native documentation belongs to the function object.
pub(crate) fn native_documentation(subr: &'static Subr) -> Option<Value> {
    let index = is_native(subr)?;
    NATIVES.with(|metadata| {
        metadata.borrow().entries.get(index).map(|entry| {
            if entry.documentation.is_empty() {
                Value::Nil
            } else {
                Value::string(entry.documentation.clone())
            }
        })
    })
}

/// Interactive metadata is tied to the native subr object, including nil.
pub(crate) fn native_interactive_form(subr: &'static Subr) -> Option<Value> {
    let index = is_native(subr)?;
    NATIVES.with(|metadata| {
        metadata
            .borrow()
            .entries
            .get(index)
            .map(|entry| entry.iform.clone())
    })
}

fn allocate_native_subr<
    T: crate::lisp::text::TextSource + ?Sized,
    N: crate::lisp::text::TextSource + ?Sized,
>(
    unit: i64,
    name: &N,
    min: u32,
    max: u32,
    entry: EmEntry,
    doc: &T,
    (arglist, iform): (Value, Value),
) -> Value {
    let name = name.with_text(|text| text.to_owned());
    let documentation = doc.with_text(|text| text.to_owned());
    let arity = if max == u32::MAX {
        Arity::Many { min: min as u16 }
    } else {
        Arity::Range {
            min: min as u16,
            max: max as u16,
        }
    };
    let s: &'static Subr = Box::leak(Box::new(Subr {
        name: Box::leak(format!("{name}").into_boxed_str()),
        arity,
        func: native_requires_subr_identity,
        doc: "",
    }));
    NATIVES.with(|n| {
        let mut registry = n.borrow_mut();
        let index = registry.entries.len();
        registry.entries.push(NativeMeta {
            name,
            documentation,
            subr: s,
            entry,
            unit,
            constants: HashMap::new(),
            arglist,
            iform,
        });
        registry.indices.insert(std::ptr::from_ref(s), index);
    });
    Value::Subr(s)
}

fn native_requires_subr_identity(i: &mut Interp, _args: crate::lisp::Argv) -> EvalResult {
    Err(i.error("Native calls require their subr object"))
}

fn define_native_subr<N: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    name: &N,
    function: Value,
) -> EvalResult {
    let id = name.with_text(|name| i.intern(name));
    super::data::f_defalias(i, vec![Value::Sym(id), function.clone()].into())?;
    Ok(function)
}

// ---------------------------------------------------------------------------
// C codegen
// ---------------------------------------------------------------------------

const C_PRELUDE: &str = r#"
typedef unsigned long long em_obj;
typedef unsigned long em_env;
typedef em_obj (*em_entry)(const void *, em_env, const em_obj *, long);
struct em_fn_desc {
    const char *name; unsigned long name_len;
    unsigned int min, max; em_entry entry;
    const char *doc; unsigned long doc_len;
    const char *arglist; unsigned long arglist_len;
    const char *iform; unsigned long iform_len;
    const char *sexp; unsigned long sexp_len;
};
struct em_api {
    em_obj (*nil)(em_env);
    em_obj (*t)(em_env);
    em_obj (*mk_int)(em_env, long long);
    em_obj (*mk_float)(em_env, double);
    em_obj (*mk_str)(em_env, const char *, unsigned long);
    em_obj (*intern)(em_env, const char *, unsigned long);
    em_obj (*read)(em_env, const char *, unsigned long);
    long (*truthy)(em_env, em_obj);
    em_obj (*call)(em_env, em_obj, const em_obj *, long);
    em_obj (*eval)(em_env, em_obj);
    em_obj (*call_lambda)(em_env, em_obj, const em_obj *, long);
    em_obj (*sym_set)(em_env, em_obj, em_obj);
    em_obj (*signal)(em_env, em_obj, em_obj);
    em_obj (*car)(em_env, em_obj);
    em_obj (*cdr)(em_env, em_obj);
    em_obj (*cons)(em_env, em_obj, em_obj);
    em_obj (*listn)(em_env, const em_obj *, long);
    long (*defsubr)(const void *, em_env, long, const void *);
    em_obj (*read_constant)(em_env, const char *, unsigned long);
    em_obj (*string_constant)(em_env, const char *, unsigned long);
    em_obj (*float_constant)(em_env, double);
    em_obj (*string_constant_kind)(em_env, const char *, unsigned long, long);
    unsigned long (*binding_mark)(em_env);
    em_obj (*bind)(em_env, em_obj, em_obj);
    em_obj (*unbind)(em_env, unsigned long);
    em_obj (*sym_value)(em_env, em_obj);
    em_obj (*intern_kind)(em_env, const char *, unsigned long, long);
    em_obj (*eval_bytecode)(em_env, const char *, unsigned long);
    em_obj (*call_builtin)(em_env, const char *, unsigned long, const em_obj *, long);
};
typedef const struct em_api *A_t;
#define NIL (A->nil)(E)
#define TT (A->t)(E)
#define INT(n) (A->mk_int)(E,(long long)(n))
#define FLT(x) (A->float_constant)(E,(x))
#define TRUTH(h) (A->truthy)(E,(h))
/* Exit the native entry before any later Lisp form or enclosing operation.
   The pending signal stays in Rust; never unwind Rust frames through C. */
#define CHECK(expr) ({em_obj checked=(expr);if(!checked)return 0;checked;})
#define CALL(f,av,n) CHECK((A->call)(E,(f),(av),(n)))
#define CALL_BUILTIN(lit,av,n) CHECK((A->call_builtin)(E,(lit),sizeof(lit)-1,(av),(n)))
#define EVAL(form) CHECK((A->eval)(E,(form)))
#define SYMSET(s,v) CHECK((A->sym_set)(E,(s),(v)))
#define LISTN(av,n) (A->listn)(E,(av),(n))
#define RDC(lit) CHECK((A->read)(E,(lit),sizeof(lit)-1))
#define KDC(lit) CHECK((A->read_constant)(E,(lit),sizeof(lit)-1))
#define SDC(lit) (A->intern)(E,(lit),sizeof(lit)-1)
#define SYMVAL(s) CHECK((A->sym_value)(E,(s)))
#define BIND(s,v) CHECK((A->bind)(E,(s),(v)))
#define UNBIND(mark) CHECK((A->unbind)(E,(mark)))
"#;

/// Sanitize a Lisp symbol name to a C identifier.
fn c_name<N: crate::lisp::text::TextSource + ?Sized>(name: &N, k: usize) -> String {
    name.with_text(|name| {
        let mut s = String::new();
        for c in name.chars() {
            s.push(match c.unicode().unwrap_or('u') {
                '-' => '_',
                '*' => 'X',
                '/' => 'F',
                '+' => 'P',
                '<' => 'L',
                '>' => 'G',
                '=' => 'E',
                '?' => 'Q',
                '!' => 'B',
                c if c.is_ascii_alphanumeric() || c == '_' => c,
                _ => 'u',
            });
        }
        if s.is_empty() || s.as_bytes()[0].is_ascii_digit() {
            s.insert(0, 'F');
        }
        format!("F{k}_{s}")
    })
}

/// GNU escapes the UTF-8 octets of surrogate names as internal byte8 text.
fn native_name_bytes(name: &crate::lisp::text::EmacsText) -> Vec<u8> {
    let mut bytes = Vec::new();
    for character in name.chars() {
        if (0xd800..=0xdfff).contains(&character.code()) {
            let mut encoded = Vec::new();
            character.encode_internal(&mut encoded);
            for byte in encoded {
                crate::lisp::text::EmacsChar::new(0x3fff00 + byte as u32)
                    .unwrap()
                    .encode_internal(&mut bytes);
            }
        } else {
            character.encode_internal(&mut bytes);
        }
    }
    bytes
}

fn c_text(text: &crate::lisp::text::EmacsText) -> String {
    c_bytes(&text.to_internal_bytes(true).unwrap())
}

fn c_bytes(bytes: &[u8]) -> String {
    let mut o = String::from("\"");
    for &b in bytes {
        match b {
            b'"' => o.push_str("\\\""),
            b'\\' => o.push_str("\\\\"),
            b'\n' => o.push_str("\\n"),
            b'\t' => o.push_str("\\t"),
            0x20..=0x7e => o.push(b as char),
            _ => o.push_str(&format!("\\{:03o}", b)),
        }
    }
    o.push('"');
    o
}

struct Emitter<'a> {
    i: &'a mut Interp,
    /// Lexical variable → C name mapping stack.
    scopes: Vec<Vec<(SymId, Option<String>)>>,
    lexical: bool,
    serial: usize,
    /// Set when a form cannot be emitted directly.
    unsupported: bool,
    error: Option<Flow>,
}

fn native_symbol_expression(i: &Interp, symbol: SymId) -> String {
    let original = i.symbol_name_text(symbol);
    let (text, kind) = if original
        .chars()
        .any(|character| (0xd800..=0xdfff).contains(&character.code()))
    {
        // GNU's native symbol relocation exposes the same C spelling as subr names.
        let (text, multibyte) =
            crate::lisp::value::auto_string_bytes(&native_name_bytes(&original));
        (text, if multibyte { 2 } else { 1 })
    } else {
        let kind = i.obarray.symbol(symbol).name_string.as_ref().map_or(0, |name| {
            i64::from(i.is_unibyte_str(name)) | (i64::from(i.is_multibyte_str(name)) << 1)
        });
        (original, kind)
    };
    let bytes = text.to_internal_bytes(true).unwrap();
    format!(
        "CHECK((A->intern_kind)(E,{},{},{kind}))",
        c_bytes(&bytes),
        bytes.len()
    )
}

impl<'a> Emitter<'a> {
    fn symbol(&self, symbol: SymId) -> String {
        native_symbol_expression(self.i, symbol)
    }

    fn constant(&self, value: &Value) -> String {
        format!("KDC({})", c_text(&self.i.prin1_to_string(value)))
    }

    fn lookup(&self, id: SymId) -> Option<String> {
        self.scopes
            .iter()
            .rev()
            .flat_map(|s| s.iter().rev())
            .find(|(k, _)| *k == id)
            .and_then(|(_, n)| n.clone())
    }

    fn dynamic(&self, id: SymId) -> bool {
        !self.lexical || self.i.obarray.symbol(self.i.var_alias_target(id)).special
    }

    fn parameter_binding(&mut self, id: SymId, value: &str) -> String {
        // Lambda arguments are lexical in a lexical function, even when
        // their names also designate globally special variables.
        if !self.lexical {
            self.scopes.last_mut().unwrap().push((id, None));
            format!("BIND({},{value});", self.symbol(id))
        } else {
            self.scopes
                .last_mut()
                .unwrap()
                .push((id, Some(value.to_string())));
            String::new()
        }
    }

    /// Emit an expression evaluating to `em_obj'.
    fn form(&mut self, f: &Value) -> String {
        if self.error.is_some() {
            return "NIL".into();
        }
        match f {
            Value::Nil => "NIL".into(),
            Value::Int(n) => {
                if let Ok(x) = i64::try_from(*n) {
                    format!("INT({x})")
                } else {
                    self.constant(f)
                }
            }
            Value::Float(x) => format!("FLT({:?})", **x),
            Value::Str(s) => {
                // The same raw characters can denote unibyte bytes or
                // multibyte eight-bit characters. Carry the metadata too;
                // printing/reading instead would lose surrogate characters.
                let kind = i64::from(self.i.is_unibyte_str(s))
                    | (i64::from(self.i.is_multibyte_str(s)) << 1);
                let s = s.borrow();
                let bytes = s.to_internal_bytes(true).unwrap();
                format!(
                    "(A->string_constant_kind)(E,{},{},{kind})",
                    c_bytes(&bytes),
                    bytes.len()
                )
            }
            Value::Sym(id) => {
                if *id == sym::T {
                    return "TT".into();
                }
                if let Some(n) = self.lookup(*id) {
                    return n;
                }
                let name = self.i.symbol_name_text(*id);
                if name.starts_with(':') {
                    return self.symbol(*id);
                }
                // A free variable reads its current dynamic/buffer-local value,
                // not the symbol itself or the caller's lexical environment.
                // Like GNU native code, honor symbol-value's function cell.
                format!("SYMVAL({})", self.symbol(*id))
            }
            Value::Cons(c) => {
                let car = c.borrow().car.clone();
                self.cons_form(f, &car)
            }
            // Self-evaluating literals (vectors, records, …):
            // retain one read object across calls, just like quote constants.
            other => self.constant(other),
        }
    }

    fn args_of(&self, f: &Value) -> Vec<Value> {
        match f {
            Value::Cons(c) => c.borrow().cdr.list_to_vec().unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn cons_form(&mut self, whole: &Value, car: &Value) -> String {
        let head = match car {
            Value::Sym(id) => *id,
            _ => {
                // ((lambda ...) a ...) or a computed head: emit the
                // head as an expression and call it.
                let fexpr = self.form(car);
                return self.call_expr(&fexpr, whole);
            }
        };
        let name = self.i.symbol_name(head);
        match name.as_str() {
            "quote" => {
                let a = self.args_of(whole);
                self.constant(&a[0])
            }
            "if" => {
                let a = self.args_of(whole);
                let c = self.form(&a[0]);
                let th = a
                    .get(1)
                    .map(|v| self.form(v))
                    .unwrap_or_else(|| "NIL".into());
                let el = if a.len() > 2 {
                    self.seq(&a[2..])
                } else {
                    "NIL".into()
                };
                format!("(TRUTH({c})?{th}:{el})")
            }
            "progn" => self.seq(&self.args_of(whole)),
            "prog1" => {
                let a = self.args_of(whole);
                if a.is_empty() {
                    return "NIL".into();
                }
                let first = self.form(&a[0]);
                let rest = if a.len() > 1 {
                    self.seq(&a[1..])
                } else {
                    "NIL".into()
                };
                format!("({{em_obj r={first};(void)({rest});r;}})")
            }
            "let" | "let*" => self.let_form(whole, name == "let*"),
            "while" => {
                let a = self.args_of(whole);
                let c = self.form(&a[0]);
                let body = self.seq(&a[1..]);
                format!("({{while(TRUTH({c})){{(void)({body});}}NIL;}})")
            }
            "and" => {
                let a = self.args_of(whole);
                // Unique label per `and' — `goto' into a nested
                // statement expression is a hard error, and fixed
                // names collide when `and's nest.
                self.serial += 1;
                let lbl = format!("ae{}", self.serial);
                // The identity of conjunction is t, including zero operands.
                let mut out = String::from("({em_obj r=TT;");
                for x in &a {
                    let v = self.form(x);
                    out.push_str(&format!("r={v};if(!TRUTH(r))goto {lbl};"));
                }
                out.push_str(&format!("{lbl}:r;}})"));
                out
            }
            "or" => {
                let a = self.args_of(whole);
                self.serial += 1;
                let lbl = format!("oe{}", self.serial);
                let mut out = String::from("({em_obj r=NIL;");
                for x in &a {
                    let v = self.form(x);
                    out.push_str(&format!("r={v};if(TRUTH(r))goto {lbl};"));
                }
                out.push_str(&format!("{lbl}:r;}})"));
                out
            }
            "not" | "null" => {
                let a = self.args_of(whole);
                let v = self.form(&a[0]);
                format!("(TRUTH({v})?NIL:TT)")
            }
            "setq" => {
                let a = self.args_of(whole);
                let mut out = String::from("({em_obj r=NIL;");
                for pair in a.chunks(2) {
                    if pair.len() < 2 {
                        self.unsupported = true;
                        continue;
                    }
                    let v = self.form(&pair[1]);
                    match &pair[0] {
                        Value::Sym(id) => match self.lookup(*id) {
                            Some(cn) => out.push_str(&format!("r={cn}={v};")),
                            None => {
                                out.push_str(&format!("r=SYMSET({},{v});", self.symbol(*id)));
                            }
                        },
                        _ => self.unsupported = true,
                    }
                }
                out.push_str("r;})");
                out
            }
            "function" => {
                let a = self.args_of(whole);
                match a.first() {
                    Some(Value::Sym(id)) => self.symbol(*id),
                    _ => {
                        // C locals are not visible to interpreter eval.  Run
                        // the whole function through the closure fallback so
                        // nested lambdas capture its actual argument/local cells.
                        self.unsupported = true;
                        "NIL".into()
                    }
                }
            }
            // Non-local exits and excursion forms need real unwind
            // semantics — take the eval fallback for the whole fn.
            "catch"
            | "throw"
            | "condition-case"
            | "unwind-protect"
            | "save-excursion"
            | "save-restriction"
            | "save-current-buffer"
            | "save-match-data"
            | "save-window-excursion"
            | "track-mouse"
            | "save-selected-window"
            | "with-local-quit"
            | "defvar"
            | "defconst"
            | "interactive"
            | "declare"
            | "eval-when-compile"
            | "eval-and-compile" => {
                self.unsupported = true;
                "NIL".into()
            }
            _ => {
                // Macros and inline'd special forms: expand, then
                // re-emit the expansion.
                if self.is_macro(head) {
                    match self.expand_once(whole) {
                        Some(x) => return self.form(&x),
                        None => {
                            self.unsupported = true;
                            return "NIL".into();
                        }
                    }
                }
                let fexpr = self.symbol(head);
                self.call_expr(&fexpr, whole)
            }
        }
    }

    fn is_macro(&mut self, head: SymId) -> bool {
        match self.i.symbol_function(head) {
            Value::Lambda(l) => l.is_macro,
            Value::Cons(c) => {
                let b = c.borrow();
                matches!(&b.car, Value::Sym(m) if *m == sym::MACRO)
            }
            _ => false,
        }
    }

    fn expand_once(&mut self, whole: &Value) -> Option<Value> {
        let mid = self.i.q("macroexpand");
        let call = Value::list(vec![
            Value::Sym(mid),
            Value::list(vec![Value::Sym(sym::QUOTE), whole.clone()]),
        ]);
        self.i.eval(&call).ok()
    }

    fn call_expr(&mut self, fexpr: &str, whole: &Value) -> String {
        let argv = self.args_of(whole);
        if argv.is_empty() {
            return format!("CALL({fexpr},0,0)");
        }
        // C initializer elements need not be evaluated left-to-right. Keep
        // Lisp argument order explicit so a failure skips all later args.
        let mut parts = format!("({{em_obj fn={fexpr};em_obj av[{}];", argv.len());
        for (k, x) in argv.iter().enumerate() {
            let v = self.form(x);
            parts.push_str(&format!("av[{k}]={v};"));
        }
        parts.push_str(&format!("CALL(fn,av,{});}})", argv.len()));
        parts
    }

    /// `(e1 e2 …)` as one expression evaluating to the last value.
    fn seq(&mut self, forms: &[Value]) -> String {
        match forms.len() {
            0 => "NIL".into(),
            1 => self.form(&forms[0]),
            _ => {
                let mut s = String::from("({em_obj r;");
                for f in forms {
                    let v = self.form(f);
                    s.push_str(&format!("r={v};"));
                }
                s.push_str("r;})");
                s
            }
        }
    }

    fn let_form(&mut self, whole: &Value, star: bool) -> String {
        let a = self.args_of(whole);
        if a.is_empty() {
            return "NIL".into();
        }
        let Ok(binders) = a[0].list_to_vec() else {
            self.unsupported = true;
            return "NIL".into();
        };
        let optimize = self.i.q("byte-optimize");
        if self.i.symbol_value(optimize).truthy() {
            // cconv turns bare variable binders into one-element lists before
            // byte-optimize-letX sees them.  Keep the caller's form unchanged.
            let input = if binders.iter().any(|b| matches!(b, Value::Sym(_))) {
                let normalized = Value::list(
                    binders
                        .iter()
                        .map(|b| match b {
                            Value::Sym(_) => Value::list(vec![b.clone()]),
                            _ => b.clone(),
                        })
                        .collect(),
                );
                let head = Value::Sym(self.i.q(if star { "let*" } else { "let" }));
                Value::cons(head, Value::cons(normalized, Value::list(a[1..].to_vec())))
            } else {
                whole.clone()
            };
            let optimizer = Value::Sym(self.i.q("byte-optimize-letX"));
            match self.i.apply(&optimizer, vec![input.clone()]) {
                Ok(form) if !same_form(&form, &input) => return self.form(&form),
                Ok(_) => {}
                Err(flow) => {
                    self.error = Some(flow);
                    return "NIL".into();
                }
            }
        }
        let mut frame = Vec::new();
        let mut decls = String::new();
        let mut bindings = String::new();
        let block = self.serial;
        self.serial += 1;
        let mut has_dynamic = false;
        if star {
            self.scopes.push(Vec::new());
        }
        for b in &binders {
            let (id, init) = match b {
                Value::Sym(id) => (*id, Value::Nil),
                Value::Cons(_) => {
                    let v = b.list_to_vec().unwrap_or_default();
                    match v.first() {
                        Some(Value::Sym(id)) if v.len() <= 2 => {
                            (*id, v.get(1).cloned().unwrap_or(Value::Nil))
                        }
                        _ => {
                            self.unsupported = true;
                            continue;
                        }
                    }
                }
                _ => {
                    self.unsupported = true;
                    continue;
                }
            };
            if self.i.obarray.symbol(self.i.var_alias_target(id)).constant {
                self.unsupported = true;
                continue;
            }
            let dynamic = self.dynamic(id);
            has_dynamic |= dynamic;
            let cn = format!("v{}", self.serial);
            self.serial += 1;
            let iv = self.form(&init);
            decls.push_str(&format!("em_obj {cn}={iv};"));
            let binding = if dynamic {
                format!("BIND({},{cn});", self.symbol(id))
            } else {
                String::new()
            };
            // Compiled dynamic lets shadow a lexical argument of the same
            // name, unlike the interpreted evaluator's environment lookup.
            let entry = (id, (!dynamic).then_some(cn));
            if star {
                // The new binding is visible to later initializers and the
                // body, but its own initializer still sees the outer binding.
                decls.push_str(&binding);
                self.scopes.last_mut().unwrap().push(entry);
            } else {
                // `let': every init form sees the outer scope.
                bindings.push_str(&binding);
                frame.push(entry);
            }
        }
        if !star {
            self.scopes.push(frame);
        }
        let body = self.seq(&a[1..]);
        self.scopes.pop();
        if has_dynamic {
            format!(
                "({{unsigned long scope{block}=A->binding_mark(E);{decls}{bindings}\
                      em_obj result{block}={body};UNBIND(scope{block});result{block};}})"
            )
        } else {
            format!("({{{decls}{body};}})")
        }
    }
}

// ---------------------------------------------------------------------------
// Function emission
// ---------------------------------------------------------------------------

fn arglist_syms(i: &mut Interp, l: &crate::lisp::value::Lambda) -> Vec<Value> {
    let mut v: Vec<Value> = l.required.iter().map(|s| Value::Sym(*s)).collect();
    if !l.optional.is_empty() {
        v.push(Value::Sym(i.q("&optional")));
        for o in &l.optional {
            v.push(Value::Sym(o.sym));
        }
    }
    if let Some(r) = &l.rest {
        v.push(Value::Sym(i.q("&rest")));
        v.push(Value::Sym(*r));
    }
    v
}

/// Emit one function's entry + descriptor; Err when the function
/// cannot be represented at all (its caller decides the fallback).
fn emit_fn(
    i: &mut Interp,
    name: &crate::lisp::text::EmacsText,
    l: &Rc<crate::lisp::value::Lambda>,
    k: usize,
    force_fallback: bool,
    interactive: Option<&Value>,
) -> Result<(String, String), Flow> {
    let body_forms = l
        .body_value
        .as_ref()
        .and_then(|body| body.list_to_vec().ok())
        .unwrap_or_else(|| l.body.clone());
    let cn = c_name(name, k);
    let min = l.required.len() as u32;
    let max = if l.rest.is_some() {
        u32::MAX
    } else {
        (l.required.len() + l.optional.len()) as u32
    };

    let direct = if force_fallback {
        None
    } else {
        try_emit_body(i, l, &cn)?
    };
    let entry = match direct {
        Some(entry) => entry,
        None => emit_fallback(i, name, l, &cn)?,
    };
    let arglist = l
        .arglist
        .clone()
        .unwrap_or_else(|| Value::list(arglist_syms(i, l)));
    let args_s = i.prin1_to_string(&arglist);
    let iform_s = interactive
        .map(|v| i.prin1_to_string(v))
        .unwrap_or_default();
    let doc_s = l.doc.clone().unwrap_or_default();
    // `defmacro': keep the whole definition as a `(defmacro …)' form
    // for the loader to evaluate; entry stays a fallback trampoline.
    let sexp_s = if l.is_macro {
        let mut head = vec![
            Value::Sym(i.q("defmacro")),
            Value::Sym(i.intern(name)),
            arglist.clone(),
        ];
        if let Some(d) = &l.doc {
            head.push(Value::string(d.clone()));
        }
        if let Some(f) = &l.interactive {
            head.push(f.clone());
        }
        head.extend(body_forms.iter().cloned());
        i.prin1_to_string(&Value::list(head))
    } else {
        (String::new()).into()
    };
    let desc = emit_fn_descriptor(name, &cn, (min, max), &doc_s, &args_s, &iform_s, &sexp_s);
    Ok((entry, desc))
}

fn emit_fn_descriptor(
    name: &crate::lisp::text::EmacsText,
    cn: &str,
    (min, max): (u32, u32),
    doc: &crate::lisp::text::EmacsText,
    arglist: &crate::lisp::text::EmacsText,
    interactive: &crate::lisp::text::EmacsText,
    macro_form: &crate::lisp::text::EmacsText,
) -> String {
    let name_bytes = native_name_bytes(name);
    format!(
        "static const struct em_fn_desc D{cn}={{{name},{nl},{min},{mx},{cn},{dstr},{dl},{astr},{al},{istr},{il},{sstr},{sl}}};",
        name = c_bytes(&name_bytes),
        nl = name_bytes.len(),
        mx = if max == u32::MAX {
            "0xffffffffu".to_string()
        } else {
            max.to_string()
        },
        dstr = c_text(doc),
        dl = doc.to_internal_bytes(true).unwrap().len(),
        astr = c_text(arglist),
        al = arglist.to_internal_bytes(true).unwrap().len(),
        istr = c_text(interactive),
        il = interactive.to_internal_bytes(true).unwrap().len(),
        sstr = c_text(macro_form),
        sl = macro_form.to_internal_bytes(true).unwrap().len(),
    )
}

/// Direct codegen; None when any form needs eval fallback.
fn try_emit_body(
    i: &mut Interp,
    l: &Rc<crate::lisp::value::Lambda>,
    cn: &str,
) -> Result<Option<String>, Flow> {
    let body_forms = l
        .body_value
        .as_ref()
        .and_then(|body| body.list_to_vec().ok())
        .unwrap_or_else(|| l.body.clone());
    let require = Value::Sym(i.q("require"));
    let feature = Value::Sym(i.q("byte-opt"));
    i.apply(&require, vec![feature])?;
    let mut e = Emitter {
        i,
        scopes: Vec::new(),
        lexical: l.env.is_some(),
        serial: 0,
        unsupported: false,
        error: None,
    };
    e.scopes.push(Vec::new());

    // Parameter unpacking.
    let mut params = String::new();
    for n in 0..l.required.len() {
        params.push_str(&format!("em_obj p{n}=args[{n}];"));
        params.push_str(&e.parameter_binding(l.required[n], &format!("p{n}")));
    }
    for (k, p) in l.optional.iter().enumerate() {
        let idx = l.required.len() + k;
        let d = p
            .default
            .as_ref()
            .map(|dv| e.form(dv))
            .unwrap_or_else(|| "NIL".into());
        params.push_str(&format!("em_obj o{k}=(n>{idx})?args[{idx}]:{d};"));
        params.push_str(&e.parameter_binding(p.sym, &format!("o{k}")));
        if let Some(s) = p.supplied {
            // supplied-p param: expose as an em_obj too.
            let c = format!("v{}", e.serial);
            e.serial += 1;
            params.push_str(&format!("em_obj {c}=(n>{idx})?TT:NIL;"));
            params.push_str(&e.parameter_binding(s, &c));
        }
    }
    if l.rest.is_some() {
        let fixed = l.required.len() + l.optional.len();
        params.push_str(&format!(
            "em_obj rest=(n>{fixed})?LISTN(args+{fixed},n-{fixed}):NIL;"
        ));
        params.push_str(&e.parameter_binding(l.rest.unwrap(), "rest"));
    }

    // Fully expand each body form so `cond'/`when'/`dolist' & co.
    // reach core forms before emission.
    let mut expanded = Vec::new();
    for f in &body_forms {
        match expand_all(&mut e, f) {
            Some(x) => expanded.push(x),
            None => {
                e.unsupported = true;
                break;
            }
        }
    }
    if e.unsupported {
        if let Some(flow) = e.error {
            return Err(flow);
        }
        return Ok(None);
    }
    let code = e.seq(&expanded);
    if let Some(flow) = e.error {
        return Err(flow);
    }
    if e.unsupported {
        return Ok(None);
    }
    Ok(Some(format!(
        "em_obj {cn}(const void *A_, em_env E, const em_obj *args, long n){{A_t A=(A_t)A_;\
         unsigned long parameter_depth=A->binding_mark(E);{params}\
         em_obj native_result={code};UNBIND(parameter_depth);return native_result;}}"
    )))
}

/// Macroexpand each top-level form; None when expansion signals.
fn expand_all(e: &mut Emitter, f: &Value) -> Option<Value> {
    let mut cur = f.clone();
    // Chase macroexpansions to a fixed point (macroexpand is
    // idempotent on non-macro forms).
    for _ in 0..32 {
        if !matches!(cur, Value::Cons(_)) {
            return Some(cur);
        }
        let mid = e.i.q("macroexpand");
        let call = Value::list(vec![
            Value::Sym(mid),
            Value::list(vec![Value::Sym(sym::QUOTE), cur.clone()]),
        ]);
        match e.i.eval(&call) {
            Ok(v) => {
                if same_form(&v, &cur) {
                    return Some(cur);
                }
                cur = v;
            }
            Err(flow) => {
                e.error = Some(flow);
                return None;
            }
        }
    }
    Some(cur)
}

fn same_form(a: &Value, b: &Value) -> bool {
    // `eq'-level check is enough: macroexpand returns the same cons
    // for non-macro forms.
    match (a, b) {
        (Value::Cons(x), Value::Cons(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

/// Eval trampoline: the native subr rebuilds the original closure
/// via `make-interpreted-closure' and calls it.
fn emit_fallback(
    i: &mut Interp,
    _name: &crate::lisp::text::EmacsText,
    l: &Rc<crate::lisp::value::Lambda>,
    cn: &str,
) -> Result<String, Flow> {
    // A nil environment means dynamic scope; lexenv_as_value's empty
    // display convention is (t), which would turn it into lexical scope.
    let env_v = if l.env.is_some() {
        crate::lisp::eval::lexenv_as_value_checked(&l.env)
            .map_err(|error| error.into_flow(i))?
    } else {
        Value::Nil
    };
    let env_s = i.prin1_to_string(&env_v);
    let arglist = l
        .arglist
        .clone()
        .unwrap_or_else(|| Value::list(arglist_syms(i, l)));
    let args_s = i.prin1_to_string(&arglist);
    let body = l
        .body_value
        .clone()
        .unwrap_or_else(|| Value::list(l.body.clone()));
    let body_s = i.prin1_to_string(&body);
    let mut form = crate::lisp::text::EmacsText::from("(make-interpreted-closure (quote ");
    form.push_str(&args_s);
    form.push_str(") (quote ");
    form.push_str(&body_s);
    form.push_str(") (quote ");
    form.push_str(&env_s);
    form.push_str("))");
    Ok(format!(
        "em_obj {cn}(const void *A_, em_env E, const em_obj *args, long n){{\
           A_t A=(A_t)A_;\
           em_obj cl=EVAL(KDC({form}));\
           return (A->call_lambda)(E,cl,args,n);}}",
        form = c_text(&form)
    ))
}

/// Compile a single native function. comp.el registers standalone function
/// objects under its --anonymous-lambda symbol.
fn emit_function_unit(
    i: &mut Interp,
    name: &crate::lisp::text::EmacsText,
    function: &Rc<crate::lisp::value::Lambda>,
) -> Result<String, Flow> {
    let mut out = String::from(C_PRELUDE);
    let interactive = function
        .interactive
        .clone()
        .map(|form| super::data::normalize_interactive_spec(i, form, true))
        .transpose()?;
    let (entry, desc) = emit_fn(i, name, function, 0, false, interactive.as_ref())?;
    out.push_str(&entry);
    out.push_str(&desc);
    let cn = c_name(name, 0);
    out.push_str(&format!(
        "\nint remacs_eln_init_v2(const void *api_, em_env E, long U){{\n\
                          A_t A=(A_t)api_; return A->defsubr(A,E,U,&D{cn});\n}}\n"
    ));
    Ok(out)
}

// ---------------------------------------------------------------------------
// C compiler driver + .eln naming
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn macos_compiler_target() -> Option<(&'static str, &'static str)> {
    match std::env::consts::ARCH {
        "aarch64" => Some(("arm64", "__aarch64__")),
        "x86_64" => Some(("x86_64", "__x86_64__")),
        _ => None,
    }
}

enum CCompiler {
    Program(String),
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    NativeAppleDriver(std::path::PathBuf),
}

impl CCompiler {
    fn supported_on_path(program: &str) -> Option<Self> {
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        if running_under_rosetta()
            && let Some(path) = crate::lifecycle::find_executable(std::ffi::OsStr::new(program))
            && let Ok(path) = path.canonicalize()
            && matches!(
                path.to_str(),
                Some("/usr/bin/cc" | "/usr/bin/clang" | "/usr/bin/gcc")
            )
        {
            let compiler = Self::NativeAppleDriver(path);
            if compiler.supports_target() {
                return Some(compiler);
            }
        }
        let compiler = Self::Program(program.to_owned());
        compiler.supports_target().then_some(compiler)
    }

    fn command(&self) -> std::process::Command {
        match self {
            Self::Program(program) => std::process::Command::new(program),
            #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
            Self::NativeAppleDriver(program) => {
                // Apple Clang can emit Intel code from its arm64 host slice.
                // Keep -arch on the probe and on compilation.
                let mut command = std::process::Command::new("/usr/bin/arch");
                command.arg("-arm64").arg(program);
                command
            }
        }
    }

    fn supports_target(&self) -> bool {
        let mut command = self.command();
        #[cfg(target_os = "macos")]
        if let Some((arch, cpu_macro)) = macos_compiler_target() {
            // Check the output target even for drivers that accept -arch
            // and ignore it.
            return command
                .args(["-arch", arch, "-dM", "-E", "-x", "c", "/dev/null"])
                .output()
                .is_ok_and(|out| {
                    out.status.success()
                        && String::from_utf8_lossy(&out.stdout)
                            .lines()
                            .any(|line| line.split_ascii_whitespace().nth(1) == Some(cpu_macro))
                });
        }
        command
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    }
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
fn running_under_rosetta() -> bool {
    static TRANSLATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRANSLATED.get_or_init(|| {
        let mut translated: libc::c_int = 0;
        let mut size = std::mem::size_of_val(&translated);
        let status = unsafe {
            libc::sysctlbyname(
                c"sysctl.proc_translated".as_ptr(),
                (&mut translated as *mut libc::c_int).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        status == 0 && size == std::mem::size_of_val(&translated) && translated == 1
    })
}

fn cc() -> Option<CCompiler> {
    if let Ok(p) = std::env::var("REMACS_CC") {
        if !p.is_empty() {
            let compiler = CCompiler::Program(p);
            return compiler.supports_target().then_some(compiler);
        }
    }
    ["cc", "clang", "gcc"]
        .into_iter()
        .find_map(CCompiler::supported_on_path)
}

/// Whether the native compiler is usable at all (one-shot probe).
fn compiler_available() -> bool {
    static OK: Mutex<Option<bool>> = Mutex::new(None);
    *OK.lock().unwrap().get_or_insert_with(|| cc().is_some())
}

/// Compile C source text to an .eln shared object.
enum NativeBuildError {
    Compiler(String),
    File {
        operation: &'static str,
        path: std::path::PathBuf,
        error: std::io::Error,
    },
}
impl From<String> for NativeBuildError {
    fn from(message: String) -> Self {
        Self::Compiler(message)
    }
}

struct TemporaryNativeFile(std::path::PathBuf);
impl Drop for TemporaryNativeFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct NativeLinkDirectory(std::path::PathBuf);

impl Drop for NativeLinkDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct NativeOptions {
    speed: i128,
    debug: i128,
    compiler: Vec<std::ffi::OsString>,
    driver: Vec<std::ffi::OsString>,
}

impl NativeOptions {
    fn current(i: &mut Interp) -> Result<Self, Flow> {
        let values = [
            "native-comp-speed",
            "native-comp-debug",
            "native-comp-compiler-options",
            "native-comp-driver-options",
        ]
        .map(|name| {
            let symbol = i.q(name);
            i.symbol_value(symbol)
        });
        Self::from_values(i, &values)
    }

    fn from_values(i: &mut Interp, values: &[Value]) -> Result<Self, Flow> {
        fn options(i: &mut Interp, list: &Value) -> Result<Vec<std::ffi::OsString>, Flow> {
            i.proper_list_to_vec(list)?
                .iter()
                .map(|value| match value {
                    Value::Str(text) => text.borrow().as_str().to_os_string().map_err(|_| {
                        i.error("Invalid encoding in native compilation option")
                    }),
                    other => Err(i.wrong_type_mut("stringp", other)),
                })
                .collect()
        }

        let [speed, debug, compiler, driver] = values else {
            return Err(i.error("Invalid native compilation settings"));
        };
        Ok(Self {
            speed: speed.int().ok_or_else(|| i.wrong_type_mut("integerp", speed))?,
            debug: debug.int().ok_or_else(|| i.wrong_type_mut("integerp", debug))?,
            compiler: options(i, compiler)?,
            driver: options(i, driver)?,
        })
    }
}

fn run_cc(
    c_src: &str,
    out_path: &std::path::Path,
    options: &NativeOptions,
) -> Result<(), NativeBuildError> {
    let cc = cc()
        .ok_or_else(|| NativeBuildError::Compiler("No C compiler found (set REMACS_CC)".into()))?;
    // GNU's intermediate source names include the output basename. Preserve its
    // native spelling so an unsupported name fails at the real filesystem path.
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let (source, mut file) = loop {
        let mut name = std::ffi::OsString::from("emacs-int-comp-");
        name.push(
            out_path
                .file_stem()
                .unwrap_or(std::ffi::OsStr::new("remacs")),
        );
        name.push(format!(
            "-{}-{}.c",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let path = std::env::temp_dir().join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => break (TemporaryNativeFile(path), file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(NativeBuildError::File {
                    operation: "Creating file with prefix",
                    path,
                    error,
                });
            }
        }
    };
    file.write_all(c_src.as_bytes())
        .map_err(|error| NativeBuildError::File {
            operation: "Writing native compilation source",
            path: source.0.clone(),
            error,
        })?;
    drop(file);
    if options.debug >= 2 {
        let path = out_path.with_extension("c");
        std::fs::write(&path, c_src).map_err(|error| NativeBuildError::File {
            operation: "Writing native compilation debug source",
            path,
            error,
        })?;
    }
    // A cached unit can be loaded by another editor while the linker runs.
    // Publish a complete file with a same-filesystem rename.
    let directory = loop {
        let path = out_path.with_file_name(format!(
            ".remacs-eln-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        match builder.create(&path) {
            Ok(()) => break NativeLinkDirectory(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(NativeBuildError::File {
                    operation: "Creating native compilation directory",
                    path,
                    error,
                });
            }
        }
    };
    let linked = directory.0.join(
        out_path
            .file_name()
            .unwrap_or(std::ffi::OsStr::new("unit.eln")),
    );
    let mut command = cc.command();
    // Preserve the final Mach-O install name when writing into staging.
    #[cfg(target_os = "macos")]
    {
        if let Some((arch, _)) = macos_compiler_target() {
            command.args(["-arch", arch]);
        }
        command.args(["-Xlinker", "-install_name", "-Xlinker"]).arg(out_path);
    }
    command.arg(format!("-O{}", options.speed.clamp(0, 3)));
    if options.debug > 0 {
        command.arg("-g");
    }
    let child = command
        .args([
            "-fPIC",
            "-fexceptions",
            "-funwind-tables",
            "-shared",
            "-Wno-unused",
        ])
        .args(&options.compiler)
        .args(&options.driver)
        .args(["-x", "c"])
        .arg(&source.0)
        .arg("-o")
        .arg(&linked)
        .spawn()
        .map_err(|error| format!("cc failed to start: {error}"))?;
    let status = child
        .wait_with_output()
        .map_err(|error| format!("cc wait: {error}"))?;
    if status.status.success() {
        std::fs::rename(&linked, out_path).map_err(|error| NativeBuildError::File {
            operation: "Installing native compilation output",
            path: out_path.to_owned(),
            error,
        })
    } else {
        Err(NativeBuildError::Compiler(format!(
            "cc exited {}: {}",
            status.status,
            String::from_utf8_lossy(&status.stderr)
        )))
    }
}

// ---------------------------------------------------------------------------
// High-level compile entry
// ---------------------------------------------------------------------------

/// A file is an ordered program, not just a collection of definitions.
/// Ordinary forms are serialized into the unit, without running them during
/// compilation. Macro expansion is the only compile-time evaluation here.
struct FileEmitter {
    code: String,
    init: String,
    late_init: Option<String>,
    serial: usize,
    macro_env: Value,
    saved_macros: Vec<(SymId, Value)>,
    has_declarations: bool,
    has_native_functions: bool,
    speed: i128,
}

impl FileEmitter {
    fn form(&mut self, i: &mut Interp, form: &Value) -> Result<(), Flow> {
        let parts = form.list_to_vec().unwrap_or_default();
        let head = parts.first().and_then(|v| match v {
            Value::Sym(id) => Some(i.symbol_name(*id)),
            _ => None,
        });
        match head.as_deref() {
            Some("progn") => {
                for form in &parts[1..] {
                    self.form(i, form)?;
                }
                return Ok(());
            }
            Some("defun" | "defmacro") if parts.len() >= 3 => {
                if let Value::Sym(id) = parts[1] {
                    let is_macro = head.as_deref() == Some("defmacro");
                    let mut body = Vec::new();
                    for form in &parts[3..] {
                        body.push(self.expand(i, form)?);
                    }
                    let mut lambda = form_to_lambda(i, &parts[2], &body, is_macro);
                    lambda.env = i.lexenv.clone();
                    let lambda = Rc::new(lambda);
                    crate::lisp::memory::allocated(&Value::Lambda(lambda.clone()));
                    if declared_speed(i, &parts[3..]).unwrap_or(self.speed) < 0 {
                        emit_bytecode_definition(i, &mut self.init, id, &parts[2..], is_macro)?;
                    } else {
                        let name = i.symbol_name_text(id);
                        let (entry, desc) = emit_fn(
                            i,
                            &name,
                            &lambda,
                            self.serial,
                            self.has_declarations,
                            lambda.interactive.as_ref(),
                        )?;
                        self.code.push_str(&entry);
                        self.code.push_str(&desc);
                        let cn = c_name(&name, self.serial);
                        let registration = format!("if(A->defsubr(A,E,U,&D{cn}))return 1;");
                        self.init.push_str(&registration);
                        if !is_macro {
                            self.has_native_functions = true;
                            if let Some(init) = &mut self.late_init {
                                init.push_str(&registration);
                            }
                        }
                        self.serial += 1;
                    }
                    if is_macro {
                        // Compilation sees local macro definitions, but must
                        // leave the caller's function cells as it found them.
                        self.saved_macros.push((id, i.symbol_function(id)));
                        i.fset(id, Value::Lambda(lambda));
                    }
                    return Ok(());
                }
            }
            Some("defvar" | "defconst") => {
                // These declarations affect native binding decisions even
                // in dynamic files, without mutating the compiler's globals.
                self.has_declarations = true;
                if let (Some(Value::Sym(id)), Some(env)) = (parts.get(1), &i.lexenv) {
                    // A compile-time declaration does not initialize the
                    // variable or mark it globally special.
                    crate::lisp::eval::lexenv_declare_checked(&Some(env.clone()), *id)
                        .map_err(|error| error.into_flow(i))?;
                }
            }
            _ => {}
        }
        // Expand only the head first, so a macro-generated top-level progn
        // or defun is handled just like its literal counterpart.
        let expand = i.q("macroexpand");
        let expanded = i.apply(
            &Value::Sym(expand),
            vec![form.clone(), self.macro_env.clone()],
        )?;
        if !same_form(&expanded, form) && matches!(form, Value::Cons(_)) {
            return self.form(i, &expanded);
        }
        let expanded = self.expand(i, &expanded)?;
        let literal = c_text(&i.prin1_to_string(&expanded));
        // CHECK returns zero for native *functions*. Unit init uses zero for
        // success, so check each callback explicitly and return one on error.
        self.init.push_str(&format!(
            "{{em_obj f=A->read(E,{literal},sizeof({literal})-1);if(!f)return 1;if(!A->eval(E,f))return 1;}}"
        ));
        Ok(())
    }

    fn expand(&self, i: &mut Interp, form: &Value) -> EvalResult {
        let expand = i.q("macroexpand-all");
        i.apply(
            &Value::Sym(expand),
            vec![form.clone(), self.macro_env.clone()],
        )
    }
}

fn declared_speed(i: &mut Interp, body: &[Value]) -> Option<i128> {
    let body = if matches!(body.first(), Some(Value::Str(_))) {
        &body[1..]
    } else {
        body
    };
    let declare = i.q("declare");
    let speed = i.q("speed");
    body.iter()
        .map_while(|form| {
            let parts = form.list_to_vec().ok()?;
            matches!(parts.first(), Some(Value::Sym(sym)) if *sym == declare).then_some(parts)
        })
        .flat_map(|parts| parts.into_iter().skip(1))
        .filter_map(|declaration| declaration.list_to_vec().ok())
        .filter_map(|parts| match parts.as_slice() {
            [Value::Sym(sym), value] if *sym == speed => value.int(),
            _ => None,
        })
        .last()
}

/// At file speed -1, ordinary files use the complete byte compiler. A file
/// that opts specific definitions back into native code needs mixed init.
fn has_native_speed_override(
    i: &mut Interp,
    chars: Rc<Vec<crate::lisp::text::EmacsChar>>,
    multibyte: bool,
) -> Result<bool, Flow> {
    fn requests_native(i: &mut Interp, form: &Value) -> bool {
        let Ok(parts) = form.list_to_vec() else { return false };
        let Some(Value::Sym(head)) = parts.first() else { return false };
        match i.symbol_name(*head).as_str() {
            "defun" | "defmacro" if parts.len() > 3 => {
                declared_speed(i, &parts[3..]).is_some_and(|speed| speed >= 0)
            }
            "progn" | "eval-and-compile" => parts[1..].iter().any(|form| requests_native(i, form)),
            _ => false,
        }
    }

    let mut position = 0;
    loop {
        let mut reader = crate::lisp::reader::Reader::with_chars(i, chars.clone());
        reader.set_position(position);
        reader.source_multibyte = multibyte;
        let Some(form) = reader.read()? else { return Ok(false) };
        position = reader.position();
        if requests_native(i, &form) {
            return Ok(true);
        }
    }
}

fn emit_bytecode_definition(
    i: &mut Interp,
    init: &mut String,
    name: SymId,
    definition: &[Value],
    is_macro: bool,
) -> Result<(), Flow> {
    let quote = Value::Sym(i.q("quote"));
    let mut lambda = vec![Value::Sym(i.q("lambda"))];
    lambda.extend_from_slice(definition);
    let mut function = Value::list(lambda);
    if is_macro {
        function = Value::cons(Value::Sym(i.q("macro")), function);
    }
    let compiler = Value::Sym(i.q("byte-compile"));
    let compiled = i.apply(&compiler, vec![function])?;
    let form = Value::list(vec![
        Value::Sym(i.q("defalias")),
        Value::list(vec![quote.clone(), Value::Sym(name)]),
        if is_macro {
            Value::list(vec![quote, compiled])
        } else {
            compiled
        },
    ]);
    let literal = c_text(&i.prin1_to_string(&form));
    init.push_str(&format!("if(!A->eval_bytecode(E,{literal},sizeof({literal})-1))return 1;"));
    Ok(())
}

fn file_init(lexical: bool) -> String {
    format!(
        "\nconst int remacs_eln_lexical={};\nint remacs_eln_init_v4(const void *api_, em_env E, long U){{A_t A=(A_t)api_;",
        lexical as u8
    )
}

const LATE_INIT: &str =
    "\nint remacs_eln_init_late_v4(const void *api_, em_env E, long U){A_t A=(A_t)api_;";
const BYTECODE_ONLY_UNIT: &str = "\nconst int remacs_eln_bytecode_only=1;\n";

fn compile_bytecode_file(
    i: &mut Interp,
    path: &crate::lisp::text::EmacsStr,
    out: &crate::lisp::text::EmacsStr,
    lexical: bool,
    options: &NativeOptions,
    late: bool,
) -> Result<(), Flow> {
    let (form, _) = i.read_from_string(
        r#"(lambda (file)
             (require 'comp)
             (require 'bytecomp)
             (let ((remacs--bytecode (make-temp-file "remacs-eln-" nil ".elc"))
                   (byte-compile-debug t)
                   (byte-compile-dynamic nil)
                   (byte-compile-dynamic-docstrings nil)
                   (byte-native-compiling t)
                   (byte+native-compile t)
                   (byte-native-qualities nil)
                   (byte-to-native-lambdas-h (make-hash-table :test 'eq))
                   (byte-to-native-top-level-forms nil)
                   (byte-to-native-plist-environment nil)
                   (byte-to-native-output-buffer-file nil))
               (unwind-protect
                   (let ((byte-compile-dest-file-function (lambda (_) remacs--bytecode)))
                     (when (eq (byte-compile-file file) t)
                       (let ((byte-native-compiling nil))
                         (comp--write-bytecode-file nil))
                       (with-temp-buffer
                         (set-buffer-multibyte nil)
                         (insert-file-contents-literally remacs--bytecode)
                         (buffer-string))))
                 (when (buffer-live-p (car byte-to-native-output-buffer-file))
                   (kill-buffer (car byte-to-native-output-buffer-file)))
                 (ignore-errors (delete-file remacs--bytecode)))))"#,
        0,
    )?;
    let function = i.eval(&form)?;
    let result = i.apply(&function, vec![Value::string(path)])?;
    let Value::Str(bytes) = result else {
        return Err(i.error(format!("Could not byte-compile {path}")));
    };
    let bytes = bytes.borrow().to_internal_bytes(false)
        .map_err(|_| i.error("Invalid byte-compiled file encoding"))?;
    let literal = c_bytes(&bytes);
    let mut code = format!("{C_PRELUDE}{BYTECODE_ONLY_UNIT}{}return !A->eval_bytecode(E,{literal},{});}}\n",
        file_init(lexical), bytes.len());
    if late {
        code.push_str(LATE_INIT);
        code.push_str("return 0;}\n");
    }
    compile_source_to(i, &code, out, options)
}

enum FileCompilation {
    Emitted(crate::lisp::text::EmacsText),
    Skipped,
    Empty,
}

fn compile_file_to<P: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    path: &P,
    out: Option<crate::lisp::text::EmacsText>,
    late: bool,
) -> Result<FileCompilation, Flow> {
    let path = path.with_text(|text| crate::editor::expand_file_name_str(i, text));
    // Read through the shared file/coding path before applying native
    // compilation's normal-mode/safe-local-variable lexical protocol.
    let (form, _) = i.read_from_string(
        r#"(lambda (file)
             (with-temp-buffer
               (insert-file-contents file)
               (let ((buffer-file-name file)
                     (dmm (default-value 'major-mode))
                     (enable-local-variables :safe)
                     (enable-local-eval nil))
                 (unwind-protect
                     (progn
                       (setq-default major-mode 'emacs-lisp-mode)
                       (delay-mode-hooks (normal-mode t)))
                   (setq-default major-mode dmm)))
               (unless (or (bound-and-true-p no-byte-compile)
                           (bound-and-true-p no-native-compile))
                 (vector (buffer-string)
                         (and (local-variable-p 'lexical-binding) lexical-binding)
                         native-comp-speed native-comp-debug
                         native-comp-compiler-options native-comp-driver-options))))"#,
        0,
    )?;
    let function = i.eval(&form)?;
    let loaded = i.apply(&function, vec![Value::string(&path)])?;
    if loaded.is_nil() {
        return Ok(FileCompilation::Skipped);
    }
    let Value::Vec(loaded) = loaded else {
        return Err(i.wrong_type_mut("vectorp", &loaded));
    };
    let (data, lexical, options) = {
        let values = loaded.borrow();
        let [Value::Str(data), lexical, options @ ..] = values.as_slice() else {
            return Err(i.error("Invalid native compilation source settings"));
        };
        (data.clone(), lexical.truthy(), NativeOptions::from_values(i, options)?)
    };
    let out = match out {
        Some(out) => out,
        None => {
            let directory = i.q("native-compile-target-directory");
            let target = i.bound_p(directory).then(|| i.symbol_value(directory));
            cached_eln_filename(i, &path, target.as_ref())?
        }
    };
    let source_multibyte = !i.is_unibyte_str(&data);
    let chars: Rc<Vec<crate::lisp::text::EmacsChar>> = Rc::new(data.borrow().chars().collect());
    if options.speed < 0 && !has_native_speed_override(i, chars.clone(), source_multibyte)? {
        compile_bytecode_file(i, &path, &out, lexical, &options, late)?;
        return Ok(FileCompilation::Emitted(out));
    }
    let mark = i.specbind_depth();
    let lb = i.q("lexical-binding");
    if let Err(error) = i.specbind(lb, Value::from_bool(lexical)) {
        i.unbind_to(mark)?;
        return Err(error);
    }
    let saved_lexenv = std::mem::replace(
        &mut i.lexenv,
        if lexical {
            crate::lisp::eval::lexenv_root()
        } else {
            None
        },
    );
    // Unlike its interpreted expander, eval-and-compile retains the expanded
    // body for load time after evaluating it once at compile time.
    let result = (|| {
        let (form, _) = i.read_from_string(
            "(lambda (&rest body) (let ((expanded (macroexpand-all (cons 'progn body) macroexpand-all-environment))) (eval expanded lexical-binding) expanded))", 0)?;
        let expander = i.eval(&form)?;
        Ok(Value::list(vec![Value::cons(
            Value::Sym(i.q("eval-and-compile")),
            expander,
        )]))
    })();
    let mut emitter = FileEmitter {
        code: String::from(C_PRELUDE),
        init: file_init(lexical),
        late_init: late.then(|| LATE_INIT.to_owned()),
        serial: 0,
        macro_env: Value::Nil,
        saved_macros: Vec::new(),
        has_declarations: false,
        has_native_functions: false,
        speed: options.speed,
    };
    let result = result.and_then(|env| {
        emitter.macro_env = env;
        // Reader::read distinguishes clean EOF (including trailing comments)
        // from an incomplete form. read_from_string turns both into an
        // end-of-file signal, so swallowing its errors loses malformed tails.
        // Share the characters and keep offsets in characters, not UTF-8 bytes.
        let mut off = 0;
        let mut any_form = false;
        loop {
            let mut reader = crate::lisp::reader::Reader::with_chars(i, chars.clone());
            reader.set_position(off);
            reader.source_multibyte = source_multibyte;
            let Some(form) = reader.read()? else { break };
            off = reader.position();
            any_form = true;
            emitter.form(i, &form)?;
        }
        if !any_form {
            return Ok(FileCompilation::Empty);
        }
        if options.speed < 0 && !emitter.has_native_functions {
            emitter.code.push_str(BYTECODE_ONLY_UNIT);
        }
        emitter.init.push_str("return 0;}\n");
        emitter.code.push_str(&emitter.init);
        if let Some(init) = &emitter.late_init {
            emitter.code.push_str(init);
            emitter.code.push_str("return 0;}\n");
        }
        compile_source_to(i, &emitter.code, &out, &options)?;
        Ok(FileCompilation::Emitted(out))
    });
    for (id, definition) in emitter.saved_macros.into_iter().rev() {
        i.fset(id, definition);
    }
    i.lexenv = saved_lexenv;
    i.unbind_to(mark)?;
    result
}

/// Build a Lambda from a `(defun name ARGLIST BODY…)' tail.
fn form_to_lambda(
    i: &mut Interp,
    arglist: &Value,
    body: &[Value],
    is_macro: bool,
) -> crate::lisp::value::Lambda {
    let mut required = Vec::new();
    let mut optional = Vec::new();
    let mut rest = None;
    let mut mode = 0u8;
    let opt_id = i.q("&optional");
    let rest_id = i.q("&rest");
    for a in arglist.list_to_vec().unwrap_or_default() {
        if let Value::Sym(id) = a {
            if id == opt_id {
                mode = 1;
                continue;
            }
            if id == rest_id {
                mode = 2;
                continue;
            }
            match mode {
                0 => required.push(id),
                1 => optional.push(OptParam {
                    sym: id,
                    default: None,
                    supplied: None,
                }),
                _ => {
                    rest = Some(id);
                    mode = 3;
                }
            }
        } else if mode == 1 {
            // `(var default [supplied-p])' optional entry.
            let parts = a.list_to_vec().unwrap_or_default();
            if let Some(Value::Sym(id)) = parts.first() {
                optional.push(OptParam {
                    sym: *id,
                    default: parts.get(1).cloned(),
                    supplied: parts.get(2).and_then(|v| {
                        if let Value::Sym(s) = v {
                            Some(*s)
                        } else {
                            None
                        }
                    }),
                });
            }
        }
    }
    let mut doc = None;
    let mut interactive = None;
    let mut start = 0;
    if let Some(Value::Str(s)) = body.first() {
        if body.len() > 1 {
            doc = Some(s.borrow().clone());
            start = 1;
        }
    }
    for f in body.iter().skip(start) {
        if let Value::Cons(c) = f {
            let b = c.borrow();
            if let Value::Sym(h) = &b.car {
                let n = i.symbol_name(*h);
                if n == "interactive" {
                    interactive = Some(f.clone());
                    start += 1;
                    continue;
                }
                if n == "declare" {
                    start += 1;
                    continue;
                }
            }
        }
        break;
    }
    crate::lisp::value::Lambda {
        is_macro,
        required,
        optional,
        rest,
        body: body[start..].to_vec(),
        body_value: None,
        env: None,
        doc,
        interactive,
        name: None,
        bad_arglist: false,
        arglist: Some(arglist.clone()),
        plain: false,
        dumped_doc: false,
        compiled: false,
        advice_link: None,
        bc_items: None,
        bc_closure: false,
        bc_prog: std::cell::RefCell::new(None),
        compiled_macro_cache: crate::lisp::value::CompiledMacroCache::default(),
        doc_value: None,
        env_value: None,
    }
}

fn compile_source_to<O: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    src: &str,
    out: &O,
    options: &NativeOptions,
) -> Result<(), Flow> {
    if let Some(path) = std::env::var_os("REMACS_COMP_DUMP_C") {
        let mut path = path;
        path.push(".c");
        let _ = std::fs::write(path, src);
    }
    let expanded = out.with_text(|text| crate::editor::expand_file_name_str(i, text));
    let native = crate::editor::native_path(i, &expanded)?;
    if let Some(parent) = native
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let directory = Value::string(crate::lisp::text::EmacsText::from_os_str(
            parent.as_os_str(),
        ));
        let file_exists = Value::Sym(i.q("file-exists-p"));
        let exists = i.apply(&file_exists, vec![directory.clone()])?;
        if exists.is_nil() {
            let make_directory = Value::Sym(i.q("make-directory"));
            i.apply(&make_directory, vec![directory, Value::t()])?;
        }
    }
    run_cc(src, &native, options).map_err(|error| match error {
        NativeBuildError::Compiler(message) => i.error(message),
        NativeBuildError::File {
            operation,
            path,
            error,
        } => crate::editor::report_file_errno(
            i,
            operation,
            vec![Value::string(crate::lisp::text::EmacsText::from_os_str(
                path.as_os_str(),
            ))],
            &error,
        ),
    })
}

// ---------------------------------------------------------------------------
// DEFUNs
// ---------------------------------------------------------------------------

fn f_native_comp_available_p(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::from_bool(compiler_available()))
}

/// `(load "x.eln")' entry: dlopen a native unit file.
pub(crate) fn native_load_file(i: &mut Interp, path: &Value) -> EvalResult {
    f_native_elisp_load(i, vec![path.clone()].into())
}

fn f_native_elisp_load(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let path = match &a[0] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", &other)),
    };
    // GNU comp.el `native-elisp-load' checks the file exists before
    // dlopen: a missing file signals `native-lisp-load-failed' with
    // data ("file does not exists" FILE) — sic, GNU's typo — while a
    // dlopen failure carries (FILE dlerror-string).
    if !crate::editor::native_path(i, &path)?.exists() {
        let s = i.q("native-lisp-load-failed");
        return Err(i.signal_data(
            s,
            vec![Value::string("file does not exists"), Value::string(path)],
        ));
    }
    let late = a.get(1).is_some_and(Value::truthy);
    match load_eln(i, &path, late) {
        Ok((idx, true)) => Ok(unit_value(i, idx)),
        Ok((_, false)) if late => Ok(Value::Nil),
        Ok((idx, false)) => Ok(native_function_in_unit(idx).unwrap_or(Value::Nil)),
        Err(LoadError::Lisp(flow)) => Err(flow),
        Err(LoadError::Open(e)) => {
            let s = i.q("native-lisp-load-failed");
            Err(i.signal_data(s, vec![Value::string(path), Value::string(e)]))
        }
    }
}

fn f_comp_el_to_eln_rel_filename(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let path = match &a[0] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", &other)),
    };
    match eln_rel_filename(i, &path) {
        Ok(p) => Ok(Value::string(p)),
        Err(e) => Err(e),
    }
}

fn f_comp_el_to_eln_filename(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let path = match &a[0] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", &other)),
    };
    Ok(Value::string(cached_eln_filename(i, &path, a.get(1))?))
}

/// A standalone compiler's extracted Lisp directory belongs to its process.
/// Only a worker that is rebasing a parent entry needs to create an anchor.
fn f_comp_embedded_lisp_directory(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    use crate::lisp::text::EmacsText;

    let directory = crate::lisp::embedded_cache::directory();
    if directory.is_none()
        && a.first().is_some_and(Value::truthy)
        && let Some(source) = crate::lisp::load::embedded("simple")
    {
        crate::lisp::embedded_cache::materialize("simple", source)
            .map_err(|error| i.error(format!("Cannot materialize compiler Lisp: {error}")))?;
    }
    Ok(crate::lisp::embedded_cache::directory()
        .map(|directory| Value::string(EmacsText::from_os_str(directory.as_os_str())))
        .unwrap_or(Value::Nil))
}

pub(crate) const LISP_NATIVE_COMPILER: &str = "comp--remacs-lisp-native-compile";

// The direct emitter resolves free symbols through their dynamic cells.
// An instantiated lexical closure needs the byte compiler's captured slots.
fn has_captured_bindings(i: &mut Interp, input: &Value) -> Result<bool, Flow> {
    let function = match input {
        Value::Sym(id) => i.symbol_function(*id),
        function => function.clone(),
    };
    let Value::Lambda(function) = function else {
        return Ok(false);
    };
    if function.env.is_none()
        || function
            .try_is_bytecode()
            .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?
    {
        return Ok(false);
    }
    let environment = crate::lisp::eval::lexenv_as_value_checked(&function.env)
        .map_err(|error| error.into_flow(i))?;
    // Bare symbols in the environment are special declarations. Only
    // binding pairs supply values to a compiled closure.
    Ok(i.proper_list_to_vec(&environment)?
        .iter()
        .any(|entry| matches!(entry, Value::Cons(_))))
}

fn f_native_compile(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let dry_run = i.q("comp-dry-run");
    if (i.bound_p(dry_run) && i.symbol_value(dry_run).truthy())
        || frontend::requested(i)
        || has_captured_bindings(i, &a[0])?
    {
        let frontend = i.q(LISP_NATIVE_COMPILER);
        if !i.fbound_p(frontend) {
            let comp = i.q("comp");
            let require = i.q("require");
            i.apply(&Value::Sym(require), vec![Value::Sym(comp)])?;
        }
        return i.apply(
            &Value::Sym(frontend),
            vec![
                a[0].clone(),
                super::arg(&a, 2),
                super::arg(&a, 1),
            ],
        );
    }
    if !compiler_available() {
        return Err(i.error("Cannot native-compile: no C compiler available"));
    }
    // GNU `comp--native-compile' rejects anything but a function or a
    // file name before any pass runs.
    if !matches!(&a[0], Value::Str(_)) && !crate::lisp::builtins::data::functionp_val(i, &a[0]) {
        let nce = i.q("native-compiler-error");
        return Err(i.signal_data(
            nce,
            vec![Value::string("Not a function symbol or file"), a[0].clone()],
        ));
    }
    let mark = i.specbind_depth();
    let native_phase = i.q("comp-native-compiling");
    let result = i
        .specbind(native_phase, Value::t())
        .and_then(|_| compile_with_c(i, a));
    i.unbind_to(mark).and(result)
}

fn compile_with_c(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Str(s) => {
            let path = s.borrow().clone();
            // GNU: the first pass's `insert-file-contents' error,
            // re-signaled by `comp--error-add-context' with the input
            // appended.
            let ef = i.q("expand-file-name");
            let abs = i.apply(&Value::Sym(ef), vec![a[0].clone()])?;
            let abs_path = match &abs {
                Value::Str(s) => s.borrow().clone(),
                _ => path.clone(),
            };
            let read_err = match std::fs::metadata(crate::editor::native_path(i, &abs_path)?) {
                Err(_) => Some((
                    sym::FILE_MISSING,
                    "Opening input file",
                    "No such file or directory",
                )),
                Ok(m) if m.is_dir() => Some((i.q("file-error"), "Read error", "Is a directory")),
                Ok(_) => None,
            };
            if let Some((err, what, why)) = read_err {
                let data = vec![Value::string(what), Value::string(why), abs, a[0].clone()];
                return Err(i.signal_data(err, data));
            }
            let out = a.get(1).and_then(|value| match value {
                Value::Str(out) => Some(out.borrow().clone()),
                _ => None,
            });
            match compile_file_to(i, &path, out, a.get(2).is_some_and(Value::truthy))? {
                FileCompilation::Emitted(out) => Ok(Value::string(out)),
                FileCompilation::Skipped => Ok(Value::Nil),
                FileCompilation::Empty => Err(i.error(format!("No defuns to compile in {path}"))),
            }
        }
        Value::Sym(id) => {
            let f = i.symbol_function(*id);
            if let Value::Lambda(lambda) = &f
                && lambda
                    .try_is_bytecode()
                    .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?
            {
                let error = i.q("native-compiler-error");
                return Err(i.signal_data(
                    error,
                    vec![
                        Value::string("can't native compile an already byte-compiled function"),
                        Value::Sym(*id),
                    ],
                ));
            }
            compile_one(i, Some(*id), &f, a.get(1))
        }
        Value::Lambda(_) => compile_one(i, None, &a[0], a.get(1)),
        // A `(lambda ...)' FORM — evaluate to a closure and compile.
        Value::Cons(_) => match i.eval(&a[0]) {
            Ok(v) => compile_one(i, None, &v, a.get(1)),
            Err(f) => Err(f),
        },
        other => Err(i.wrong_type_mut("functionp", &other)),
    }
}

fn compile_one(
    i: &mut Interp,
    symbol: Option<SymId>,
    f: &Value,
    out: Option<&Value>,
) -> EvalResult {
    match f {
        Value::Lambda(l) => {
            let l = l.clone();
            compile_one_lambda(i, symbol, &l, out)
        }
        // Already compiled — idempotent, like GNU re-using the unit.
        Value::Subr(s) if is_native(s).is_some() => Ok(f.clone()),
        other => Err(i.wrong_type_mut("functionp", &other)),
    }
}

fn compile_one_lambda(
    i: &mut Interp,
    symbol: Option<SymId>,
    l: &Rc<crate::lisp::value::Lambda>,
    out: Option<&Value>,
) -> EvalResult {
    if l.try_is_bytecode()
        .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?
    {
        let function = Value::Lambda(l.clone());
        let generic = Value::Sym(i.q("comp--spill-lap-function"));
        let condition = i.q("cl-no-applicable-method");
        return Err(i.signal_data(condition, vec![generic, function.clone(), function]));
    }
    let name = symbol
        .map(|id| i.symbol_name_text(id))
        .unwrap_or_else(|| "--anonymous-lambda".into());
    let options = NativeOptions::current(i)?;
    let code = emit_function_unit(i, &name, l)?;
    let out_path = match out {
        Some(Value::Str(s)) => s.borrow().clone(),
        None | Some(Value::Nil) => {
            let prefix = if let Some(id) = symbol {
                let c_name = Value::Sym(i.q("comp-c-func-name"));
                i.apply(
                    &c_name,
                    vec![Value::Sym(id), Value::string("freefn-"), Value::t()],
                )?
            } else {
                Value::string("comp-lambda-")
            };
            let temp = Value::Sym(i.q("make-temp-file"));
            let file = i.apply(&temp, vec![prefix, Value::Nil, Value::string(".eln")])?;
            let Value::Str(file) = file else {
                return Err(i.wrong_type_mut("stringp", &file));
            };
            file.borrow().clone()
        }
        Some(other) => return Err(i.wrong_type_mut("stringp", other)),
    };
    if let Err(flow) = compile_source_to(i, &code, &out_path, &options) {
        if matches!(out, None | Some(Value::Nil))
            && let Ok(path) = crate::editor::native_path(i, &out_path)
        {
            let _ = std::fs::remove_file(path);
        }
        return Err(flow);
    }
    match load_eln(i, &out_path, false) {
        Ok((unit, _)) => Ok(native_function_in_unit(unit).unwrap_or_else(|| Value::string(out_path))),
        Err(LoadError::Open(e)) => Err(i.error(e)),
        Err(LoadError::Lisp(flow)) => Err(flow),
    }
}

fn f_native_comp_function_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::from_bool(match &a[0] {
        Value::Subr(s) => is_native(s).is_some(),
        // `compiled' Lambdas stand in for GNU's native-compiled defuns
        // (see `subrp') — macros and `.elc' byte-code objects stay nil.
        Value::Lambda(l) => l
            .try_is_native_compiled()
            .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?
            && !l.is_macro,
        _ => false,
    }))
}

fn f_subr_native_lambda_list(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Subr(s) => {
            if let Some(k) = is_native(s) {
                Ok(NATIVES.with(|m| m.borrow().entries[k].arglist.clone()))
            } else {
                Ok(Value::t())
            }
        }
        // Dumped source definitions stand in for native-compiled defuns
        // (`subrp' t), but carry no stored native arglist. Byte-code objects
        // are not subrs and retain the type error.
        Value::Lambda(l) => {
            let native = l
                .try_is_native_compiled()
                .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?;
            if native && !l.is_macro {
                Ok(Value::t())
            } else {
                Err(i.wrong_type_mut("subrp", &a[0]))
            }
        }
        other => Err(i.wrong_type_mut("subrp", &other)),
    }
}

fn f_subr_native_comp_unit(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Subr(s) => {
            if let Some(k) = is_native(s) {
                let u = NATIVES.with(|m| m.borrow().entries[k].unit);
                if u >= 0 {
                    Ok(unit_value(i, u as usize))
                } else {
                    Ok(Value::Nil)
                }
            } else {
                Ok(Value::Nil)
            }
        }
        // Dumped source definitions stand in for native-compiled subrs but
        // have no comp-unit of their own here — answer nil.
        Value::Lambda(l) => {
            let native = l
                .try_is_native_compiled()
                .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?;
            if native && !l.is_macro {
                Ok(Value::Nil)
            } else {
                Err(i.wrong_type_mut("subrp", &a[0]))
            }
        }
        other => Err(i.wrong_type_mut("subrp", &other)),
    }
}

fn f_native_comp_unit_file(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let idx = unit_index(i, &a[0])?;
    UNITS.with(|u| match u.borrow().get(idx) {
        Some(u) => Ok(Value::string(u.path.clone())),
        None => Ok(Value::Nil),
    })
}

fn f_native_comp_unit_set_file(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let idx = unit_index(i, &a[0])?;
    let p = match &a[1] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", &other)),
    };
    UNITS.with(|u| {
        if let Some(u) = u.borrow_mut().get_mut(idx) {
            u.path = p;
        }
    });
    Ok(Value::Nil)
}

fn f_comp_libgccjit_version(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    // remacs emits C and drives the system compiler — no libgccjit.
    Ok(Value::Nil)
}

/// `comp--subr-signature' (SUBR): GNU takes the subr object itself
/// (`CHECK_SUBR' — a symbol naming a subr is NOT resolved) and answers
/// the "NAME(MIN . MAX)" string, where MAX is `many' or `unevalled'
/// for MANY/UNEVALLED arities.
fn f_comp_subr_signature(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let (name, arity) = match &a[0] {
        Value::Subr(s) => (s.name.to_string(), s.arity),
        // Native-compiled Lisp functions report `subrp' t in GNU; dumped
        // source definitions stand in for those. Byte-code functions and
        // macros are not subrs.
        Value::Lambda(l)
            if l
                .try_is_native_compiled()
                .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?
                && !l.is_macro =>
        {
            let name = i
                .lambda_name(l)
                .map(|s| s.to_unicode_lossy())
                .unwrap_or_else(|| "anonymous".to_string());
            (name, signature_lambda_arity(i, l)?)
        }
        other => return Err(i.wrong_type_mut("subrp", other)),
    };
    let (min, max) = match arity {
        Arity::Range { min, max } => (min.to_string(), max.to_string()),
        Arity::Many { min } => (min.to_string(), "many".to_string()),
        Arity::Unevalled => (
            crate::lisp::special::special_form_min_args(i.q(&name)).to_string(),
            "unevalled".to_string(),
        ),
    };
    Ok(Value::string(format!("{name}({min} . {max})")))
}

/// Same argdesc walk as `subr-arity': prefer the packed/list argdesc in
/// `bc_items[0]' for `#[...]' objects, else the Lambda's own arity.
fn signature_lambda_arity(
    i: &mut Interp,
    l: &Rc<crate::lisp::value::Lambda>,
) -> Result<Arity, Flow> {
    if let Some(items) = &l.bc_items {
        let argdesc = items
            .try_borrow()
            .map_err(|_| i.error("Cannot inspect a mutably borrowed byte-code object"))?
            .first()
            .cloned();
        match argdesc {
            Some(Value::Int(n)) => {
                let parsed = crate::lisp::bytecode::parse_argdesc(i, &Value::Int(n));
                let req = u16::try_from(parsed.req).map_err(|_| {
                    i.signal_data(sym::INVALID_FUNCTION, vec![Value::Lambda(l.clone())])
                })?;
                if parsed.has_rest {
                    Ok(Arity::Many { min: req })
                } else {
                    let max = u16::try_from(parsed.reported_max).map_err(|_| {
                        i.signal_data(sym::INVALID_FUNCTION, vec![Value::Lambda(l.clone())])
                    })?;
                    Ok(Arity::Range { min: req, max })
                }
            }
            Some(list @ (Value::Cons(_) | Value::Nil)) => {
                let arity = crate::lisp::builtins::misc::raw_arglist_arity(i, &list)
                    .ok_or_else(|| {
                        i.signal_data(sym::INVALID_FUNCTION, vec![Value::Lambda(l.clone())])
                    })?;
                match arity {
                    crate::lisp::builtins::misc::FunctionArity::Range { min, max } => {
                        let min = u16::try_from(min).map_err(|_| {
                            i.signal_data(sym::INVALID_FUNCTION, vec![Value::Lambda(l.clone())])
                        })?;
                        let max = u16::try_from(max).map_err(|_| {
                            i.signal_data(sym::INVALID_FUNCTION, vec![Value::Lambda(l.clone())])
                        })?;
                        Ok(Arity::Range { min, max })
                    }
                    crate::lisp::builtins::misc::FunctionArity::Many { min } => {
                        let min = u16::try_from(min).map_err(|_| {
                            i.signal_data(sym::INVALID_FUNCTION, vec![Value::Lambda(l.clone())])
                        })?;
                        Ok(Arity::Many { min })
                    }
                    crate::lisp::builtins::misc::FunctionArity::Unevalled => {
                        Ok(Arity::Unevalled)
                    }
                }
            }
            _ => Ok(l.arity()),
        }
    } else {
        Ok(l.arity())
    }
}

/// Pending ctxt source for `comp--compile-ctxt-to-file0' — our own
/// pipeline doesn't need the ctxt builder calls (comp.el's LIMPLE
/// pass targets GNU's ABI), but the trio stays honest.
fn f_comp_init_ctxt(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    CTXT.with(|c| *c.borrow_mut() = Some(String::new()));
    Ok(Value::t())
}

fn f_comp_release_ctxt(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    CTXT.with(|c| *c.borrow_mut() = None);
    Ok(Value::Nil)
}

fn f_comp_compile_ctxt_to_file0(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let path = match &a[0] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", &other)),
    };
    let src = CTXT.with(|c| c.borrow().clone()).unwrap_or_default();
    if src.is_empty() && frontend::has_context(i) {
        frontend::compile_context(i, &path)?;
        return Ok(Value::string(path));
    }
    if src.is_empty() {
        return Err(i.error("Nothing in compilation context to emit"));
    }
    let options = NativeOptions::current(i)?;
    match compile_source_to(i, &src, &path, &options) {
        Ok(()) => Ok(Value::string(path)),
        Err(flow) => Err(flow),
    }
}

/// `comp--install-trampoline' (SUBR-NAME TRAMPOLINE): TRAMPOLINE is an
/// .eln file exporting `comp_trampoline'; install it as SUBR-NAME's
/// definition (advice/late-trampoline machinery).
fn f_comp_install_trampoline(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let name = match &a[0] {
        Value::Sym(id) => i.symbol_name(*id),
        Value::Str(s) => (s.borrow().clone()).to_unicode_lossy(),
        other => return Err(i.wrong_type_mut("symbolp", &other)),
    };
    let file = match &a[1] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", &other)),
    };
    let lib = match unsafe { libloading::Library::new(crate::editor::native_path(i, &file)?) } {
        Ok(l) => l,
        Err(e) => return Err(i.error(format!("Cannot load trampoline: {e}"))),
    };
    let entry: Option<EmEntry> = unsafe { crate::lisp::dynlib::sym(&lib, b"comp_trampoline\0") };
    let Some(entry) = entry else {
        return Err(i.error("Trampoline lacks comp_trampoline entry"));
    };
    core::mem::forget(lib);
    let function = allocate_native_subr(
        -1,
        &name,
        0,
        u32::MAX,
        entry,
        "",
        (Value::Nil, Value::Nil),
    );
    let symbol = i.intern(&name);
    i.fset(symbol, function.clone());
    Ok(function)
}

/// `comp--register-subr'/`-late-register-subr' (NAME C-NAME MINARG
/// MAXARG TYPE REST COMP-U): resolve C_NAME inside COMP-U's handle
/// and install it as the native subr NAME.
fn f_comp_register_subr(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    register_subr_common(i, &a)
}

fn register_subr_common(i: &mut Interp, a: &[Value]) -> EvalResult {
    let name = match &a[0] {
        Value::Sym(id) => i.symbol_name(*id),
        Value::Str(s) => (s.borrow().clone()).to_unicode_lossy(),
        other => return Err(i.wrong_type_mut("symbolp", &other)),
    };
    let cname = match &a[1] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", &other)),
    };
    let min = match &a[2] {
        Value::Int(n) => (*n).max(0) as u32,
        other => return Err(i.wrong_type_mut("fixnump", &other)),
    };
    let mut max = match &a[3] {
        Value::Int(n) => (*n).max(0) as u32,
        _ => u32::MAX,
    };
    if let Some(v) = a.get(5) {
        if !v.is_nil() {
            max = u32::MAX;
        }
    }
    let (unit_idx, entry) = match a.get(6) {
        Some(v) => {
            let idx = unit_index(i, v)?;
            let e = UNITS.with(|us| {
                us.borrow().get(idx).and_then(|u| unsafe {
                    u._lib
                        .get::<EmEntry>(format!("{cname}\0").as_bytes())
                        .ok()
                        .map(|s| *s)
                })
            });
            (idx as i64, e)
        }
        None => (-1, None),
    };
    let Some(entry) = entry else {
        return Err(i.error(format!("Cannot resolve {cname} in comp unit")));
    };
    let function = allocate_native_subr(
        unit_idx,
        &name,
        min,
        max,
        entry,
        "",
        (Value::Nil, Value::Nil),
    );
    define_native_subr(i, &name, function)
}

/// `comp--register-lambda' (RELOC-IDX C-NAME MINARG MAXARG TYPE REST
/// COMP-U): produce the native function object (no fset).
fn f_comp_register_lambda(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let cname = match &a[1] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", &other)),
    };
    let min = match &a[2] {
        Value::Int(n) => (*n).max(0) as u32,
        other => return Err(i.wrong_type_mut("fixnump", &other)),
    };
    let mut max = match &a[3] {
        Value::Int(n) => (*n).max(0) as u32,
        _ => u32::MAX,
    };
    if let Some(v) = a.get(5) {
        if !v.is_nil() {
            max = u32::MAX;
        }
    }
    let unit_idx = match a.get(6) {
        Some(v) => unit_index(i, v)?,
        None => return Err(i.error("comp--register-lambda needs COMP-U")),
    };
    let entry = UNITS.with(|us| {
        us.borrow().get(unit_idx).and_then(|u| unsafe {
            u._lib
                .get::<EmEntry>(format!("{cname}\0").as_bytes())
                .ok()
                .map(|s| *s)
        })
    });
    let Some(entry) = entry else {
        return Err(i.error(format!("Cannot resolve {cname}")));
    };
    Ok(allocate_native_subr(
        unit_idx as i64,
        &cname,
        min,
        max,
        entry,
        "",
        (Value::Nil, Value::Nil),
    ))
}

fn f_comp_native_compiler_options_effective_p(
    _i: &mut Interp,
    _a: crate::lisp::Argv,
) -> EvalResult {
    Ok(Value::from_bool(compiler_available()))
}
fn f_comp_native_driver_options_effective_p(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::from_bool(compiler_available()))
}

// ---------------------------------------------------------------------------
// SUBRS table + install
// ---------------------------------------------------------------------------

pub(crate) const SUBRS: &[Subr] = &[
    S!(
        "native-comp-available-p",
        0,
        0,
        f_native_comp_available_p,
        "Return non-nil if native compilation support is built-in."
    ),
    S!(
        "native-elisp-load",
        1,
        2,
        f_native_elisp_load,
        "Load native elisp code FILENAME."
    ),
    S!(
        "comp-el-to-eln-filename",
        1,
        2,
        f_comp_el_to_eln_filename,
        "Return the absolute .eln file name for source FILENAME."
    ),
    S!(
        "comp-el-to-eln-rel-filename",
        1,
        1,
        f_comp_el_to_eln_rel_filename,
        "Return the relative name of the .eln file for FILENAME."
    ),
    // Startup Lisp wrappers select the C emitter for native output.
    // The Lisp compiler driver remains available for dry runs.
    S!(
        "comp--remacs-native-compile",
        1,
        3,
        f_native_compile,
        "Compile FUNCTION-OR-FILE into native code."
    ),
    S!(
        "comp--remacs-embedded-lisp-directory",
        0,
        1,
        f_comp_embedded_lisp_directory,
        "Return this process's directory of extracted Lisp libraries."
    ),
    S!(
        "native-comp-function-p",
        1,
        1,
        f_native_comp_function_p,
        "Return t if OBJECT is a native-compiled Lisp function."
    ),
    S!(
        "module-function-p",
        1,
        1,
        f_module_function_p,
        "Return t if OBJECT is a function provided via the module API."
    ),
    S!(
        "subr-native-lambda-list",
        1,
        1,
        f_subr_native_lambda_list,
        "Return the lambda list for a native-compiled function."
    ),
    S!(
        "subr-native-comp-unit",
        1,
        1,
        f_subr_native_comp_unit,
        "Return the native compilation unit."
    ),
    S!(
        "native-comp-unit-file",
        1,
        1,
        f_native_comp_unit_file,
        "Return the file of the native compilation unit."
    ),
    S!(
        "native-comp-unit-set-file",
        2,
        2,
        f_native_comp_unit_set_file,
        "Set the file of the native compilation unit."
    ),
    S!(
        "comp-libgccjit-version",
        0,
        0,
        f_comp_libgccjit_version,
        "Return libgccjit version (nil — remacs uses cc)."
    ),
    S!(
        "comp--subr-signature",
        1,
        1,
        f_comp_subr_signature,
        "Support function for internal ABI hashing."
    ),
    S!(
        "comp--init-ctxt",
        0,
        0,
        f_comp_init_ctxt,
        "Initialize the native compiler context."
    ),
    S!(
        "comp--release-ctxt",
        0,
        0,
        f_comp_release_ctxt,
        "Release the native compiler context."
    ),
    S!(
        "comp--compile-ctxt-to-file0",
        1,
        1,
        f_comp_compile_ctxt_to_file0,
        "Compile the current context as native code to file FILENAME."
    ),
    S!(
        "comp--install-trampoline",
        2,
        2,
        f_comp_install_trampoline,
        "Install a TRAMPOLINE for primitive SUBR-NAME."
    ),
    S!(
        "comp--register-subr",
        7,
        7,
        f_comp_register_subr,
        "Register exported subr (called by .eln load code)."
    ),
    S!(
        "comp--late-register-subr",
        7,
        7,
        f_comp_register_subr,
        "Register exported subr at late load phase."
    ),
    S!(
        "comp--register-lambda",
        7,
        7,
        f_comp_register_lambda,
        "Register anonymous lambda from a comp unit."
    ),
    S!(
        "comp-native-compiler-options-effective-p",
        0,
        0,
        f_comp_native_compiler_options_effective_p,
        "Return t if `comp-native-compiler-options' is effective."
    ),
    S!(
        "comp-native-driver-options-effective-p",
        0,
        0,
        f_comp_native_driver_options_effective_p,
        "Return t if `comp-native-driver-options' is effective."
    ),
];

pub(crate) fn install(i: &mut Interp) {
    // GNU advertises the compiled-in backend as `native-compile'.
    // Runtime compiler usability is a separate native-comp-available-p
    // probe; there is no additional `native-comp' feature.
    let f = i.q("native-compile");
    if !i.features.contains(&f) {
        i.features.push(f);
    }
    let dry_run = i.q("comp-dry-run");
    i.obarray.symbol_mut(dry_run).special = true;

    let arities = i.q("comp-subr-arities-h");
    let binding = i.obarray.symbol_mut(arities);
    binding.special = true;
    if matches!(binding.value, Value::Hash(_)) {
        return;
    }
    // Preserve primitive arities the way loadup.el does, so that Lisp
    // compiler passes can still analyze calls to redefined primitives.
    let table = Value::Hash(Rc::new(RefCell::new(LispHash::new(HashTest::Equal)))).tracked();
    let func_arity = super::canonical_subr("func-arity").expect("func-arity is a built-in");
    for symbol in i.obarray.all_ids() {
        if let Value::Subr(subr) = i.symbol_function(symbol) {
            let arity = (func_arity.func)(i, vec![Value::Subr(subr)].into())
                .expect("a primitive has an arity");
            super::hashfn::f_puthash(i, vec![Value::Sym(symbol), arity, table.clone()].into())
                .expect("primitive arities use an ordinary hash table");
        }
    }
    i.obarray.symbol_mut(arities).value = table;
}

fn f_module_function_p(_i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::from_bool(matches!(a[0], Value::ModuleFunction(_))))
}

#[cfg(test)]
mod subr_signature_identity_tests {
    use super::*;
    use crate::lisp::{
        obarray::Obarray,
        value::{Argv, Arity, Subr},
    };

    fn unevalled_special(_: &mut Interp, _: Argv) -> EvalResult {
        Ok(Value::Nil)
    }

    static IF_SUBR: Subr = Subr {
        name: "if",
        arity: Arity::Unevalled,
        func: unevalled_special,
        doc: "",
    };

    #[test]
    fn special_subr_signature_keeps_the_original_symbol_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let special = interp.q("if");
        assert!(interp.obarray.unintern_symbol(special));
        let replacement = interp.intern("if");

        let signature =
            f_comp_subr_signature(&mut interp, vec![Value::Subr(&IF_SUBR)].into()).unwrap();
        let Value::Str(signature) = signature else {
            panic!("expected a signature string");
        };

        assert_ne!(special, replacement);
        assert_eq!(signature.borrow().to_unicode_lossy(), "if(2 . unevalled)");
    }
}
