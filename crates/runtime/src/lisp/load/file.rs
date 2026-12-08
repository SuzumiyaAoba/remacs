//! File byte decoding, gzip expansion, and GNU compiled-header classification.

use super::source::eval_src_kind_with_layout;
use crate::lisp::{Interp, error::EvalResult, value::Value};

struct DecodedLoad {
    text: crate::lisp::text::EmacsText,
    file_layout: Option<crate::lisp::reader::FileReadLayout>,
}

/// Decode GNU utf-8-emacs without collapsing extended characters or raw octets.
fn decode_load_bytes(bytes: Vec<u8>, compiled: bool) -> DecodedLoad {
    if !compiled {
        return DecodedLoad {
            text: crate::lisp::builtins::coding_legacy::internal_decode(&bytes),
            file_layout: None,
        };
    }
    // Direct compiled streams use Emacs's internal encoding: unlike source
    // conversion, this accepts surrogate codes and C0/C1 byte8 sequences.
    let mut text = crate::lisp::text::EmacsText::new();
    let mut byte_widths = Vec::new();
    let mut oversized_codes = rustc_hash::FxHashMap::default();
    let mut position = 0;
    while position < bytes.len() {
        let first = bytes[position];
        let width = match first {
            0..=0x7f => 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            0xf8..=0xff => 5,
            _ => 0,
        };
        let complete = width > 0
            && position + width <= bytes.len()
            && bytes[position + 1..position + width]
                .iter()
                .all(|byte| byte & 0xc0 == 0x80);
        let (code, width) = if !complete {
            (0x3fff00 + u32::from(first), 1)
        } else if width == 2 && first < 0xc2 {
            (
                0x3fff80 + (u32::from(first & 1) << 6) + u32::from(bytes[position + 1] & 0x3f),
                2,
            )
        } else {
            // GNU's direct reader accepts noncanonical sequences and masks the
            // five-byte result to the character's 22-bit representation.
            let mut code = u32::from(first & [0, 0x7f, 0x1f, 0x0f, 0x07, 0x07][width]);
            for byte in &bytes[position + 1..position + width] {
                code = (code << 6) | u32::from(byte & 0x3f);
            }
            (code, width)
        };
        if code > 0x3fffff {
            oversized_codes.insert(text.len(), code);
        }
        let character = crate::lisp::text::EmacsChar::new(code & 0x3fffff).unwrap();
        text.push(character);
        byte_widths.push(width as u8);
        position += width;
    }
    DecodedLoad {
        text,
        file_layout: Some(crate::lisp::reader::FileReadLayout {
            bytes: std::rc::Rc::new(bytes),
            byte_widths: byte_widths.into(),
            oversized_codes: (!oversized_codes.is_empty()).then(|| std::rc::Rc::new(oversized_codes)),
        }),
    }
}

/// Read a lazy string from a compiled file by its byte offset.
pub(crate) fn compiled_dynamic_string_bytes(
    i: &mut Interp,
    bytes: &[u8],
    offset: usize,
) -> Result<Option<Vec<u8>>, crate::lisp::Flow> {
    if offset == 0 || offset > bytes.len() {
        return Ok(None);
    }
    if bytes[offset - 1] != 31 {
        if bytes[offset - 1] != b' ' {
            return Ok(None);
        }
        let mut at = offset - 1;
        while at > 0 && bytes[at - 1].is_ascii_digit() {
            at -= 1;
        }
        if at < 2 || &bytes[at - 2..at] != b"#@" {
            return Ok(None);
        }
    }
    decode_doc_string_bytes(i, &bytes[offset..]).map(Some)
}

pub(crate) fn decode_doc_string_bytes(i: &mut Interp, bytes: &[u8]) -> Result<Vec<u8>, crate::lisp::Flow> {
    let end = bytes
        .iter()
        .position(|b| *b == 31)
        .unwrap_or(bytes.len());
    let mut decoded = Vec::new();
    let mut at = 0;
    while at < end {
        let byte = bytes[at];
        at += 1;
        if byte != 1 {
            decoded.push(byte);
            continue;
        }
        let escape = if at < end { bytes[at] } else { 0 };
        at += 1;
        decoded.push(match escape {
            1 => 1,
            b'0' => 0,
            b'_' => 31,
            value => {
                return Err(i.error(format!(
                    "Invalid data in documentation file -- \u{1} followed by code {:03o}",
                    value
                )));
            }
        });
    }
    Ok(decoded)
}

/// Evaluate bytecode stored in a native unit using the enclosing load's
/// filename, history, and after-load handling.
pub(crate) fn eval_native_bytecode(i: &mut Interp, bytes: &[u8]) -> EvalResult {
    use std::{cell::RefCell, rc::Rc};

    let decoded = decode_load_bytes(bytes.to_vec(), true);
    let name = i.q("load-file-name");
    let file = match i.symbol_value(name) {
        Value::Str(file) => file.borrow().clone(),
        _ => crate::lisp::text::EmacsText::new(),
    };
    let mark = i.specbind_depth();
    let stream_symbol = i.q("get-file-char");
    let previous = i.load_stream.replace(Rc::new(RefCell::new(super::LoadStream {
        chars: Rc::new(decoded.text.chars().collect()),
        file_layout: decoded.file_layout,
        position: 0,
    })));
    let previous_symbol = i.load_stream_symbol.replace(stream_symbol);
    let was_elc = std::mem::replace(&mut i.reading_elc, true);
    let result = (|| {
        for (name, value) in [
            ("standard-input", Value::Sym(stream_symbol)),
            ("read-symbol-shorthands", Value::Nil),
            ("load-read-function", Value::Nil),
        ] {
            let variable = i.q(name);
            i.specbind(variable, value)?;
        }
        super::eager::eval_str_for_load(i, &file, &decoded.text, None, true)
    })();
    let result = i.offer_flow(result);
    i.reading_elc = was_elc;
    i.load_stream = previous;
    i.load_stream_symbol = previous_symbol;
    i.unbind_to(mark).and(result)
}

/// Read the file at PATH and evaluate all forms in it.
/// Binds `load-file-name` and `load-in-progress` like Emacs `load`.
pub fn eval_file<P: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    path: &P,
) -> EvalResult {
    eval_file_lex(i, path, false)
}

/// `--script FILE`: like `load`, but `lexical-binding' is forced on —
/// GNU's `command-line--load-script' does `setq-local lexical-binding t'
/// before eval-buffer, independent of any file cookie.
pub fn eval_file_script<P: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    path: &P,
) -> EvalResult {
    eval_file_lex(i, path, true)
}

fn eval_file_lex<P: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    path: &P,
    force_lex: bool,
) -> EvalResult {
    eval_file_lex_dumped(i, path, force_lex, false, None)
}

/// Fload reports an outdated, valid byte-code file even on a quiet load.
/// An epoch timestamp marks compiler bootstrap files exempt from that warning.
fn announce_bytecode(
    i: &mut Interp,
    file: &crate::lisp::text::EmacsStr,
    native: &std::path::Path,
    requested: &crate::lisp::text::EmacsStr,
    quiet: bool,
) -> Option<crate::lisp::text::EmacsText> {
    let source = &file[..file.len() - 1];
    let modified = |path: &std::path::Path| path.metadata().ok()?.modified().ok();
    let prefer_newer = i
        .q_soft("load-prefer-newer")
        .is_some_and(|id| i.symbol_value(id).truthy());
    let stale = if prefer_newer {
        None
    } else {
        modified(native)
            .zip(modified(&native.with_extension("el")))
            .filter(|(bytecode, source)| bytecode < source)
    };
    if quiet {
        if stale.is_some_and(|(bytecode, _)| bytecode != std::time::UNIX_EPOCH) {
            let message = i.quoted_message_text(
                "Source file `%s' newer than byte-compiled file; using older file",
                &[source.to_owned()],
            );
            i.message_with_string(&message);
        }
        return None;
    }
    let mut message = crate::lisp::text::EmacsText::from("Loading ");
    message.push_str(requested);
    message.push_str(if stale.is_some() {
        " (compiled; note, source file is newer)..."
    } else {
        "..."
    });
    i.message_with_string(&message);
    (!i.noninteractive).then_some(message)
}

pub(super) fn eval_file_lex_dumped<P: crate::lisp::text::TextSource + ?Sized>(
    i: &mut Interp,
    path: &P,
    force_lex: bool,
    dumped_like: bool,
    notice: Option<(&crate::lisp::text::EmacsStr, bool)>,
) -> EvalResult {
    let path = path.with_text(|text| text.to_owned());
    let native = crate::editor::native_path(i, &path)?;
    eval_located_file(i, &path, &native, force_lex, dumped_like, notice)
}

pub(super) fn eval_located_file(
    i: &mut Interp,
    path: &crate::lisp::text::EmacsText,
    native: &std::path::Path,
    force_lex: bool,
    dumped_like: bool,
    notice: Option<(&crate::lisp::text::EmacsStr, bool)>,
) -> EvalResult {
    // Compressed files follow jka-compr's source path: only an actual
    // .elc suffix forces rejection when the compiler header is absent.
    let elc = path.ends_with(".elc");
    if !force_lex
        && elc
        && std::fs::metadata(&native)
            .is_ok_and(|metadata| !metadata.is_file() && !metadata.is_dir())
    {
        return Err(i.error_q_text("File `%s' was not compiled in Emacs", &[path.clone()]));
    }
    let bytes = std::fs::read(native).map_err(|error| {
        let symbol = if error.kind() == std::io::ErrorKind::NotFound {
            i.q("file-missing")
        } else {
            crate::lisp::sym::FILE_ERROR
        };
        i.signal_data(
            symbol,
            vec![
                Value::string("Opening input file"),
                Value::string(error.to_string()),
                Value::string(path.clone()),
            ],
        )
    })?;
    let bytes = if path.ends_with(".gz") {
        gunzip(&bytes).ok_or_else(|| {
            i.signal_data(
                crate::lisp::sym::FILE_ERROR,
                vec![
                    Value::string("Opening input file"),
                    Value::string("Malformed or misplaced compressed data"),
                    Value::string(path.clone()),
                ],
            )
        })?
    } else {
        bytes
    };
    // Fload validates the compiler header before reading/evaluating forms.
    // --script uses eval-buffer instead and does not impose this check.
    let version = if force_lex {
        0
    } else {
        compiled_file_version(i, &bytes)?
    };
    if !force_lex && elc && version == 0 {
        return Err(i.error_q_text("File `%s' was not compiled in Emacs", &[path.clone()]));
    }
    let compiled = !force_lex && (elc || version > 1);
    let message = notice
        .filter(|_| elc && !i.boot_loading)
        .and_then(|(requested, quiet)| announce_bytecode(i, path, native, requested, quiet));
    let src = decode_load_bytes(bytes, compiled);
    // Track load-file-name / load-in-progress like Emacs does.  GNU
    // binds `load-file-name' to the filename `openp' located — the
    // tried path itself, not its truename.
    let result = eval_src_kind_with_layout(
        i,
        &path,
        &src.text,
        force_lex,
        dumped_like,
        compiled,
        src.file_layout.as_ref(),
    );
    if result.is_ok()
        && let Some(mut message) = message
    {
        message.push_str("done");
        i.message_with_string(&message);
    }
    result
}

/// GNU safe_to_load_version: inspect at most 512 raw bytes, searching
/// after the first newline. Empty files return 1; zero rejects .elc.
/// The marker alone is insufficient, and historical headers remain valid.
fn compiled_file_version(i: &mut Interp, bytes: &[u8]) -> Result<i32, crate::lisp::Flow> {
    let bytes = &bytes[..bytes.len().min(512)];
    if bytes.is_empty() {
        return Ok(1);
    }
    let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') else {
        return Ok(0);
    };
    let variable = i.q("bytecomp-version-regexp");
    let pattern = i.symbol_value(variable);
    let Value::Str(pattern) = &pattern else {
        return Err(i.wrong_type_mut("stringp", &pattern));
    };
    let regexp =
        crate::lisp::regexp::compile_case(pattern.borrow().as_str(), true).map_err(|error| {
            let symbol = i.q("invalid-regexp");
            i.signal_data(symbol, vec![Value::string(error.0)])
        })?;
    let chars: Vec<_> = bytes[newline..]
        .iter()
        .map(|byte| char::from(*byte))
        .collect();
    let syntax = crate::editor::re_syntax(i);
    if crate::lisp::regexp::search(
        &regexp,
        &chars,
        0,
        &syntax,
        &crate::editor::re_category(i),
        crate::lisp::regexp::NO_POINT,
    )
    .is_none()
    {
        return Ok(0);
    }
    Ok(if newline > 4 {
        i32::from(bytes[4] as i8)
    } else {
        1
    })
}

/// Decompress gzip data; None on malformed input.
fn gunzip(bytes: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut d = flate2::read::GzDecoder::new(bytes);
    let mut out = Vec::new();
    d.read_to_end(&mut out).ok().map(|_| out)
}

#[cfg(test)]
mod script_load_tests {
    use super::eval_file_script;
    use crate::lisp::Interp;

    #[test]
    fn script_evaluation_uses_a_lexical_load_buffer_and_accepts_elc_suffix() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let path = std::env::temp_dir().join(format!(
                    "remacs-script-load-{}.elc",
                    std::process::id()
                ));
                let source = concat!(
                    "#!/usr/bin/env remacs-lisp\n",
                    "(setq qa-script-load-state\n",
                    "      (list (bufferp standard-input)\n",
                    "            (eq standard-input (current-buffer))\n",
                    "            lexical-binding\n",
                    "            (with-current-buffer standard-input lexical-binding)\n",
                    "            (string-prefix-p \";; -*- lexical-binding: t -*-\\n\"\n",
                    "                             (with-current-buffer standard-input (buffer-string)))))\n",
                    "(setq qa-script-load-closure\n",
                    "      (let ((captured 'script-lexical)) (lambda () captured)))\n"
                );
                std::fs::write(&path, source).unwrap();

                let result = (|| {
                    let mut interp = Interp::new();
                    interp
                        .eval_str(
                            "(defvar qa-script-load-state nil)\
                             (defvar qa-script-load-closure nil)",
                        )
                        .unwrap();
                    let original_buffer = interp.current_buffer;
                    let standard_input = interp.q("standard-input");
                    let original_input = interp.symbol_value(standard_input);
                    let lexical_binding = interp.q("lexical-binding");
                    let original_lexical = interp.symbol_value(lexical_binding);
                    eval_file_script(&mut interp, &path.to_string_lossy()).unwrap();

                    let state = interp.q("qa-script-load-state");
                    assert_eq!(interp.prin1_to_string(&interp.symbol_value(state)), "(t t t t t)");
                    let closure = interp.q("qa-script-load-closure");
                    let function = interp.symbol_value(closure);
                    let value = interp.apply(&function, vec![]).unwrap();
                    assert_eq!(interp.prin1_to_string(&value), "script-lexical");
                    assert_eq!(interp.current_buffer, original_buffer);
                    assert!(crate::lisp::builtins::eq_values(
                        &interp.symbol_value(standard_input),
                        &original_input
                    ));
                    assert!(crate::lisp::builtins::eq_values(
                        &interp.symbol_value(lexical_binding),
                        &original_lexical
                    ));
                })();

                let _ = std::fs::remove_file(path);
                result
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
