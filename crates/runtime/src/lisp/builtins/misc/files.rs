//! File predicates, metadata updates, temporary names and symlink creation.

use super::time::lisp_time_to_ns;
use crate::lisp::builtins::{arg, want_string};
use crate::lisp::{Interp, error::EvalResult, obarray::sym, value::Value};

// ---------- files ----------

pub(super) fn f_make_temp_name(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    f_make_temp_file_internal(
        i,
        vec![args[0].clone(), Value::Int(0), Value::string(""), Value::Nil].into(),
    )
}

pub(super) fn f_make_temp_file_internal(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    // GNU Fmake_temp_file_internal: PREFIX is used VERBATIM — never
    // expanded against temporary-file-directory — so a relative prefix
    // resolves in the working directory (make-temp-file wraps it to
    // expand first).  DIR-FLAG selects create-file (nil), name-only
    // verification (0) or mkdir (other non-nil).  "X"*6 is filled from
    // the base-62 alphabet; files get mode 0600, dirs 0700.
    for name in [&args[0], &args[2]] {
        if !matches!(name, Value::Str(_)) {
            return Err(i.wrong_type_mut("stringp", name));
        }
    }
    let mut candidate = super::encode_file_name_bytes(i, &args[0])?;
    let suffix = super::encode_file_name_bytes(i, &args[2])?;
    let suffix_start = candidate.len() + 6;
    let random = candidate.len()..suffix_start;
    candidate.resize(suffix_start, 0);
    candidate.extend_from_slice(&suffix);
    let dir_flag = arg(&args, 1);
    let text = arg(&args, 3);
    enum Kind {
        File,
        NoCreate,
        Dir,
    }
    let kind = if dir_flag.is_nil() {
        Kind::File
    } else if matches!(dir_flag, Value::Int(0)) {
        Kind::NoCreate
    } else {
        Kind::Dir
    };
    let kind_message = match kind {
        Kind::File => "Creating file with prefix",
        Kind::Dir => "Creating directory with prefix",
        Kind::NoCreate => "Creating file name with prefix",
    };
    for _ in 0..62 * 62 * 62 {
        let suffix = tempname_suffix().map_err(|error| {
            crate::editor::report_file_errno(i, kind_message, vec![args[0].clone()], &error)
        })?;
        candidate[random.clone()].copy_from_slice(&suffix);
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(&candidate));
        let res: Result<Option<std::fs::File>, std::io::Error> = match kind {
            Kind::Dir => std::fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .map(|_| None),
            Kind::NoCreate => match std::fs::symlink_metadata(path) {
                Ok(_) => Err(std::io::Error::from_raw_os_error(libc::EEXIST)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            },
            Kind::File => std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .map(Some),
        };
        match res {
            Ok(file) => {
                let filename = super::decode_file_name_bytes(i, &candidate)?;
                if matches!(&text, Value::Str(string) if !string.borrow().is_empty()) {
                    use std::io::Write;
                    // Coding selection may replace the name. Keep using the
                    // open descriptor and leave pathname cleanup to the caller.
                    let name = want_string(i, &filename)?;
                    let bytes = crate::editor::temp_file_text_bytes(i, &name, &text)?;
                    let write_result = match file {
                        Some(mut file) => file.write_all(&bytes),
                        None => Err(std::io::Error::from_raw_os_error(libc::EBADF)),
                    };
                    if let Err(error) = write_result {
                        return Err(crate::editor::report_file_errno(
                            i,
                            "Write error",
                            vec![filename],
                            &error,
                        ));
                    }
                }
                return Ok(filename);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                // GNU report_file_error: the *unexpanded* PREFIX is the
                // reported name, errno picks the symbol.
                return Err(crate::editor::report_file_errno(
                    i,
                    kind_message,
                    vec![args[0].clone()],
                    &e,
                ));
            }
        }
    }
    Err(crate::editor::report_file_errno(
        i,
        kind_message,
        vec![args[0].clone()],
        &std::io::Error::from_raw_os_error(libc::EEXIST),
    ))
}

/// Choose six base-62 characters using the operating system's random source.
fn tempname_suffix() -> std::io::Result<[u8; 6]> {
    const LETTERS: &[u8; 62] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    const NAME_COUNT: u64 = 62_u64.pow(6);
    // Reject the unpaired values at the end of the u64 range before reducing
    // it to the number of representable names.
    const LIMIT: u64 = u64::MAX - u64::MAX % NAME_COUNT;

    let mut number = loop {
        let mut bytes = [0u8; 8];
        #[cfg(target_os = "macos")]
        unsafe {
            libc::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len());
        }
        #[cfg(not(target_os = "macos"))]
        {
            use std::io::Read;
            std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        }
        let number = u64::from_ne_bytes(bytes);
        if number < LIMIT {
            break number % NAME_COUNT;
        }
    };
    let mut suffix = [0u8; 6];
    for byte in &mut suffix {
        *byte = LETTERS[(number % 62) as usize];
        number /= 62;
    }
    Ok(suffix)
}

pub(super) fn f_make_symbolic_link(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    let raw_target = want_string(i, &args[0])?;
    let ok_if_exists = arg(&args, 2);
    // The interactive form supplies a fixnum. Interpret filename quoting
    // only in that form; other callers supply literal link contents.
    let target_argument = if ok_if_exists.fixnump() && raw_target.starts_with('~') {
        crate::editor::f_expand_file_name(i, vec![args[0].clone()].into())?
    } else if ok_if_exists.fixnump() && raw_target.starts_with("/:") {
        crate::lisp::builtins::strfn::f_substring_no_properties(
            i, vec![args[0].clone(), Value::Int(2)].into(),
        )?
    } else {
        args[0].clone()
    };
    let target = want_string(i, &target_argument)?;
    let name_argument = crate::editor::expand_file_target(i, &target_argument, &args[1], true)?;
    let name = want_string(i, &name_argument)?;
    if let Some((handler, operation)) = crate::editor::file_handler(i, "make-symbolic-link", &[&name]) {
        return i.apply(&handler, vec![operation, target_argument, name_argument, ok_if_exists]);
    }
    let native_target = crate::editor::coded_native_path(i, &target_argument)?;
    let native_name = crate::editor::coded_native_path(i, &name_argument)?;
    match std::os::unix::fs::symlink(&native_target, &native_name) {
        Ok(()) => Ok(Value::Nil),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            crate::editor::confirm_file_overwrite(i, &name, &ok_if_exists, "make it a link")?;
            crate::editor::replace_link(&native_name, |link| {
                std::os::unix::fs::symlink(&native_target, link)
            })
            .map(|()| Value::Nil)
            .map_err(|error| {
                crate::editor::report_file_errno(
                    i,
                    "Making symbolic link",
                    vec![Value::string(target), Value::string(name)],
                    &error,
                )
            })
        }
        // GNU report_file_error: ("Making symbolic link" strerror TARGET
        // LINKNAME) — errno picks file-missing/permission-denied/file-error.
        Err(e) => Err(crate::editor::report_file_errno(
            i,
            "Making symbolic link",
            vec![Value::string(target), Value::string(name)],
            &e,
        )),
    }
}

pub(super) fn f_directory_name_p(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    let s = want_string(i, &args[0])?;
    Ok(Value::from_bool(s.ends_with('/')))
}

pub(crate) fn f_file_name_case_insensitive_p(
    i: &mut Interp,
    args: crate::lisp::Argv,
) -> EvalResult {
    let filename = crate::editor::f_expand_file_name(i, vec![args[0].clone()].into())?;
    let path = want_string(i, &filename)?;
    if let Some((handler, operation)) =
        crate::editor::file_handler(i, "file-name-case-insensitive-p", &[&path])
    {
        return i.apply(&handler, vec![operation, filename]);
    }
    let native = crate::editor::coded_native_path(i, &filename)?;
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let bytes = native.as_os_str().as_bytes();
        // GNU uses file-name-directory for its fallback. That operation
        // keeps a trailing slash, so a directory spelling is its own parent.
        let parent = bytes
            .iter()
            .rposition(|byte| *byte == b'/')
            .map(|slash| &bytes[..=slash])
            .filter(|parent| *parent != bytes);
        for probe in std::iter::once(bytes).chain(parent) {
            let Ok(c) = CString::new(probe) else {
                return Ok(Value::Nil);
            };
            let result = unsafe { libc::pathconf(c.as_ptr(), libc::_PC_CASE_SENSITIVE) };
            if result >= 0 {
                return Ok(Value::from_bool(result == 0));
            }
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
                return Ok(Value::Nil);
            }
        }
        Ok(Value::Nil)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Probe by statting a case-flipped spelling where pathconf has no
        // case-sensitivity query.
        let flipped: crate::lisp::text::EmacsText = path
            .chars()
            .map(|c| {
                if c.is_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        if flipped == path {
            return Ok(Value::Nil);
        }
        Ok(Value::from_bool(
            native.exists()
                && crate::editor::coded_native_path(i, &Value::string(flipped))?.exists(),
        ))
    }
}

pub(super) fn f_file_attributes_lessp(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    // GNU CHECK_LIST on both attribute lists.
    for v in args.iter().take(2) {
        match v {
            Value::Nil | Value::Cons(_) => {}
            other => return Err(i.wrong_type_mut("listp", other)),
        }
    }
    let name = |entry: &Value| match entry {
        Value::Cons(pair) => pair.borrow().car.clone(),
        _ => Value::Nil,
    };
    crate::lisp::builtins::strfn::f_string_lessp(
        i,
        vec![name(&args[0]), name(&args[1])].into(),
    )
}

pub(super) fn f_set_file_times(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    // GNU Fset_file_times order: symlink_nofollow_flag (FLAG), then
    // lisp_time_argument (TIMESTAMP), then expand FILENAME — so a bogus
    // TIMESTAMP signals "Invalid time specification" before FILENAME is
    // checked.
    // GNU symlink_nofollow_flag treats every non-nil value as nofollow.
    let nofollow = args.get(2).is_some_and(Value::truthy);
    let time = args.get(1).cloned().unwrap_or(Value::Nil);
    let ns = lisp_time_to_ns(i, &time)?;
    let secs = libc::time_t::try_from(ns.div_euclid(1_000_000_000))
        .map_err(|_| i.error("Specified time is not representable"))?;
    let nsec = ns.rem_euclid(1_000_000_000) as libc::c_long;
    let default = i.q("default-directory");
    let name_value = crate::editor::f_expand_file_name(
        i, vec![args[0].clone(), i.symbol_value(default)].into(),
    )?;
    let name = want_string(i, &name_value)?;
    if let Some((handler, op)) = crate::editor::file_handler(i, "set-file-times", &[&name]) {
        return i.apply(
            &handler,
            vec![
                op,
                name_value,
                time,
                args.get(2).cloned().unwrap_or(Value::Nil),
            ],
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = crate::editor::coded_native_path(i, &name_value)?;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| i.signal_data(sym::FILE_ERROR, vec![Value::string("bad filename")]))?;
        let ts = libc::timespec {
            tv_sec: secs,
            tv_nsec: nsec,
        };
        let times = [ts, ts];
        let flag = if nofollow {
            libc::AT_SYMLINK_NOFOLLOW
        } else {
            0
        };
        let r = unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), flag) };
        if r != 0 {
            // GNU report_file_error: ("Setting file times" strerror ABSNAME),
            // errno choosing file-missing/permission-denied/file-error.
            let e = std::io::Error::last_os_error();
            return Err(crate::editor::report_file_errno(
                i,
                "Setting file times",
                vec![name_value],
                &e,
            ));
        }
    }
    Ok(Value::t())
}

pub(super) fn f_get_file_buffer(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    find_file_buffer(i, args, false)
}

pub(super) fn f_find_buffer_visiting(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    find_file_buffer(i, args, true)
}

fn find_file_buffer(i: &mut Interp, args: crate::lisp::Argv, aliases: bool) -> EvalResult {
    let name = want_string(i, &args[0])?;
    let predicate = args.get(1).cloned();
    // Look up the requested name first. `find-buffer-visiting' can then
    // consider buffers visiting the same truename under a different name.
    let canonical = crate::editor::expand_file_name_str(i, &name);
    let check = |i: &mut Interp, id: usize| -> EvalResult {
        match &predicate {
            None | Some(Value::Nil) => Ok(i.buffer_value(id).unwrap_or(Value::Nil)),
            Some(p) => {
                let bv = i.buffer_value(id).unwrap_or(Value::Nil);
                match i.apply(p, vec![bv]) {
                    Err(fl) => Err(fl),
                    Ok(v) if v.truthy() => Ok(i.buffer_value(id).unwrap_or(Value::Nil)),
                    _ => Ok(Value::Nil),
                }
            }
        }
    };
    for id in i.buffers.list() {
        if let Some(b) = i.buffers.get(id) {
            let matches = {
                let bb = b.borrow();
                bb.file_name.as_deref() == Some(canonical.as_str())
            };
            if matches {
                let r = check(i, id)?;
                if r.truthy() {
                    return Ok(r);
                }
            }
        }
    }
    if !aliases {
        return Ok(Value::Nil);
    }
    let truename = crate::buffer::file_truename(&canonical);
    let abbreviated = crate::editor::abbreviate_visited_name(i, &truename)?;
    let bft = i.q("buffer-file-truename");
    for id in i.buffers.list() {
        if let Some(b) = i.buffers.get(id) {
            let matches = {
                let bb = b.borrow();
                bb.file_name.is_some()
                    && matches!(bb.locals.get(&bft), Some(Value::Str(t))
                        if *t.borrow() == truename || *t.borrow() == abbreviated)
            };
            if matches {
                let r = check(i, id)?;
                if r.truthy() {
                    return Ok(r);
                }
            }
        }
    }
    Ok(Value::Nil)
}

pub(crate) fn f_file_acl(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let filename = crate::editor::expand_and_dir_to_file(i, &a[0])?;
    let path = want_string(i, &filename)?;
    if let Some((handler, operation)) = crate::editor::file_handler(i, "file-acl", &[&path]) {
        return i.apply(&handler, vec![operation, filename]);
    }
    #[cfg(target_os = "macos")]
    {
        let native = crate::editor::coded_native_path(i, &filename)?;
        return match darwin_acl::read(&native) {
            Ok(Some(text)) => Ok(Value::string(&text)),
            Ok(None) => Ok(Value::Nil),
            Err(error) if acl_unavailable(&error) => Ok(Value::Nil),
            Err(error) => Err(crate::editor::report_file_errno(
                i, "Getting ACLs", vec![filename], &error,
            )),
        };
    }
    #[cfg(not(target_os = "macos"))]
    Ok(Value::Nil)
}

pub(super) fn f_set_file_acl(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let filename = crate::editor::f_expand_file_name(i, vec![a[0].clone()].into())?;
    let path = want_string(i, &filename)?;
    if let Some((handler, operation)) = crate::editor::file_handler(i, "set-file-acl", &[&path]) {
        return i.apply(&handler, vec![operation, filename, a[1].clone()]);
    }
    #[cfg(target_os = "macos")]
    {
        let Value::Str(text) = &a[1] else { return Ok(Value::Nil) };
        let acl = match darwin_acl::Acl::parse(&text.borrow().to_external_bytes()) {
            Ok(acl) => acl,
            Err(error) if acl_unavailable(&error) => return Ok(Value::Nil),
            Err(error) => return Err(crate::editor::report_file_errno(
                i, "Converting ACL", vec![filename], &error,
            )),
        };
        let native = crate::editor::coded_native_path(i, &filename)?;
        return match acl.set(&native) {
            Ok(()) => Ok(Value::t()),
            Err(error) if acl_unavailable(&error) => Ok(Value::Nil),
            Err(error) => Err(crate::editor::report_file_errno(
                i, "Setting ACL", vec![filename], &error,
            )),
        };
    }
    #[cfg(not(target_os = "macos"))]
    Ok(Value::Nil)
}

#[cfg(target_os = "macos")]
fn acl_unavailable(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(
        libc::ENOENT | libc::ENOTDIR | libc::EINVAL | libc::ENOATTR | libc::ENOTSUP | libc::ENOSYS
    ))
}

#[cfg(target_os = "macos")]
mod darwin_acl {
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::NonNull;

    const ACL_TYPE_EXTENDED: u32 = 0x100;

    unsafe extern "C" {
        fn acl_get_file(path: *const c_char, kind: u32) -> *mut c_void;
        fn acl_set_file(path: *const c_char, kind: u32, acl: *mut c_void) -> i32;
        fn acl_from_text(text: *const c_char) -> *mut c_void;
        fn acl_to_text(acl: *mut c_void, length: *mut isize) -> *mut c_char;
        fn acl_free(pointer: *mut c_void) -> i32;
    }

    pub(super) struct Acl(NonNull<c_void>);

    impl Acl {
        pub(super) fn parse(text: &[u8]) -> io::Result<Self> {
            let text = c_string(text)?;
            Self::from_handle(unsafe { acl_from_text(text.as_ptr()) })
        }

        pub(super) fn set(&self, path: &Path) -> io::Result<()> {
            let path = c_string(path.as_os_str().as_bytes())?;
            if unsafe { acl_set_file(path.as_ptr(), ACL_TYPE_EXTENDED, self.0.as_ptr()) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        fn from_handle(handle: *mut c_void) -> io::Result<Self> {
            NonNull::new(handle).map(Self).ok_or_else(io::Error::last_os_error)
        }
    }

    impl Drop for Acl {
        fn drop(&mut self) {
            unsafe { acl_free(self.0.as_ptr()) };
        }
    }

    pub(super) fn read(path: &Path) -> io::Result<Option<String>> {
        let path = c_string(path.as_os_str().as_bytes())?;
        let acl = Acl::from_handle(unsafe { acl_get_file(path.as_ptr(), ACL_TYPE_EXTENDED) })?;
        let text = unsafe { acl_to_text(acl.0.as_ptr(), std::ptr::null_mut()) };
        if text.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned();
        unsafe { acl_free(text.cast()) };
        Ok((!result.is_empty()).then_some(result))
    }

    fn c_string(bytes: &[u8]) -> io::Result<CString> {
        CString::new(bytes).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
    }
}

pub(super) fn f_move_file_to_trash(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    #[cfg(target_os = "macos")]
    let (source, operation) = if crate::editor::f_file_directory_p(i, a.clone())?.truthy()
        && crate::editor::f_file_symlink_p(i, a.clone())?.is_nil()
    {
        (crate::editor::f_directory_file_name(i, a)?, "delete-directory")
    } else {
        (a[0].clone(), "delete-file")
    };
    #[cfg(not(target_os = "macos"))]
    let source = a[0].clone();
    let filename = crate::editor::f_expand_file_name(i, vec![source].into())?;
    let mut path = want_string(i, &filename)?;
    #[cfg(target_os = "macos")]
    if let Some((handler, operation)) = crate::editor::file_handler(i, operation, &[&path]) {
        return i.apply(&handler, vec![operation, filename]);
    }
    // Keep a trailing separator from dereferencing a symbolic link.
    while path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    let filename = crate::editor::file_name_argument(&filename, &path);
    let src = crate::editor::coded_native_path(i, &filename)?;
    let report = |i: &mut Interp, error: &std::io::Error| {
        crate::editor::report_file_errno(i, "Removing old name", vec![filename.clone()], error)
    };
    let metadata = std::fs::symlink_metadata(&src).map_err(|error| report(i, &error))?;
    let home = std::env::var("HOME").unwrap_or_default();
    if path == "/" || (!home.is_empty() && path == home) {
        return Err(report(i, &std::io::Error::from_raw_os_error(libc::EPERM)));
    }
    #[cfg(target_os = "macos")]
    let result = crate::lisp::builtins::nsgui::ns_trash_item(&src, metadata.is_dir());
    #[cfg(not(target_os = "macos"))]
    let result = {
        let _ = metadata;
        freedesktop_trash_item(&src, &home, &path)
    };
    result.map_err(|error| report(i, &error))?;
    Ok(Value::Nil)
}

#[cfg(not(target_os = "macos"))]
fn freedesktop_trash_item(
    src: &std::path::Path,
    home: &str,
    path: &crate::lisp::text::EmacsText,
) -> std::io::Result<()> {
    // freedesktop trash: ~/.local/share/Trash/{files,info}
    let trash = std::path::Path::new(home).join(".local/share/Trash");
    let files = trash.join("files");
    let info = trash.join("info");
    let _ = std::fs::create_dir_all(&files);
    let _ = std::fs::create_dir_all(&info);
    let name = src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unnamed");
    let mut dest = files.join(name);
    let mut n = 1;
    while dest.exists() {
        dest = files.join(format!("{}.{}", name, n));
        n += 1;
    }
    std::fs::rename(src, &dest)?;
    if let Some(stem) = dest.file_name().and_then(|s| s.to_str()) {
        let _ = std::fs::write(
            info.join(format!("{}.trashinfo", stem)),
            format!("[Trash Info]\nPath={}\nDeletionDate=0\n", path),
        );
    }
    Ok(())
}

/// `file-selinux-context` — no SELinux: GNU shape (nil nil nil nil).
pub(super) fn f_file_selinux_context(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    want_string(i, &a[0])?;
    Ok(Value::list(vec![
        Value::Nil,
        Value::Nil,
        Value::Nil,
        Value::Nil,
    ]))
}

/// GNU `set-file-selinux-context': CHECK_STRING on FILENAME (a bare
/// `stringp' — GNU's Fexpand_file_name path isn't reached on this
/// no-libselinux build, so "~" isn't expanded and CONTEXT is never
/// type-checked), then nil.
pub(super) fn f_set_file_selinux_context(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _ = want_string(i, &a[0])?;
    Ok(Value::Nil)
}
