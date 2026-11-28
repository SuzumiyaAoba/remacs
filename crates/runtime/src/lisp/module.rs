//! GNU dynamic-module hosting. The C ABI is described by include/emacs-module.h.
//! Opaque Lisp handles are scoped to a native call unless the module promotes
//! them to global references. No Lisp heap address crosses the ABI.

mod abi;
mod api;
mod assertions;

pub(crate) use assertions::ThreadState;
pub use assertions::enable_assertions;

use self::abi::{Entry, Finalizer, Handle, Runtime};
use super::{Argv, EvalResult, Flow, Interp, Value};
use rustc_hash::FxHashMap;
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Cleanup(Finalizer, *mut c_void);

impl Drop for Cleanup {
    fn drop(&mut self) {
        unsafe { (self.0)(self.1) }
    }
}

#[derive(Default)]
pub(crate) struct ModuleState {
    handles: Rc<Handles>,
    finalizers: Rc<RefCell<Vec<Cleanup>>>,
}

impl ModuleState {
    pub(crate) fn has_global_refs(&self) -> bool {
        !self.handles.global.borrow().entries.is_empty()
    }

    pub(crate) fn visit_roots(&self, mut visit: impl FnMut(&Value)) {
        for value in self.handles.local.borrow().values() {
            visit(value);
        }
        for reference in self.handles.global.borrow().entries.values() {
            visit(&reference.value);
        }
    }

    pub(crate) fn finalize(&self) {
        let deferred = std::mem::take(&mut *self.finalizers.borrow_mut());
        drop(deferred);
    }
}

#[derive(Default)]
struct Handles {
    local: RefCell<FxHashMap<usize, Value>>,
    global: RefCell<GlobalRefs>,
}

struct GlobalRef {
    value: Value,
    hash: u32,
    count: isize,
}

#[derive(Default)]
struct GlobalRefs {
    entries: FxHashMap<usize, GlobalRef>,
    by_hash: FxHashMap<u32, Vec<usize>>,
}

impl GlobalRefs {
    fn acquire(&mut self, i: &mut Interp, value: Value) -> Result<Handle, Flow> {
        let hash = super::builtins::strfn::builtin_hash_code(i, &value, super::HashTest::Eq)?;
        let bucket = self.by_hash.entry(hash).or_default();
        for &id in bucket.iter() {
            let reference = self.entries.get_mut(&id).expect("indexed global reference");
            if super::builtins::eq_values_with_interp(i, &reference.value, &value) {
                reference.count = reference.count.checked_add(1).ok_or_else(|| {
                    let condition = i.q("overflow-error");
                    i.signal_data(condition, vec![])
                })?;
                return Ok(id as Handle);
            }
        }
        let id = next_handle();
        self.entries.insert(
            id,
            GlobalRef {
                value,
                hash,
                count: 1,
            },
        );
        bucket.push(id);
        Ok(id as Handle)
    }

    fn release(&mut self, id: usize) -> bool {
        let Some(reference) = self.entries.get_mut(&id) else {
            return false;
        };
        reference.count -= 1;
        if reference.count == 0 {
            let hash = reference.hash;
            self.entries.remove(&id);
            let bucket = self
                .by_hash
                .get_mut(&hash)
                .expect("indexed global reference");
            bucket.retain(|&other| other != id);
            if bucket.is_empty() {
                self.by_hash.remove(&hash);
            }
        }
        true
    }
}

fn next_handle() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("exhausted module value handles")
}

struct ForeignData {
    data: Cell<*mut c_void>,
    finalizer: Cell<Option<Finalizer>>,
    queue: Weak<RefCell<Vec<Cleanup>>>,
}

impl ForeignData {
    fn new(i: &Interp, data: *mut c_void, finalizer: Option<Finalizer>) -> Self {
        Self {
            data: Cell::new(data),
            finalizer: Cell::new(finalizer),
            queue: Rc::downgrade(&i.modules.finalizers),
        }
    }
}

impl Drop for ForeignData {
    fn drop(&mut self) {
        if let Some(finalizer) = self.finalizer.take() {
            let cleanup = Cleanup(finalizer, self.data.get());
            if let Some(queue) = self.queue.upgrade() {
                queue.borrow_mut().push(cleanup);
            }
        }
    }
}

pub struct UserPointer(ForeignData);

pub struct ModuleFunction {
    entry: Entry,
    data: ForeignData,
    pub(crate) min: isize,
    pub(crate) max: isize,
    pub(crate) documentation: Value,
    pub(crate) interactive: RefCell<Value>,
}

impl ModuleFunction {
    pub(crate) fn description(&self) -> super::text::EmacsText {
        use super::text::EmacsText;
        let mut name = EmacsText::from(format!("at {:p}", self.entry as *const ()));
        let mut file: Option<EmacsText> = None;
        #[cfg(unix)]
        unsafe {
            use std::os::unix::ffi::OsStrExt;
            let native_text = |p| {
                EmacsText::from_os_str(std::ffi::OsStr::from_bytes(CStr::from_ptr(p).to_bytes()))
            };
            let mut info = std::mem::MaybeUninit::<libc::Dl_info>::uninit();
            if libc::dladdr(self.entry as *const c_void, info.as_mut_ptr()) != 0 {
                let info = info.assume_init();
                if !info.dli_sname.is_null() {
                    name = native_text(info.dli_sname);
                }
                if !info.dli_fname.is_null() {
                    file = Some(native_text(info.dli_fname));
                }
            }
        }
        let mut text = EmacsText::from("#<module function ");
        text.push_str(&name);
        let data = self.data.data.get();
        if !data.is_null() {
            text.push_str(format!(" with data {data:p}"));
        }
        if let Some(file) = file {
            text.push_str(" from ");
            text.push_str(&file);
        }
        text.push('>');
        text
    }
}

impl UserPointer {
    pub(crate) fn description(&self) -> String {
        let fin = self
            .0
            .finalizer
            .get()
            .map_or(std::ptr::null(), |f| f as *const ());
        format!("#<user-ptr ptr={:p} finalizer={fin:p}>", self.0.data.get())
    }
}

type LocalRefs = Rc<RefCell<Vec<usize>>>;

/// The private state remains on the invoking Lisp stack.
/// Nested Lisp/module calls get independent local handles and nonlocal exits.
struct Call {
    interp: *mut Interp,
    handles: Rc<Handles>,
    locals: LocalRefs,
    pending: RefCell<Option<Flow>>,
}

impl Call {
    fn new(i: &mut Interp) -> Self {
        let handles = i.modules.handles.clone();
        Self {
            interp: i,
            handles,
            locals: LocalRefs::default(),
            pending: RefCell::new(None),
        }
    }

    fn local(&self, value: Value) -> Handle {
        let id = next_handle();
        self.handles.local.borrow_mut().insert(id, value);
        self.locals.borrow_mut().push(id);
        id as Handle
    }

    fn value(&self, i: &mut Interp, handle: Handle) -> EvalResult {
        let key = handle as usize;
        assertions::check_value(&self.handles, key);
        self.handles
            .local
            .borrow()
            .get(&key)
            .cloned()
            .or_else(|| {
                self.handles
                    .global
                    .borrow()
                    .entries
                    .get(&key)
                    .map(|r| r.value.clone())
            })
            .ok_or_else(|| i.error("Invalid module value reference"))
    }

    fn finish(
        &self,
        i: &mut Interp,
        on_return: impl FnOnce(&mut Interp) -> EvalResult,
    ) -> EvalResult {
        let pending = self.pending.borrow_mut().take();
        if let Some(flow) = pending {
            match flow {
                Flow::Signal(signal) => Err(i.signal_condition(signal.condition)),
                Flow::Throw(tag, value) => {
                    super::builtins::evalfn::f_throw(i, vec![tag, value].into())
                }
                other => Err(other),
            }
        } else {
            on_return(i)
        }
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let mut values = self.handles.local.borrow_mut();
        for id in self.locals.borrow_mut().drain(..) {
            values.remove(&id);
        }
    }
}

pub(crate) fn invoke(i: &mut Interp, function: &Rc<ModuleFunction>, args: &Argv) -> EvalResult {
    let n = args.len() as isize;
    if n < function.min || function.max >= 0 && n > function.max {
        return Err(i.signal_data(
            super::sym::WRONG_NUMBER_OF_ARGUMENTS,
            vec![
                Value::ModuleFunction(function.clone()),
                Value::Int(n as i128),
            ],
        ));
    }
    let call = Call::new(i);
    let mut values: Vec<_> = args.iter().map(|v| call.local(v.clone())).collect();
    let args = if values.is_empty() {
        std::ptr::null_mut()
    } else {
        values.as_mut_ptr()
    };
    assertions::with_environment(&call, |env| {
        let result = unsafe { (function.entry)(env, n, args, function.data.data.get()) };
        i.maybe_quit()?;
        call.finish(i, |i| call.value(i, result))
    })
}

pub(crate) const FILE_SUFFIX: &str = if cfg!(target_os = "macos") {
    ".dylib"
} else if cfg!(windows) {
    ".dll"
} else {
    ".so"
};

pub(crate) const LOAD_SUFFIXES: &[&str] = if cfg!(target_os = "macos") {
    &[".so", ".dylib", ".elc", ".el"]
} else if cfg!(windows) {
    &[".dll", ".elc", ".el"]
} else {
    &[".so", ".elc", ".el"]
};

pub(crate) fn is_module_file(path: &super::text::EmacsStr) -> bool {
    path.ends_with(FILE_SUFFIX) || cfg!(target_os = "macos") && path.ends_with(".so")
}

pub(crate) fn load(i: &mut Interp, file: &Value) -> EvalResult {
    let name =
        super::load::filename_text(i, file)?.ok_or_else(|| i.wrong_type_mut("stringp", file))?;
    let path = crate::editor::native_path(i, &name)?;
    #[cfg(unix)]
    let library = unsafe {
        libloading::os::unix::Library::open(Some(&path), libloading::os::unix::RTLD_LAZY)
            .map(libloading::Library::from)
    };
    #[cfg(not(unix))]
    let library = unsafe { libloading::Library::new(&path) };
    let library = library.map_err(|error| {
        let symbol = i.q("module-open-failed");
        i.signal_data(symbol, vec![file.clone(), Value::string(error.to_string())])
    })?;
    // As in GNU, a successfully opened module stays mapped for the life
    // of the process. Its constructors or init may already have created
    // workers and callbacks, including on an initialization error.
    let library = std::mem::ManuallyDrop::new(library);
    type Init = unsafe extern "C-unwind" fn(*mut Runtime) -> libc::c_int;
    let init = unsafe {
        if library
            .get::<*mut c_void>(b"plugin_is_GPL_compatible\0")
            .is_err()
        {
            let symbol = i.q("module-not-gpl-compatible");
            return Err(i.signal_data(symbol, vec![file.clone()]));
        }
        *library.get::<Init>(b"emacs_module_init\0").map_err(|_| {
            let symbol = i.q("missing-module-init-function");
            i.signal_data(symbol, vec![file.clone()])
        })?
    };
    let call = Call::new(i);
    assertions::with_environment(&call, |env| {
        assertions::with_runtime(env, |runtime| {
            let rc = unsafe { init(runtime) };
            i.maybe_quit()?;
            if rc != 0 {
                let symbol = i.q("module-init-failed");
                return Err(i.signal_data(symbol, vec![file.clone(), Value::Int(rc.into())]));
            }
            call.finish(i, |_| Ok(Value::t()))
        })
    })
}
