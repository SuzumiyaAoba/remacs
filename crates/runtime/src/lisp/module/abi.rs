//! Slot order is the prefix-compatible GNU emacs_env_31 ABI.

use super::{Call, api};
use libc::{c_char, c_int, c_void, timespec};

pub(super) type Handle = *mut c_void;
pub(super) type Entry =
    unsafe extern "C-unwind" fn(*mut Environment, isize, *mut Handle, *mut c_void) -> Handle;
pub(super) type Finalizer = unsafe extern "C-unwind" fn(*mut c_void);

#[repr(C)]
pub(super) struct Runtime {
    size: isize,
    environment: *mut Environment,
    get_environment: unsafe extern "C-unwind" fn(*mut Runtime) -> *mut Environment,
}

impl Runtime {
    pub(super) fn new(env: *mut Environment) -> Self {
        unsafe extern "C-unwind" fn get(runtime: *mut Runtime) -> *mut Environment {
            super::assertions::check_runtime(runtime);
            unsafe { (*runtime).environment }
        }
        Self {
            size: size_of::<Self>() as isize,
            environment: env,
            get_environment: get,
        }
    }
}

macro_rules! environment {
    ($($slot:ident ($($arg:ty),*) -> $ret:ty;)+) => {
        #[repr(C)]
        pub(super) struct Environment {
            size: isize,
            pub(super) private: *const Call,
            $($slot: unsafe extern "C-unwind" fn(*mut Environment, $($arg),*) -> $ret,)+
        }
        impl Environment {
            pub(super) fn new(private: &Call) -> Self {
                Self { size: size_of::<Self>() as isize, private, $($slot: api::$slot,)+ }
            }
        }
    }
}

environment! {
    make_global_ref(Handle) -> Handle;
    free_global_ref(Handle) -> ();
    non_local_exit_check() -> c_int;
    non_local_exit_clear() -> ();
    non_local_exit_get(*mut Handle, *mut Handle) -> c_int;
    non_local_exit_signal(Handle, Handle) -> ();
    non_local_exit_throw(Handle, Handle) -> ();
    make_function(isize, isize, Entry, *const c_char, *mut c_void) -> Handle;
    funcall(Handle, isize, *mut Handle) -> Handle;
    intern(*const c_char) -> Handle;
    type_of(Handle) -> Handle;
    is_not_nil(Handle) -> bool;
    eq(Handle, Handle) -> bool;
    extract_integer(Handle) -> i64;
    make_integer(i64) -> Handle;
    extract_float(Handle) -> f64;
    make_float(f64) -> Handle;
    copy_string_contents(Handle, *mut c_char, *mut isize) -> bool;
    make_string(*const c_char, isize) -> Handle;
    make_user_ptr(Option<Finalizer>, *mut c_void) -> Handle;
    get_user_ptr(Handle) -> *mut c_void;
    set_user_ptr(Handle, *mut c_void) -> ();
    get_user_finalizer(Handle) -> Option<Finalizer>;
    set_user_finalizer(Handle, Option<Finalizer>) -> ();
    vec_get(Handle, isize) -> Handle;
    vec_set(Handle, isize, Handle) -> ();
    vec_size(Handle) -> isize;
    should_quit() -> bool;
    process_input() -> c_int;
    extract_time(Handle) -> timespec;
    make_time(timespec) -> Handle;
    extract_big_integer(Handle, *mut c_int, *mut isize, *mut usize) -> bool;
    make_big_integer(c_int, isize, *const usize) -> Handle;
    get_function_finalizer(Handle) -> Option<Finalizer>;
    set_function_finalizer(Handle, Option<Finalizer>) -> ();
    open_channel(Handle) -> c_int;
    make_interactive(Handle, Handle) -> ();
    make_unibyte_string(*const c_char, isize) -> Handle;
}
