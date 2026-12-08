//! GNU DOC-file indexing and built-in documentation lookup.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::PathBuf,
};

use crate::lisp::{
    Interp,
    error::{EvalResult, Flow},
    obarray::sym,
    text::EmacsText,
    value::{SymId, Value},
};

type DocIndex = HashMap<String, usize>;

// Entries use US + KIND + NAME + newline, followed by the body.
fn doc_headers(bytes: &[u8]) -> impl Iterator<Item = (usize, Option<(&[u8], usize)>)> {
    let mut position = 0;
    bytes
        .split(|&byte| byte == 0x1f)
        .enumerate()
        .filter_map(move |(entry, record)| {
            let start = position;
            position += record.len() + 1;
            if entry == 0 {
                return None;
            }
            let header = record
                .iter()
                .position(|&byte| byte == b'\n')
                .map(|newline| (&record[..newline], start + newline + 1));
            Some((start - 1, header))
        })
}

fn doc_path(i: &mut Interp) -> Result<Option<(EmacsText, PathBuf)>, Flow> {
    let dir_sym = i.q("doc-directory");
    let Value::Str(dir) = i.symbol_value(dir_sym) else {
        return Ok(None);
    };
    let file_sym = i.q("internal-doc-file-name");
    let file_value = i.symbol_value(file_sym);
    let Value::Str(file) = &file_value else {
        return Ok(None);
    };
    let file = file.borrow().clone();
    let absolute = crate::editor::f_file_name_absolute_p(i, vec![file_value].into())?;
    let path = if absolute.truthy() {
        file.clone()
    } else {
        let mut path = dir.borrow().clone();
        path.append(&file);
        path
    };
    let path = crate::editor::coded_native_path(i, &Value::string(path))?;
    Ok(Some((file, path)))
}

fn doc_index(i: &mut Interp) -> Option<DocIndex> {
    let (_, path) = doc_path(i).ok()??;
    let bytes = std::fs::read(path).ok()?;
    Some(
        doc_headers(&bytes)
            .filter_map(|(_, header)| {
                let (key, offset) = header?;
                if !matches!(key.first(), Some(b'F' | b'V')) || bytes[offset..].starts_with(b"SKIP")
                {
                    return None;
                }
                Some((String::from_utf8_lossy(key).into_owned(), offset))
            })
            .collect(),
    )
}

fn install_variable_doc(i: &mut Interp, property: SymId, name: &str, offset: usize) {
    if let Some(id) = i.obarray.intern_soft(name) {
        if i.bound_p(id) {
            i.put_prop(id, property, Value::Int(offset as i128));
        }
    }
}

/// Install documentation after startup supplies the definitions.
pub(crate) fn install_builtin_docs(i: &mut Interp) {
    let Some(index) = doc_index(i) else { return };
    let prop = i.q("variable-documentation");
    for (key, &offset) in &index {
        if let Some(name) = key.strip_prefix('V') {
            install_variable_doc(i, prop, name, offset);
        }
    }
    i.subr_doc_offsets = Some(function_offsets(&index));
}

fn function_offsets(index: &DocIndex) -> std::collections::BTreeMap<String, usize> {
    index
        .iter()
        .filter_map(|(key, &offset)| Some((key.strip_prefix('F')?.to_owned(), offset)))
        .collect()
}

/// Rebind numeric DOC references after a portable image changes its resource
/// directory. Saved strings, forms, and external .elc references are independent.
pub(crate) fn relocate_builtin_docs(i: &mut Interp) {
    let file = i.q("internal-doc-file-name");
    let filename = i.symbol_value(file);
    if !matches!(filename, Value::Str(_))
        || crate::editor::f_file_name_absolute_p(i, vec![filename].into())
            .is_ok_and(|absolute| absolute.truthy())
    {
        return;
    }
    let Some(index) = doc_index(i) else { return };
    i.subr_doc_offsets = Some(function_offsets(&index));
    let prop = i.q("variable-documentation");
    for id in i.obarray.all_ids() {
        let old = i.get_prop(id, prop);
        if old.fixnump() && !matches!(old, Value::Int(0)) {
            let key = format!("V{}", i.symbol_name(id));
            let updated = index
                .get(&key)
                .map_or(Value::Nil, |&offset| Value::Int(offset as i128));
            i.put_prop(id, prop, updated);
        }
    }
}

/// Older portable images do not carry the primitive DOC slots.
pub(crate) fn ensure_subr_doc_offsets(i: &mut Interp) {
    if i.subr_doc_offsets.is_none() {
        i.subr_doc_offsets = Some(
            doc_index(i)
                .as_ref()
                .map(function_offsets)
                .unwrap_or_default(),
        );
    }
}

pub(crate) fn snarf_doc(i: &mut Interp, bytes: &[u8]) -> EvalResult {
    let prop = i.q("variable-documentation");
    for (position, header) in doc_headers(bytes) {
        let invalid = |i: &Interp| -> Flow {
            i.signal_data(
                sym::ERROR,
                vec![Value::string(format!(
                    "DOC file invalid at position {position}"
                ))],
            )
        };
        let Some((header, offset)) = header else {
            return Err(invalid(i));
        };
        let Some((&kind, name)) = header.split_first() else {
            return Err(invalid(i));
        };
        if kind == b'S' || bytes[offset..].starts_with(b"SKIP") {
            continue;
        }
        let name = String::from_utf8_lossy(name);
        match kind {
            b'V' => install_variable_doc(i, prop, &name, offset),
            b'F' => {
                if let Some(id) = i.obarray.intern_soft(&name) {
                    let function =
                        crate::lisp::builtins::data::macro_inner(i, i.symbol_function(id));
                    match function {
                        Value::Subr(subr) => {
                            i.subr_doc_offsets
                                .get_or_insert_default()
                                .insert(subr.name.to_owned(), offset);
                        }
                        Value::Lambda(closure) if closure.is_bytecode() => {
                            if let Some(items) = &closure.bc_items {
                                if let Some(doc) = items.borrow_mut().get_mut(4) {
                                    if super::diagnostics::is_documentation_string(doc) {
                                        *doc = Value::Int(offset as i128);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ if i.obarray.intern_soft(&name).is_none() => continue,
            _ => return Err(invalid(i)),
        }
    }
    Ok(Value::Nil)
}

pub(crate) fn doc_text(i: &mut Interp, name: &str) -> Result<Option<EmacsText>, Flow> {
    let Some(offset) = doc_offset(i, name) else {
        return Ok(None);
    };
    doc_text_at(i, offset)
}

/// A subr's DOC slot survives filename changes and missing entries.
pub(crate) fn doc_offset(i: &mut Interp, name: &str) -> Option<usize> {
    if let Some(offsets) = &i.subr_doc_offsets {
        return offsets.get(name).copied();
    }
    let rc = doc_index(i)?;
    rc.get(&format!("F{name}")).copied()
}

fn read_doc_entry(file: File, offset: usize) -> io::Result<Option<Vec<u8>>> {
    // GNU checks up to the start of the aligned read block, with at
    // least 1024 bytes of lookbehind when the offset allows it.
    let prefix_len = offset.min(1024.max(offset % 8192));
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start((offset - prefix_len) as u64))?;
    let mut prefix = Vec::with_capacity(prefix_len);
    reader
        .by_ref()
        .take(prefix_len as u64)
        .read_to_end(&mut prefix)?;
    if prefix.len() != prefix_len || prefix.pop() != Some(b'\n') {
        return Ok(None);
    }
    if prefix.iter().rev().find(|&&byte| byte <= b' ') != Some(&0x1f) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    reader.read_until(0x1f, &mut bytes)?;
    Ok(Some(bytes))
}

/// DOC-entry text starting at byte offset OFF (GNU `get_doc_string'
/// for `variable-documentation'/function cells that store raw
/// positions).
pub(crate) fn doc_text_at(i: &mut Interp, off: usize) -> Result<Option<EmacsText>, Flow> {
    let Some((file, path)) = doc_path(i)? else {
        return Ok(None);
    };
    let bytes = match File::open(path).and_then(|file| read_doc_entry(file, off)) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            let mut message = EmacsText::from("Cannot open doc string file \"");
            message.append(&file);
            message.push_str("\"\n");
            return Ok(Some(message));
        }
        Err(error) => {
            return Err(crate::editor::report_file_errno(
                i,
                "Read error on documentation file",
                vec![Value::string(file)],
                &error,
            ));
        }
    };
    let decoded = crate::lisp::load::decode_doc_string_bytes(i, &bytes)?;
    Ok(Some(
        EmacsText::from_internal_bytes(&decoded, true)
            .unwrap_or_else(|_| EmacsText::from_external_bytes(&decoded)),
    ))
}

pub(super) fn f_function_documentation(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match i.indirect_function_value(&a[0]) {
        Value::ModuleFunction(function) => Ok(function.documentation.clone()),
        Value::Subr(s) => {
            if let Some(documentation) = crate::lisp::builtins::comp::native_documentation(s) {
                return Ok(documentation);
            }
            // GNU's doc slot for a dumped builtin is the DOC offset.
            if let Some(off) = doc_offset(i, s.name) {
                return Ok(Value::Int(off as i128));
            }
            if !s.doc.is_empty() {
                return Ok(Value::string(s.doc));
            }
            Ok(Value::Nil)
        }
        _ => Ok(Value::Nil),
    }
}
