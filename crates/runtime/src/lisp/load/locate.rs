//! Load-path search, source identity, and embedded-source publication.

use crate::lisp::{Interp, value::Value};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub(crate) fn unicode_name<T: crate::lisp::text::TextSource + ?Sized>(name: &T) -> Option<String> {
    name.with_text(|text| text.chars().map(|character| character.unicode()).collect())
}

pub(crate) fn filename_text(
    i: &Interp,
    value: &Value,
) -> Result<Option<crate::lisp::text::EmacsText>, crate::lisp::error::Flow> {
    let Value::Str(name) = value else {
        return Ok(None);
    };
    let unibyte = i.is_unibyte_str(name);
    let text = name
        .try_borrow()
        .map_err(|_| i.error("Cannot inspect a mutably borrowed filename string"))?;
    Ok(Some(
        text.chars()
            .map(|character| {
                if unibyte && (128..=255).contains(&character.code()) {
                    crate::lisp::text::EmacsChar::new(0x3fff00 + character.code()).unwrap()
                } else {
                    character
                }
            })
            .collect(),
    ))
}

fn explicit_suffix(name: &crate::lisp::text::EmacsStr) -> bool {
    name.ends_with(".el")
        || name.ends_with(".elc")
        || name.ends_with(".eln")
        || crate::lisp::module::is_module_file(name)
}

fn suffix_variable(
    i: &mut Interp,
    name: &str,
    initial: &[&str],
) -> Result<Vec<Value>, crate::lisp::Flow> {
    let Some(id) = i.q_soft(name).filter(|&id| i.bound_p(id)) else {
        return Ok(initial.iter().map(|s| Value::string(*s)).collect());
    };
    crate::lisp::builtins::want_list(i, &i.symbol_value(id))
}

/// GNU combines each library suffix with each file representation, except
/// compression extensions on a native module. A separate representation-only
/// tail admits bare filenames when requested by the caller.
pub(crate) fn load_suffixes(
    i: &mut Interp,
    required: bool,
    bare: bool,
) -> Result<Vec<Value>, crate::lisp::Flow> {
    let reps = suffix_variable(i, "load-file-rep-suffixes", &[""])?;
    let mut result = Vec::new();
    if required {
        let compressed = Value::list(suffix_variable(i, "jka-compr-load-suffixes", &[".gz"])?);
        for suffix in suffix_variable(i, "load-suffixes", crate::lisp::module::LOAD_SUFFIXES)? {
            let name = crate::lisp::builtins::want_string(i, &suffix)?;
            let module = crate::lisp::module::is_module_file(&name);
            for rep in &reps {
                if module
                    && !crate::lisp::builtins::want_string(i, rep)?.is_empty()
                    && crate::lisp::builtins::listfn::f_member(
                        i,
                        vec![rep.clone(), compressed.clone()].into(),
                    )?
                    .truthy()
                {
                    continue;
                }
                result.push(crate::lisp::builtins::strfn::f_concat(
                    i,
                    vec![suffix.clone(), rep.clone()].into(),
                )?);
            }
        }
    }
    if bare {
        result.extend(reps);
    }
    Ok(result)
}

fn candidates(
    dir: &Path,
    name: &crate::lisp::text::EmacsStr,
    suffixes: &[OsString],
) -> Vec<PathBuf> {
    let Ok(native_name) = name.to_os_string() else {
        return Vec::new();
    };
    let base = dir.join(native_name);
    suffixes
        .iter()
        .map(|suffix| {
            let mut candidate = base.as_os_str().to_owned();
            candidate.push(suffix);
            PathBuf::from(candidate)
        })
        .collect()
}

/// A located file retains its Lisp spelling and the path used for I/O.
pub(crate) enum Found {
    File(crate::lisp::text::EmacsText, PathBuf),
    Dir(crate::lisp::text::EmacsText),
    Denied,
}

impl Found {
    fn native_file(native: PathBuf) -> Self {
        Self::File(crate::lisp::text::EmacsText::from_os_str(native.as_os_str()), native)
    }
}

fn pick_existing(paths: Vec<PathBuf>, prefer_newer: bool, last_problem: &mut Option<Found>) -> Option<Found> {
    let paths = paths.into_iter().map(|path| {
        (crate::lisp::text::EmacsText::from_os_str(path.as_os_str()), path)
    });
    pick_named_candidate(paths, prefer_newer, last_problem)
}

fn pick_named_candidate(
    paths: impl IntoIterator<Item = (crate::lisp::text::EmacsText, PathBuf)>,
    prefer_newer: bool,
    last_problem: &mut Option<Found>,
) -> Option<Found> {
    use std::io::ErrorKind::PermissionDenied;

    let mut best = None;
    for (name, path) in paths {
        let metadata = match path.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                if error.kind() == PermissionDenied {
                    *last_problem = Some(Found::Denied);
                }
                continue;
            }
        };
        if !metadata.is_file() && !metadata.is_dir() {
            continue;
        }
        if let Err(error) = check_load_access(&path) {
            if error.kind() == PermissionDenied {
                *last_problem = Some(Found::Denied);
            }
            continue;
        }
        if metadata.is_dir() {
            *last_problem = Some(Found::Dir(name));
            continue;
        }
        if !prefer_newer {
            return Some(Found::File(name, path));
        }
        let modified = metadata.modified()
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(_, previous)| modified > *previous) {
            best = Some((Found::File(name, path), modified));
        }
    }
    best.map(|(file, _)| file)
}

fn check_load_access(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        if unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::R_OK, libc::AT_EACCESS) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    if path.is_dir() { Ok(()) } else { std::fs::File::open(path).map(drop) }
}

fn lisp_candidates(
    i: &mut Interp,
    name: &crate::lisp::text::EmacsText,
    directory: Option<&Value>,
    suffixes: &[OsString],
) -> Result<Vec<(crate::lisp::text::EmacsText, PathBuf)>, crate::lisp::Flow> {
    let original = Value::string(name);
    let base = crate::editor::expand_file_name_value(i, &original, name.clone(), directory);
    suffixes.iter().map(|suffix| {
        let candidate = if suffix.is_empty() {
            base.clone()
        } else {
            let suffix = Value::string(crate::lisp::text::EmacsText::from_os_str(suffix));
            crate::lisp::builtins::strfn::f_concat(i, vec![base.clone(), suffix].into())?
        };
        let path = crate::editor::coded_native_path(i, &candidate)?;
        Ok((crate::lisp::builtins::want_string(i, &candidate)?, path))
    }).collect()
}

/// Locate a load candidate, also reporting directory hits: GNU's `openp'
/// opens directories happily and `Fload' signals "Is a directory"
/// afterwards, so the distinction must survive the search.
pub(crate) fn locate_full<N: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    name: &N,
    nosuffix: bool,
    mustsuffix: bool,
) -> Result<Option<Found>, crate::lisp::error::Flow> {
    let name = name.with_text(|text| text.to_owned());
    // GNU's `openp' consults `load-prefer-newer' per directory: the
    // newest of the candidates inside a dir wins before the next dir.
    let prefer_newer = !nosuffix
        && i.symbol_value(i.q_soft("load-prefer-newer").unwrap_or(0))
            .truthy();
    // GNU's `openp' on "" stats "" and misses (ENOENT) — never a hit.
    if name.is_empty() {
        return Ok(None);
    }
    // GNU's `openp' expand-file-name's `~/`/`~user/` names up front —
    // an existing `~' directory must surface as Found::Dir so `load'
    // reports "Is a directory" instead of ENOENT.
    let expanded;
    let name = if name.starts_with('~') {
        expanded = crate::editor::expand_file_name_str(i, &name);
        expanded
    } else {
        name.to_owned()
    };
    let Ok(native_name) = name.to_os_string() else {
        return Ok(None);
    };
    let p = Path::new(&native_name);
    let explicit = nosuffix || explicit_suffix(&name);
    let bare = explicit || !mustsuffix || name.contains('/');
    let mut suffixes = Vec::new();
    for value in load_suffixes(i, !explicit, bare)? {
        if let Some(suffix) = filename_text(i, &value)?.and_then(|s| s.to_os_string().ok()) {
            suffixes.push(suffix);
        }
    }
    // Remacs can load an executable-side native compilation unit directly.
    let no_native = i.q("load-no-native");
    if !explicit && !i.symbol_value(no_native).truthy()
        && !suffixes.iter().any(|s| s == OsStr::new(".eln")) {
        if let Some(pos) = suffixes.iter().position(|s| s == OsStr::new(".elc") || s == OsStr::new(".el")) {
            suffixes.insert(pos, ".eln".into());
        }
    }
    let source_suffixes = if explicit && suffixes.iter().any(|s| s.is_empty()) {
        vec![String::new()]
    } else if suffixes.iter().any(|s| s == OsStr::new(".el")) {
        vec![".el".to_owned()]
    } else {
        Vec::new()
    };
    let mut last_problem = None;
    if p.is_absolute() {
        let hit = pick_named_candidate(
            lisp_candidates(i, &name, None, &suffixes)?,
            prefer_newer,
            &mut last_problem,
        );
        return Ok(hit.or(last_problem));
    }
    if name.contains('/') || name.contains(std::path::MAIN_SEPARATOR) {
        // Relative name with a directory part ("language/burmese",
        // "quail/arabic").  GNU resolves it against load-path entries
        // (`leim' + "quail/arabic" → leim/quail/arabic.el); try the
        // same against every search dir.
        if let Some(hit) = search_load_path(i, &name, &suffixes, &source_suffixes, prefer_newer, &mut last_problem)? {
            return Ok(Some(hit));
        }
        // Our bundled tree is flat under lisp/, with colliding
        // basenames renamed to SUBDIR-BASE.el; also try that spelling,
        // then the bare basename (unique basenames like "arabic").
        let flat = name.replace('/', "-");
        let base = name.rsplit('/').next().unwrap_or(&name);
        for dir_s in builtin_dirs() {
            let dir = PathBuf::from(dir_s);
            for n in [&flat, base] {
                if let Some(hit) =
                    pick_existing(candidates(&dir, n, &suffixes), prefer_newer, &mut last_problem)
                {
                    return Ok(Some(hit));
                }
            }
        }
        return Ok(last_problem);
    }
    let hit = search_load_path(i, &name, &suffixes, &source_suffixes, prefer_newer, &mut last_problem)?;
    Ok(hit.or(last_problem))
}

fn search_load_path(
    i: &mut Interp,
    name: &crate::lisp::text::EmacsText,
    suffixes: &[OsString],
    source_suffixes: &[String],
    prefer_newer: bool,
    last_problem: &mut Option<Found>,
) -> Result<Option<Found>, crate::lisp::Flow> {
    let load_path = i.q("load-path");
    let load_path = i.symbol_value(load_path);
    let directories = if load_path.is_nil() {
        vec![Value::Nil]
    } else {
        load_path.list_to_vec().unwrap_or_default()
    };
    for directory in directories {
        if !matches!(directory, Value::Str(_) | Value::Nil) {
            continue;
        }
        if let Some(hit) = pick_named_candidate(
            lisp_candidates(i, name, Some(&directory), suffixes)?, prefer_newer, last_problem,
        ) {
            return Ok(Some(hit));
        }
        if matches!(directory, Value::Str(_)) {
            let native = crate::editor::coded_native_path(i, &directory)?;
            if let Ok(Some(path)) = locate_cache_source(i, &native, name, source_suffixes)
                && let Ok(path) = path.to_os_string()
            {
                return Ok(Some(Found::native_file(path.into())));
            }
        }
    }
    for directory in builtin_dirs() {
        if let Some(hit) = pick_existing(candidates(&directory, name, suffixes), prefer_newer, last_problem) {
            return Ok(Some(hit));
        }
        if let Ok(Some(path)) = locate_cache_source(i, &directory, name, source_suffixes)
            && let Ok(path) = path.to_os_string()
        {
            return Ok(Some(Found::native_file(path.into())));
        }
    }
    Ok(None)
}

/// Directories searched for bundled libraries after `load-path'
/// (mirrors `locate''s built-in fallback): the exe-relative lisp/
/// dirs, the development cwd's lisp/, and an already-created source cache.
/// Return absolute paths so Lisp default-directory cannot reinterpret hits.
pub(crate) fn builtin_dirs() -> Vec<PathBuf> {
    let mut v = installed_library_dirs();
    if let Ok(cwd) = std::env::current_dir() {
        if bundle_resources().is_some() {
            v.push(cwd.join("lisp"));
        } else {
            v.insert(0, cwd.join("lisp"));
        }
    }
    v
}

/// Publish the post-bootstrap load path. Environment directories must
/// not replace internal bootstrap libraries before the dumped surface
/// has been reconstructed. Empty EMACSLOADPATH entries insert defaults.
pub(crate) fn finish_load_path(i: &mut Interp) {
    let load_path = i.q("load-path");
    let mut defaults = i.symbol_value(load_path).list_to_vec().unwrap_or_default();
    let environment = std::env::var_os("EMACSLOADPATH")
        .map(|value| std::env::split_paths(&value).collect::<Vec<_>>());
    let needs_defaults = environment
        .as_ref()
        .is_none_or(|paths| paths.iter().any(|path| path.as_os_str().is_empty()));
    if needs_defaults {
        // A copied executable may have no installed source directory.
        // Publish one core source as an anchor; the existing resolver
        // materializes other embedded sources when they are requested.
        if defaults.is_empty() {
            if let Some(source) = embedded("simple") {
                let _ = crate::lisp::embedded_cache::materialize("simple", source);
            }
        }
        if let Some(cache) = crate::lisp::embedded_cache::directory() {
            let canonical = std::fs::canonicalize(&cache).ok();
            // Cache publication uses its logical temporary path. Keep
            // that spelling in load-path so repeated lookups are stable.
            for directory in &mut defaults {
                if let Value::Str(path) = directory {
                    if canonical.is_some()
                        && path
                            .borrow()
                            .to_os_string()
                            .ok()
                            .and_then(|path| std::fs::canonicalize(path).ok())
                            == canonical
                    {
                        *directory = Value::string(crate::lisp::text::EmacsText::from_os_str(
                            cache.as_os_str(),
                        ));
                    }
                }
            }
            let cache = Value::string(crate::lisp::text::EmacsText::from_os_str(cache.as_os_str()));
            if !defaults
                .iter()
                .any(|path| crate::lisp::builtins::equal_values(i, path, &cache).unwrap_or(false))
            {
                defaults.push(cache);
            }
        }
    }
    let paths = match environment {
        None => defaults,
        Some(paths) => {
            let mut expanded = Vec::new();
            for path in paths {
                if path.as_os_str().is_empty() {
                    expanded.extend(defaults.iter().cloned());
                } else {
                    expanded.push(Value::string(crate::lisp::text::EmacsText::from_os_str(
                        path.as_os_str(),
                    )));
                }
            }
            expanded
        }
    };
    let paths = Value::list(paths);
    if !crate::lisp::builtins::equal_values(i, &i.symbol_value(load_path), &paths).unwrap_or(false)
    {
        let _ = i.set_symbol(load_path, paths);
    }
}

/// Resources move with a self-contained macOS application, including when
/// its executable is invoked from a terminal or through a symlink.
pub(crate) fn bundle_resources() -> Option<&'static Path> {
    static RESOURCES: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    RESOURCES
        .get_or_init(|| {
            if !cfg!(target_os = "macos") {
                return None;
            }
            let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
            let macos = executable.parent()?;
            let contents = macos.parent()?;
            if !macos.ends_with("Contents/MacOS")
                || !contents.parent()?.extension()?.eq_ignore_ascii_case("app")
            {
                return None;
            }
            let directory = contents.join("Resources");
            directory.is_dir().then_some(directory)
        })
        .as_deref()
}

/// Runtime source locations whose contents belong to the executable.
fn installed_library_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(resources) = bundle_resources() {
        v.push(resources.join("lisp"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exedir) = exe.parent() {
            v.push(exedir.join("../lisp"));
            v.push(exedir.join("../share/remacs/lisp"));
        }
    }
    if let Some(directory) = crate::lisp::embedded_cache::directory() {
        v.push(directory);
    }
    v
}

/// Distinguish shipped sources from user overrides, including a user's
/// cwd/lisp directory. All roots are compared after canonicalization.
pub(super) fn path_is_bundled_source<T: crate::lisp::text::TextSource + ?Sized>(path: &T) -> bool {
    path.with_text(|path| {
        let Some(p) = path
            .to_os_string()
            .ok()
            .and_then(|path| std::fs::canonicalize(path).ok())
        else {
            return false;
        };
        bundled_relative_path(&p).is_some()
    })
}

/// The source path within the installed (or development) Lisp tree.
/// The caller supplies a canonical path, including resolved symlinks.
pub(crate) fn bundled_relative_path(canonical: &Path) -> Option<&Path> {
    let mut roots = installed_library_dirs();
    roots.push(Path::new(env!("REMACS_SOURCE_ROOT")).join("lisp"));
    roots.iter().find_map(|root| {
        canonical.strip_prefix(std::fs::canonicalize(root).ok()?).ok()
    })
}

/// Resolved-load identity for comparing against `loads_in_progress':
/// `builtin:' names and on-disk bundled sources with an embedded key
/// all normalize to `builtin:<key>' — the
/// three spellings (virtual path, disk `.el', disk `.elc' twin
/// fallback) one file can appear under while loading.  Everything
/// else is the literal resolved path GNU's `Fequal' would compare.
pub(crate) fn load_key<P: crate::lisp::text::TextSource + ?Sized>(
    path: &P,
) -> crate::lisp::text::EmacsText {
    let path = path.with_text(|text| text.to_owned());
    let name = path.strip_prefix("builtin:").unwrap_or(&path);
    if path.starts_with("builtin:") || path_is_bundled_source(&path) {
        if let Some((key, _)) = embedded_entry(name) {
            let key = if key == "emacs-lisp-subr-x" {
                "subr-x"
            } else {
                key
            };
            return format!("builtin:{key}").into();
        }
    }
    path.to_string()
}

use remacs_libraries::EMBEDDED_LISP;

/// Resolve a source key without consuming another filename suffix.
pub(super) fn embedded_key(stem: &str) -> Option<(&'static str, &'static str)> {
    EMBEDDED_LISP
        .iter()
        .find(|(key, _)| *key == stem)
        .or_else(|| {
            stem.rsplit_once('/').and_then(|(dir, base)| {
                let flat = format!("{dir}-{base}");
                EMBEDDED_LISP.iter().find(|(key, _)| *key == flat)
            })
        })
        .or_else(|| {
            let base = stem.rsplit('/').next().unwrap_or(stem);
            EMBEDDED_LISP.iter().find(|(key, _)| {
                *key == base
                    || (key.len() == base.len()
                        && key
                            .bytes()
                            .map(|byte| if byte == b'/' { b'-' } else { byte })
                            .eq(base.bytes()))
            })
        })
        .copied()
}

pub(super) fn embedded_entry_unicode(name: &str) -> Option<(&'static str, &'static str)> {
    let stem = name
        .strip_suffix(".el")
        .or_else(|| name.strip_suffix(".elc"))
        .unwrap_or(name);
    embedded_key(stem)
}

/// Embedded source for library NAME (including a returned flat filename).
/// Locate the default bundled source after the caller's search path.
/// Explicit PATH searches never enter here. Only real .el candidates
/// participate, so NOSUFFIX and representation suffixes remain meaningful.
pub(crate) fn locate_bundled_source_unicode(
    i: &mut Interp,
    name: &str,
    suffixes: &[String],
) -> Result<Option<crate::lisp::text::EmacsText>, crate::lisp::Flow> {
    if Path::new(name).is_absolute()
        || name.starts_with('~')
        || Path::new(name).components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Ok(None);
    }
    for suffix in suffixes {
        let candidate = format!("{name}{suffix}");
        let Some(stem) = candidate.strip_suffix(".el") else {
            continue;
        };
        let Some((mut key, mut source)) = embedded_key(stem) else {
            continue;
        };
        // The compatibility amalgam is only a bootstrap artifact.
        if !i.boot_loading && key == "subr-x" {
            (key, source) = embedded_key("emacs-lisp-subr-x").unwrap();
        }
        return bundled_source_file(i, name, key, source).map(Some);
    }
    Ok(None)
}

/// The published source directory represents embedded libraries at its
/// actual load-path position, before directories that follow a default
/// path placeholder. Other directories retain ordinary filesystem lookup.
pub(crate) fn locate_cache_source_unicode(
    i: &mut Interp,
    directory: &Path,
    name: &str,
    suffixes: &[String],
) -> Result<Option<crate::lisp::text::EmacsText>, crate::lisp::Flow> {
    if i.boot_loading
        || Path::new(name).is_absolute()
        || name.starts_with('~')
        || Path::new(name).components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Ok(None);
    }
    let Some(cache) = crate::lisp::embedded_cache::directory() else {
        return Ok(None);
    };
    let Ok(cache) = std::fs::canonicalize(cache) else {
        return Ok(None);
    };
    if std::fs::canonicalize(directory).ok().as_ref() != Some(&cache) {
        return Ok(None);
    }
    for suffix in suffixes {
        let candidate = format!("{name}{suffix}");
        let Some(stem) = candidate.strip_suffix(".el") else {
            continue;
        };
        let Some((mut key, mut source)) = embedded_key(stem) else {
            continue;
        };
        // Basename fallback remains a final bundled lookup, rather than
        // claiming arbitrary qualified filenames at this directory.
        if key != stem && key.replace('/', "-") != stem {
            continue;
        }
        if key == "subr-x" {
            (key, source) = embedded_key("emacs-lisp-subr-x").unwrap();
        }
        return materialized_source_file(i, name, key, source).map(Some);
    }
    Ok(None)
}

pub(super) fn bundled_source_file(
    i: &mut Interp,
    name: &str,
    key: &str,
    source: &str,
) -> Result<crate::lisp::text::EmacsText, crate::lisp::Flow> {
    let filename = format!("{}.el", key.replace('/', "-"));
    for directory in builtin_dirs() {
        let path = Path::new(&directory).join(&filename);
        if path.is_file() {
            return Ok(crate::lisp::text::EmacsText::from_os_str(path.as_os_str()));
        }
    }
    materialized_source_file(i, name, key, source)
}

/// Definition provenance must use shipped source, not a cwd/lisp override.
pub(crate) fn dump_source_file(
    i: &mut Interp,
    name: &str,
) -> Result<crate::lisp::text::EmacsText, crate::lisp::Flow> {
    let (key, source) = embedded_key(name)
        .ok_or_else(|| i.error(format!("Missing dumped library source: {name}")))?;
    let filename = format!("{}.el", key.replace('/', "-"));
    for directory in builtin_dirs() {
        let path = Path::new(&directory).join(&filename);
        if path.is_file()
            && path_is_bundled_source(&crate::lisp::text::EmacsText::from_os_str(path.as_os_str()))
        {
            return Ok(crate::lisp::text::EmacsText::from_os_str(path.as_os_str()));
        }
    }
    materialized_source_file(i, name, key, source)
}

pub(crate) fn bundled_history_path(file: &str) -> bool {
    file.starts_with("builtin:") || path_is_bundled_source(file)
}

/// Only unchanged shipped sources can be republished by a portable image.
pub(crate) fn dump_source_identity<T: crate::lisp::text::TextSource + ?Sized>(
    file: &T,
) -> Option<&'static str> {
    file.with_text(|file| {
        let path = std::path::PathBuf::from(file.to_os_string().ok()?);
        let prelude = concat!(
            env!("REMACS_SOURCE_ROOT"),
            "/crates/runtime/src/lisp/prelude.el"
        );
        let (key, source) = if file == prelude
            || (path.ends_with("remacs-prelude.el") && path_is_bundled_source(file))
        {
            ("remacs-prelude", crate::lisp::prelude::PRELUDE)
        } else {
            if !path_is_bundled_source(file) {
                return None;
            }
            // Bundled basenames are Unicode registry keys; the directory
            // itself can contain arbitrary native path bytes.
            embedded_entry(path.file_name()?.to_str()?)?
        };
        (std::fs::read(path).ok()?.as_slice() == source.as_bytes()).then_some(key)
    })
}

pub(super) fn materialized_source_file(
    i: &mut Interp,
    name: &str,
    key: &str,
    source: &str,
) -> Result<crate::lisp::text::EmacsText, crate::lisp::Flow> {
    let path = crate::lisp::embedded_cache::materialize(key, source).map_err(|error| {
        i.signal_data(
            crate::lisp::sym::FILE_ERROR,
            vec![
                Value::string("Writing embedded library source"),
                Value::string(error.to_string()),
                Value::string(name),
            ],
        )
    })?;
    Ok(crate::lisp::text::EmacsText::from_os_str(path.as_os_str()))
}

/// Normalize bundled source hits to the source that normal load uses.
pub(crate) fn located_source<N: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    name: &N,
    path: crate::lisp::text::EmacsText,
) -> Result<crate::lisp::text::EmacsText, crate::lisp::Flow> {
    let name = name.with_text(|text| text.to_owned());
    let stem = name.strip_suffix(".el").unwrap_or(&name);
    if !i.boot_loading && stem == "subr-x" && path_is_bundled_source(&path) {
        let source = PathBuf::from(
            path.to_os_string()
                .map_err(|_| i.error("Invalid source filename"))?,
        )
        .with_file_name("emacs-lisp-subr-x.el");
        if source.is_file() {
            return Ok(crate::lisp::text::EmacsText::from_os_str(
                source.as_os_str(),
            ));
        }
        let (key, source) = embedded_key("emacs-lisp-subr-x").unwrap();
        return bundled_source_file(i, &unicode_name(&name).unwrap_or_default(), key, source);
    }
    Ok(path)
}

pub(super) fn embedded_entry<T: crate::lisp::text::TextSource + ?Sized>(
    name: &T,
) -> Option<(&'static str, &'static str)> {
    embedded_entry_unicode(&unicode_name(name)?)
}
pub(crate) fn embedded<T: crate::lisp::text::TextSource + ?Sized>(
    name: &T,
) -> Option<&'static str> {
    embedded_entry(name).map(|(_, source)| source)
}
pub(crate) fn locate_bundled_source<T: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    name: &T,
    suffixes: &[String],
) -> Result<Option<crate::lisp::text::EmacsText>, crate::lisp::Flow> {
    let Some(name) = unicode_name(name) else {
        return Ok(None);
    };
    locate_bundled_source_unicode(i, &name, suffixes)
}
pub(crate) fn locate_cache_source<T: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    directory: &Path,
    name: &T,
    suffixes: &[String],
) -> Result<Option<crate::lisp::text::EmacsText>, crate::lisp::Flow> {
    let Some(name) = unicode_name(name) else {
        return Ok(None);
    };
    locate_cache_source_unicode(i, directory, &name, suffixes)
}
