//! File-system notification primitives, a port of GNU `src/kqueue.c`
//! (plus `insert-special-event` delivery and the `special-event-map'
//! dispatch GNU's keyboard loop performs).
//!
//! Events from the kernel kqueue fd are collected on a reader thread
//! into `KERNEL_EVENTS'; the Lisp thread drains them in the
//! `sleep-firing-timers' wait loop (the remacs equivalent of GNU's
//! `kbd_buffer_store_event' + command-loop dispatch).

use crate::lisp::text::{EmacsStr, EmacsText};
use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::{S, want_list, want_string};
use crate::lisp::error::{EvalResult, Flow};
use crate::lisp::obarray::sym;
use crate::lisp::value::{SymId, Value};

// kqueue vnode note flags (FreeBSD/macOS <sys/event.h>).
const NOTE_DELETE: u32 = 0x0001;
const NOTE_WRITE: u32 = 0x0002;
const NOTE_EXTEND: u32 = 0x0004;
const NOTE_ATTRIB: u32 = 0x0008;
const NOTE_LINK: u32 = 0x0010;
const NOTE_RENAME: u32 = 0x0020;
const NOTE_REVOKE: u32 = 0x0040;

// kqueue() itself is only real on BSD-ish targets; elsewhere the
// primitives report GNU's "File watching is not available" error.
#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const HAVE_KQUEUE: bool = true;
#[cfg(not(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
const HAVE_KQUEUE: bool = false;

// ---------------------------------------------------------------------------
// Global kernel-side state
// ---------------------------------------------------------------------------

/// The process-lifetime shared kqueue fd (GNU's `kqueuefd').
/// Keep it alive with the once-started reader, even without active watches.
/// Closing it at the last watch would stop the reader permanently.
static KQ_FD: AtomicI32 = AtomicI32::new(-1);
/// Kernel registrations outlive individual reads but not their Lisp
/// watches. Use the registration ID in kernel events and Lisp callbacks
/// because the OS can reuse the file descriptor while notifications wait.
static NEXT_REGISTRATION: AtomicUsize = AtomicUsize::new(1);
static KERNEL_EVENTS: Mutex<KernelEvents> = Mutex::new(KernelEvents {
    active: HashSet::with_hasher(std::hash::BuildHasherDefault::new()),
    pending: Vec::new(),
});
static KQ_THREAD_ONCE: OnceLock<()> = OnceLock::new();

struct KernelEvents {
    active: HashSet<usize, std::hash::BuildHasherDefault<rustc_hash::FxHasher>>,
    pending: Vec<(usize, u32)>,
}

struct Registration {
    id: usize,
    _file: OwnedFd,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut events = KERNEL_EVENTS.lock().unwrap();
        events.active.remove(&self.id);
        events.pending.retain(|(id, _)| *id != self.id);
    }
}

#[derive(Clone)]
pub(crate) struct DirEnt {
    ino: u64,
    name: EmacsText,
    /// mtime in nanoseconds since epoch.
    mtime_ns: i64,
    /// ctime (status-change) in nanoseconds since epoch.
    ctime_ns: i64,
    size: u64,
}

/// A `kqueue' watch (GNU's watch_object: (descriptor file flags
/// callback [dir-list])).
pub(crate) struct KqWatch {
    registration: Registration,
    cancelled: Rc<Cell<bool>>,
    file: EmacsText,
    native_path: PathBuf,
    file_coding: Option<SymId>,
    callback: Value,
    /// `Some' for directory watches: last directory listing.
    dir_list: Option<Vec<DirEnt>>,
}

/// Interp-side watch table (GNU's `watch_list').
pub struct FnState {
    watches: Vec<KqWatch>,
    pending_notifications: VecDeque<PendingNotification>,
}

struct PendingNotification {
    cancelled: Rc<Cell<bool>>,
    event: Value,
}

impl FnState {
    pub(crate) fn has_dump_resources(&self) -> bool {
        !self.watches.is_empty() || !self.pending_notifications.is_empty()
    }

    pub fn new() -> Self {
        FnState {
            watches: Vec::new(),
            pending_notifications: VecDeque::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// kqueue plumbing
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod sys {
    // O_EVTONLY on macOS; elsewhere falls back to O_RDONLY.
    pub const O_EVTONLY: i32 = 0x8000;
    pub const O_SYMLINK: i32 = 0x200000;
}
#[cfg(not(target_os = "macos"))]
mod sys {
    pub const O_EVTONLY: i32 = 0;
    pub const O_SYMLINK: i32 = 0;
}

fn ensure_kqueue() -> i32 {
    let cur = KQ_FD.load(Ordering::SeqCst);
    if cur >= 0 {
        return cur;
    }
    if !HAVE_KQUEUE {
        return -1;
    }
    let fd = unsafe { libc::kqueue() };
    if fd < 0 {
        return -1;
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        unsafe { libc::close(fd) };
        return -1;
    }
    if KQ_FD
        .compare_exchange(-1, fd, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        unsafe { libc::close(fd) };
        return KQ_FD.load(Ordering::SeqCst);
    }
    KQ_THREAD_ONCE.get_or_init(|| {
        std::thread::Builder::new()
            .name("filenotify-kqueue".into())
            .spawn(kq_reader_loop)
            .ok();
    });
    fd
}

fn kq_reader_loop() {
    loop {
        let kq = KQ_FD.load(Ordering::SeqCst);
        if kq < 0 {
            return;
        }
        let mut evs: [libc::kevent; 16] = unsafe { std::mem::zeroed() };
        let n = unsafe {
            libc::kevent(
                kq,
                std::ptr::null(),
                0,
                evs.as_mut_ptr(),
                evs.len() as i32,
                std::ptr::null(),
            )
        };
        if n <= 0 {
            if n < 0 && KQ_FD.load(Ordering::SeqCst) != kq {
                continue; // fd was recycled
            }
            if n < 0 {
                // kqueue fd closed — retry after a tick; if it stays
                // closed the watches are gone and we simply sleep.
                std::thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
            continue;
        }
        let mut events = KERNEL_EVENTS.lock().unwrap();
        for ev in &evs[..n as usize] {
            let id = ev.udata as usize;
            if ev.filter == libc::EVFILT_VNODE as i16 && events.active.contains(&id) {
                events.pending.push((id, ev.fflags));
            }
        }
    }
}

fn register_watch_fd(kq: i32, fd: i32, fflags: u32, id: usize) -> i32 {
    let kev = libc::kevent {
        ident: fd as usize,
        filter: libc::EVFILT_VNODE as i16,
        flags: (libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR) as u16,
        fflags,
        data: 0,
        udata: id as *mut libc::c_void,
    };
    unsafe { libc::kevent(kq, &kev, 1, std::ptr::null_mut(), 0, std::ptr::null()) }
}

fn directory_listing(
    dir: &Path,
    mut decode: impl FnMut(&std::ffi::OsStr) -> Result<EmacsText, Flow>,
) -> Result<Vec<DirEnt>, Flow> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(md) = std::fs::symlink_metadata(entry.path()) {
                out.push(DirEnt {
                    ino: md.ino(),
                    name: decode(&entry.file_name())?,
                    mtime_ns: md.mtime() * 1_000_000_000 + md.mtime_nsec(),
                    ctime_ns: md.ctime() * 1_000_000_000 + md.ctime_nsec(),
                    size: md.len(),
                });
            }
        }
    }
    Ok(out)
}

fn watch_directory_listing(
    i: &mut crate::lisp::eval::Interp,
    dir: &Path,
    coding: Option<SymId>,
) -> Result<Vec<DirEnt>, Flow> {
    directory_listing(dir, |name| {
        let decoded =
            super::misc::decode_file_name_bytes_using(i, name.as_bytes(), coding.map(Value::Sym))?;
        want_string(i, &decoded)
    })
}

// ---------------------------------------------------------------------------
// Lisp helpers
// ---------------------------------------------------------------------------

fn intern(i: &mut crate::lisp::eval::Interp, s: &str) -> SymId {
    i.q(s)
}

fn file_notify_error(i: &mut crate::lisp::eval::Interp, data: crate::lisp::Argv) -> Flow {
    let s = intern(i, "file-notify-error");
    i.signal_data(s, data.as_slice().to_vec())
}

fn call_lisp(i: &mut crate::lisp::eval::Interp, f: &str, args: Vec<Value>) -> Result<Value, Flow> {
    let fun = Value::Sym(i.intern(f));
    i.apply(&fun, args)
}

fn car_safe(v: &Value) -> Value {
    match v {
        Value::Cons(c) => c.borrow().car.clone(),
        _ => Value::Nil,
    }
}

/// Dispatch a lispy special event the way GNU's command loop does:
/// look up `(car EVENT)' in `special-event-map' and call the binding
/// with EVENT.  Used by `insert-special-event' and the filenotify
/// event pump (GNU dispatches on the next event read; a batch
/// interpreter has no read loop, so we dispatch synchronously).
pub(crate) fn dispatch_special_event(
    i: &mut crate::lisp::eval::Interp,
    event: &Value,
) -> EvalResult {
    let key = car_safe(event);
    if key.is_nil() {
        return Ok(Value::Nil);
    }
    let sem = intern(i, "special-event-map");
    let map = i.symbol_value(sem);
    if map.is_nil() {
        return Ok(Value::Nil);
    }
    let lookup = Value::Sym(intern(i, "lookup-key"));
    let vec = match &key {
        Value::Sym(s) => Value::vector(vec![Value::Sym(*s)]),
        _ => return Ok(Value::Nil),
    };
    let binding = i.apply(&lookup, vec![map, vec, Value::t()])?;
    if binding.is_nil() || matches!(binding, Value::Sym(s) if s == sym::UNBOUND) {
        return Ok(Value::Nil);
    }
    i.apply(&binding, vec![event.clone()])
}

fn f_insert_special_event(i: &mut crate::lisp::eval::Interp, a: crate::lisp::Argv) -> EvalResult {
    if !matches!(&a[0], Value::Cons(_)) {
        return Err(i.wrong_type_mut("consp", &a[0]));
    }
    // GNU: check that the event kind has a binding in special-event-map.
    let key = car_safe(&a[0]);
    let sem = intern(i, "special-event-map");
    let map = i.symbol_value(sem);
    let lookup = Value::Sym(intern(i, "lookup-key"));
    let vec = match &key {
        Value::Sym(s) => Value::vector(vec![Value::Sym(*s)]),
        _ => return Ok(Value::Nil),
    };
    let binding = i.apply(&lookup, vec![map, vec, Value::t()])?;
    if binding.is_nil() || matches!(binding, Value::Sym(s) if s == sym::UNBOUND) {
        return Err(i.error_obj("Invalid special event kind", &key));
    }
    // GNU queues the event for the next command-loop iteration; batch
    // remacs dispatches synchronously.
    i.apply(&binding, vec![a[0].clone()])
}

// ---------------------------------------------------------------------------
// kqueue DEFUNs
// ---------------------------------------------------------------------------

fn flag_sym(i: &mut crate::lisp::eval::Interp, name: &str) -> Value {
    Value::Sym(intern(i, name))
}

/// `directory-file-name' equivalent (trim trailing /, keep all-/').
fn f_kqueue_add_watch(i: &mut crate::lisp::eval::Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU normalizes the file through the filename handlers before it
    // checks existence, and reports a missing file before invalid flags.
    let expanded = crate::editor::f_expand_file_name(i, vec![a[0].clone()].into())?;
    let filename = crate::editor::f_directory_file_name(i, vec![expanded].into())?;
    let file = want_string(i, &filename)?;
    if crate::editor::f_file_exists_p(i, vec![filename.clone()].into())?.is_nil() {
        // GNU reports through `report_file_error': the file-missing
        // condition carries (MESSAGE STRERROR FILENAME).
        let fm = intern(i, "file-missing");
        return Err(i.signal_data(
            fm,
            vec![
                Value::string("File does not exist"),
                Value::string("No such file or directory"),
                Value::string(file.clone()),
            ],
        ));
    }

    let native_path = crate::editor::coded_native_path(i, &filename)?;
    let file_coding = super::misc::file_name_coding_system(i).and_then(|value| i.sym_id(&value));
    let flags = want_list(i, &a[1])?;
    let callback = a[2].clone();
    let fp = call_lisp(i, "functionp", vec![callback.clone()])?;
    if fp.is_nil() {
        return Err(i.wrong_type_mut("invalid-function", &callback));
    }

    if !HAVE_KQUEUE {
        return Err(file_notify_error(
            i,
            vec![Value::string("File watching is not available"), Value::Nil].into(),
        ));
    }
    let kq = ensure_kqueue();
    if kq < 0 {
        return Err(file_notify_error(
            i,
            vec![Value::string("File watching is not available"), Value::Nil].into(),
        ));
    }

    // Assemble note flags from the flags list.
    let mut has = |name: &str| flags.iter().any(|f| i.sym_id(f) == Some(intern(i, name)));
    let mut fflags = 0u32;
    if has("delete") {
        fflags |= NOTE_DELETE;
    }
    if has("write") {
        fflags |= NOTE_WRITE;
    }
    if has("extend") {
        fflags |= NOTE_EXTEND;
    }
    if has("attrib") {
        fflags |= NOTE_ATTRIB;
    }
    if has("link") {
        fflags |= NOTE_LINK;
    }
    if has("rename") {
        fflags |= NOTE_RENAME;
    }
    if has("revoke") {
        fflags |= NOTE_REVOKE;
    }

    // Open the file the way GNU does (O_EVTONLY|O_SYMLINK preferred).
    let cpath = std::ffi::CString::new(native_path.as_os_str().as_bytes())
        .map_err(|_| i.error("File name contains NUL"))?;
    let mut oflags = libc::O_NONBLOCK | libc::O_CLOEXEC | sys::O_EVTONLY;
    if sys::O_SYMLINK != 0 {
        oflags |= sys::O_SYMLINK;
    } else {
        oflags |= libc::O_NOFOLLOW;
    }
    if sys::O_EVTONLY == 0 {
        oflags |= libc::O_RDONLY;
    }
    let fd = unsafe { libc::open(cpath.as_ptr(), oflags) };
    if fd < 0 {
        return Err(crate::editor::report_file_errno(
            i,
            "File cannot be opened",
            vec![filename],
            &std::io::Error::last_os_error(),
        ));
    }

    let registration = Registration {
        id: NEXT_REGISTRATION.fetch_add(1, Ordering::Relaxed),
        _file: unsafe { OwnedFd::from_raw_fd(fd) },
    };
    KERNEL_EVENTS.lock().unwrap().active.insert(registration.id);
    if register_watch_fd(kq, fd, fflags, registration.id) < 0 {
        return Err(crate::editor::report_file_errno(
            i,
            "Cannot watch file",
            vec![filename],
            &std::io::Error::last_os_error(),
        ));
    }

    let dir_list = if crate::editor::f_file_directory_p(i, vec![filename].into())?.truthy() {
        Some(watch_directory_listing(i, &native_path, file_coding)?)
    } else {
        None
    };
    let watch = KqWatch {
        registration,
        cancelled: Rc::default(),
        file: file.clone(),
        callback: callback.clone(),
        native_path,
        file_coding,
        dir_list,
    };
    let descriptor = watch.desc();
    i.filenotify.watches.push(watch);
    Ok(Value::Int(descriptor))
}

fn find_watch_pos(state: &FnState, desc: i128) -> Option<usize> {
    state.watches.iter().position(|w| w.desc() == desc)
}

fn f_kqueue_rm_watch(i: &mut crate::lisp::eval::Interp, a: crate::lisp::Argv) -> EvalResult {
    let desc = match &a[0] {
        Value::Int(n) => *n,
        _ => {
            return Err(file_notify_error(
                i,
                vec![Value::string("Not a watch descriptor"), a[0].clone()].into(),
            ));
        }
    };
    let Some(pos) = find_watch_pos(&i.filenotify, desc) else {
        return Err(file_notify_error(
            i,
            vec![Value::string("Not a watch descriptor"), a[0].clone()].into(),
        ));
    };
    i.filenotify.watches.remove(pos).cancelled.set(true);
    i.filenotify
        .pending_notifications
        .retain(|notification| !notification.cancelled.get());

    Ok(Value::t())
}

fn f_kqueue_valid_p(i: &mut crate::lisp::eval::Interp, a: crate::lisp::Argv) -> EvalResult {
    let ok = matches!(&a[0], Value::Int(n) if find_watch_pos(&i.filenotify, *n).is_some());
    if ok { Ok(Value::t()) } else { Ok(Value::Nil) }
}

// ---------------------------------------------------------------------------
// Event translation + delivery
// ---------------------------------------------------------------------------

/// Build `(file-notify (DESC ACTIONS FILE [FILE1]) CALLBACK)' — GNU's
/// `(Qfile_notify . arg)' event, i.e. the `file-notify' cl-defstruct.
fn make_event(
    i: &mut crate::lisp::eval::Interp,
    desc: i128,
    actions: Vec<Value>,
    file: &EmacsStr,
    file1: Option<&EmacsStr>,
    callback: &Value,
) -> Value {
    let mut ev = vec![
        Value::Int(desc),
        Value::list(actions),
        Value::string(file),
    ];
    if let Some(f1) = file1 {
        ev.push(Value::string(f1));
    }
    Value::list(vec![
        flag_sym(i, "file-notify"),
        Value::list(ev),
        callback.clone(),
    ])
}

/// Port of GNU `kqueue_generate_event' + queueing.
fn emit(
    i: &mut crate::lisp::eval::Interp,
    w: &WatchCallback,
    actions: &[&str],
    file: &EmacsStr,
    file1: Option<&EmacsStr>,
    notifications: &mut Vec<PendingNotification>,
) -> EvalResult {
    if actions.is_empty() {
        return Ok(Value::Nil);
    }
    let acts: Vec<Value> = actions.iter().map(|n| flag_sym(i, n)).collect();
    notifications.push(PendingNotification {
        cancelled: w.cancelled.clone(),
        event: make_event(i, w.desc, acts, file, file1, &w.callback),
    });
    Ok(Value::Nil)
}

fn take_unmatched(
    entries: Option<&mut VecDeque<usize>>,
    matched: &mut [bool],
) -> Option<usize> {
    let entries = entries?;
    while let Some(index) = entries.pop_front() {
        if !std::mem::replace(&mut matched[index], true) {
            return Some(index);
        }
    }
    None
}

/// Port of GNU `kqueue_compare_dir_list'.
fn compare_dir_list(
    i: &mut crate::lisp::eval::Interp,
    idx: usize,
    notifications: &mut Vec<PendingNotification>,
) -> EvalResult {
    let (id, dir, native_path, file_coding) = {
        let w = &i.filenotify.watches[idx];
        (
            w.registration.id,
            w.file.clone(),
            w.native_path.clone(),
            w.file_coding,
        )
    };

    if !native_path.is_dir() {
        let watch = i.filenotify.watches[idx].clone_watch();
        return emit(i, &watch, &["delete"], &dir, None, notifications);
    }
    let current = watch_directory_listing(i, &native_path, file_coding)?;
    // File name decoding can run Lisp that removes or replaces the watch.
    let Some(idx) = find_registration_pos(&i.filenotify, id) else {
        return Ok(Value::Nil);
    };
    let watch = i.filenotify.watches[idx].clone_watch();
    let old = i.filenotify.watches[idx].dir_list.clone().unwrap_or_default();
    let mut unmatched = Vec::new();
    // Reserve every surviving name before pairing renames. Index the
    // snapshot once: removing entries from the front of a Vec shifts all
    // remaining entries, even when only one file in the directory changed.
    let mut by_name_and_inode = rustc_hash::FxHashMap::<(&EmacsStr, u64), VecDeque<usize>>::default();
    by_name_and_inode.reserve(current.len());
    for (index, entry) in current.iter().enumerate() {
        by_name_and_inode
            .entry((&entry.name, entry.ino))
            .or_default()
            .push_back(index);
    }
    let mut matched = vec![false; current.len()];
    for previous in &old {
        let position = by_name_and_inode
            .get_mut(&(&*previous.name, previous.ino))
            .and_then(VecDeque::pop_front);
        if let Some(index) = position {
            matched[index] = true;
            let entry = &current[index];
            if entry.mtime_ns != previous.mtime_ns {
                emit(i, &watch, &["write"], &previous.name, None, notifications)?;
            }
            if entry.ctime_ns != previous.ctime_ns {
                emit(i, &watch, &["attrib"], &previous.name, None, notifications)?;
            }
        } else {
            unmatched.push(previous);
        }
    }
    // Keep both lookup orders stable when multiple names share an inode
    // or filename decoding maps more than one entry to the same name.
    let mut by_inode = rustc_hash::FxHashMap::<u64, VecDeque<usize>>::default();
    let mut by_name = rustc_hash::FxHashMap::<&EmacsStr, VecDeque<usize>>::default();
    for (index, entry) in current.iter().enumerate() {
        if !matched[index] {
            by_inode.entry(entry.ino).or_default().push_back(index);
            by_name.entry(&entry.name).or_default().push_back(index);
        }
    }
    let mut pending = Vec::<Option<&DirEnt>>::new();
    let mut pending_by_inode = rustc_hash::FxHashMap::<u64, VecDeque<usize>>::default();
    let mut renamed_targets = rustc_hash::FxHashMap::<&EmacsStr, usize>::default();

    for old_entry in unmatched {
        if let Some(index) = take_unmatched(by_inode.get_mut(&old_entry.ino), &mut matched) {
            let entry = &current[index];
            emit(i, &watch, &["rename"], &old_entry.name, Some(&entry.name), notifications)?;
            *renamed_targets.entry(&entry.name).or_default() += 1;
            continue;
        }

        // Same name, different inode. Defer the write notification in
        // case the entry is the new name of a later old entry.
        if let Some(index) = take_unmatched(by_name.get_mut(&*old_entry.name), &mut matched) {
            let entry = &current[index];
            pending_by_inode.entry(entry.ino).or_default().push_back(pending.len());
            pending.push(Some(entry));
            continue;
        }

        if let Some(index) = pending_by_inode
            .get_mut(&old_entry.ino)
            .and_then(VecDeque::pop_front)
        {
            let entry = pending[index].take().expect("indexed pending entry");
            emit(i, &watch, &["rename"], &old_entry.name, Some(&entry.name), notifications)?;
            continue;
        }

        if let Some(count) = renamed_targets.get_mut(&*old_entry.name)
            && *count > 0
        {
            *count -= 1;
            continue;
        }

        emit(i, &watch, &["delete"], &old_entry.name, None, notifications)?;
    }

    for (entry, matched) in current.iter().zip(matched) {
        if !matched {
            emit(i, &watch, &["create"], &entry.name, None, notifications)?;
            if entry.size > 0 {
                emit(i, &watch, &["write"], &entry.name, None, notifications)?;
            }
        }
    }
    for entry in pending.into_iter().flatten() {
        emit(i, &watch, &["write"], &entry.name, None, notifications)?;
    }

    i.filenotify.watches[idx].dir_list = Some(current);
    Ok(Value::Nil)
}

fn find_registration_pos(state: &FnState, id: usize) -> Option<usize> {
    state.watches.iter().position(|watch| watch.registration.id == id)
}

/// Port of GNU `kqueue_callback' for one kernel event.
fn dispatch_kevent(
    i: &mut crate::lisp::eval::Interp,
    id: usize,
    fflags: u32,
    notifications: &mut Vec<PendingNotification>,
) -> EvalResult {
    let Some(mut idx) = find_registration_pos(&i.filenotify, id) else {
        return Ok(Value::Nil);
    };

    let mut actions: Vec<&'static str> = Vec::new();
    if fflags & NOTE_DELETE != 0 {
        actions.push("delete");
    }
    if fflags & NOTE_WRITE != 0 {
        if i.filenotify.watches[idx].dir_list.is_none() {
            actions.push("write");
        } else {
            compare_dir_list(i, idx, notifications)?;
            let Some(pos) = find_registration_pos(&i.filenotify, id) else {
                return Ok(Value::Nil);
            };
            idx = pos;
        }
    }
    if fflags & NOTE_EXTEND != 0 {
        actions.push("extend");
    }
    if fflags & NOTE_ATTRIB != 0 {
        actions.push("attrib");
    }
    if fflags & NOTE_LINK != 0 {
        actions.push("link");
    }
    if fflags & NOTE_RENAME != 0 {
        actions.push("rename");
    }
    if fflags & NOTE_REVOKE != 0 {
        actions.push("revoke");
    }

    if !actions.is_empty() {
        // GNU builds the action list with Fcons (prepend) over the
        // same flag-scan order — net order is the reverse of ours.
        actions.reverse();
        let file = i.filenotify.watches[idx].file.clone();
        let w = i.filenotify.watches[idx].clone_watch();
        emit(i, &w, &actions, &file, None, notifications)?;
    }

    // GNU removes the watch on delete/rename/revoke.
    if fflags & (NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE) != 0 {
        i.filenotify.watches.remove(idx);
    }
    Ok(Value::Nil)
}

// Pop before calling Lisp: an error consumes only the current event, and a
// nested read can deliver the older notifications still waiting in this queue.
fn dispatch_pending(i: &mut crate::lisp::eval::Interp) -> Result<bool, Flow> {
    let mut did_work = false;
    while let Some(notification) = i.filenotify.pending_notifications.pop_front() {
        // Explicit removal cancels staged notifications too. Kernel removal
        // leaves the token alone so the terminal event can still be delivered.
        if !notification.cancelled.get() {
            dispatch_special_event(i, &notification.event)?;
            did_work = true;
        }
    }
    Ok(did_work)
}

fn take_kernel_events(state: &FnState) -> Vec<(usize, u32)> {
    let mut events = KERNEL_EVENTS.lock().unwrap();
    let mut raw = Vec::new();
    if !events.pending.is_empty() && !state.watches.is_empty() {
        let owned: rustc_hash::FxHashMap<_, _> = state
            .watches
            .iter()
            .map(|watch| (watch.registration.id, watch.dir_list.is_some()))
            .collect();
        events.pending.retain(|event| {
            let Some(&directory) = owned.get(&event.0) else {
                return true;
            };
            // The reader may collect many writes before Lisp takes its
            // next snapshot. A run of plain writes can use that snapshot
            // once; keep file events and lifecycle flags in their order.
            if !(directory && event.1 == NOTE_WRITE && raw.last() == Some(event)) {
                raw.push(*event);
            }
            false
        });
    }
    raw
}

/// Drain kernel events into Lisp callbacks — called from the
/// `sleep_firing_timers' wait pump (and `accept-process-output').
pub fn drain(i: &mut crate::lisp::eval::Interp) -> Result<bool, Flow> {
    let mut did_work = dispatch_pending(i)?;
    let raw = take_kernel_events(&i.filenotify);
    if std::env::var_os("FN_DEBUG").is_some() && !raw.is_empty() {
        eprintln!("[fndbg] raw events: {:?}", raw);
    }
    // GNU queues every translated notification before Lisp callbacks run.
    // Finish directory comparisons and watch bookkeeping first: callbacks
    // may remove or replace any watch, or create another directory entry.
    let mut notifications = Vec::new();
    did_work |= !raw.is_empty();
    let mut raw = raw.into_iter();
    while let Some((id, fflags)) = raw.next() {
        if let Err(flow) = dispatch_kevent(i, id, fflags, &mut notifications) {
            // A filename decoder can exit through Lisp. Preserve translated
            // notifications and put unprocessed events ahead of newer ones.
            i.filenotify.pending_notifications.extend(notifications);
            let mut events = KERNEL_EVENTS.lock().unwrap();
            let mut remaining: Vec<_> = raw.filter(|(id, _)| events.active.contains(id)).collect();
            remaining.append(&mut events.pending);
            events.pending = remaining;
            return Err(flow);
        }
    }
    i.filenotify.pending_notifications.extend(notifications);
    did_work |= dispatch_pending(i)?;
    Ok(did_work)
}

// ---------------------------------------------------------------------------

struct WatchCallback {
    desc: i128,
    callback: Value,
    cancelled: Rc<Cell<bool>>,
}

impl KqWatch {
    fn desc(&self) -> i128 {
        self.registration.id as i128
    }

    /// Snapshot event data without retaining the kernel registration.
    fn clone_watch(&self) -> WatchCallback {
        WatchCallback {
            desc: self.desc(),
            callback: self.callback.clone(),
            cancelled: self.cancelled.clone(),
        }
    }
}

pub(crate) static SUBRS: &[crate::lisp::value::Subr] = &[
    S!(
        "kqueue-add-watch",
        3,
        3,
        f_kqueue_add_watch,
        "Add a watch for filesystem events pertaining to FILE."
    ),
    S!(
        "kqueue-rm-watch",
        1,
        1,
        f_kqueue_rm_watch,
        "Remove an existing WATCH-DESCRIPTOR."
    ),
    S!(
        "kqueue-valid-p",
        1,
        1,
        f_kqueue_valid_p,
        "Check a watch specified by its WATCH-DESCRIPTOR."
    ),
    S!(
        "insert-special-event",
        1,
        1,
        f_insert_special_event,
        "Insert the special EVENT into the input event queue."
    ),
];

/// `(provide 'kqueue)' — GNU registers it in `syms_of_kqueue' on
/// platforms where kqueue exists.
pub(crate) fn install(i: &mut crate::lisp::eval::Interp) {
    if HAVE_KQUEUE {
        let f = i.q("kqueue");
        if !i.features.contains(&f) {
            i.features.push(f);
        }
    }
}

#[cfg(test)]
mod wide_watch_path_tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn draining_one_watch_table_keeps_events_for_other_tables() {
        fn state(directory: bool) -> FnState {
            let id = NEXT_REGISTRATION.fetch_add(1, Ordering::Relaxed);
            let registration = Registration {
                id,
                _file: std::fs::File::open("/dev/null").unwrap().into(),
            };
            let mut events = KERNEL_EVENTS.lock().unwrap();
            events.active.insert(id);
            events.pending.push((id, NOTE_WRITE));
            let mut state = FnState::new();
            state.watches.push(KqWatch {
                registration,
                cancelled: Rc::default(),
                file: EmacsText::from("/dev/null"),
                native_path: PathBuf::from("/dev/null"),
                file_coding: None,
                callback: Value::Nil,
                dir_list: directory.then(Vec::new),
            });
            state
        }

        let first = state(true);
        let second = state(false);
        let first_id = first.watches[0].registration.id;
        let second_id = second.watches[0].registration.id;
        KERNEL_EVENTS.lock().unwrap().pending.extend([
            (first_id, NOTE_WRITE),
            (first_id, NOTE_WRITE | NOTE_RENAME),
            (first_id, NOTE_WRITE),
            (first_id, NOTE_WRITE),
            (second_id, NOTE_WRITE),
        ]);
        assert_eq!(
            take_kernel_events(&first),
            [(first_id, NOTE_WRITE), (first_id, NOTE_WRITE | NOTE_RENAME), (first_id, NOTE_WRITE)]
        );
        assert_eq!(take_kernel_events(&second), [(second_id, NOTE_WRITE), (second_id, NOTE_WRITE)]);

        let removed = state(false);
        let removed_id = removed.watches[0].registration.id;
        drop(removed);
        let events = KERNEL_EVENTS.lock().unwrap();
        assert!(!events.active.contains(&removed_id));
        assert!(!events.pending.iter().any(|(id, _)| *id == removed_id));
    }

    #[test]
    fn file_notify_error_keeps_its_original_condition_after_unintern() {
        let mut interp = crate::lisp::Interp::vacant();
        interp.obarray = crate::lisp::obarray::Obarray::new();
        let condition = interp.q("file-notify-error");
        assert!(interp.obarray.unintern_symbol(condition));
        let replacement = interp.intern("file-notify-error");

        let flow = file_notify_error(&mut interp, Vec::<Value>::new().into());

        assert_ne!(condition, replacement);
        assert!(matches!(flow, Flow::Signal(ref signal) if signal.is_symbol(condition)));
    }

    #[test]
    fn directory_spelling_keeps_root_and_extended_components() {
        let mut interp = crate::lisp::Interp::vacant();
        interp.obarray = crate::lisp::obarray::Obarray::new();
        let normalize = |interp: &mut crate::lisp::Interp, name| {
            let result = crate::editor::f_directory_file_name(interp, vec![Value::string(name)].into())
                .unwrap();
            want_string(interp, &result).unwrap()
        };
        assert_eq!(normalize(&mut interp, EmacsText::from("//")), "//");
        let mut text = EmacsText::from_codes([47, 0xf0080, 0x3fff80]).unwrap();
        text.push_str("//");
        assert_eq!(
            normalize(&mut interp, text).codes().collect::<Vec<_>>(),
            [47, 0xf0080, 0x3fff80]
        );
    }
    #[cfg(unix)]
    #[test]
    fn watch_directory_snapshot_keeps_private_use_names() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("remacs-wide-watch-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let name = EmacsText::from_codes([0xf0080, 0xf0c80]).unwrap();
        std::fs::write(path.join(name.to_os_string().unwrap()), b"event").unwrap();
        let entries = directory_listing(&path, |name| Ok(EmacsText::from_os_str(name))).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, name);
        assert_eq!(entries[0].size, 5);
    }
}
