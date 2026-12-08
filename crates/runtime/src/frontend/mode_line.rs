//! Evaluate dynamic mode-line constructs before the read-only grid renderer.
use super::render::{
    ModeLineContext, format_mode_line_value, lisp_mode_line_variable, mode_line_minor_values,
    mode_line_variable,
};
use crate::{
    editor::{WindowRef, frame_of_window, sel_window},
    lisp::{Flow, Interp, Value},
};
use std::{collections::HashSet, ops::Range, rc::Rc};

pub(crate) struct FormattedLineGlyph {
    pub(crate) pixels: Range<usize>,
    pub(crate) source: Option<(crate::lisp::value::StrRef, usize)>,
}

#[derive(Default)]
pub(crate) struct FormattedLine {
    pub(crate) plain: Option<crate::lisp::value::StrRef>,
    pub(crate) glyphs: Vec<FormattedLineGlyph>,
    pub(crate) help_echoes: Vec<super::GridHelpEcho>,
}

#[derive(Default)]
pub(crate) struct FormattedWindowLines {
    pub(crate) mode: FormattedLine,
    pub(crate) header: FormattedLine,
    pub(crate) tab: FormattedLine,
}

impl FormattedWindowLines {
    pub(crate) fn source_strings(&self) -> impl Iterator<Item = &crate::lisp::value::StrRef> {
        [&self.mode, &self.header, &self.tab]
            .into_iter()
            .flat_map(|line| {
                line.plain.iter().chain(
                    line.glyphs.iter().filter_map(|glyph| glyph.source.as_ref().map(|(string, _)| string)),
                )
            })
    }
}

pub(crate) fn format_for_lisp(i: &mut Interp, args: crate::lisp::Argv) -> crate::lisp::EvalResult {
    use crate::lisp::builtins::arg;

    let selected = sel_window(i);
    let window = match arg(&args, 2) {
        Value::Nil => selected.clone(),
        Value::Window(window) => Some(window),
        other => return Err(i.wrong_type_mut("windowp", &other)),
    };
    let buffer = match arg(&args, 3) {
        Value::Nil => {
            let Some(window) = &window else {
                return Ok(i.empty_string(false));
            };
            let window = window.borrow();
            if let Some(child) = window.children.first() {
                return Err(i.wrong_type_mut("bufferp", &Value::Window(child.clone())));
            }
            window.buffer
        }
        value @ Value::Buffer(_) => i
            .buffer_id_of(&value)
            .ok_or_else(|| i.error("Attempt to format a mode line for a dead buffer"))?,
        other => return Err(i.wrong_type_mut("bufferp", &other)),
    };
    if !i.buffer_live(buffer) {
        return Err(i.error("Attempt to format a mode line for a dead buffer"));
    }
    if args[0].is_nil() || i.noninteractive {
        return Ok(i.empty_string(false));
    }
    let Some(window) = window else {
        return Ok(i.empty_string(false));
    };
    let face = arg(&args, 1);
    let no_properties = face.integerp();
    let default_face = i.q("default");
    let face = if no_properties || i.sym_is(&face, default_face) {
        Value::Nil
    } else if i.sym_is(&face, crate::lisp::sym::T) {
        let active = selected.is_some_and(|selected| Rc::ptr_eq(&selected, &window));
        Value::Sym(i.q(if active { "mode-line-active" } else { "mode-line-inactive" }))
    } else {
        face
    };
    with_window(i, &window, |i| {
        i.set_current_buffer(buffer);
        let prepared = prepare_value(i, buffer, &args[0], 0, false, &mut false, ModeLineTarget::Lisp)?;
        super::render::format_lisp_mode_line(i, buffer, &window, &prepared, face, no_properties)
    })
}

const FORMATS: [&str; 3] = ["mode-line-format", "header-line-format", "tab-line-format"];
const CACHE: &str = "remacs--mode-line-formats";

pub(crate) fn window_line_format(i: &Interp, window: &crate::editor::Window, name: &str) -> Value {
    window_line_format_using(i, window, name, mode_line_variable)
}

/// Lisp geometry queries see bindings that redisplay deliberately ignores.
pub(crate) fn window_line_format_for_lisp(
    i: &Interp, window: &crate::editor::Window, name: &str,
) -> Value {
    window_line_format_using(i, window, name, lisp_mode_line_variable)
}

fn window_line_format_using(
    i: &Interp,
    window: &crate::editor::Window,
    name: &str,
    variable: fn(&Interp, usize, &str) -> Option<Value>,
) -> Value {
    let parameter = i.q_soft(name).map_or(Value::Nil, |key| {
        crate::lisp::eval::plist_get(&window.params, key)
    });
    if i.q_soft("none").is_some_and(|symbol| i.sym_is(&parameter, symbol)) {
        Value::Nil
    } else if parameter.is_nil() {
        variable(i, window.buffer, name).unwrap_or(Value::Nil)
    } else {
        parameter
    }
}

pub(super) fn format(i: &Interp, window: &crate::editor::Window, name: &str) -> Value {
    let original = window_line_format(i, window, name);
    let buffer = window.buffer;
    let Some(index) = FORMATS.iter().position(|candidate| *candidate == name) else {
        return original;
    };
    let Some(cache) = mode_line_variable(i, buffer, CACHE) else {
        return original;
    };
    let Ok(entries) = cache.list_to_vec() else {
        return original;
    };
    for entry in entries {
        let Value::Cons(entry) = entry else {
            continue;
        };
        let entry = entry.borrow();
        if entry.car.int() != Some(window.id as i128) {
            continue;
        }
        let Ok(formats) = entry.cdr.list_to_vec() else {
            break;
        };
        let Some(Value::Cons(cached)) = formats.get(index) else {
            break;
        };
        let cached = cached.borrow();
        if crate::lisp::eq_values(&original, &cached.car) {
            return cached.cdr.clone();
        }
        break;
    }
    original
}

pub(super) fn with_window<T>(
    i: &mut Interp,
    window: &WindowRef,
    body: impl FnOnce(&mut Interp) -> Result<T, Flow>,
) -> Result<T, Flow> {
    let frame =
        frame_of_window(i, window).ok_or_else(|| i.error("Mode-line window has no frame"))?;
    let caller = i.current_buffer;
    let old_frame = i.selected_frame.clone();
    let old_window = sel_window(i);
    let mut frames = vec![frame.clone()];
    if let Some(old) = &old_frame
        && !Rc::ptr_eq(old, &frame)
    {
        frames.push(old.clone());
    }
    let frames: Vec<_> = frames
        .into_iter()
        .map(|frame| {
            let (selected, old_selected) = {
                let frame = frame.borrow();
                (frame.selected.clone(), frame.old_selected.clone())
            };
            (frame, selected, old_selected)
        })
        .collect();
    let mut windows = vec![window.clone()];
    windows.extend(old_window.iter().cloned());
    windows.extend(frames.iter().map(|(_, selected, _)| selected.clone()));
    let window_points: Vec<_> = windows
        .iter()
        .map(|window| (window.clone(), window.borrow().point()))
        .collect();
    let buffer = window.borrow().buffer;
    let mut seen = HashSet::new();
    let points: Vec<_> = std::iter::once(caller)
        .chain(windows.iter().map(|window| window.borrow().buffer))
        .filter(|buffer| seen.insert(*buffer))
        .filter_map(|buffer| {
            i.buffers
                .get(buffer)
                .map(|value| (buffer, value.borrow().point()))
        })
        .collect();
    let selected = old_window
        .as_ref()
        .is_some_and(|old| Rc::ptr_eq(old, window));
    let matches = i.match_data.clone();
    let mark = i.specbind_depth();
    let result = (|| {
        let old_selected = i.q("remacs--mode-line-selected-window");
        i.specbind(
            old_selected,
            old_window.map(Value::Window).unwrap_or(Value::Nil),
        )?;
        frame.borrow_mut().selected = window.clone();
        i.selected_frame = Some(frame);
        i.set_current_buffer(buffer);
        if !selected && let Some(buffer) = i.buffers.get(buffer) {
            buffer.borrow_mut().set_point(window.borrow().point());
        }
        body(i)
    })();
    let unwind = i.unbind_to(mark);
    for (buffer, point) in points {
        if let Some(buffer) = i.buffers.get(buffer) {
            buffer.borrow_mut().set_point(point);
        }
    }
    for (window, point) in window_points {
        if !window.borrow().dead {
            window.borrow_mut().set_point(point);
        }
    }
    for (frame, selected, old_selected) in frames {
        if i.frames.iter().any(|live| Rc::ptr_eq(live, &frame)) && !selected.borrow().dead {
            let mut frame = frame.borrow_mut();
            frame.selected = selected;
            frame.old_selected = old_selected;
        }
    }
    if let Some(frame) = old_frame
        && i.frames.iter().any(|live| Rc::ptr_eq(live, &frame))
    {
        i.selected_frame = Some(frame);
    }
    if i.buffer_live(caller) {
        i.set_current_buffer(caller);
    }
    i.match_data = matches;
    unwind?;
    let result = result?;
    Ok(result)
}

pub(super) fn evaluate(i: &mut Interp, form: &Value) -> Result<Value, Flow> {
    evaluate_with_quit(i, form, true)
}

pub(super) fn call_for_redisplay(
    i: &mut Interp,
    function: Value,
    args: Vec<Value>,
) -> Result<Value, Flow> {
    if i.q_soft("inhibit-eval-during-redisplay")
        .is_some_and(|symbol| {
            let value = i.symbol_value(symbol);
            value.truthy() && !matches!(value, Value::Sym(crate::lisp::obarray::sym::UNBOUND))
        })
    {
        return Ok(Value::Nil);
    }
    let quote = Value::Sym(i.q("quote"));
    let form = Value::list(
        std::iter::once(function)
            .chain(
                args.into_iter()
                    .map(|arg| Value::list(vec![quote.clone(), arg])),
            )
            .collect(),
    );
    evaluate_with_quit(i, &form, false)
}

fn evaluate_with_quit(i: &mut Interp, form: &Value, inhibit_quit: bool) -> Result<Value, Flow> {
    let mark = i.specbind_depth();
    let result = (|| {
        let redisplay = i.q("inhibit-redisplay");
        i.specbind(redisplay, Value::t())?;
        if inhibit_quit {
            let quit = i.q("inhibit-quit");
            i.specbind(quit, Value::t())?;
        }
        let eval = Value::Sym(i.q("eval"));
        let quote = Value::Sym(i.q("quote"));
        let condition_case = Value::Sym(i.q("condition-case"));
        // A catch-all handler suppresses the debugger without changing the
        // debug options which the user's expression may itself inspect.
        let guarded = Value::list(vec![
            condition_case,
            Value::Nil,
            Value::list(vec![
                eval,
                Value::list(vec![quote, form.clone()]),
                Value::t(),
            ]),
            Value::list(vec![Value::t(), Value::Nil]),
        ]);
        match i.with_eval_context(false, |i| i.eval(&guarded)) {
            Err(Flow::Signal(_)) | Err(Flow::Quit) => Ok(Value::Nil),
            result => result,
        }
    })();
    let unwind = i.unbind_to(mark);
    unwind?;
    let result = result?;
    Ok(result)
}

#[derive(Clone, Copy)]
enum ModeLineTarget {
    Lisp,
    Redisplay,
}

fn prepare_value(
    i: &mut Interp,
    buffer: usize,
    value: &Value,
    depth: usize,
    unsafe_value: bool,
    fill: &mut bool,
    target: ModeLineTarget,
) -> Result<Value, Flow> {
    if depth > 32 || *fill {
        return Ok(Value::Nil);
    }
    let lisp = matches!(target, ModeLineTarget::Lisp);
    let variable = match target {
        ModeLineTarget::Lisp => lisp_mode_line_variable,
        ModeLineTarget::Redisplay => mode_line_variable,
    };
    match value {
        Value::Nil => Ok(Value::Nil),
        Value::Sym(symbol) => {
            let name = i.symbol_name(*symbol);
            let risky = i.q("risky-local-variable");
            let unsafe_value = unsafe_value || !i.get_prop(*symbol, risky).truthy();
            if name == "mode-line-minor-modes" {
                let values = mode_line_minor_values(i, buffer, variable);
                let mut result = Vec::new();
                for value in values {
                    result.push(prepare_value(
                        i,
                        buffer,
                        &value,
                        depth + 1,
                        unsafe_value,
                        fill,
                        target,
                    )?);
                }
                return Ok(Value::list(result));
            }
            let Some(next) = variable(i, buffer, &name) else {
                return Ok(Value::Nil);
            };
            if crate::lisp::eq_values(value, &next) {
                return Ok(Value::Nil);
            }
            if let Value::Str(string) = &next {
                return Ok(literal_mode_line_string(i, string, !unsafe_value));
            }
            prepare_value(i, buffer, &next, depth + 1, unsafe_value, fill, target)
        }
        Value::Cons(cons) => {
            if lisp {
                let bounds = {
                    let pair = cons.borrow();
                    pair.car.fixnump().then(|| (pair.car.clone(), pair.cdr.clone()))
                };
                if let Some((width, rest)) = bounds {
                    let body = prepare_value(i, buffer, &rest, depth + 1, unsafe_value, fill, target)?;
                    return Ok(Value::list(vec![width, body]));
                }
            }
            let (mut parts, dotted) = match value.list_to_vec() {
                Ok(parts) => (parts, false),
                Err(crate::lisp::value::ListError::Dotted(_)) if lisp => {
                    let mut parts = Vec::new();
                    value.each_car(|part| parts.push(part.clone()));
                    (parts, true)
                }
                Err(_) => return Ok(Value::Nil),
            };
            if parts.is_empty() {
                return Ok(Value::Nil);
            }
            let condition = if let Value::Sym(head) = parts[0] {
                let name = i.symbol_name(head);
                match name.as_str() {
                    ":eval" => {
                        if unsafe_value {
                            return Ok(Value::Nil);
                        }
                        let Some(form) = parts.get(1) else {
                            return Ok(Value::Nil);
                        };
                        let next = evaluate(i, form)?;
                        return prepare_value(i, buffer, &next, depth + 1, false, fill, target);
                    }
                    ":propertize" => {
                        if unsafe_value {
                            return Ok(Value::Nil);
                        }
                        if let Some(body) = parts.get(1).cloned() {
                            parts[1] =
                                prepare_value(i, buffer, &body, depth + 1, false, fill, target)?;
                        }
                        return Ok(Value::list(parts));
                    }
                    _ => {}
                }
                (parts.len() > 1 || lisp)
                    .then(|| variable(i, buffer, &name).is_some_and(|value| value.truthy()))
            } else {
                (lisp && parts[0].is_nil()).then_some(false)
            };
            if let Some(condition) = condition {
                return match parts.get(if condition { 1 } else { 2 }) {
                    Some(branch) => {
                        prepare_value(i, buffer, branch, depth + 1, unsafe_value, fill, target)
                    }
                    None if lisp && (parts.len() == 1 || dotted) => {
                        Ok(Value::string("*invalid*"))
                    }
                    None => Ok(Value::Nil),
                };
            }
            if lisp && !matches!(&parts[0], Value::Str(_) | Value::Cons(_)) {
                return Ok(Value::Nil);
            }
            let mut result = Vec::new();
            for (index, part) in parts.iter().enumerate() {
                result.push(if index == 0 && matches!(part, Value::Int(_)) {
                    part.clone()
                } else {
                    prepare_value(i, buffer, part, depth + 1, unsafe_value, fill, target)?
                });
            }
            Ok(Value::list(result))
        }
        Value::Vec(values) if !lisp => {
            let values = values.borrow().clone();
            let mut result = Vec::new();
            for value in values {
                result.push(prepare_value(
                    i,
                    buffer,
                    &value,
                    depth + 1,
                    unsafe_value,
                    fill,
                    target,
                )?);
            }
            Ok(Value::vector(result))
        }
        Value::Str(string) => prepare_string(i, buffer, string, depth, unsafe_value, fill, target),
        _ if lisp => Ok(Value::string("*invalid*")),
        _ => {
            let _ = format_mode_line_value(i, buffer, value, &ModeLineContext::default(), 0, fill);
            Ok(value.clone())
        }
    }
}

fn prepare_string(
    i: &mut Interp,
    buffer: usize,
    string: &crate::lisp::value::StrRef,
    depth: usize,
    unsafe_value: bool,
    fill: &mut bool,
    target: ModeLineTarget,
) -> Result<Value, Flow> {
    let source = Value::Str(string.clone());
    let redisplay = matches!(target, ModeLineTarget::Redisplay);
    let (length, expansions) = {
        let text = string.borrow();
        let mut characters = text.chars().enumerate().peekable();
        let mut expansions = Vec::new();
        while let Some((start, character)) = characters.next() {
            if character.unicode() != Some('%') {
                continue;
            }
            let mut width = 0i128;
            while let Some(digit) = characters
                .peek()
                .and_then(|(_, character)| character.unicode()?.to_digit(10))
            {
                width = (width * 10 + i128::from(digit)).min(i128::from(i32::MAX));
                characters.next();
            }
            if let Some((end, character)) = characters.next()
                && character.unicode() == Some('M')
            {
                expansions.push((start, end + 1, width));
            }
        }
        (text.len(), expansions)
    };
    let slice = |i: &mut Interp, start: usize, end: usize| -> Result<Value, Flow> {
        let slice = crate::lisp::builtins::strfn::f_substring(
            i,
            vec![source.clone(), Value::Int(start as i128), Value::Int(end as i128)].into(),
        )?;
        if unsafe_value && let Value::Str(string) = &slice {
            i.clear_str_props(string);
        }
        Ok(slice)
    };
    if expansions.is_empty() {
        let prepared = if unsafe_value && i.has_str_props(string) {
            slice(i, 0, length)?
        } else {
            source
        };
        if redisplay {
            let _ = format_mode_line_value(i, buffer, &prepared, &ModeLineContext::default(), 0, fill);
        }
        return Ok(prepared);
    }
    let mut parts = Vec::new();
    let mut cursor = 0;
    for (start, end, width) in expansions {
        if cursor < start {
            parts.push(slice(i, cursor, start)?);
        }
        let global = lisp_mode_line_variable(i, buffer, "global-mode-string").unwrap_or(Value::Nil);
        let body = prepare_value(i, buffer, &global, depth + 1, unsafe_value, fill, target)?;
        parts.push(if width > 0 {
            Value::list(vec![Value::Int(width), body])
        } else {
            body
        });
        cursor = end;
        if *fill {
            return Ok(Value::list(parts));
        }
    }
    if cursor < length {
        let suffix = slice(i, cursor, length)?;
        if redisplay {
            let _ = format_mode_line_value(i, buffer, &suffix, &ModeLineContext::default(), 0, fill);
        }
        parts.push(suffix);
    }
    Ok(Value::list(parts))
}

fn literal_mode_line_string(
    i: &mut Interp,
    original: &crate::lisp::value::StrRef,
    preserve_properties: bool,
) -> Value {
    let text = original.borrow();
    let has_percent = text.chars().any(|character| character.unicode() == Some('%'));
    if !has_percent && (preserve_properties || i.str_props(original).is_empty()) {
        return Value::Str(original.clone());
    }
    // The renderer treats a direct string as a format. Escape percent
    // characters to retain the literal value captured from a symbol.
    let mut escaped = crate::lisp::text::EmacsText::new();
    let mut positions = Vec::with_capacity(text.len() + 1);
    for character in text.chars() {
        positions.push(escaped.len());
        if character.unicode() == Some('%') {
            escaped.push(character);
        }
        escaped.push(character);
    }
    positions.push(escaped.len());
    drop(text);
    let result = Value::string(escaped);
    if let Value::Str(string) = &result {
        if i.is_unibyte_str(original) {
            i.mark_unibyte(string);
        } else {
            i.mark_multibyte(string);
        }
        if preserve_properties {
            let intervals = i
                .str_props(original)
                .iter()
                .filter_map(|(from, to, properties)| {
                    Some((*positions.get(*from)?, *positions.get(*to)?, properties.clone()))
                })
                .collect::<Vec<_>>();
            if !intervals.is_empty() {
                i.set_str_props(string, intervals);
            }
        }
    }
    result
}

/// Put the effective properties on the strings returned by posn-string.
/// Keep the format constructs for the renderer, which also emits padding.
fn prepare_line_sources(
    i: &mut Interp,
    value: Value,
    properties: &[Value],
) -> Result<Value, Flow> {
    match &value {
        Value::Str(_) if properties.len() >= 2 => {
            let mut args = vec![value];
            args.extend_from_slice(&properties[..properties.len() / 2 * 2]);
            crate::buffer::primitives::f_propertize(i, args.into())
        }
        Value::Cons(_) => {
            let Ok(mut parts) = value.list_to_vec() else {
                return Ok(value);
            };
            if parts.first().is_some_and(|head| {
                i.q_soft(":propertize").is_some_and(|symbol| i.sym_is(head, symbol))
            }) {
                if parts.len() >= 2 {
                    parts[1] = prepare_line_sources(i, parts[1].clone(), &parts[2..])?;
                }
                Ok(Value::list(parts))
            } else {
                parts.into_iter()
                    .map(|part| prepare_line_sources(i, part, properties))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Value::list)
            }
        }
        Value::Vec(parts) => parts.borrow().iter().cloned()
            .map(|part| prepare_line_sources(i, part, properties))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::vector),
        _ => Ok(value),
    }
}

pub(super) fn prepare(i: &mut Interp, windows: &[WindowRef]) -> Result<(), Flow> {
    let cache = i.q(CACHE);
    let mut buffers = HashSet::new();
    for window in windows {
        let buffer = window.borrow().buffer;
        if buffers.insert(buffer)
            && let Some(buffer) = i.buffers.get(buffer)
        {
            buffer.borrow_mut().locals.insert(cache, Value::Nil);
        }
    }
    for window in windows {
        let (buffer, id, skip) = {
            let window = window.borrow();
            (window.buffer, window.id, window.dead || window.minibuffer)
        };
        if skip || !i.buffer_live(buffer) {
            continue;
        }
        let mut formats = Vec::new();
        for name in FORMATS {
            let original = window_line_format(i, &window.borrow(), name);
            let prepared = with_window(i, window, |i| {
                let value = prepare_value(
                    i, buffer, &original, 0, false, &mut false, ModeLineTarget::Redisplay,
                )?;
                prepare_line_sources(i, value, &[])
            })?;
            if window.borrow().dead || frame_of_window(i, window).is_none() {
                break;
            }
            formats.push(Value::cons(original, prepared));
        }
        if formats.len() != FORMATS.len() || window.borrow().buffer != buffer {
            continue;
        }
        if let Some(buffer) = i.buffers.get(buffer) {
            let mut buffer = buffer.borrow_mut();
            let previous = buffer.locals.get(&cache).cloned().unwrap_or(Value::Nil);
            buffer.locals.insert(
                cache,
                Value::cons(
                    Value::cons(Value::Int(id as i128), Value::list(formats)),
                    previous,
                ),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod cache_symbol_identity_tests {
    use super::*;
    use crate::lisp::{Interp, obarray::Obarray};

    #[test]
    fn mode_line_cache_uses_its_first_interned_symbol() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let original = interp.intern(CACHE);
        assert!(interp.obarray.unintern_symbol(original));
        let replacement = interp.intern(CACHE);

        prepare(&mut interp, &[]).unwrap();

        assert_ne!(original, replacement);
        assert_eq!(interp.fixed_symbols.get(CACHE), Some(&original));
    }
}
