//! Ordered source evaluation and eager macro expansion while loading.

use super::history::progn_children;
use super::locate::{embedded_entry, path_is_bundled_source};
use crate::lisp::{Interp, error::EvalResult, value::Value};
use std::rc::Rc;

/// Read and eval each top-level form, eagerly expanding macros the way
/// GNU's `internal-macroexpand-for-load' does during `load'.  This is
/// what resolves macro autoloads (e.g. `define-minor-mode') at load
/// time rather than first call.
pub(super) fn eval_str_for_load(
    i: &mut Interp,
    file: &crate::lisp::text::EmacsStr,
    src: &crate::lisp::text::EmacsStr,
    load_buffer: Option<&crate::lisp::value::BufferRef>,
    compiled: bool,
) -> EvalResult {
    let native_bridges = native_backend_bridges(i, file, src);
    let native_driver = (!native_bridges.is_empty()).then(|| i.q("comp--native-compile"));
    let stream = if load_buffer.is_none() {
        i.load_stream.clone()
    } else {
        None
    };
    let file_layout = stream
        .as_ref()
        .and_then(|stream| stream.borrow().file_layout.clone());
    let oversized_codes = file_layout.as_ref().and_then(|layout| layout.oversized_codes.as_ref());
    let mut chars: Rc<Vec<crate::lisp::text::EmacsChar>> = stream
        .as_ref()
        .map(|stream| stream.borrow().chars.clone())
        .unwrap_or_else(|| Rc::new(src.chars().collect()));
    // Refresh from the live buffer even before the first form: binding
    // watchers may already have changed or narrowed the source.
    let mut source_version = None;
    let mut pos = 0usize;
    let mut last = Value::Nil;
    // Capture availability once per stream, as GNU readevalloop does.
    // The symbol itself remains live so redefinitions during the load
    // affect later calls.  Compiled streams have already been expanded.
    let expander = i.q("internal-macroexpand-for-load");
    let expander = if i.fbound_p(expander) && !compiled {
        Value::Sym(expander)
    } else {
        Value::Nil
    };
    let lrf_sym = i.q("load-read-function");
    let source_multibyte = match load_buffer {
        Some(buffer) => crate::lisp::builtins::readfn::buffer_source_multibyte(i, buffer)?,
        None => true,
    };
    let stream_source = i.load_stream_symbol.map(Value::Sym).unwrap_or(Value::Nil);
    let result = 'load: loop {
        if let Some(buffer) = load_buffer {
            let b = buffer.borrow();
            if !b.live {
                break 'load Err(i.error("Reading from killed buffer"));
            }
            pos = b.point();
            let version = (b.text.chars_mod_tick.get(), b.zv);
            if source_version != Some(version) {
                chars = Rc::new(b.text.text().chars().take(b.zv).collect());
                source_version = Some(version);
            }
        } else if let Some(stream) = &stream {
            pos = stream.borrow().position;
        }
        // GNU's `readevalloop' peeks at the stream itself; the
        // `load-read-function' is consulted only while content remains,
        // so a trailing-whitespace file never reaches it, and a custom
        // reader's `end-of-file' signal propagates as a real error
        // rather than ending the load cleanly.
        let syntax_at = |position: usize| {
            if oversized_codes
                .as_ref()
                .is_some_and(|codes| codes.contains_key(&position))
            {
                None
            } else {
                chars
                    .get(position)
                    .and_then(|character| character.unicode())
            }
        };
        let next = {
            let lrf = i.symbol_value(lrf_sym);
            let is_default = matches!(&lrf, Value::Nil)
                || matches!(&lrf, Value::Sym(s) if i.q_soft("read") == Some(*s));
            if is_default {
                // GNU's readevalloop consumes top-level whitespace and
                // semicolon comments before calling the reader.  In
                // particular, a comment-only tail is clean EOF rather than
                // an `end-of-file' signal from the reader.
                let mut read_pos = pos;
                loop {
                    while read_pos < chars.len()
                        && syntax_at(read_pos).is_some_and(|c| {
                            matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r' | '\u{A0}')
                        })
                    {
                        read_pos += 1;
                    }
                    if read_pos < chars.len() && syntax_at(read_pos) == Some(';') {
                        while read_pos < chars.len() && syntax_at(read_pos) != Some('\n') {
                            read_pos += 1;
                        }
                        continue;
                    }
                    break;
                }
                if let Some(buffer) = load_buffer {
                    buffer.borrow_mut().set_point(read_pos);
                }
                if let Some(stream) = &stream {
                    stream.borrow_mut().position = read_pos;
                }
                if read_pos >= chars.len() {
                    break 'load Ok(last);
                }
                let _rt = std::time::Instant::now();
                // Loaded forms never position symbols. Only buffer
                // sources add line/column data to syntax errors.
                let (read, end) = crate::lisp::builtins::readfn::read_parser_at_with_layout(
                    i,
                    chars.clone(),
                    read_pos,
                    None,
                    load_buffer.is_some(),
                    source_multibyte,
                    file_layout.as_ref(),
                );
                if let Some(buffer) = load_buffer {
                    buffer.borrow_mut().set_point(end);
                }
                if let Some(stream) = &stream {
                    stream.borrow_mut().position = end;
                }
                match read {
                    Err(error) => {
                        let context = match load_buffer {
                            Some(buffer) => Value::Buffer(buffer.clone()),
                            None => {
                                let filename = i.q("load-true-file-name");
                                i.symbol_value(filename)
                            }
                        };
                        break 'load crate::lisp::builtins::readfn::finish_stream_read(
                            i,
                            Err(error),
                            Some(context),
                        );
                    }
                    Ok(Some(f)) => {
                        let e = _rt.elapsed().as_micros();
                        if std::env::var_os("LOAD_TIME_SPLIT").is_some() && e > 3000 {
                            eprintln!("[read {}@{}] {}us", file, pos, e);
                        }
                        Some((f, end))
                    }
                    Ok(None) => None,
                }
            } else if let Some(buffer) = load_buffer {
                let mut p = pos;
                loop {
                    while p < chars.len()
                        && syntax_at(p).is_some_and(|c| {
                            matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r' | '\u{A0}')
                        })
                    {
                        p += 1;
                    }
                    if p < chars.len() && syntax_at(p) == Some(';') {
                        while p < chars.len() && syntax_at(p) != Some('\n') {
                            p += 1;
                        }
                        continue;
                    }
                    break;
                }
                buffer.borrow_mut().set_point(p);
                if p >= chars.len() {
                    break 'load Ok(last);
                }
                match i.apply(&lrf, vec![Value::Buffer(buffer.clone())]) {
                    Err(f) => break 'load Err(f),
                    Ok(form) => Some((form, buffer.borrow().point())),
                }
            } else {
                let stream = stream.as_ref().expect("direct load stream");
                // GNU `readevalloop::read_next' consumes whitespace and
                // `;'-comments on the stream itself before checking EOF,
                // so the read function only ever sees real input.
                let mut p = stream.borrow().position;
                loop {
                    while p < chars.len()
                        && syntax_at(p).is_some_and(|c| {
                            matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r' | '\u{A0}')
                        })
                    {
                        p += 1;
                    }
                    if p < chars.len() && syntax_at(p) == Some(';') {
                        while p < chars.len() && syntax_at(p) != Some('\n') {
                            p += 1;
                        }
                        continue;
                    }
                    break;
                }
                stream.borrow_mut().position = p;
                if p >= chars.len() {
                    break 'load Ok(last);
                }
                match i.apply(&lrf, vec![stream_source.clone()]) {
                    Err(f) => break 'load Err(f),
                    Ok(form) => {
                        pos = stream.borrow().position;
                        Some((form, pos))
                    }
                }
            }
        };
        if i.dbg_flags & 0x8000 != 0 {
            if let Some((form, end)) = &next {
                eprintln!(
                    "[load-pos] {}: {}..{} len={} head={}",
                    file,
                    pos,
                    end,
                    chars.len(),
                    i.princ_to_string(form)
                        .chars()
                        .take(60)
                        .collect::<crate::lisp::text::EmacsText>()
                );
            }
        }
        match next {
            Some((form, end)) => {
                pos = end;
                if let Some(buffer) = load_buffer {
                    buffer.borrow_mut().set_point(end);
                }
                if let Some(stream) = &stream {
                    stream.borrow_mut().position = end;
                }
                let t0 = (i.dbg_flags & 0x200 != 0).then(std::time::Instant::now);
                let evaluated = eval_for_load(i, form.clone(), &expander);
                // comp.el/comp-run.el initialize the real GNU helper
                // surface, but their libgccjit driver cannot replace this
                // build's cc backend. Restore the backend after every form,
                // including one whose eager expansion or evaluation signals:
                // a defun may install its function cell before a declaration
                // action fails.
                for (symbol, function) in &native_bridges {
                    if native_driver == Some(*symbol) {
                        let definition = i.symbol_function(*symbol);
                        if matches!(definition, Value::Lambda(_))
                            && !crate::lisp::builtins::eq_values(&definition, function)
                        {
                            let frontend = i.q(crate::lisp::builtins::comp::LISP_NATIVE_COMPILER);
                            i.obarray.symbol_mut(frontend).function = definition;
                        }
                    }
                    i.obarray.symbol_mut(*symbol).function = function.clone();
                }
                match evaluated {
                    Ok(v) => {
                        last = v;
                        if let Some(t0) = t0 {
                            let ms = t0.elapsed().as_millis();
                            let min: u128 = std::env::var("REMACS_FORM_PROF")
                                .ok()
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(10);
                            if ms >= min {
                                eprintln!(
                                    "[form {}@{}] {}ms {}",
                                    file,
                                    end,
                                    ms,
                                    i.princ_to_string(&form)
                                        .chars()
                                        .take(90)
                                        .collect::<crate::lisp::text::EmacsText>()
                                );
                            }
                        }
                    }
                    Err(f) => {
                        if i.dbg_flags & 0x1000 != 0 {
                            let fdesc = match &f {
                                crate::lisp::Flow::Signal(signal) => format!(
                                    "signal {} {}",
                                    i.prin1_to_string(&signal.symbol()),
                                    i.prin1_to_string(&signal.data())
                                        .chars()
                                        .take(120)
                                        .collect::<crate::lisp::text::EmacsText>()
                                ),
                                other => format!("{:?}", other),
                            };
                            eprintln!(
                                "[load-err@{}] {} => {}",
                                end,
                                i.princ_to_string(&form)
                                    .chars()
                                    .take(120)
                                    .collect::<crate::lisp::text::EmacsText>(),
                                fdesc
                            );
                        }
                        break 'load Err(f);
                    }
                }
            }
            None => break 'load Ok(last),
        }
    };
    result
}

fn native_backend_bridges(
    i: &Interp,
    file: &crate::lisp::text::EmacsStr,
    source: &crate::lisp::text::EmacsStr,
) -> Vec<(crate::lisp::SymId, Value)> {
    if i.boot_loading {
        return Vec::new();
    }
    let identity = file.strip_prefix("builtin:").unwrap_or(file);
    let Some((key, embedded_source)) = embedded_entry(identity) else {
        return Vec::new();
    };
    if !matches!(key, "comp" | "comp-run")
        || !(source == embedded_source
            || remacs_libraries::embedded_elc(key).is_some_and(|compiled| source == compiled))
        || !(file.starts_with("builtin:") || path_is_bundled_source(file))
    {
        return Vec::new();
    }
    [
        "native-compile",
        "native-compile-async",
        "comp--native-compile",
    ]
    .into_iter()
    .filter_map(|name| {
        let symbol = i.q_soft(name)?;
        let function = i.symbol_function(symbol);
        match &function {
            Value::Lambda(_) | Value::Subr(_) => Some((symbol, function)),
            _ => None,
        }
    })
    .collect()
}

/// Whether FORM is compile-only work in GNU's already byte-compiled dump.
fn is_boot_compile_only_form(
    i: &mut Interp,
    form: &Value,
) -> Result<bool, crate::lisp::Flow> {
    if !i.boot_loading {
        return Ok(false);
    }
    let Value::Cons(outer) = form else {
        return Ok(false);
    };
    let (head, body) = crate::lisp::eval::cons_parts(i, outer)?;
    let prefill = i.q("cl--generic-prefill-dispatchers");
    if i.sym_id(&head) == Some(prefill) {
        // GNU's dump has these prefilled dispatchers from byte compilation.
        // Remacs builds them lazily; evaluating the source macro would try
        // to invoke the unavailable byte-compiler during startup.
        return Ok(true);
    }
    let eval_when_compile = i.q("eval-when-compile");
    if i.sym_id(&head) != Some(eval_when_compile) {
        return Ok(false);
    }
    let Ok(body) = body.list_to_vec() else {
        return Ok(false);
    };
    if body.is_empty() {
        return Ok(false);
    }
    let require = i.q("require");
    for form in body {
        let Value::Cons(call) = form else {
            return Ok(false);
        };
        let (head, _) = crate::lisp::eval::cons_parts(i, &call)?;
        if i.sym_id(&head) != Some(require) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether FORM is a top-level definition or scope that should be evaluated
/// without walking its full body during boot.
fn is_boot_shallow_form(i: &Interp, form: &Value) -> bool {
    let Value::Cons(cell) = form else {
        return false;
    };
    let head = cell.borrow().car.clone();
    i.sym_id(&head).is_some_and(|id| {
        matches!(
            i.symbol_name(id).as_str(),
            "defalias"
                | "defvar"
                | "defconst"
                | "let"
                | "let*"
                | "custom-declare-variable"
                | "custom-declare-face"
        )
    })
}

/// Function-definition macros in dump stand-ins need only their outer
/// expansion; their bodies remain interpreted by Remacs.
fn is_boot_macro_definition_form(i: &Interp, form: &Value) -> bool {
    let Value::Cons(cell) = form else {
        return false;
    };
    let head = cell.borrow().car.clone();
    i.sym_id(&head).is_some_and(|id| {
        matches!(
            i.symbol_name(id).as_str(),
            "defcustom" | "defface" | "define-minor-mode"
        )
    })
}

/// Expand and evaluate one top-level form the way GNU's
/// `internal-macroexpand-for-load' does. A top-level `progn' is spliced so
/// each child is expanded only after earlier children run, preserving
/// observable autoload timing.
fn eval_for_load(i: &mut Interp, form: Value, expander: &Value) -> EvalResult {
    let skip_deep_expansion = i.boot_loading && is_boot_macro_definition_form(i, &form);
    // Boot sources stand in for GNU's already byte-compiled dump. Compile-
    // only requires and dispatcher prefill forms have no load-time work in
    // those files; expanding them here can pull unavailable compiler helpers.
    if is_boot_compile_only_form(i, &form)? {
        return Ok(Value::Nil);
    }
    let expanded = if expander.is_nil() {
        form
    } else {
        // GNU first expands the head, then splices a resulting progn.
        // Each child is expanded only after earlier children evaluate,
        // so macro definitions and autoloads retain their load order.
        let head = expand_for_load(i, expander, form, false)?;
        if let Some(children) = progn_children(i, &head) {
            let mut last = Value::Nil;
            for child in children {
                last = eval_for_load(i, child, expander)?;
            }
            return Ok(last);
        }
        // Boot sources stand in for compiled dump definitions. Expanding
        // every function body or deeply nested top-level data table is
        // unnecessary for the interpreter and can exceed the Lisp depth
        // limit. Expand the top-level head, then let normal eval process
        // these definitions and scopes.
        if skip_deep_expansion || (i.boot_loading && is_boot_shallow_form(i, &head)) {
            return i.eval(&head);
        }
        // Non-progn forms, including function bodies, receive the full
        // expansion pass.  The GNU hook also handles expansion failures
        // and cycles, and remains observable to advice and redefinition.
        expand_for_load(i, expander, head, true)?
    };
    // Preserve a matched `throw' across the load boundary. `f_throw' has
    // already converted unmatched tags to `no-catch'; converting a matched
    // Flow::Throw here prevents a surrounding Lisp `catch' from receiving it.
    i.eval(&expanded)
}

fn expand_for_load(i: &mut Interp, expander: &Value, form: Value, full: bool) -> EvalResult {
    i.macroexp_call_depth += 1;
    let compiled = i.loading_compiled_library || i.boot_loading || i.loading_dumped;
    let saved_expansion = std::mem::replace(&mut i.compiled_macro_expansion, compiled);
    let result = i.apply(expander, vec![form, Value::from_bool(full)]);
    i.compiled_macro_expansion = saved_expansion;
    i.macroexp_call_depth -= 1;
    result
}

#[cfg(test)]
mod native_backend_bridge_tests {
    use super::*;
    use crate::lisp::{
        obarray::Obarray,
        text::EmacsText,
        value::{Argv, Arity, Subr},
    };

    fn stub_native_compile(_: &mut Interp, _: Argv) -> EvalResult {
        Ok(Value::Nil)
    }

    static NATIVE_COMPILE_STUB: Subr = Subr {
        name: "qa-native-compile-stub",
        arity: Arity::Range { min: 0, max: 0 },
        func: stub_native_compile,
        doc: "",
    };

    #[test]
    fn bridge_lookup_keeps_the_original_function_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        interp.boot_loading = false;
        let original = interp.q("native-compile");
        interp.obarray.symbol_mut(original).function = Value::Subr(&NATIVE_COMPILE_STUB);
        assert!(interp.obarray.unintern_symbol(original));

        let replacement = interp.intern("native-compile");
        let file = EmacsText::from("builtin:comp");
        let (_, embedded_source) = embedded_entry("comp").unwrap();
        let source = EmacsText::from(embedded_source);
        let bridges = native_backend_bridges(&interp, &file, &source);

        assert_ne!(original, replacement);
        assert!(bridges.iter().any(|(symbol, _)| *symbol == original));
    }
}
