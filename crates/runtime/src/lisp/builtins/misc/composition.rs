//! Glyph strings for Lisp composition functions.

mod static_composition;
pub(crate) use static_composition::{
    StaticComposition, StaticCompositionMethod, column_width, display_components, static_ranges,
};
pub(super) use static_composition::find_composition;

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::rc::Rc;

use crate::buffer::SharedText;
use crate::editor::WindowRef;
use crate::editor::fonts::{is_font_object, native_font_glyphs, native_font_name_and_size};
use crate::frontend::{FontGlyph, GridCompositionGlyph, GridCompositionGlyphRun, ShapedFontGlyph};
use crate::lisp::builtins::{strfn::{gnu_char_code_width, validate_subarray}, want_int_or_mark};
use crate::lisp::text::EmacsChar;
use crate::lisp::value::{FIXNUM_MAX, SymId, VecRef};
use crate::lisp::{Argv, EvalResult, Flow, Interp, Value, sym};

use super::coding::{coding_canonical, coding_fixed_eol, coding_known, f_terminal_coding_system};

const GLYPH_FIELDS: usize = 10;
const MIN_GLYPH_SLOTS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum GlyphFontKey {
    Native(usize),
    Terminal(SymId),
}

#[derive(Default)]
pub(crate) struct GlyphStringCache {
    // Keep the font alive independently of the Lisp-visible cached header.
    entries: HashMap<(GlyphFontKey, Vec<u32>), (Value, Value)>,
    next_id: usize,
    work: Option<VecRef>,
    work_headers: [Option<VecRef>; MIN_GLYPH_SLOTS],
}

impl GlyphStringCache {
    pub(crate) fn remove_font(&mut self, font: &Value) {
        if let Value::Record(font) = font {
            let key = GlyphFontKey::Native(Rc::as_ptr(font) as usize);
            self.entries.retain(|(owner, _), _| *owner != key);
        }
    }

    pub(crate) fn visit_roots(&self, mut visit: impl FnMut(&Value)) {
        if let Some(work) = &self.work {
            visit(&Value::Vec(work.clone()));
        }
        for header in self.work_headers.iter().flatten() {
            visit(&Value::Vec(header.clone()));
        }
        for (font, string) in self.entries.values() {
            visit(font);
            visit(string);
        }
    }

    fn lookup(&self, font: &Value, characters: &[u32]) -> Option<Value> {
        let key = cache_key(font, characters)?;
        self.entries.get(&key).map(|(_, glyphs)| glyphs.clone())
    }

    fn prepare_header(&mut self, font: Value, characters: &[u32]) -> Value {
        let fields = glyph_header_fields(font, characters);
        if let Some(entry) = self.work_headers.get_mut(characters.len() - 1) {
            if let Some(header) = entry {
                *header.borrow_mut() = fields;
            } else {
                *entry = Some(Value::vector_ref(fields));
            }
            Value::Vec(entry.as_ref().unwrap().clone())
        } else {
            Value::vector(fields)
        }
    }
}

fn cache_key(font: &Value, characters: &[u32]) -> Option<(GlyphFontKey, Vec<u32>)> {
    let key = match font {
        Value::Record(font) => GlyphFontKey::Native(Rc::as_ptr(font) as usize),
        Value::Sym(coding) => GlyphFontKey::Terminal(*coding),
        _ => return None,
    };
    Some((key, characters.to_vec()))
}

pub(super) fn find_native_composition(
    i: &mut Interp,
    position: i128,
    limit: i128,
    object: &Value,
) -> EvalResult {
    let buffer_id = i.current_buffer;
    let Some(frame) = i.selected_frame.clone().filter(crate::editor::ns_frame::has_native_layout) else {
        return Ok(Value::Nil);
    };
    let Some(window) = crate::editor::changes::frame_windows(&frame).into_iter().find(|window| {
        let window = window.borrow();
        !window.dead && window.buffer == buffer_id
    }) else {
        return Ok(Value::Nil);
    };
    find_native_composition_in_window(i, &window, position, limit, object)
}

pub(crate) fn find_native_composition_in_window(
    i: &mut Interp,
    window: &WindowRef,
    position: i128,
    limit: i128,
    object: &Value,
) -> EvalResult {
    const MAX_LOOKBACK: i128 = 3;
    let buffer_id = i.current_buffer;
    let setting = |i: &Interp, name| {
        i.q_soft(name).filter(|symbol| i.bound_p(*symbol))
            .map_or(Value::Nil, |symbol| i.symbol_value(symbol))
    };
    if !setting(i, "auto-composition-mode").truthy() {
        return Ok(Value::Nil);
    }
    let Some(buffer) = i.buffers.get(buffer_id) else { return Ok(Value::Nil) };
    let (text, base) = if let Value::Str(string) = object {
        if i.is_unibyte_str(string) {
            return Ok(Value::Nil);
        }
        (string.borrow().clone(), 0)
    } else {
        if !setting(i, "enable-multibyte-characters").truthy() {
            return Ok(Value::Nil);
        }
        let buffer = buffer.borrow();
        let start = buffer.text.line_start(buffer.text.line_of_pos(position as usize - 1)).max(buffer.begv);
        let last = usize::try_from(position.max(limit).saturating_add(MAX_LOOKBACK))
            .unwrap_or(usize::MAX).min(buffer.zv);
        let end = buffer.text.line_end(last).min(buffer.zv);
        (buffer.text.substring(start, end), start as i128 + 1)
    };
    let characters = text.chars().collect::<Vec<_>>();
    let from = position - base;
    let limit = if limit < 0 { from } else { limit - base };
    let forward = limit > from;
    let mut scan_end = usize::try_from(
        from.max(limit).saturating_add(MAX_LOOKBACK + i128::from(!forward)),
    ).unwrap_or(usize::MAX).min(characters.len());
    let point = (buffer.borrow().point() as i128 + 1 - base).max(0) as usize;
    let table = setting(i, "composition-function-table");
    let auto = setting(i, "auto-composition-function");
    if auto.is_nil() || !super::is_char_table(i, &table) {
        return Ok(Value::Nil);
    }
    let arabic_shape = i.q("arabic-shape-gstring");
    let hebrew_shape = i.q("hebrew-shape-gstring");
    let composition = Value::Sym(i.q("composition"));
    if crate::buffer::primitives::f_get_text_property(
        i, vec![Value::Int(position), composition, object.clone()].into(),
    )?.truthy() {
        return Ok(Value::Nil);
    }
    let categories = super::CharTableSnapshot::new(i, &setting(i, "unicode-category-table"));
    let composable = |position: usize| {
        characters.get(position).is_some_and(|character| {
            let code = character.code();
            // GNU includes general categories through Zs (space separator),
            // the join controls and the emoji tag characters.
            const CATEGORY_SPACE_SEPARATOR: i128 = 23;
            code >= u32::from(' ')
                && (matches!(code, 0x200c | 0x200d | 0xe0020..=0xe007f)
                    || categories.as_ref().and_then(|table| table.get(code).int())
                        .is_some_and(|category| category <= CATEGORY_SPACE_SEPARATOR))
        })
    };
    let mut cursor = usize::try_from(from).unwrap_or(0).min(characters.len());
    loop {
        if composable(cursor) || !forward {
            if !composable(cursor) {
                while !composable(cursor) {
                    if cursor == 0 || cursor as i128 <= limit {
                        return Ok(Value::Nil);
                    }
                    cursor -= 1;
                }
                scan_end = cursor + 1;
            }
            // Start where no earlier composition can overlap this one.
            while cursor > 0 && composable(cursor - 1) {
                cursor -= 1;
            }
        }
        let restart = cursor.checked_sub(1);
        let mut previous = Value::Nil;
        while cursor < scan_end {
            let character = characters[cursor];
            let rules = super::char_table_ref(i, &table, character.code() as usize);
            let mut next = cursor + 1;
            for rule in rules.list_to_vec().unwrap_or_default() {
                let Value::Vec(rule) = rule else { continue };
                let (pattern, lookback, function, script_class) = {
                    let rule = rule.borrow();
                    let [pattern, lookback, function] = &rule[..] else { continue };
                    let script_class = match i.sym_id(function) {
                        Some(symbol) if symbol == arabic_shape => Some(unicode_bidi::BidiClass::AL),
                        Some(symbol) if symbol == hebrew_shape => Some(unicode_bidi::BidiClass::R),
                        _ => None,
                    };
                    let Some(lookback) = lookback.int().and_then(|value| usize::try_from(value).ok()) else {
                        continue;
                    };
                    (pattern.clone(), lookback, function.clone(), script_class)
                };
                let Some(start) = cursor.checked_sub(lookback) else { continue };
                if (forward && start as i128 >= limit) || (!forward && start as i128 > from) {
                    continue;
                }
                previous = Value::Nil;
                let Some(end) = composition_rule_end(i, &characters, &pattern, start, point, None) else { continue };
                if end <= start || end <= cursor || end > characters.len() {
                    continue;
                }
                let font_position = script_class.and_then(|script| {
                    (start..end).find(|&index| {
                        characters[index].unicode().is_some_and(|character| unicode_bidi::bidi_class(character) == script)
                    })
                }).unwrap_or(start);
                let position = base + font_position as i128;
                let font = if object.is_nil() {
                    super::faces::font_at_buffer_position(i, window, &buffer, (position - 1) as usize)?
                } else {
                    super::faces::f_font_at(i, vec![
                        Value::Int(position), Value::Window(window.clone()), object.clone(),
                    ].into())?
                };
                if !is_font_object(i, &font) {
                    continue;
                }
                let from_value = Value::Int(base + start as i128);
                let to_value = Value::Int(base + end as i128);
                let glyphs = f_composition_get_gstring(i, vec![
                    from_value.clone(), to_value.clone(), font.clone(), object.clone(),
                ].into())?;
                let shaped = if validate_glyph_string(i, &glyphs).is_some_and(|(_, shaped, _)| shaped) {
                    glyphs
                } else {
                    call_automatic_composer(i, &auto, vec![
                        function, from_value.clone(), to_value, font, object.clone(), Value::Nil,
                    ], object.is_nil())?
                };
                let Some((font, cached, contents)) = validate_glyph_string(i, &shaped) else { continue };
                let end = start.saturating_add(contents.len());
                if end <= cursor || end > characters.len() {
                    continue;
                }
                let end_offset = end as i128;
                let shaped = if cached { shaped } else { freeze_composed_glyph_string(i, shaped, font, &contents) };
                let result = Value::list(vec![from_value, Value::Int(base + end_offset), shaped]);
                if end_offset > from {
                    return Ok(result);
                }
                previous = result;
                // A successful composition consumes its source range. An
                // overlapping suffix cannot start an independent composition.
                next = end;
                break;
            }
            cursor = next;
        }
        // With a backward or unbounded query GNU can return the last
        // composition encountered in this search segment.
        if forward || !previous.is_nil() {
            return Ok(if forward { Value::Nil } else { previous });
        }
        let Some(restart) = restart else { return Ok(Value::Nil) };
        cursor = restart;
    }
}

fn composition_rule_end(
    i: &Interp, text: &[EmacsChar], pattern: &Value, start: usize, point: usize, limit: Option<usize>,
) -> Option<usize> {
    if pattern.is_nil() {
        return start.checked_add(1);
    }
    let Value::Str(pattern) = pattern else { return None };
    let regex = crate::lisp::regexp::compile(&*pattern.borrow()).ok()?;
    let syntax = crate::editor::re_syntax(i);
    let category = crate::editor::re_category(i);
    let registers = if let Some(limit) = limit {
        crate::lisp::regexp::match_at_within(
            &regex, text, start, limit, usize::MAX, &syntax, &category, point,
        )
    } else {
        crate::lisp::regexp::match_at(&regex, text, start, &syntax, &category, point)
    }?;
    registers.get(1).copied().flatten()
}

pub(crate) enum MotionCompositionStop {
    RetryAt(usize),
    Rule {
        start: usize,
        trigger: usize,
        lookback: usize,
        rules: Vec<Value>,
        rule_index: usize,
    },
}

fn automatic_setting(i: &Interp, name: &str) -> Value {
    i.q_soft(name).map_or(Value::Nil, |symbol| i.symbol_value(symbol))
}

pub(crate) fn motion_automatic_stop(
    i: &mut Interp,
    text: &SharedText,
    start: usize,
    limit: usize,
) -> Result<MotionCompositionStop, Flow> {
    const SCAN_LENGTH: usize = 500;
    const OVERLAP: usize = 3;
    use MotionCompositionStop::{RetryAt, Rule};
    let mode = automatic_setting(i, "auto-composition-mode");
    let callback = automatic_setting(i, "auto-composition-function");
    let table = automatic_setting(i, "composition-function-table");
    if mode.is_nil() || callback.is_nil() || !super::is_char_table(i, &table) {
        return Ok(RetryAt(limit));
    }
    if let Value::Str(disabled_terminal) = mode
        && let Value::Str(terminal) = crate::editor::winxtra::f_tty_type(i, Vec::new().into())?
        && *terminal.borrow() == *disabled_terminal.borrow()
    {
        return Ok(RetryAt(limit));
    }
    let stop = limit.min(start.saturating_add(SCAN_LENGTH));
    for trigger in start..stop {
        let character = text.char_at(trigger);
        if character == '\n' {
            return Ok(RetryAt(trigger + 1));
        }
        let rules = super::char_table_ref(i, &table, character.code() as usize)
            .list_to_vec().unwrap_or_default();
        let candidate = rules.iter().enumerate().find_map(|(index, rule)| {
            let Value::Vec(rule) = rule else { return None };
            let rule = rule.borrow();
            let [_, count, _] = &rule[..] else { return None };
            let lookback = usize::try_from(count.int()?).ok()?;
            (lookback <= trigger - start).then_some((index, lookback))
        });
        if let Some((rule_index, lookback)) = candidate {
            return Ok(Rule { start: trigger - lookback, trigger, lookback, rules, rule_index });
        }
    }
    let retry = if stop < limit { stop.saturating_sub(OVERLAP).max(start + 1) } else { limit };
    Ok(RetryAt(retry))
}

pub(crate) fn motion_automatic_clusters(
    i: &mut Interp,
    window: &WindowRef,
    text: &SharedText,
    accessible: &Range<usize>,
    stop: MotionCompositionStop,
    limit: usize,
) -> Result<VecDeque<(usize, i128)>, Flow> {
    let MotionCompositionStop::Rule { start, trigger, lookback, rules, rule_index } = stop else {
        return Ok(VecDeque::new());
    };
    let callback = automatic_setting(i, "auto-composition-function");
    let relative_start = start.saturating_sub(accessible.start);
    let relative_limit = limit.saturating_sub(accessible.start);
    for rule in rules.into_iter().skip(rule_index) {
        let Value::Vec(rule) = rule else { continue };
        let (pattern, function) = {
            let rule = rule.borrow();
            let [pattern, count, function] = &rule[..] else { continue };
            let Some(count) = count.int() else { continue };
            if count != lookback as i128 {
                break;
            }
            (pattern.clone(), function.clone())
        };
        let point = i.buffers.get(i.current_buffer)
            .map_or(0, |buffer| buffer.borrow().point().saturating_sub(accessible.start));
        let end = {
            let text = text.as_slice();
            text.get(accessible.start..accessible.end.min(text.len())).and_then(|characters| {
                composition_rule_end(i, characters, &pattern, relative_start, point, Some(relative_limit))
            })
        };
        let Some(end) = end.map(|position| position + accessible.start)
            .filter(|&end| trigger < end && end <= limit)
        else { continue };

        let Some(frame) = crate::editor::frame_of_window(i, window) else { continue };
        let from = Value::Int(start as i128 + 1);
        let to = Value::Int(end as i128 + 1);
        let font = if crate::editor::frame_is_graphical(i, &frame) {
            let Some(buffer) = i.buffers.get(i.current_buffer) else { continue };
            let font = super::faces::font_at_buffer_position(i, window, &buffer, start)?;
            if !is_font_object(i, &font) {
                continue;
            }
            font
        } else {
            Value::Frame(frame)
        };
        let glyphs = f_composition_get_gstring(i, vec![
            from.clone(), to.clone(), font.clone(), Value::Nil,
        ].into())?;
        let shaped = if validate_glyph_string(i, &glyphs).is_some_and(|(_, cached, _)| cached) {
            glyphs
        } else {
            call_automatic_composer(i, &callback, vec![function, from, to, font, Value::Nil, Value::Nil], true)?
        };
        let Some((font, cached, characters)) = validate_glyph_string(i, &shaped) else { continue };
        if characters.len() > limit - start {
            continue;
        }
        if let Some(clusters) = motion_cluster_widths(i, &shaped, &characters) {
            if !cached {
                freeze_composed_glyph_string(i, shaped, font, &characters);
            }
            return Ok(clusters);
        }
    }
    Ok(VecDeque::new())
}

fn motion_cluster_widths(i: &Interp, shaped: &Value, characters: &[u32]) -> Option<VecDeque<(usize, i128)>> {
    let Value::Vec(shaped) = shaped else { return None };
    let mut clusters = VecDeque::new();
    let mut last_from = None;
    let mut next_source = 0;
    for glyph in shaped.borrow().iter().skip(2).take_while(|glyph| !glyph.is_nil()) {
        let Value::Vec(fields) = glyph else { return None };
        let fields = fields.borrow();
        let from = usize::try_from(fields[0].int()?).ok()?;
        if last_from == Some(from) {
            continue;
        }
        let end = usize::try_from(fields[1].int()?).ok()?.checked_add(1)?;
        if from != next_source || from >= end {
            return None;
        }
        let width = characters.get(from..end)?.iter()
            .map(|&code| gnu_char_code_width(i, code) as i128).sum();
        clusters.push_back((end - from, width));
        last_from = Some(from);
        next_source = end;
    }
    if clusters.is_empty() {
        clusters.push_back((characters.len(), 0));
    }
    Some(clusters)
}

pub(crate) struct CompositionPixelCluster {
    pub source: Range<usize>,
    pub width: usize,
    pub ascent: usize,
    pub descent: usize,
    pub shaped: Option<GridCompositionGlyphRun>,
}

pub(crate) fn composition_pixel_clusters(
    i: &Interp,
    shaped: &Value,
    for_paint: bool,
) -> Option<Vec<CompositionPixelCluster>> {
    let (font, _, characters) = validate_glyph_string(i, shaped)?;
    let (font_ascent, font_descent, space_width) =
        crate::editor::fonts::opened_font_line_extents(i, &font)?;
    let paint_font = if for_paint { native_font_name_and_size(i, &font) } else { None };
    let Value::Vec(shaped) = shaped else { return None };
    let slots = shaped.borrow();
    let glyphs = &slots[2..];
    let glyphs = &glyphs[..glyphs.iter().position(Value::is_nil).unwrap_or(glyphs.len())];
    let glyph_from = |glyph: &Value| {
        let Value::Vec(fields) = glyph else { return None };
        fields.borrow().first()?.int()
    };
    let mut clusters = Vec::new();
    for group in glyphs.chunk_by(|left, right| glyph_from(left) == glyph_from(right)) {
        let Value::Vec(first) = &group[0] else { return None };
        let (start, end) = {
            let first = first.borrow();
            (usize::try_from(first[0].int()?).ok()?,
             usize::try_from(first[1].int()?).ok()?.checked_add(1)?)
        };
        if start >= end || end > characters.len() {
            return None;
        }
        let (mut width, mut ascent, mut descent) = (0i128, font_ascent as i128, font_descent as i128);
        let mut positioned = Vec::new();
        for glyph in group {
            let Value::Vec(glyph) = glyph else { return None };
            let glyph = glyph.borrow();
            let (advance, x, y) = if let Value::Vec(adjustment) = &glyph[9] {
                let adjustment = adjustment.borrow();
                (adjustment.get(2)?.int()?, adjustment.first()?.int()?, adjustment.get(1)?.int()?)
            } else {
                (glyph[4].int()?, 0, 0)
            };
            if paint_font.is_some() {
                positioned.push(GridCompositionGlyph {
                    code: (glyph[3].int()? & u16::MAX as i128) as u16,
                    x: i64::try_from(width.saturating_add(x)).ok()?,
                    y: i64::try_from(y).ok()?,
                });
            }
            width += advance;
            ascent = ascent.max(glyph[7].int()? - y);
            descent = descent.max(glyph[8].int()? + y);
        }
        clusters.push(CompositionPixelCluster {
            source: start..end,
            width: usize::try_from(width).ok().filter(|&width| width != 0).unwrap_or(space_width),
            ascent: usize::try_from(ascent).ok()?,
            descent: usize::try_from(descent).ok()?,
            shaped: paint_font.as_ref().map(|(name, size)| GridCompositionGlyphRun {
                postscript_name: name.clone(),
                size: *size as usize,
                glyphs: positioned,
                fallback_text: characters[start..end].iter()
                    .map(|&code| char::from_u32(code).unwrap_or('\u{fffd}')).collect(),
            }),
        });
    }
    if clusters.is_empty() {
        clusters.push(CompositionPixelCluster {
            source: 0..characters.len(),
            width: space_width,
            ascent: font_ascent,
            descent: font_descent,
            shaped: None,
        });
    }
    Some(clusters)
}

fn freeze_composed_glyph_string(i: &mut Interp, value: Value, font: Value, characters: &[u32]) -> Value {
    let (Value::Vec(slots), Some(key)) = (&value, cache_key(&font, characters)) else { return value };
    // Some Lisp composers modify the reusable work vector without calling
    // font-shape-gstring. Retain a separate result for subsequent lookups.
    let source = slots.borrow();
    let mut result = vec![Value::vector(glyph_header_fields(font.clone(), characters)),
        Value::Int(i.glyph_strings.next_id as i128)];
    i.glyph_strings.next_id += 1;
    for glyph in source.iter().skip(2) {
        let Value::Vec(fields) = glyph else { break };
        let mut fields = fields.borrow().clone();
        if let Value::Vec(adjustment) = &fields[GLYPH_FIELDS - 1] {
            let values = adjustment.borrow().clone();
            fields[GLYPH_FIELDS - 1] = Value::vector(values);
        }
        result.push(Value::vector(fields));
    }
    let result = Value::vector(result);
    i.glyph_strings.entries.insert(key, (font, result.clone()));
    result
}

fn call_automatic_composer(i: &mut Interp, function: &Value, args: Vec<Value>, buffer_source: bool) -> EvalResult {
    let saved_match = i.match_data.clone();
    let saved_excursion = buffer_source.then(|| i.save_excursion_state(false));
    let depth = i.specbind_depth();
    let inhibit = i.q("inhibit-redisplay");
    let result = i.specbind(inhibit, Value::t()).and_then(|_| i.apply(function, args));
    let unwind = i.unbind_to(depth);
    if let Some(saved) = saved_excursion {
        i.restore_excursion_state(saved);
    }
    i.match_data = saved_match;
    unwind?;
    match result {
        Err(flow @ Flow::Signal(_)) if !flow.is_quit() => Ok(Value::Nil),
        other => other,
    }
}

pub(super) fn f_clear_composition_cache(i: &mut Interp, _: Argv) -> EvalResult {
    i.glyph_strings.entries.clear();
    i.glyph_strings.next_id = 0;
    Ok(Value::Nil)
}

pub(super) fn f_composition_get_gstring(i: &mut Interp, a: Argv) -> EvalResult {
    let font = if is_font_object(i, &a[2]) {
        a[2].clone()
    } else {
        let coding = f_terminal_coding_system(i, vec![a[2].clone()].into())?;
        let canonical = coding_canonical(i, &coding);
        let needs_encoding = !matches!(
            canonical.as_str(),
            "raw-text" | "no-conversion" | "undecided"
        ) || matches!(coding_fixed_eol(i, &coding), Some(1 | 2));
        if !needs_encoding {
            Value::Sym(i.safe_terminal_coding.unwrap_or_else(|| i.q("us-ascii")))
        } else {
            coding
        }
    };
    let characters = composition_characters(i, &a)?;
    if characters.is_empty() {
        return Err(i.error("Attempt to shape zero-length text"));
    }
    let header = i.glyph_strings.prepare_header(font.clone(), &characters);
    if let Some(cached) = i.glyph_strings.lookup(&font, &characters) {
        return Ok(cached);
    }
    let measured = native_font_glyphs(i, &font, &characters)?;
    let required = characters.len().max(MIN_GLYPH_SLOTS) + 2;
    let storage = i
        .glyph_strings
        .work
        .get_or_insert_with(|| Value::vector_ref(vec![Value::Nil; required]));
    if storage.borrow().len() < required {
        *storage = Value::vector_ref(vec![Value::Nil; required]);
    }
    let work = storage.clone();
    let mut slots = work.borrow_mut();
    slots[0] = header;
    slots[1] = Value::Nil;
    for (index, &character) in characters.iter().enumerate() {
        let glyph = measured
            .as_ref()
            .and_then(|glyphs| glyphs.get(index))
            .and_then(Option::as_ref);
        let fields = if let Some(glyph) = glyph {
            glyph_fields(index, index, character, glyph, None)
        } else {
            terminal_glyph_fields(i, index, character)
        };
        replace_glyph(&mut slots[index + 2], fields);
    }
    slots[characters.len() + 2..].fill(Value::Nil);
    drop(slots);
    Ok(Value::Vec(work))
}

fn glyph_header_fields(font: Value, characters: &[u32]) -> Vec<Value> {
    let mut header = Vec::with_capacity(characters.len() + 1);
    header.push(font);
    header.extend(characters.iter().map(|&code| Value::Int(code.into())));
    header
}

fn composition_characters(i: &mut Interp, args: &[Value]) -> Result<Vec<u32>, Flow> {
    let (object, from, to) = if args[3].is_nil() {
        let multibyte = i.q("enable-multibyte-characters");
        if i.symbol_value(multibyte).is_nil() {
            return Err(i.error("Attempt to shape unibyte text"));
        }
        let from = Value::Int(want_int_or_mark(i, &args[0])?);
        let to = Value::Int(want_int_or_mark(i, &args[1])?);
        let string =
            crate::buffer::primitives::f_buffer_substring_no_properties(i, vec![from, to].into())?;
        (string, Value::Nil, Value::Nil)
    } else {
        (args[3].clone(), args[0].clone(), args[1].clone())
    };
    let Value::Str(string) = &object else {
        return Err(i.wrong_type_mut("stringp", &object));
    };
    let unibyte = i.is_unibyte_str(string);
    let string = string.borrow();
    let (start, end) = validate_subarray(i, &object, &from, &to, string.len())?;
    if unibyte && string.chars().any(|character| character.code() > 127) {
        return Err(i.error("Attempt to shape unibyte text"));
    }
    Ok(string
        .chars()
        .skip(start)
        .take(end - start)
        .map(|character| character.code())
        .collect())
}

fn terminal_glyph_fields(i: &Interp, index: usize, character: u32) -> Vec<Value> {
    let width = i
        .q_soft("char-width-table")
        .and_then(|id| super::char_table_ref(i, &i.symbol_value(id), character as usize).int())
        .unwrap_or(1);
    vec![
        Value::Int(index as i128),
        Value::Int(index as i128),
        Value::Int(character.into()),
        Value::Int(character.into()),
        Value::Int(width),
        Value::Int(0),
        Value::Int(width),
        Value::Int(1),
        Value::Int(0),
        Value::Nil,
    ]
}

fn glyph_fields(
    from: usize,
    to: usize,
    character: u32,
    glyph: &FontGlyph,
    adjustment: Option<[i64; 3]>,
) -> Vec<Value> {
    vec![
        Value::Int(from as i128),
        Value::Int(to as i128),
        Value::Int(character.into()),
        Value::Int(glyph.code.into()),
        Value::Int(glyph.width.into()),
        Value::Int(glyph.left_bearing.into()),
        Value::Int(glyph.right_bearing.into()),
        Value::Int(glyph.ascent.into()),
        Value::Int(glyph.descent.into()),
        adjustment.map_or(Value::Nil, |offsets| {
            Value::vector(
                offsets
                    .into_iter()
                    .map(|offset| Value::Int(offset.into()))
                    .collect(),
            )
        }),
    ]
}

fn replace_glyph(slot: &mut Value, fields: Vec<Value>) {
    if let Value::Vec(old) = slot
        && let Ok(mut glyph) = old.try_borrow_mut()
    {
        *glyph = fields;
    } else {
        *slot = Value::vector(fields);
    }
}

fn validate_glyph_string(i: &Interp, value: &Value) -> Option<(Value, bool, Vec<u32>)> {
    let Value::Vec(slots) = value else {
        return None;
    };
    let slots = slots.borrow();
    let [Value::Vec(header), id, glyphs @ ..] = slots.as_slice() else {
        return None;
    };
    let header = header.borrow();
    let (font, characters) = header.split_first()?;
    if characters.is_empty()
        || !(font.is_nil() || is_font_object(i, font) || coding_known(i, font).is_some())
        || !(id.is_nil() || id.int().is_some_and(|id| (0..=FIXNUM_MAX).contains(&id)))
        || !glyphs.iter().take_while(|glyph| !glyph.is_nil()).all(
            |glyph| matches!(glyph, Value::Vec(fields) if fields.borrow().len() == GLYPH_FIELDS),
        )
    {
        return None;
    }
    let characters = characters
        .iter()
        .map(|character| {
            character
                .int()
                .filter(|code| (0..=FIXNUM_MAX).contains(code))
                .map(|code| u32::try_from(code).unwrap_or(u32::MAX))
        })
        .collect::<Option<_>>()?;
    Some((font.clone(), !id.is_nil(), characters))
}

pub(super) fn f_font_shape_gstring(i: &mut Interp, a: Argv) -> EvalResult {
    let Some((font, shaped, characters)) = validate_glyph_string(i, &a[0]) else {
        return Err(i.signal_data(
            sym::ERROR,
            vec![Value::string("Invalid glyph-string: "), a[0].clone()],
        ));
    };
    if shaped {
        return Ok(a[0].clone());
    }
    if let Some(cached) = i.glyph_strings.lookup(&font, &characters) {
        return Ok(cached);
    }
    if !is_font_object(i, &font) {
        return Err(i.wrong_type_mut("font-object", &font));
    }
    let Some((name, size)) = native_font_name_and_size(i, &font) else {
        return Ok(Value::Nil);
    };
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(Value::Nil);
    };
    let Some(mut glyphs) = backend
        .shape_font_glyphs(&name, size, &characters)
        .map_err(|error| i.error(error))?
    else {
        return Ok(Value::Nil);
    };
    if !adjust_clusters(&mut glyphs) {
        return Ok(Value::Nil);
    }
    let result_len = glyphs.len() + 2;
    let mut result = Vec::with_capacity(result_len);
    result.push(Value::vector(glyph_header_fields(
        font.clone(),
        &characters,
    )));
    result.push(Value::Int(i.glyph_strings.next_id as i128));
    i.glyph_strings.next_id += 1;
    let Value::Vec(input) = &a[0] else {
        unreachable!()
    };
    let mut input = input.borrow_mut();
    let fits = result_len <= input.len();
    for (index, glyph) in glyphs.into_iter().enumerate() {
        let fields = glyph_fields(
            glyph.from,
            glyph.to,
            glyph.character,
            &glyph.metrics,
            glyph.adjustment,
        );
        if fits {
            replace_glyph(&mut input[index + 2], fields.clone());
        }
        result.push(Value::vector(fields));
    }
    if let Some(slot) = input.get_mut(result.len()) {
        *slot = Value::Nil;
    }
    let result = Value::vector(result);
    if let Some(key) = cache_key(&font, &characters) {
        i.glyph_strings.entries.insert(key, (font, result.clone()));
    }
    Ok(result)
}

pub(crate) fn adjust_clusters(glyphs: &mut [ShapedFontGlyph]) -> bool {
    let mut remaining = glyphs;
    let mut from = 0;
    if remaining.is_empty() {
        return false;
    }
    while let Some(first) = remaining.first() {
        let end = first.to;
        if first.from != from || end < from {
            return false;
        }
        let count = remaining
            .iter()
            .take_while(|glyph| glyph.from == from)
            .count();
        let (cluster, next) = remaining.split_at_mut(count);
        if cluster.iter().any(|glyph| glyph.to != end) {
            return false;
        }
        let width: i64 = cluster
            .iter()
            .map(|glyph| {
                glyph
                    .adjustment
                    .map_or(glyph.metrics.width, |offsets| offsets[2])
            })
            .sum();
        if width == 0 {
            let last = &mut cluster[count - 1];
            last.adjustment.get_or_insert([0, 0, last.metrics.width])[2] += 1;
        }
        from = end + 1;
        remaining = next;
    }
    true
}
