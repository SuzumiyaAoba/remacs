//! Host paths and environment values used to initialize Lisp startup variables.

use super::super::paths::{doc_dir_of_emacs, find_emacs_on_path, info_dir_of_emacs};
use crate::lisp::load::bundle_resources;
use crate::lisp::text::EmacsText;
use crate::lisp::value::Value;
use std::path::{Path, PathBuf};

pub(super) fn shell() -> Value {
    Value::string(std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()))
}

pub(super) fn temporary_directory() -> Value {
    Value::string({
        let d = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        if d.ends_with('/') { d } else { format!("{d}/") }
    })
}

pub(super) fn executable_paths() -> (Value, Value) {
    use std::ffi::OsString;

    let path = std::env::var_os("PATH").filter(|path| !path.is_empty());
    #[cfg(unix)]
    let path = path.or_else(crate::lifecycle::default_path);
    let helpers = std::env::var_os("EMACSPATH")
        .unwrap_or_else(|| OsString::from("/usr/local/bin"));
    let helpers: Vec<_> = std::env::split_paths(&helpers).collect();
    let directory = helpers
        .first()
        .map(|path| directory_value(path))
        .unwrap_or_else(|| Value::string("./"));
    let search = path
        .iter()
        .flat_map(std::env::split_paths)
        .chain(helpers)
        .map(|path| {
            if path.as_os_str().is_empty() {
                Value::string(".")
            } else {
                Value::string(EmacsText::from_os_str(path.as_os_str()))
            }
        })
        .collect();
    (Value::list(search), directory)
}

fn resource_dir(name: &str, marker: &str) -> Option<PathBuf> {
    if let Some(root) = bundle_resources() {
        return Some(root.join(name));
    }
    let exe = std::env::current_exe().ok()?;
    let prefix = exe.parent()?.parent()?;
    for path in [prefix.join("share/remacs").join(name), prefix.join(name)] {
        if path.join(marker).exists() {
            return Some(path);
        }
    }
    let root = Path::new(env!("REMACS_SOURCE_ROOT"));
    let path = root.join(name);
    (exe.starts_with(root) && path.join(marker).exists()).then_some(path)
}

pub(super) fn directory_value(path: &Path) -> Value {
    if path.as_os_str().is_empty() {
        return Value::string("./");
    }
    let mut name = EmacsText::from_os_str(path.as_os_str());
    if !name.ends_with('/') {
        name.push('/');
    }
    Value::string(name)
}

pub(super) fn data_and_doc_dirs() -> (PathBuf, PathBuf) {
    let first_directory = |name| {
        let value = std::env::var_os(name)?;
        std::env::split_paths(&value).next()
    };
    let etc = resource_dir("etc", "charsets").unwrap_or_else(|| {
        find_emacs_on_path(&|exe| doc_dir_of_emacs(exe, 0))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/share/emacs"))
    });
    let data = first_directory("EMACSDATA").unwrap_or_else(|| etc.clone());
    let docs = first_directory("EMACSDOC").unwrap_or(etc);
    (data, docs)
}

pub(super) fn info_directory() -> Value {
    if let Some(info) = resource_dir("info", "emacs.info") {
        return Value::string(EmacsText::from_os_str(info.as_os_str()));
    }
    Value::string(
        find_emacs_on_path(&|exe| info_dir_of_emacs(exe, 0))
            .unwrap_or_else(|| "/usr/local/share/info/".into()),
    )
}
