//! Relocate source metadata before decoding the object graph, so shared
//! filenames and hash keys keep their identity. Equal user strings are data.
use std::path::{Component, Path, PathBuf};

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use super::graph::{Encoder, Node, Ref, Result, decode_text, encode_text};
use crate::lisp::{Interp, Value};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Sources {
    files: Vec<Source>,
    directories: Vec<Directory>,
    #[serde(default)]
    info_files: Vec<InfoFile>,
}

#[derive(Serialize, Deserialize)]
struct Source {
    key: String,
    old: Vec<u32>,
    objects: Vec<u32>,
}

#[derive(Serialize, Deserialize)]
struct Directory {
    old: Vec<u32>,
    objects: Vec<u32>,
    trailing_slash: bool,
    #[serde(default)]
    source_cache: bool,
}

#[derive(Serialize, Deserialize)]
struct InfoFile {
    relative: Vec<u32>,
    object: u32,
}

impl Sources {
    pub fn capture(i: &Interp, encoder: &mut Encoder<'_>) -> Result<Self> {
        let mut sources = Self::default();
        let mut indices = FxHashMap::default();
        let mut roots = FxHashSet::default();
        let mut file = |value: &Value, encoder: &mut Encoder<'_>| -> Result<()> {
            let Value::Str(text) = value else {
                return Ok(());
            };
            let text = text.borrow().clone();
            let Some(key) = crate::lisp::load::dump_source_identity(&text) else {
                return Ok(());
            };
            let native = text
                .to_os_string()
                .map_err(|_| "Cannot encode image source path")?;
            if let Some(parent) = Path::new(&native).parent() {
                if let Ok(parent) = std::fs::canonicalize(parent) {
                    roots.insert(parent);
                }
            }
            let index = *indices.entry(text.clone()).or_insert_with(|| {
                let index = sources.files.len();
                sources.files.push(Source {
                    key: key.into(),
                    old: encode_text(&text),
                    objects: Vec::new(),
                });
                index
            });
            if let Ref::Object(id) = encoder.value(value)? {
                if !sources.files[index].objects.contains(&id) {
                    sources.files[index].objects.push(id);
                }
            }
            Ok(())
        };
        if let Some(history) = i.q_soft("load-history") {
            for entry in i.symbol_value(history).list_to_vec().unwrap_or_default() {
                if let Value::Cons(cell) = entry {
                    file(&cell.borrow().car, encoder)?;
                }
            }
        }
        if let Some(property) = i.q_soft("function-history") {
            for id in 0..i.obarray.len() as crate::lisp::value::SymId {
                let history = i.get_prop(id, property).list_to_vec().unwrap_or_default();
                for filename in history.iter().step_by(2) {
                    file(filename, encoder)?;
                }
            }
        }
        let (buffers, ..) = i.buffers.dump_registry();
        for buffer in buffers.iter().flatten() {
            let buffer = buffer.borrow();
            if let Some(filename) = &buffer.file_name {
                file(&Value::string(filename.clone()), encoder)?;
            }
            for name in ["buffer-file-name", "buffer-file-truename"] {
                if let Some(id) = i.q_soft(name) {
                    if let Some(value) = buffer.locals.get(&id) {
                        file(value, encoder)?;
                    }
                }
            }
        }
        drop(file);
        let source_cache_root = crate::lisp::embedded_cache::directory()
            .and_then(|root| std::fs::canonicalize(root).ok());
        let bundle_resources = crate::lisp::load::bundle_resources();
        let bundle_info = bundle_resources
            .and_then(|root| std::fs::canonicalize(root.join("info")).ok());
        let mut directory = |value: &Value, encoder: &mut Encoder<'_>| -> Result<()> {
            let Value::Str(text) = value else {
                return Ok(());
            };
            let text = text.borrow().clone();
            let Some(root) = text
                .to_os_string()
                .ok()
                .and_then(|path| std::fs::canonicalize(path).ok())
            else {
                return Ok(());
            };
            let source_cache = source_cache_root.as_ref() == Some(&root);
            if source_cache || roots.contains(&root)
                || bundle_resources.is_some_and(|bundle| root.starts_with(bundle))
            {
                if let Ref::Object(id) = encoder.value(value)? {
                    sources.directories.push(Directory {
                        old: encode_text(&text),
                        objects: vec![id],
                        trailing_slash: text.ends_with('/'),
                        source_cache,
                    });
                }
            }
            Ok(())
        };
        for name in [
            "load-path",
            "find-function-source-path",
            "Info-default-directory-list",
            "Info-directory-list",
        ] {
            if let Some(id) = i.q_soft(name) {
                for path in i.symbol_value(id).list_to_vec().unwrap_or_default() {
                    directory(&path, encoder)?;
                }
            }
        }
        if let Some(id) = i.q_soft("tutorial-directory") {
            directory(&i.symbol_value(id), encoder)?;
        }
        if let Some(id) = i.q_soft("default-directory") {
            for buffer in buffers.iter().flatten() {
                let buffer = buffer.borrow();
                if let Some(value) = buffer.locals.get(&id) {
                    directory(value, encoder)?;
                }
            }
        }
        if let Some(bundle_info) = bundle_info {
            let mut info_file = |value: &Value, encoder: &mut Encoder<'_>| -> Result<()> {
                let Value::Str(text) = value else {
                    return Ok(());
                };
                let Ok(native) = text.borrow().to_os_string() else {
                    return Ok(());
                };
                let path = Path::new(&native);
                if !path.is_absolute() {
                    return Ok(());
                }
                let Some(filename) = path.file_name() else {
                    return Ok(());
                };
                let Some(parent) = path.parent().and_then(|path| std::fs::canonicalize(path).ok())
                else {
                    return Ok(());
                };
                // Info often omits the suffix from the manual filename.
                // Resolve the containing directory, not the filename.
                let Ok(relative) = parent.strip_prefix(&bundle_info) else {
                    return Ok(());
                };
                if let Ref::Object(object) = encoder.value(value)? {
                    let relative = relative.join(filename);
                    let text = crate::lisp::text::EmacsText::from_os_str(relative.as_os_str());
                    sources.info_files.push(InfoFile {
                        relative: encode_text(&text),
                        object,
                    });
                }
                Ok(())
            };
            let mut info_history = |value: &Value, encoder: &mut Encoder<'_>| -> Result<()> {
                for entry in value.list_to_vec().unwrap_or_default() {
                    if let Value::Cons(cell) = entry {
                        info_file(&cell.borrow().car, encoder)?;
                    }
                }
                Ok(())
            };
            if let Some(id) = i.q_soft("Info-history-list") {
                info_history(&i.symbol_value(id), encoder)?;
            }
            for buffer in buffers.iter().flatten() {
                let buffer = buffer.borrow();
                for name in ["Info-history", "Info-history-forward"] {
                    if let Some(value) = i.q_soft(name).and_then(|id| buffer.locals.get(&id)) {
                        info_history(value, encoder)?;
                    }
                }
            }
            drop(info_history);
            for buffer in buffers.iter().flatten() {
                let buffer = buffer.borrow();
                for name in ["Info-current-file", "Info-current-subfile"] {
                    if let Some(value) = i.q_soft(name).and_then(|id| buffer.locals.get(&id)) {
                        info_file(value, encoder)?;
                    }
                }
            }
        }
        Ok(sources)
    }

    pub fn relocate(&self, nodes: &mut [Node]) -> Result<FxHashMap<Vec<u32>, Vec<u32>>> {
        let mut files = FxHashMap::default();
        for source in &self.files {
            let text = if source.key == "remacs-prelude" {
                crate::lisp::prelude::PRELUDE
            } else {
                crate::lisp::load::embedded(&source.key)
                    .ok_or_else(|| format!("Missing image source {}", source.key))?
            };
            let path = crate::lisp::embedded_cache::materialize(&source.key, text)
                .map_err(|error| format!("Publishing image source: {error}"))?;
            let text = encode_text(&crate::lisp::text::EmacsText::from_os_str(path.as_os_str()));
            Self::replace(nodes, &source.objects, &text)?;
            files.insert(source.old.clone(), text);
        }
        let cache = crate::lisp::embedded_cache::directory();
        for entry in &self.directories {
            let old = decode_text(&entry.old).to_os_string().ok();
            let new = old
                .as_deref()
                .and_then(|path| relocated_bundle_directory(Path::new(path)));
            if new.is_none()
                && !entry.source_cache
                && old.as_deref().is_some_and(|path| Path::new(path).is_dir())
            {
                // A development source tree may contain user edits.
                continue;
            }
            let Some(path) = new.as_ref().or(cache.as_ref()) else {
                continue;
            };
            let mut text = crate::lisp::text::EmacsText::from_os_str(path.as_os_str());
            if entry.trailing_slash && !text.ends_with('/') {
                text.push('/');
            }
            Self::replace(nodes, &entry.objects, &encode_text(&text))?;
        }
        if let Some(root) = crate::lisp::load::bundle_resources() {
            for entry in &self.info_files {
                let native = decode_text(&entry.relative)
                    .to_os_string()
                    .map_err(|_| "Invalid Info source path in portable dump")?;
                let relative = Path::new(&native);
                if !relative.components().all(|part| matches!(part, Component::Normal(_))) {
                    return Err("Invalid Info source path in portable dump".into());
                }
                let path = root.join("info").join(relative);
                let text = crate::lisp::text::EmacsText::from_os_str(path.as_os_str());
                Self::replace(nodes, &[entry.object], &encode_text(&text))?;
            }
        }
        Ok(files)
    }

    fn replace(nodes: &mut [Node], objects: &[u32], new: &[u32]) -> Result<()> {
        for id in objects {
            let Some(Node::String { text, representation, .. }) = nodes.get_mut(*id as usize) else {
                return Err("Invalid image source reference".into());
            };
            *text = new.to_vec();
            if new.iter().any(|&character| character > 0x7f) {
                // The original path can be an ASCII unibyte string.
                *representation = 2;
            }
        }
        Ok(())
    }
}

fn relocated_bundle_directory(old: &Path) -> Option<PathBuf> {
    let active = crate::lisp::load::bundle_resources()?;
    let previous = old.ancestors().find(|ancestor| {
        ancestor.ends_with("Contents/Resources")
            && ancestor
                .ancestors()
                .nth(2)
                .and_then(Path::extension)
                .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
    })?;
    let current = active.join(old.strip_prefix(previous).ok()?);
    current.is_dir().then_some(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lisp::{obarray::Obarray, value::Value};

    #[test]
    fn source_capture_uses_the_original_buffer_file_variable_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let variable = interp.q("buffer-file-truename");
        assert!(interp.obarray.unintern_symbol(variable));
        let replacement = interp.intern("buffer-file-truename");
        assert_ne!(variable, replacement);

        let path = Path::new(env!("REMACS_SOURCE_ROOT")).join("lisp/simple.el");
        let load_path = interp.q("load-path");
        let lisp_directory = path.parent().unwrap();
        interp.obarray.symbol_mut(load_path).value = Value::list(vec![Value::string(
            crate::lisp::text::EmacsText::from_os_str(lisp_directory.as_os_str()),
        )]);
        assert!(interp.obarray.unintern_symbol(load_path));
        let load_path_replacement = interp.intern("load-path");
        interp.obarray.symbol_mut(load_path_replacement).value = Value::Nil;

        let buffer_id = interp.create_buffer("qa-dump-source-unintern");
        interp
            .buffers
            .get(buffer_id)
            .unwrap()
            .borrow_mut()
            .locals
            .insert(
                variable,
                Value::string(crate::lisp::text::EmacsText::from_os_str(path.as_os_str())),
            );

        let mut encoder = Encoder::new(&interp);
        let sources = Sources::capture(&interp, &mut encoder).unwrap();

        assert_eq!(sources.files.len(), 1);
        assert_eq!(sources.files[0].key, "simple");
        assert_eq!(sources.directories.len(), 1);
    }
}
