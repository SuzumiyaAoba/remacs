//! Optional GNU module contract checks. Each Lisp stack owns its list of
//! live interfaces. Checked public C interfaces retain unique addresses.

use super::abi::{Environment, Runtime};
use super::{Call, Handles, LocalRefs};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Enable GNU's module diagnostics at program startup, before loading modules.
pub fn enable_assertions() {
    ENABLED.store(true, Ordering::Relaxed);
}

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Environment,
    Runtime,
}

struct Interface {
    kind: Kind,
    address: usize,
    locals: Option<LocalRefs>,
}

#[derive(Default)]
pub(crate) struct ThreadState(Option<Rc<RefCell<Vec<Interface>>>>);

thread_local! {
    static CURRENT: RefCell<ThreadState> = const { RefCell::new(ThreadState(None)) };
    static LISP_THREAD: Cell<bool> = const { Cell::new(false) };
}

impl ThreadState {
    pub(crate) fn take() -> Self {
        CURRENT.take()
    }

    pub(crate) fn install(self) {
        CURRENT.set(self);
    }
}

struct Scope(Rc<RefCell<Vec<Interface>>>);

impl Scope {
    fn enter(interface: Interface) -> Self {
        LISP_THREAD.set(true);
        let stack =
            CURRENT.with_borrow_mut(|state| state.0.get_or_insert_with(Default::default).clone());
        stack.borrow_mut().push(interface);
        Self(stack)
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        // A suspended coroutine can be destroyed while another stack is
        // current. Remove the interface from the stack that registered it.
        self.0.borrow_mut().pop();
    }
}

fn with_interface<T, R>(
    mut object: T,
    kind: Kind,
    locals: impl FnOnce() -> Option<LocalRefs>,
    invoke: impl FnOnce(*mut T) -> R,
) -> R {
    if !enabled() {
        return invoke(&mut object);
    }
    // GNU keeps the public vtable address unique even after scope exit.
    // Only the vtable is retained. The stack owns all Lisp references.
    let pointer: *mut T = Box::leak(Box::new(object));
    let _scope = Scope::enter(Interface {
        kind,
        address: pointer as usize,
        locals: locals(),
    });
    invoke(pointer)
}

pub(super) fn with_environment<R>(call: &Call, invoke: impl FnOnce(*mut Environment) -> R) -> R {
    with_interface(
        Environment::new(call),
        Kind::Environment,
        || Some(call.locals.clone()),
        invoke,
    )
}

pub(super) fn with_runtime<R>(env: *mut Environment, invoke: impl FnOnce(*mut Runtime) -> R) -> R {
    with_interface(Runtime::new(env), Kind::Runtime, || None, invoke)
}

#[cold]
fn abort(message: fmt::Arguments<'_>) -> ! {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "Emacs module assertion: {message}"
    );
    // Modules can leave diagnostics buffered in C stdio before an API call.
    unsafe { libc::fflush(std::ptr::null_mut()) };
    std::process::abort();
}

fn with_stack<R>(inspect: impl FnOnce(&[Interface]) -> R) -> R {
    CURRENT.with_borrow(|state| match &state.0 {
        Some(stack) => inspect(&stack.borrow()),
        None => inspect(&[]),
    })
}

fn find_interface(kind: Kind, address: usize) -> Result<(), usize> {
    with_stack(|stack| {
        let mut count = 0;
        for interface in stack.iter().filter(|entry| entry.kind == kind) {
            if interface.address == address {
                return Ok(());
            }
            count += 1;
        }
        Err(count)
    })
}

fn check_interface(kind: Kind, address: usize) {
    if !enabled() {
        return;
    }
    if !LISP_THREAD.get() {
        abort(format_args!(
            "Module function called from outside the current Lisp thread"
        ));
    }
    if crate::lisp::memory::is_collecting() {
        abort(format_args!(
            "Module function called during garbage collection"
        ));
    }
    if let Err(count) = find_interface(kind, address) {
        let (name, plural) = match kind {
            Kind::Environment => ("Environment", "environments"),
            Kind::Runtime => ("Runtime", "runtimes"),
        };
        abort(format_args!(
            "{name} pointer not found in list of {count} {plural}"
        ));
    }
}

pub(super) fn check_environment(env: *mut Environment) {
    check_interface(Kind::Environment, env as usize);
}

pub(super) fn check_runtime(runtime: *mut Runtime) {
    check_interface(Kind::Runtime, runtime as usize);
}

fn find_local(id: usize) -> Result<(), (usize, usize)> {
    with_stack(|stack| {
        let mut environments = 0;
        let mut values = 0;
        for locals in stack.iter().filter_map(|entry| entry.locals.as_ref()) {
            let locals = locals.borrow();
            if locals.contains(&id) {
                return Ok(());
            }
            environments += 1;
            values += locals.len();
        }
        Err((values, environments))
    })
}

pub(super) fn check_value(handles: &Handles, id: usize) {
    if !enabled() {
        return;
    }
    let globals = handles.global.borrow();
    if !globals.entries.contains_key(&id) {
        if let Err((locals, environments)) = find_local(id) {
            let values = locals + globals.entries.len();
            abort(format_args!(
                "Emacs value not found in {values} values of {environments} environments"
            ));
        }
    }
}

pub(super) fn missing_global(handles: &Handles) -> ! {
    let count = handles.global.borrow().entries.len();
    abort(format_args!(
        "Global value was not found in list of {count} globals"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(address: usize, locals: &[usize]) -> Scope {
        Scope::enter(Interface {
            kind: Kind::Environment,
            address,
            locals: Some(Rc::new(RefCell::new(locals.to_vec()))),
        })
    }

    #[test]
    fn checked_interfaces_and_local_refs_follow_lisp_stack_switches() {
        let runtime = Scope::enter(Interface {
            kind: Kind::Runtime,
            address: 1,
            locals: None,
        });
        let outer = environment(2, &[10, 11]);
        let nested = environment(3, &[12]);
        assert_eq!(find_interface(Kind::Runtime, 1), Ok(()));
        assert_eq!(find_interface(Kind::Environment, 1), Err(2));
        assert_eq!(find_local(10), Ok(()));
        assert_eq!(find_local(13), Err((3, 2)));
        drop(nested);
        assert_eq!(find_local(12), Err((2, 1)));

        let main = ThreadState::take();
        let worker = environment(4, &[20]);
        assert_eq!(find_interface(Kind::Runtime, 1), Err(0));
        assert_eq!(find_local(10), Err((1, 1)));
        let parked_worker = ThreadState::take();
        main.install();
        drop(worker);
        assert_eq!(find_interface(Kind::Environment, 2), Ok(()));
        assert_eq!(find_local(20), Err((2, 1)));
        drop(outer);
        drop(runtime);
        parked_worker.install();
        assert_eq!(find_interface(Kind::Environment, 4), Err(0));
        assert_eq!(find_local(20), Err((0, 0)));
    }
}
