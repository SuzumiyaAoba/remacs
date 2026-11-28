//! Resolve native compilation output and find a current unit during library loading.
use crate::lisp::text::{EmacsStr, EmacsText};
use crate::lisp::{EvalResult, Flow, Interp, Value, sym};

fn writable_eln_base(i: &mut Interp) -> EvalResult {
    let path = i.q("native-comp-eln-load-path");
    let mut tail = i.symbol_value(path);
    let mut cycle = crate::lisp::builtins::listfn::ListCycle::new(&tail);
    let exists = Value::Sym(i.q("file-exists-p"));
    let writable = Value::Sym(i.q("file-writable-p"));
    let mkdir = Value::Sym(i.q("make-directory"));
    while let Value::Cons(cell) = tail {
        let dir = crate::lisp::eval::cons_car(i, &cell)?;
        if i.apply(&exists, vec![dir.clone()])?.truthy() {
            if i.apply(&writable, vec![dir.clone()])?.truthy() {
                return Ok(dir);
            }
        } else {
            match i.apply(&mkdir, vec![dir.clone(), Value::t()]) {
                Ok(_) => return Ok(dir),
                Err(Flow::Signal(signal)) if !signal.is_symbol(sym::QUIT) => {}
                Err(flow) => return Err(flow),
            }
        }
        tail = crate::lisp::eval::cons_cdr(i, &cell)?;
        cycle.step(i, &tail)?;
    }
    if !tail.is_nil() {
        return Err(i.wrong_type_mut("listp", &tail));
    }
    Err(i.error_q::<str>(
        "Cannot find suitable directory for output in `native-comp-eln-load-path'.",
        &[],
    ))
}

/// GNU probes the configured candidates in order. A relative base is
/// resolved against invocation-directory when constructing the output name.
fn eln_output_directory(
    i: &mut Interp,
    target_directory: Option<&Value>,
) -> Result<EmacsText, Flow> {
    let base = match target_directory {
        Some(Value::Str(directory)) => Value::Str(directory.clone()),
        Some(Value::Nil) | None => writable_eln_base(i)?,
        Some(other) => return Err(i.wrong_type_mut("stringp", other)),
    };
    let invocation_directory_symbol = i.q("invocation-directory");
    let expanded = expand(i, base, i.symbol_value(invocation_directory_symbol))?;
    let version = i.q("comp-native-version-dir");
    let mut directory = expand(i, i.symbol_value(version), Value::string(expanded))?;
    if !directory.ends_with('/') {
        directory.push('/');
    }
    Ok(directory)
}

/// `<base>-<md5(truename)>-<md5(contents)>.eln' — GNU's naming.
pub(super) fn eln_rel_filename<P: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    path: &P,
) -> Result<EmacsText, Flow> {
    let path = path.with_text(|text| crate::editor::expand_file_name_str(i, text));
    let native = crate::editor::native_path(i, &path)?;
    if !native.exists() {
        return Err(i.signal_data(sym::FILE_MISSING, vec![Value::string(path)]));
    }
    let true_name = std::fs::canonicalize(&native).map_err(|error| {
        crate::editor::report_file_errno(
            i,
            "Resolving input file",
            vec![Value::string(path.clone())],
            &error,
        )
    })?;
    let data = std::fs::read(&native).map_err(|error| {
        crate::editor::report_file_errno(
            i,
            "Opening input file",
            vec![Value::string(path.clone())],
            &error,
        )
    })?;
    use md5::{Digest, Md5};
    let physical = EmacsText::from_os_str(true_name.as_os_str());
    let mut contents = Md5::new();
    if physical.ends_with(".gz") {
        hash_compressed_source(&data, &mut contents).ok_or_else(|| {
            let error = i.q("file-notify-error");
            i.signal_data(
                error,
                vec![Value::string("hashing failed"), Value::string(&physical)],
            )
        })?;
    } else {
        contents.update(&data);
    }
    // The system Lisp prefix can change when a macOS app is moved. GNU uses
    // a double slash to keep these cache keys independent of installation.
    let portable = crate::lisp::load::bundled_relative_path(&true_name).map(|relative| {
        let mut name = EmacsText::from("//");
        name.push_str(EmacsText::from_os_str(relative.as_os_str()));
        name
    });
    let physical = portable.as_ref().unwrap_or(&physical);
    let filename = physical.strip_suffix(".gz").unwrap_or(physical);
    let path_hash = Md5::digest(filename.to_owned().to_internal_bytes(true).unwrap());
    // GNU takes exactly the final three characters off the source name,
    // including when its basename contains multiple .el suffixes.
    let end = filename.len().checked_sub(3).ok_or_else(|| {
        i.signal_data(
            sym::ARGS_OUT_OF_RANGE,
            vec![Value::string(filename), Value::Int(0), Value::Int(-3)],
        )
    })?;
    let stem = &filename[..end];
    let mut result = stem
        .rsplit_once('/')
        .map_or(stem, |(_, name)| name)
        .to_owned();
    result.push_str(format!(
        "-{}-{}.eln",
        digest_prefix(&path_hash),
        digest_prefix(&contents.finalize())
    ));
    Ok(result)
}

pub(super) fn cached_eln_filename(
    i: &mut Interp,
    source: &EmacsText,
    target_directory: Option<&Value>,
) -> Result<EmacsText, Flow> {
    let relative = eln_rel_filename(i, source)?;
    let mut path = eln_output_directory(i, target_directory)?;
    let preloaded = i.q("comp-file-preloaded-p");
    let is_preloaded = if i.symbol_value(preloaded).truthy() {
        true
    } else if let Some(files) = crate::editor::lisp_getenv(i, "LISP_PRELOADED") {
        let basename = Value::Sym(i.q("file-name-base"));
        let name = i.apply(&basename, vec![Value::string(source.clone())])?;
        let split = Value::Sym(i.q("split-string"));
        let files = i.apply(&split, vec![Value::string(files)])?;
        let mapcar = Value::Sym(i.q("mapcar"));
        let names = i.apply(&mapcar, vec![basename, files])?;
        let member = Value::Sym(i.q("member"));
        i.apply(&member, vec![name, names])?.truthy()
    } else {
        false
    };
    if is_preloaded {
        path.push_str("preloaded/");
    }
    path.push_str(&relative);
    Ok(path)
}

fn digest_prefix(digest: &[u8]) -> String {
    digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// GNU's md5_gz_stream accepts gzip or zlib framing and stops at the
/// first complete stream. Truncated streams do not produce cache keys.
fn hash_compressed_source(data: &[u8], hash: &mut md5::Md5) -> Option<()> {
    use flate2::{Decompress, FlushDecompress, Status};
    use md5::Digest;
    if data.starts_with(&[0x1f, 0x8b]) {
        std::io::copy(&mut flate2::read::GzDecoder::new(data), hash).ok()?;
        return Some(());
    }
    let mut decoder = Decompress::new(true);
    let mut output = [0; 8192];
    loop {
        let start = decoder.total_in();
        let written = decoder.total_out();
        let status = decoder
            .decompress(&data[start as usize..], &mut output, FlushDecompress::None)
            .ok()?;
        let count = (decoder.total_out() - written) as usize;
        hash.update(&output[..count]);
        if status == Status::StreamEnd {
            return Some(());
        }
        if count == 0 && decoder.total_in() == start {
            return None;
        }
    }
}

fn expand(i: &mut Interp, filename: Value, base: Value) -> Result<EmacsText, Flow> {
    let value =
        crate::lisp::builtins::call_canonical_builtin(i, "expand-file-name", vec![filename, base])?;
    match value {
        Value::Str(name) => Ok(name.borrow().clone()),
        other => Err(i.wrong_type_mut("stringp", &other)),
    }
}

pub(super) fn source_for_bytecode(
    i: &mut Interp,
    file: &EmacsStr,
) -> Result<Option<EmacsText>, Flow> {
    if !file.ends_with(".elc") {
        return Ok(None);
    }
    let mut source = file[..file.len() - 1].to_owned();
    if crate::editor::native_path(i, &source)?.is_file() {
        return Ok(Some(source));
    }
    source.push_str(".gz");
    Ok(crate::editor::native_path(i, &source)?.is_file().then_some(source))
}

/// GNU openp only substitutes a cached unit after selecting byte-code.
/// Reading the cache never creates a directory or triggers compilation.
pub(crate) fn cached_eln_for_load(
    i: &mut Interp,
    requested: &EmacsStr,
    selected: &EmacsStr,
) -> Result<Option<EmacsText>, Flow> {
    use crate::lisp::builtins::hashfn::{f_puthash, f_remhash};
    let selected = crate::editor::expand_file_name_str(i, selected);
    let flag = i.q("load-no-native");
    let bypass = requested.ends_with(".elc") || i.symbol_value(flag).truthy();
    let excluded = i.q("comp-no-native-file-h");
    let excluded = i.symbol_value(excluded);
    let filename = Value::string(&selected);
    if bypass {
        f_puthash(i, vec![filename, Value::t(), excluded].into())?;
        return Ok(None);
    }
    f_remhash(i, vec![filename, excluded].into())?;
    if !selected.ends_with(".elc") {
        return Ok(None);
    }
    let source = if let Some(source) = source_for_bytecode(i, &selected)? {
        source
    } else {
        let warn = i.q("native-comp-warning-on-missing-source");
        if !i.symbol_value(warn).truthy() {
            // GNU still attempts the compressed source when warnings are
            // disabled, so the missing input becomes a file-missing error.
            let mut missing = selected[..selected.len() - 1].to_owned();
            missing.push_str(".gz");
            return Err(i.signal_data(sym::FILE_MISSING, vec![Value::string(missing)]));
        }
        if crate::lisp::load::locate_full(i, "simple.el", false, false)?.is_some() {
            let warnings = i.q("delayed-warnings-list");
            let category = i.q("native-compiler");
            let warning = Value::list(vec![
                Value::Sym(category),
                Value::string(format!(
                    "Cannot look up .eln file for {selected} because no source file was found for it"
                )),
            ]);
            i.set_symbol(warnings, Value::cons(warning, i.symbol_value(warnings)))?;
        }
        return Ok(None);
    };
    let name = Value::string(eln_rel_filename(i, &source)?);
    let bytecode = crate::editor::native_path(i, &selected)?;
    let Ok(bytecode_time) = bytecode.metadata().and_then(|m| m.modified()) else {
        return Ok(None);
    };
    let candidate = |i: &mut Interp, dir: Value| -> Result<Option<EmacsText>, Flow> {
        let path = expand(i, name.clone(), dir)?;
        let file = crate::editor::native_path(i, &path)?;
        Ok(std::fs::metadata(&file)
            .ok()
            .filter(|meta| {
                meta.is_file()
                    && meta.modified().is_ok_and(|time| time >= bytecode_time)
                    && std::fs::File::open(&file).is_ok()
            })
            .map(|_| path))
    };
    let version = i.q("comp-native-version-dir");
    let paths = i.q("native-comp-eln-load-path");
    let mut tail = i.symbol_value(paths);
    let mut cycle = crate::lisp::builtins::listfn::ListCycle::new(&tail);
    let mut last = Value::Nil;
    let mut found = None;
    while let Value::Cons(cell) = tail {
        let dir = crate::lisp::eval::cons_car(i, &cell)?;
        last = Value::string(expand(i, i.symbol_value(version), dir)?);
        found = candidate(i, last.clone())?;
        if found.is_some() {
            break;
        }
        tail = crate::lisp::eval::cons_cdr(i, &cell)?;
        if cycle.advance(i, &tail)? {
            break;
        }
    }
    if found.is_none() {
        if last.is_nil() {
            last = Value::string(expand(i, i.symbol_value(version), Value::Nil)?);
        }
        let preloaded = expand(i, Value::string("preloaded"), last)?;
        found = candidate(i, Value::string(preloaded))?;
    }
    if found.is_some() {
        let table = i.q("comp-eln-to-el-h");
        f_puthash(
            i,
            vec![name, Value::string(source), i.symbol_value(table)].into(),
        )?;
    }
    Ok(found)
}

/// Cached units use their corresponding .elc name for load-history and
/// after-load hooks. A manually loaded unit keeps its own name.
pub(crate) fn effective_eln_filename(i: &mut Interp, actual: &EmacsStr) -> Result<EmacsText, Flow> {
    let filename = crate::lisp::builtins::call_canonical_builtin(
        i,
        "file-name-nondirectory",
        vec![Value::string(actual)],
    )?;
    let table = i.q("comp-eln-to-el-h");
    match crate::lisp::builtins::hashfn::gethash_entry(i, &filename, &i.symbol_value(table))? {
        None | Some(Value::Nil) => Ok(actual.to_owned()),
        Some(Value::Str(source)) => {
            let source = source.borrow();
            let mut bytecode = if source.ends_with("el.gz") {
                source[..source.len() - 3].to_owned()
            } else {
                source.clone()
            };
            bytecode.push('c');
            Ok(bytecode)
        }
        Some(other) => Err(i.wrong_type_mut("stringp", &other)),
    }
}
