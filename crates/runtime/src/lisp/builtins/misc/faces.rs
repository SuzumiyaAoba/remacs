//! Face, font, colour and fringe compatibility primitives.

use super::compat::desc_rgb3;

use super::display::want_opt_frame;

use crate::lisp::builtins::{arg, want_string, want_sym};
use crate::lisp::{
    Interp,
    error::{EvalResult, Flow},
    obarray::sym,
    value::{SymId, Value},
};

/// Whether V names a face (symbol or string), like GNU's face lookup.
pub(super) fn face_exists(i: &Interp, value: &Value) -> bool {
    crate::editor::face_symbol(i, value)
        .and_then(|face| crate::editor::face_resolve(i, &face))
        .is_some()
}

/// `face-name` — GNU faces.el returns the face's name as a *string*
/// (`symbol-name`), rejects string args with `wrong-type-argument
/// (symbolp ...)', and errors "Not a face: X" on anything else that
/// doesn't name an existing face.
pub(super) fn f_face_name(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU: strings (and other non-symbols) signal "Not a face: X".
    if let Some(s) = i.sym_id(&a[0]) {
        if face_exists(i, &a[0]) {
            return crate::lisp::builtins::data::f_symbol_name(i, vec![Value::Sym(s)].into());
        }
    }
    Err(i.error(format!("Not a face: {}", i.princ_to_string(&a[0]))))
}

pub(super) fn f_face_font(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame_value = a.get(1).cloned().unwrap_or(Value::Nil);
    want_opt_frame(i, &frame_value)?;
    if !face_exists(i, &a[0]) {
        return Err(crate::editor::invalid_face(i, &a[0]));
    }
    let frame = match &frame_value {
        Value::Nil => crate::editor::sel_frame(i),
        Value::Frame(frame) => Some(frame.clone()),
        _ => None,
    };
    if let Some(frame) = frame.filter(|frame| crate::editor::frame_is_graphical(i, frame)) {
        let font = i.q_soft("font");
        let font = font
            .map(|font| crate::lisp::eval::plist_get_v(&frame.borrow().params, &Value::Sym(font)))
            .filter(|font| !font.is_nil());
        return Ok(font.unwrap_or_else(|| Value::string("Menlo")));
    }
    // Text terminals have no scalable font objects.
    Ok(Value::Nil)
}

pub(super) fn f_invert_face(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    want_opt_frame(i, a.get(1).unwrap_or(&Value::Nil))?;
    if !face_exists(i, &a[0]) {
        return Err(crate::editor::invalid_face(i, &a[0]));
    }
    // GNU internal-set-lisp-face-attribute path: swap the stored
    // :foreground/:background spec values (`unspecified' is legal and
    // stays unspecified on both sides).
    let name = crate::editor::face_symbol(i, &a[0])
        .and_then(|face| crate::editor::face_resolve(i, &face))
        .unwrap();
    let fg_kw = i.q(":foreground");
    let bg_kw = i.q(":background");
    let _unsp = i.q("unspecified");
    let getv = |t: &Vec<(SymId, Value)>, n: &SymId, kw, miss: &str| -> Value {
        t.iter()
            .find(|(f, _)| f == n)
            .map(|(_, p)| crate::lisp::eval::plist_get(p, kw))
            .map(|v| if v.is_nil() { Value::string(miss) } else { v })
            .unwrap_or_else(|| Value::string(miss))
    };
    // GNU's tty realizes unset fg/bg as the "unspecified-fg"/
    // "unspecified-bg" pseudo-strings; unset slots swap those.
    let fg = getv(&i.face_table, &name, fg_kw, "unspecified-fg");
    let bg = getv(&i.face_table, &name, bg_kw, "unspecified-bg");
    if let Some((_, plist)) = i.face_table.iter_mut().find(|(n, _)| *n == name) {
        *plist = crate::lisp::eval::plist_put(plist, fg_kw, bg);
        *plist = crate::lisp::eval::plist_put(plist, bg_kw, fg);
    }
    Ok(a[0].clone())
}

fn window_font_metric(i: &mut Interp, a: crate::lisp::Argv, horizontal: bool) -> EvalResult {
    let window = crate::editor::win_err_live(i, &arg(&a, 0))?;
    let Some(frame) = crate::editor::frame_of_window(i, &window) else {
        return Ok(Value::Int(1));
    };
    let canonical = if horizontal {
        crate::editor::frame_char_width(i, &frame)
    } else {
        crate::editor::frame_char_height(i, &frame)
    } as i128;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::Int(canonical));
    }
    let value = arg(&a, 1);
    let name = if value.is_nil() {
        "default".to_owned()
    } else {
        let face = crate::editor::face_symbol(i, &value)
            .and_then(|face| crate::editor::face_resolve(i, &face))
            .filter(|face| crate::editor::face_known(i, face))
            .ok_or_else(|| crate::editor::invalid_face(i, &value))?;
        i.symbol_name(face)
    };
    let Some((default_style, style)) =
        crate::frontend::window_face_font_styles(i, &frame, &window, &name)
    else {
        return Ok(Value::Int(canonical));
    };
    let frame_id = frame.borrow().id;
    let metric = i.font_family_list_backend.as_ref().and_then(|backend| {
        let opened = backend.native_font_at(frame_id, &style, None, &[]).ok().flatten()?;
        let metric = if horizontal {
            if opened.info.average_width > 0 { opened.info.average_width } else { opened.info.space_width }
        } else {
            opened.info.height
        };
        (metric > 0).then_some(metric)
    });
    Ok(Value::Int(metric.unwrap_or_else(|| {
        let default_height = default_style.height.unwrap_or(140).max(1);
        let scale = f64::from(style.height.unwrap_or(default_height)) / f64::from(default_height);
        let width_scale = if horizontal {
            f64::from(style.width.unwrap_or(100)) / f64::from(default_style.width.unwrap_or(100).max(1))
        } else {
            1.0
        };
        (canonical as f64 * scale * width_scale).round().max(1.0) as i128
    })))
}

pub(super) fn f_window_font_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    window_font_metric(i, a, true)
}

pub(super) fn f_window_font_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    window_font_metric(i, a, false)
}

fn selected_face_attribute(
    i: &mut Interp,
    frame: &Value,
    attribute: &str,
) -> Result<Value, Flow> {
    let function = Value::Sym(i.q("internal-get-lisp-face-attribute"));
    let face = Value::Sym(i.q("default"));
    let attribute = Value::Sym(i.q(attribute));
    i.apply(&function, vec![face, attribute, frame.clone()])
}

fn selected_font_weight(i: &Interp, value: &Value) -> u16 {
    let weight = match value {
        Value::Int(weight) => *weight,
        Value::Sym(symbol) => match i.symbol_name(*symbol).as_str() {
            "thin" => 100,
            "ultra-light" | "extra-light" => 200,
            "light" => 300,
            "semi-light" | "book" | "normal" | "regular" => 400,
            "medium" => 500,
            "semi-bold" | "demi-bold" | "bold" => 700,
            "extra-bold" | "ultra-bold" | "black" | "heavy" => 900,
            _ => 400,
        },
        _ => 400,
    };
    weight.clamp(100, 900) as u16
}

/// Select a font for FRAME using the graphical font panel.
pub(super) fn f_select_font(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live(i, &arg(&a, 0))?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(i.error("Window system frame should be used"));
    }
    let Some(backend) = i.font_selection_backend.clone() else {
        return Err(i.error("Window system frame should be used"));
    };
    let frame_value = Value::Frame(frame.clone());
    let family = match selected_face_attribute(i, &frame_value, ":family")? {
        Value::Str(family) => {
            let family = family.borrow().to_unicode_lossy();
            (!family.is_empty() && family != "default" && family != "unspecified")
                .then_some(family)
        }
        _ => None,
    };
    let frame_font = i
        .q_soft("font")
        .map(|font| crate::lisp::eval::plist_get(&frame.borrow().params, font))
        .and_then(|value| match value {
            Value::Str(name) => {
                let name = name.borrow().to_unicode_lossy();
                (name != "tty").then_some(name)
            }
            _ => None,
        });
    let family = family.or(frame_font).unwrap_or_else(|| "Menlo".to_owned());
    let size = match selected_face_attribute(i, &frame_value, ":height")? {
        Value::Int(height) if height > 1 => height as f64 / 10.0,
        _ => 14.0,
    };
    let weight_attribute = selected_face_attribute(i, &frame_value, ":weight")?;
    let weight = selected_font_weight(i, &weight_attribute);
    let slant = match selected_face_attribute(i, &frame_value, ":slant")? {
        Value::Sym(slant) => match i.symbol_name(slant).as_str() {
            "italic" | "reverse-italic" => "italic",
            "oblique" | "reverse-oblique" => "oblique",
            _ => "normal",
        },
        _ => "normal",
    }
    .to_owned();
    let width = match selected_face_attribute(i, &frame_value, ":width")? {
        Value::Sym(width) => {
            let width = i.symbol_name(width).to_string();
            if matches!(
                width.as_str(),
                "ultra-condensed"
                    | "extra-condensed"
                    | "condensed"
                    | "semi-condensed"
                    | "narrow"
                    | "normal"
                    | "regular"
                    | "medium"
                    | "semi-expanded"
                    | "expanded"
                    | "extra-expanded"
                    | "ultra-expanded"
            ) {
                width
            } else {
                "normal".to_owned()
            }
        }
        _ => "normal".to_owned(),
    };
    let current = crate::frontend::FontSelection {
        family,
        size,
        weight,
        slant,
        width,
    };
    match backend.select_font(frame.borrow().id, current) {
        Ok(Some(font)) => {
            let args = vec![
                Value::Sym(i.q(":family")),
                Value::string(font.family),
                Value::Sym(i.q(":size")),
                Value::float(font.size),
                Value::Sym(i.q(":weight")),
                Value::Int(font.weight as i128),
                Value::Sym(i.q(":slant")),
                Value::Sym(i.q(&font.slant)),
                Value::Sym(i.q(":width")),
                Value::Sym(i.q(&font.width)),
            ];
            f_font_spec(i, args.into())
        }
        Ok(None) => Err(Flow::Quit),
        Err(error) => Err(i.error(format!("Font selection failed: {error}"))),
    }
}

/// `face-documentation' — GNU reads the symbol's `face-documentation'
/// property; nil for unknown faces (no facep check).
pub(super) fn f_face_documentation(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let id = want_sym(i, &a[0])?;
    let prop = i.q("face-documentation");
    Ok(i.get_prop(id, prop))
}

/// `xw-color-defined-p' — errors until an X connection was tried,
/// then answers from the standard color table.
pub(super) fn f_xw_color_defined_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !i.x_display_attempted {
        return Err(i.error("Window system is not in use or not initialized"));
    }
    match &a[0] {
        Value::Str(_) => Ok(Value::from_bool(
            parse_graphical_color_16(i, &a[0], &arg(&a, 1)).is_some(),
        )),
        _ => Ok(Value::Nil),
    }
}

/// `internal-make-lisp-face' — creates the face (GNU registers it in
/// the face table) and returns the fresh face vector
/// `[face unspecified ...]' with 19 attribute slots.
pub(super) fn f_internal_make_lisp_face(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let name = want_sym(i, &a[0])?;
    let frame = a.get(1)
        .filter(|frame| !frame.is_nil())
        .map(|frame| crate::editor::frame_live(i, frame))
        .transpose()?;
    let new_face = !i.face_table.iter().any(|(id, _)| *id == name);
    if new_face {
        // The global declaration alone does not create a face in the
        // selected frame.
        let sentinel = Value::Sym(i.q("remacs--raw-face"));
        i.face_table.push((name, sentinel));
    }
    if new_face || frame.is_none() {
        crate::editor::face_register_global(i, &name);
    }
    if let Some(frame) = frame {
        let mut frame = frame.borrow_mut();
        if let Some((_, attributes)) = frame.face_attributes.iter_mut().find(|(id, _)| *id == name) {
            *attributes = Value::Nil;
        } else {
            frame.face_attributes.push((name, Value::Nil));
        }
    }
    let mut v = vec![Value::Sym(i.q("face"))];
    let unspec = Value::Sym(i.q("unspecified"));
    for _ in 0..19 {
        v.push(unspec.clone());
    }
    Ok(Value::vector(v))
}

pub(super) fn f_internal_copy_lisp_face(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    crate::editor::copy_face_attributes(i, &a[0], &a[1], &a[2], &a[3])
}

/// `font-at' — GNU checks that WINDOW (default selected) displays
/// the current buffer, then bounds-checks POSITION against the
/// buffer (1-based) or STRING (0-based).  tty text has no font.
fn font_at_object(i: &mut Interp, style: crate::frontend::FontAtStyle, family: String) -> Value {
    let weight = style.weight.unwrap_or(if style.bold { 700 } else { 400 });
    let width = style.width.unwrap_or(100);
    let height = style.height.unwrap_or(140);
    Value::record(vec![
        Value::Sym(i.q("font-object")),
        Value::Sym(i.q("gpui")),
        Value::Nil,
        Value::string(family),
        Value::Nil,
        Value::Nil,
        Value::Int(i128::from(weight) * 256),
        Value::Sym(i.q(if style.italic { "italic" } else { "normal" })),
        Value::Int(i128::from(width)),
        Value::Int(i128::from(height)),
        Value::Nil,
    ])
}

fn resolve_font_at(
    i: &mut Interp,
    frame: Option<crate::editor::FrameRef>,
    font: Option<crate::frontend::FontAtPosition>,
) -> EvalResult {
    let Some(frame) = frame else {
        return Ok(Value::Nil);
    };
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::Nil);
    }
    let Some(crate::frontend::FontAtPosition { style, character, explicit_height }) = font else {
        return Ok(Value::Nil);
    };
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(Value::Nil);
    };
    let frame_id = frame.borrow().id;
    let candidates = character.map(|character| {
        crate::editor::fontsets::fallbacks_for_character(i, &frame, character)
    }).unwrap_or_default();
    let fallbacks = candidates.iter().map(|rule| rule.candidate.clone()).collect::<Vec<_>>();
    if crate::editor::frame_is_nextstep(i, &frame)
        && let Some(crate::frontend::OpenedFont { face, info, fallback_index }) =
            backend.native_font_at(frame_id, &style, character, &fallbacks)
            .map_err(|error| i.error(error))?
    {
        if let (Some(character), Some(index)) = (character, fallback_index)
            && let Some(rule) = candidates.get(index)
        {
            crate::editor::fontsets::remember_opened_font(i, frame_id, character, rule, &info.opened_name);
        }
        let default = crate::frontend::default_face_font_style(i, &frame);
        let default_family = default.family.as_deref().is_some_and(|family| family.eq_ignore_ascii_case(&face.family))
            || (style.family == default.family
                && backend.resolve_font_at(frame_id, &default).ok().flatten()
                    .is_some_and(|family| family.eq_ignore_ascii_case(&face.family)));
        let explicit_size = explicit_height || style.height != default.height || !default_family;
        return Ok(crate::editor::fonts::cached_display_font_object(i, frame_id, face, info, explicit_size));
    }
    let Some(family) = backend
        .resolve_font_at(frame_id, &style)
        .map_err(|error| i.error(error))?
    else {
        return Ok(Value::Nil);
    };
    Ok(font_at_object(i, style, family))
}

pub(super) fn font_at_buffer_position(
    i: &mut Interp,
    window: &crate::lisp::value::WindowRef,
    buffer: &crate::lisp::value::BufferRef,
    position: usize,
) -> EvalResult {
    let frame = crate::editor::frame_of_window(i, window);
    let style = frame.as_ref().and_then(|frame| {
        crate::frontend::font_at_style_for_buffer_position(i, frame, window, buffer, position)
    });
    resolve_font_at(i, frame, style)
}

pub(super) fn f_font_at(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU font.c: decode_live_window(WINDOW) first (wta window-live-p),
    // then the STRING branch: CHECK_FIXNUM(position) + CHECK_STRING;
    // else the window's buffer must BE the current buffer, and
    // fix_position(pos) accepts ints/markers (integer-or-marker-p).
    let w = crate::editor::win_live(i, &arg(&a, 1))?;
    let aoor = |i: &mut Interp, v: Vec<Value>| {
        let s = i.q("args-out-of-range");
        i.signal_data(s, v)
    };
    if !arg(&a, 2).is_nil() {
        let pos = crate::lisp::builtins::want_fixnum(i, &a[0])?;
        let s = want_string(i, &a[2])?;
        let len = s.chars().count() as i128;
        if pos < 0 || pos >= len {
            return Err(aoor(i, vec![Value::string(s.clone()), Value::Int(pos)]));
        }
        let frame = crate::editor::frame_of_window(i, &w);
        let style = frame.as_ref().and_then(|frame| match &a[2] {
            Value::Str(string) => crate::frontend::font_at_style_for_string_position(
                i,
                frame,
                string,
                pos as usize,
            ),
            _ => None,
        });
        return resolve_font_at(i, frame, style);
    }
    let wid = w.borrow().buffer;
    let Some(cur) = i.buffers.get(i.current_buffer).filter(|buffer| buffer.borrow().id == wid) else {
        return Err(i.error("Specified window is not displaying the current buffer"));
    };
    let pos = crate::lisp::builtins::want_int_or_mark(i, &a[0])?;
    let (begv, zv) = {
        let buffer = cur.borrow();
        (buffer.begv as i128 + 1, buffer.text_len() as i128 + 1)
    };
    if pos < begv || pos >= zv {
        return Err(aoor(
            i,
            vec![a[0].clone(), Value::Int(begv), Value::Int(zv)],
        ));
    }
    font_at_buffer_position(i, &w, &cur, (pos - 1) as usize)
}

/// `font-info' — needs a window-system frame; GNU always errors on
/// a tty.
pub(super) fn f_font_family_list(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = arg(&a, 0);
    let frame = crate::editor::frame_live(i, &display)?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::Nil);
    }
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(Value::Nil);
    };
    let frame_id = frame.borrow().id;
    let families = backend
        .list_families(frame_id)
        .map_err(|error| i.error(error))?;
    Ok(Value::list(
        families.into_iter().map(Value::string).collect(),
    ))
}

#[derive(Clone, Copy)]
enum FontValueKind {
    Spec,
    Entity,
    Object,
}

fn font_value_kind(i: &Interp, value: &Value) -> Option<FontValueKind> {
    if value.record_kind() == Some(crate::lisp::value::RecordKind::FontSpec) {
        return Some(FontValueKind::Spec);
    }
    let Value::Record(record) = value else {
        return None;
    };
    let tag = record.borrow().first().cloned()?;
    match &tag {
        Value::Sym(symbol) if i.symbol_name(*symbol) == "font-entity" => {
            Some(FontValueKind::Entity)
        }
        Value::Sym(symbol) if i.symbol_name(*symbol) == "font-object" => {
            Some(FontValueKind::Object)
        }
        _ => None,
    }
}

fn font_property_value(i: &Interp, value: &Value, kind: FontValueKind, property: &str) -> Value {
    match (kind, value) {
        (FontValueKind::Spec, Value::Record(record)) => {
            let properties = record.borrow().get(1).cloned().unwrap_or(Value::Nil);
            i.q_soft(property)
                .map(|key| crate::lisp::eval::plist_get_v(&properties, &Value::Sym(key)))
                .unwrap_or(Value::Nil)
        }
        (FontValueKind::Entity | FontValueKind::Object, Value::Record(record)) => {
            // C font vectors store the driver type in slot 0; Remacs records
            // have a Lisp type tag in that slot, so attribute indices shift by
            // one in their serialized representation.
            let index = match property {
                ":type" => 1,
                ":foundry" => 2,
                ":family" => 3,
                ":adstyle" => 4,
                ":registry" => 5,
                ":weight" => 6,
                ":slant" => 7,
                ":width" => 8,
                ":size" => 9,
                ":dpi" => 10,
                ":spacing" => 11,
                _ => return Value::Nil,
            };
            record.borrow().get(index).cloned().unwrap_or(Value::Nil)
        }
        _ => Value::Nil,
    }
}

pub(crate) fn font_object_property(i: &Interp, value: &Value, property: &str) -> Value {
    font_value_kind(i, value).map_or(Value::Nil, |kind| {
        font_property_value(i, value, kind, property)
    })
}

pub(crate) fn font_properties_match(
    i: &Interp,
    specification: &Value,
    font: &Value,
    properties: &[&str],
) -> bool {
    let Some(kind) = font_value_kind(i, font) else {
        return false;
    };
    properties.iter().all(|property| {
        let requested = font_property_value(i, specification, FontValueKind::Spec, property);
        let actual = font_property_value(i, font, kind, property);
        if *property == ":size"
            && matches!(kind, FontValueKind::Entity)
            && matches!(actual, Value::Int(0))
        {
            return true;
        }
        font_attribute_matches(i, property, &requested, &actual, kind)
    })
}

fn font_numeric_property_value(
    i: &Interp,
    value: &Value,
    kind: FontValueKind,
    property: &str,
) -> Option<f64> {
    let table: &[(&str, i128)] = match property {
        ":weight" => &[
            ("thin", 0),
            ("ultra-light", 40),
            ("ultralight", 40),
            ("extra-light", 40),
            ("extralight", 40),
            ("light", 50),
            ("semi-light", 55),
            ("semilight", 55),
            ("demilight", 55),
            ("book", 80),
            ("regular", 80),
            ("normal", 80),
            ("unspecified", 80),
            ("medium", 100),
            ("semi-bold", 180),
            ("semibold", 180),
            ("demibold", 180),
            ("demi-bold", 180),
            ("demi", 180),
            ("bold", 200),
            ("extra-bold", 205),
            ("extrabold", 205),
            ("ultra-bold", 205),
            ("ultrabold", 205),
            ("black", 210),
            ("heavy", 210),
            ("ultra-heavy", 250),
            ("ultraheavy", 250),
        ],
        ":slant" => &[
            ("reverse-oblique", 0),
            ("ro", 0),
            ("reverse-italic", 10),
            ("ri", 10),
            ("normal", 100),
            ("roman", 100),
            ("r", 100),
            ("unspecified", 100),
            ("italic", 200),
            ("i", 200),
            ("ot", 200),
            ("oblique", 210),
            ("o", 210),
        ],
        ":width" => &[
            ("ultra-condensed", 50),
            ("ultracondensed", 50),
            ("extra-condensed", 63),
            ("extracondensed", 63),
            ("condensed", 75),
            ("compressed", 75),
            ("narrow", 75),
            ("semi-condensed", 87),
            ("semicondensed", 87),
            ("demicondensed", 87),
            ("normal", 100),
            ("medium", 100),
            ("regular", 100),
            ("unspecified", 100),
            ("semi-expanded", 113),
            ("semiexpanded", 113),
            ("demiexpanded", 113),
            ("expanded", 125),
            ("extra-expanded", 150),
            ("extraexpanded", 150),
            ("ultra-expanded", 200),
            ("ultraexpanded", 200),
            ("wide", 200),
        ],
        _ => &[],
    };
    let symbol_name = match value {
        Value::Sym(symbol) => Some(i.symbol_name(*symbol)),
        Value::Str(string) => Some(string.borrow().to_unicode_lossy()),
        _ => None,
    };
    if let Some(symbol_name) = symbol_name
        && let Some((_, number)) = table
            .iter()
            .find(|(name, _)| *name == symbol_name.as_str())
    {
        return Some(*number as f64);
    }
    match value {
        Value::Int(number)
            if matches!(kind, FontValueKind::Entity | FontValueKind::Object)
                && matches!(property, ":weight" | ":slant" | ":width") =>
        {
            Some(if *number > 255 || *number < -255 {
                (number >> 8) as f64
            } else {
                *number as f64
            })
        }
        Value::Int(number) => Some(*number as f64),
        Value::Float(number) => Some(**number),
        _ => None,
    }
}

fn font_attribute_matches(
    i: &Interp,
    property: &str,
    left: &Value,
    right: &Value,
    right_kind: FontValueKind,
) -> bool {
    if left.is_nil() || right.is_nil() {
        return true;
    }
    if let (Some(left), Some(right)) = (
        font_numeric_property_value(i, left, FontValueKind::Spec, property),
        font_numeric_property_value(i, right, right_kind, property),
    ) {
        return left == right;
    }
    let name = |value: &Value| match value {
        Value::Sym(symbol) => Some(i.symbol_name(*symbol)),
        Value::Str(string) => Some(string.borrow().to_unicode_lossy()),
        _ => None,
    };
    match (name(left), name(right)) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(&right),
        _ => match (left, right) {
            (Value::Int(left), Value::Int(right)) => left == right,
            (Value::Float(left), Value::Float(right)) => **left == **right,
            (Value::Int(left), Value::Float(right)) => *left as f64 == **right,
            (Value::Float(left), Value::Int(right)) => **left == *right as f64,
            _ => false,
        },
    }
}

/// `font-match-p' — test the specified family and style constraints.
pub(super) fn f_font_match_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if a[0].record_kind() != Some(crate::lisp::value::RecordKind::FontSpec) {
        return Err(i.wrong_type_mut("font-spec", &a[0]));
    }
    if font_value_kind(i, &a[1]).is_none() {
        return Err(i.wrong_type_mut("font", &a[1]));
    }
    crate::editor::fonts::font_matches(i, &a[0], &a[1]).map(Value::from_bool)
}

pub(super) fn invalid_font_object(i: &mut Interp, v: &Value) -> Flow {
    // GNU font.c: (error "Invalid font object" OBJ) — the object is a
    // separate signal datum, not part of the format string.
    let err = i.q("error");
    i.signal_data(err, vec![Value::string("Invalid font object"), v.clone()])
}

pub(super) fn f_font_face_attributes(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    use crate::editor::fonts;
    crate::editor::frame_live(i, &arg(&a, 1))?;
    let font = match &a[0] {
        Value::Str(name) => {
            let key = Value::Sym(i.q(":name"));
            let message = format!("Invalid font name: {}", name.borrow().to_unicode_lossy());
            match fonts::create_font_spec(i, vec![key, a[0].clone()].into()) {
                Err(Flow::Signal(signal))
                    if signal.condition.list_to_vec().ok().is_some_and(|data| {
                        matches!(data.get(1), Some(Value::Str(text))
                            if text.borrow().to_unicode_lossy() == message)
                    }) =>
                {
                    let error = i.q("error");
                    return Err(i.signal_data(
                        error,
                        vec![Value::string("Invalid font name"), a[0].clone()],
                    ));
                }
                result => result?,
            }
        }
        font if font_value_kind(i, font).is_some() => font.clone(),
        Value::Nil => return Err(i.error("Invalid font object")),
        font => return Err(invalid_font_object(i, font)),
    };
    let get = |i: &mut Interp, property| {
        let key = Value::Sym(i.q(property));
        fonts::f_font_get(i, vec![font.clone(), key].into())
    };
    let mut attributes = Vec::new();
    if let Value::Sym(family) = get(i, ":family")? {
        attributes.extend([Value::Sym(i.q(":family")), Value::string(i.symbol_name(family))]);
    }
    let height = match get(i, ":size")? {
        Value::Int(pixels) => {
            // GNU uses 72.27 points per inch and truncates the AppKit
            // display resolution to an integer before converting pixels.
            let dpi = match get(i, ":dpi")? {
                Value::Int(dpi) if dpi > 0 => dpi as f64,
                _ => 72.0,
            };
            Some((pixels as f64 * 10.0 * 72.27 / dpi).round() as i128)
        }
        Value::Float(points) => Some((points.trunc() as i128).saturating_mul(10)),
        _ => None,
    };
    if let Some(height) = height {
        attributes.extend([Value::Sym(i.q(":height")), Value::Int(height)]);
    }
    for property in [":weight", ":slant", ":width"] {
        let value = get(i, property)?;
        if let Some(style) = fonts::face_style_property(i, property, &value) {
            attributes.extend([Value::Sym(i.q(property)), style]);
        }
    }
    Ok(Value::list(attributes))
}

fn font_size_height(size: f64) -> Option<u16> {
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let tenths = (size * 10.0).round();
    if !(1.0..=f64::from(u16::MAX)).contains(&tenths) {
        return None;
    }
    Some(tenths as u16)
}

fn font_name_family_and_height(name: &str, families: &[String]) -> (String, Option<u16>) {
    if let Some(family) = families
        .iter()
        .find(|family| family.eq_ignore_ascii_case(name))
    {
        return (family.clone(), None);
    }

    let (family, size) = crate::frontend::font_family_and_size(name);
    let family = families
        .iter()
        .find(|installed| installed.eq_ignore_ascii_case(&family))
        .cloned()
        .unwrap_or(family);
    (family, size.and_then(font_size_height))
}

/// `set-frame-font' — apply the selected font family to the default face.
pub(crate) fn f_set_frame_font(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !matches!(&a[0], Value::Str(_)) && font_value_kind(i, &a[0]).is_none() {
        return Ok(Value::Nil);
    }
    set_frame_font(i, a, Some(false))?;
    let run_hooks = Value::Sym(i.q("run-hooks"));
    let hook = Value::Sym(i.q("after-setting-font-hook"));
    let legacy_hook = Value::Sym(i.q("after-setting-font-hooks"));
    i.apply(&run_hooks, vec![hook, legacy_hook])
}

pub(crate) fn set_frame_font(
    i: &mut Interp,
    a: crate::lisp::Argv,
    inherited_fontset_size: Option<bool>,
) -> EvalResult {
    let font = &a[0];
    let frames = arg(&a, 2);
    let all_frames = matches!(&frames, Value::Sym(symbol) if *symbol == sym::T);
    let mut target_frames = Vec::new();
    match &frames {
        Value::Nil => {
            if let Some(frame) = crate::editor::sel_frame(i) {
                target_frames.push(frame);
            }
        }
        Value::Sym(_) if all_frames => {
            target_frames.extend(
                i.frames
                    .iter()
                    .filter(|frame| !frame.borrow().dead)
                    .cloned(),
            );
        }
        Value::Cons(_) => {
            let values = frames
                .list_to_vec()
                .map_err(|_| i.wrong_type_mut("listp", &frames))?;
            for value in values {
                target_frames.push(crate::editor::frame_live(i, &value)?);
            }
        }
        other => return Err(i.wrong_type_mut("listp", other)),
    }
    target_frames.retain(|frame| crate::editor::frame_is_graphical(i, frame));

    if target_frames.is_empty() {
        return Ok(Value::Nil);
    }
    let keep_size = a.get(1).is_some_and(Value::truthy);
    for frame in target_frames {
        set_font_for_frame(i, &frame, font, keep_size, inherited_fontset_size)?;
    }
    if !frames.is_nil()
        && !a.get(3).is_some_and(Value::truthy)
        && let Some(frame) = crate::editor::sel_frame(i)
    {
        customize_frame_font(i, Value::Frame(frame))?;
    }
    Ok(Value::Nil)
}

fn customize_frame_font(i: &mut Interp, frame: Value) -> EvalResult {
    let face = i.q("default");
    let theme_face = i.q("theme-face");
    let user = Value::Sym(i.q("user"));
    let existing = i.get_prop(face, theme_face);
    let assoc = Value::Sym(i.q("assq"));
    let user_theme = i.apply(&assoc, vec![user.clone(), existing])?;
    let user_theme = crate::lisp::builtins::want_list(i, &user_theme)?;
    let mut specs = crate::lisp::builtins::want_list(i, &arg(&user_theme, 1))?;
    if specs.is_empty() {
        specs.push(Value::list(vec![Value::t(), Value::Nil]));
    }

    let matches_display = Value::Sym(i.q("face-spec-set-match-display"));
    let copy_tree = Value::Sym(i.q("copy-tree"));
    let mut updated = Vec::with_capacity(specs.len());
    for spec in specs {
        let entry = crate::lisp::builtins::want_list(i, &spec)?;
        let display = entry.first().cloned().unwrap_or(Value::Nil);
        let values = entry.get(1).cloned().unwrap_or(Value::Nil);
        let mut values = i.apply(&copy_tree, vec![values])?;
        if matches!(display, Value::Sym(symbol) if symbol == sym::T || symbol == face)
            || i.apply(&matches_display, vec![display.clone(), frame.clone()])?.truthy()
        {
            for name in [":family", ":foundry", ":slant", ":weight", ":height", ":width"] {
                let value = selected_face_attribute(i, &frame, name)?;
                values = crate::lisp::eval::plist_put(&values, i.q(name), value);
            }
        }
        updated.push(Value::list(vec![display, values]));
    }

    let updated = Value::list(updated);
    let customized = i.q("customized-face");
    let modified = i.q("face-modified");
    let set = Value::Sym(i.q("set"));
    let push_theme = Value::Sym(i.q("custom-push-theme"));
    i.put_prop(face, customized, updated.clone());
    i.apply(
        &push_theme,
        vec![Value::Sym(theme_face), Value::Sym(face), user, set, updated],
    )?;
    i.put_prop(face, modified, Value::Nil);
    Ok(Value::Nil)
}

fn set_font_for_frame(
    i: &mut Interp,
    frame: &crate::editor::FrameRef,
    font: &Value,
    keep_size: bool,
    inherited_fontset_size: Option<bool>,
) -> EvalResult {
    use crate::editor::fonts;

    let named = match font {
        Value::Str(name) => crate::editor::fontsets::ascii_font_name(i, &name.borrow()),
        _ => None,
    };
    let requested = named.as_ref().map_or_else(|| font.clone(), |name| Value::string(name.clone()));
    let native = crate::editor::frame_is_nextstep(i, frame);
    let (font_name, native_font) = if native && i.font_family_list_backend.is_some() {
        let info = fonts::prepare_frame_font(i, frame, &requested)?;
        (info.opened_name.clone(), Some(info))
    } else {
        let Some(name) = fonts::font_setter_name(i, frame, &requested)? else {
            return Ok(Value::Nil);
        };
        (name, None)
    };
    let stored_name = if let Some(info) = &native_font {
        Value::string(&info.opened_name)
    } else if named.is_some() {
        fonts::font_info(i, frame, font_name.clone())?
            .map_or_else(|| requested.clone(), |info| Value::string(info.opened_name))
    } else if matches!(font, Value::Str(_)) {
        font.clone()
    } else {
        Value::string(&font_name)
    };
    let font_cell_size = native_font.as_ref().and_then(fonts::cell_size);
    let families = if native_font.is_none()
        && let Some(backend) = i.font_family_list_backend.clone()
    {
        let frame_id = frame.borrow().id;
        backend
            .list_families(frame_id)
            .map_err(|error| i.error(error))?
    } else {
        Vec::new()
    };
    let (family, height) = font_name_family_and_height(&font_name, &families);
    let [weight, slant, width] = crate::frontend::font_name_style(&font_name);
    let weight = match weight {
        Some("thin") => "ultra-light",
        Some("extralight") => "extra-light",
        Some("ultralight") => "ultra-light",
        Some("semilight") => "semi-light",
        Some("semibold" | "demibold") => "semi-bold",
        Some("extrabold") => "extra-bold",
        Some("ultrabold") => "ultra-bold",
        Some("light" | "extra-light" | "ultra-light" | "semi-light" | "regular"
            | "medium" | "semi-bold" | "bold" | "extra-bold" | "ultra-bold" | "black") => {
            weight.unwrap_or("normal")
        }
        _ => "normal",
    };
    let slant = match slant {
        Some("italic" | "i") => "italic",
        Some("oblique" | "o") => "oblique",
        _ => "normal",
    };
    let width = match width {
        Some("semicondensed") => "semi-condensed",
        Some("semiexpanded") => "semi-expanded",
        Some("condensed" | "semi-condensed" | "semi-expanded" | "expanded") => {
            width.unwrap_or("normal")
        }
        _ => "normal",
    };

    let default = Value::Sym(i.q("default"));
    let family = Value::string(family);
    let opened_face = if let Some(info) = &native_font {
        if fonts::is_font_object(i, font) {
            font.clone()
        } else {
            let explicit_size = inherited_fontset_size.map_or_else(
                || {
                    !matches!(&requested, Value::Str(name) if
                        crate::frontend::font_family_and_size(&name.borrow().to_unicode_lossy()).1.is_none())
                },
                |inherited| !inherited,
            );
            fonts::face_font_object(i, info.clone(), explicit_size)
        }
    } else {
        family.clone()
    };
    let mut attributes = vec![
        default,
        Value::Frame(frame.clone()),
        Value::Sym(i.q(":width")),
        Value::Sym(i.q(width)),
        Value::Sym(i.q(":weight")),
        Value::Sym(i.q(weight)),
        Value::Sym(i.q(":slant")),
        Value::Sym(i.q(slant)),
        Value::Sym(i.q(":family")),
        family,
        Value::Sym(i.q(":font")),
        opened_face,
    ];
    if let Some(height) = height {
        attributes.push(Value::Sym(i.q(":height")));
        attributes.push(Value::Int(i128::from(height)));
    }
    if native_font.is_some() {
        attributes.extend([Value::Sym(i.q(":foundry")), Value::string("nil")]);
    }
    crate::editor::set_face_attributes(i, attributes.into(), false)?;

    let font_parameter = Value::Sym(i.q("font"));
    let requested_font_parameter = Value::Sym(i.q("font-parameter"));
    let font_size_request_parameter = Value::Sym(i.q("remacs--frame-font-size-request"));
    let font_keep_size_parameter = Value::Sym(i.q("remacs--frame-font-keep-size"));
    if native && named.is_none() {
        crate::editor::fontsets::clear_frame_fontset(i, frame);
        if let (Some(inherited_size), Some(info)) = (inherited_fontset_size, &native_font) {
            crate::editor::fontsets::select_automatic_for_frame(i, frame, &info.opened_name, inherited_size);
        }
    }
    let mut params = frame.borrow().params.clone();
    let request_id = crate::lisp::eval::plist_get_v(&params, &font_size_request_parameter)
        .int()
        .unwrap_or(0)
        .saturating_add(1);
    params = crate::lisp::eval::plist_put_front(&params, &font_parameter, stored_name);
    if native && native_font.is_some() {
        // The face supplies the font. Explicit frame parameter callers
        // restore the original request after installing the face.
        params = crate::lisp::eval::plist_put_front(&params, &requested_font_parameter, Value::Nil);
    }
    params = crate::lisp::eval::plist_put_front(
        &params,
        &font_size_request_parameter,
        Value::Int(request_id),
    );
    params = crate::lisp::eval::plist_put_front(
        &params,
        &font_keep_size_parameter,
        Value::from_bool(keep_size),
    );
    frame.borrow_mut().params = params;
    if let Some(cell_size) = font_cell_size {
        crate::editor::ns_frame::change_font_metrics(i, frame, cell_size, keep_size);
    }
    Ok(Value::Nil)
}

/// `destroy-fringe-bitmap' — the name must be a symbol.
pub(super) fn f_destroy_fringe_bitmap(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Sym(_) => Ok(Value::Nil),
        other => Err(i.wrong_type_mut("symbolp", other)),
    }
}

/// `set-fringe-bitmap-face' — symbolp name, then GNU fails because
/// no fringe bitmaps are defined.
pub(super) fn f_set_fringe_bitmap_face(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Sym(_) => Err(i.error("Undefined fringe bitmap")),
        other => Err(i.wrong_type_mut("symbolp", other)),
    }
}

/// `internal-set-alternative-font-family-alist' — each element's car
/// must be a string (GNU stores family-name → alternative list).
pub(super) fn f_set_alt_font_family_alist(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU CHECK_LIST first — non-nil non-cons signals listp.
    if !matches!(a[0], Value::Nil | Value::Cons(_)) {
        return Err(i.wrong_type_mut("listp", &a[0]));
    }
    let mut cur = a[0].clone();
    while let Value::Cons(c) = cur {
        let (elt, rest) = (c.borrow().car.clone(), c.borrow().cdr.clone());
        let car = match &elt {
            Value::Cons(e) => e.borrow().car.clone(),
            other => other.clone(),
        };
        if !matches!(car, Value::Str(_)) {
            return Err(i.wrong_type_mut("stringp", &car));
        }
        cur = rest;
    }
    Ok(Value::Nil)
}

/// `internal-set-alternative-font-registry-alist' — each element's
/// car is char-or-string-p.
pub(super) fn f_set_alt_font_registry_alist(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !matches!(a[0], Value::Nil | Value::Cons(_)) {
        return Err(i.wrong_type_mut("listp", &a[0]));
    }
    let mut cur = a[0].clone();
    while let Value::Cons(c) = cur {
        let (elt, rest) = (c.borrow().car.clone(), c.borrow().cdr.clone());
        let car = match &elt {
            Value::Cons(e) => e.borrow().car.clone(),
            other => other.clone(),
        };
        if !matches!(car, Value::Str(_) | Value::Int(_)) {
            return Err(i.wrong_type_mut("char-or-string-p", &car));
        }
        cur = rest;
    }
    Ok(Value::Nil)
}

/// `internal-set-lisp-face-attribute-from-resource' — GNU xfaces.c
/// arg order: CHECK_SYMBOL(FACE), CHECK_SYMBOL(ATTR), CHECK_STRING(VALUE),
/// then the resource value is decoded per ATTR name (unknown attrs pass
/// straight through to `internal-set-lisp-face-attribute', which is
/// where "Invalid face attribute name" comes from).
pub(super) fn f_set_lisp_face_attr_resource(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    const ATTRS: &[&str] = &[
        ":family",
        ":foundry",
        ":width",
        ":height",
        ":weight",
        ":slant",
        ":underline",
        ":inverse-video",
        ":foreground",
        ":background",
        ":stipple",
        ":overline",
        ":strike-through",
        ":box",
        ":font",
        ":inherit",
        ":fontset",
        ":distant-foreground",
        ":extend",
        ":bold",
        ":italic",
    ];
    if i.sym_id(&a[0]).is_none() {
        return Err(i.wrong_type_mut("symbolp", &a[0]));
    }
    // GNU CHECK_SYMBOLs ATTR, then CHECK_STRINGs VALUE — both before
    // the attribute-name test inside internal-set-lisp-face-attribute.
    if i.sym_id(&a[1]).is_none() {
        return Err(i.wrong_type_mut("symbolp", &a[1]));
    }
    let _v = want_string(i, &a[2])?;
    let attr_id = i.sym_id(&a[1]).unwrap();
    if !ATTRS.contains(&i.symbol_name(attr_id).as_str()) {
        // GNU signals (error "Invalid face attribute name" ATTR) —
        // structured signal data, not a message-formatted string.
        return Err(i.signal_data(
            sym::ERROR,
            vec![Value::string("Invalid face attribute name"), a[1].clone()],
        ));
    }
    Ok(a[0].clone())
}

/// `(tty-color-desc COLOR FRAME)' — the prelude Lisp entry; returns
/// (NAME INDEX R G B) or nil.  `frame' is the already-validated frame
/// arg (nil = selected), forwarded verbatim like GNU's C callers do.
pub(crate) fn tty_color_desc(i: &mut Interp, color: &Value, frame: &Value) -> Result<Value, Flow> {
    let f = Value::Sym(i.q("tty-color-desc"));
    i.apply(&f, vec![color.clone(), frame.clone()])
}

/// GNU xfaces.c `face_color_supported_p' on a tty frame:
/// `tty_defined_color' — "" succeeds vacuously, the unspecified-fg/-bg
/// names map to the terminal defaults, everything else needs a
/// fixnum INDEX from `tty-color-desc'.
pub(super) fn tty_color_supported(
    i: &mut Interp,
    color: &str,
    frame: &Value,
) -> Result<bool, Flow> {
    // GNU tty_defined_color checks `*color_name' — the C string's
    // first byte, so a Lisp "\0xxx" reads as empty: the default
    // black pixel is installed and status comes back true.
    if color.is_empty()
        || color.starts_with('\0')
        || color == "unspecified-fg"
        || color == "unspecified-bg"
    {
        return Ok(true);
    }
    let desc = tty_color_desc(i, &Value::string(color), frame)?;
    let idx = match crate::lisp::builtins::listfn::nthcdr_of(&desc, 1) {
        Value::Cons(c) => c.borrow().car.clone(),
        _ => Value::Nil,
    };
    Ok(matches!(idx, Value::Int(_)))
}

/// `color-supported-p' — GNU xfaces.c: CHECK_STRING (COLOR), then
/// decode_any_frame (FRAME), then the display-specific lookup.
pub(super) fn f_color_defined_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let s = match &a[0] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", other)),
    };
    let frame_v = arg(&a, 1);
    let frame = crate::editor::frame_any(i, &frame_v)?;
    if crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::from_bool(
            parse_graphical_color_16(i, &a[0], &Value::Frame(frame)).is_some(),
        ));
    }
    Ok(Value::from_bool(tty_color_supported(
        i,
        &(s).to_unicode_lossy(),
        &frame_v,
    )?))
}

/// `color-gray-p' — GNU xfaces.c `face_color_gray_p': CHECK_STRING,
/// decode_any_frame, then the defined-color's RGB distance from the
/// gray diagonal (any near-black color counts too).
pub(super) fn f_color_gray_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let s = match &a[0] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", other)),
    };
    let frame_v = arg(&a, 1);
    let frame = crate::editor::frame_any(i, &frame_v)?;
    let rgb = if crate::editor::frame_is_graphical(i, &frame) {
        parse_graphical_color_16(i, &a[0], &Value::Frame(frame))
            .map(|(r, g, b)| (i128::from(r), i128::from(g), i128::from(b)))
    } else if s.is_empty() || s.starts_with('\0') {
        // GNU tty_defined_color reads `*color_name' — a leading NUL
        // truncates the C view, so "\0xxx" lands on the {0,0,0}
        // default like "" does.
        Some((0, 0, 0))
    } else {
        let desc = tty_color_desc(i, &a[0], &frame_v)?;
        desc_rgb3(&desc)
    };
    let ok = match rgb {
        Some((r, g, b)) => {
            (r < 5000 && g < 5000 && b < 5000)
                || ((r - g).abs() < std::cmp::max(r, g) / 20
                    && (g - b).abs() < std::cmp::max(g, b) / 20
                    && (b - r).abs() < std::cmp::max(b, r) / 20)
        }
        None => false,
    };
    Ok(Value::from_bool(ok))
}

/// Parse a color to 16-bit (0-65535) RGB like GNU: "#rgb"/"#rrggbb"
/// strings, the 8 standard color names, or a (R G B) list.
pub(super) fn color_hex_value(text: &crate::lisp::text::EmacsStr) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    text.chars().try_fold(0i64, |value, character| {
        if !character.is_ascii_hexdigit() {
            return None;
        }
        value
            .checked_mul(16)?
            .checked_add(character.to_digit(16)? as i64)
    })
}

fn parse_rgb_spec_16(text: &crate::lisp::text::EmacsStr) -> Option<(i64, i64, i64)> {
    let parse_hex_component = |component: &crate::lisp::text::EmacsStr| {
        let digits = component.len();
        if !(1..=4).contains(&digits) {
            return None;
        }
        let value = color_hex_value(component)?;
        let maximum = (1i64 << (digits * 4)) - 1;
        Some(value * 65_535 / maximum)
    };
    let (red, green, blue) = if let Some(hex) = text.strip_prefix('#') {
        if ![3, 6, 9, 12].contains(&hex.len()) {
            return None;
        }
        let digits = hex.len() / 3;
        (
            parse_hex_component(&hex[0..digits])?,
            parse_hex_component(&hex[digits..2 * digits])?,
            parse_hex_component(&hex[2 * digits..3 * digits])?,
        )
    } else if let Some((rgb, intensity)) = text.strip_prefix("rgb:").map(|rgb| (rgb, false))
        .or_else(|| text.strip_prefix("rgbi:").map(|rgb| (rgb, true)))
    {
        let parse_component = |component: &crate::lisp::text::EmacsStr| {
            if intensity {
                let value = component.to_unicode_lossy().parse::<f64>().ok()?;
                (0.0..=1.0).contains(&value)
                    .then(|| (value * 65_535.0).round_ties_even() as i64)
            } else {
                parse_hex_component(component)
            }
        };
        let mut components = rgb.split('/');
        let red = parse_component(components.next()?)?;
        let green = parse_component(components.next()?)?;
        let blue = parse_component(components.next()?)?;
        if components.next().is_some() {
            return None;
        }
        (red, green, blue)
    } else {
        return None;
    };
    Some((red, green, blue))
}

pub(crate) fn parse_color_16(v: &Value) -> Option<(i64, i64, i64)> {
    if let Value::Str(s) = v {
        let t = s.borrow().clone();
        if let Some(rgb) = parse_rgb_spec_16(&t) {
            return Some(rgb);
        }
        // Standard color names (tty-color-standard-values).
        // tty-defined colors: like tty_defined_color, a leading NUL
        // truncates the C view of the name to "" — the default
        // black is returned, never "Invalid color".
        if t.starts_with('\0') {
            return Some((0, 0, 0));
        }
        let rgb = match () {
            _ if t == "black" => (0, 0, 0),
            _ if t == "red" => (65535, 0, 0),
            _ if t == "green" => (0, 65535, 0),
            _ if t == "yellow" => (65535, 65535, 0),
            _ if t == "blue" => (0, 0, 65535),
            _ if t == "magenta" => (65535, 0, 65535),
            _ if t == "cyan" => (0, 65535, 65535),
            _ if t == "white" => (65535, 65535, 65535),
            _ => return None,
        };
        return Some(rgb);
    }
    if let Value::Cons(_) = v {
        let items = v.list_to_vec().ok()?;
        if items.len() == 3 {
            let mut out = [0i64; 3];
            for (k, item) in items.iter().enumerate() {
                out[k] = match item {
                    Value::Int(n) => (*n).clamp(0, 65535) as i64,
                    _ => return None,
                };
            }
            return Some((out[0], out[1], out[2]));
        }
    }
    None
}

pub(crate) fn parse_graphical_color_16(
    i: &mut Interp, color: &Value, display: &Value,
) -> Option<(i64, i64, i64)> {
    parse_color_16_with_name_alist(i, color).or_else(|| {
        let Value::Str(name) = color else { return None };
        let frame = super::decode_display(i, display).ok()?;
        if crate::editor::frame_is_nextstep(i, &frame) {
            let appearance = crate::lisp::builtins::nsgui::ns_color_appearance_for_frame(i, &frame);
            crate::lisp::builtins::nsgui::ns_catalog_color_rgb(
                &name.borrow().to_unicode_lossy(), appearance,
            )
        } else {
            None
        }
    })
}

/// Resolve a color through the parsed specification and the GUI color-name
/// table used by the renderer.
pub(crate) fn parse_color_16_with_name_alist(
    i: &Interp,
    value: &Value,
) -> Option<(i64, i64, i64)> {
    if let Some(rgb) = parse_color_16(value) {
        return Some(rgb);
    }
    let Value::Str(name) = value else {
        return None;
    };
    let name = name.borrow().to_lowercase().replace(' ', "");
    let symbol = i.q_soft("color-name-rgb-alist")?;
    let Value::Cons(entries) = i.symbol_value(symbol) else {
        return None;
    };
    let entries = Value::Cons(entries).list_to_vec().ok()?;
    let mut result = None;
    for entry in entries {
        let Value::Cons(entry) = entry else {
            continue;
        };
        let (key, value) = {
            let entry = entry.borrow();
            (entry.car.clone(), entry.cdr.clone())
        };
        let Value::Str(key) = key else {
            continue;
        };
        if key.borrow().to_lowercase().replace(' ', "") != name {
            continue;
        }
        let Ok(rgb) = value.list_to_vec() else {
            continue;
        };
        if rgb.len() < 3 {
            continue;
        }
        let component = |value: &Value| match value {
            Value::Int(component) => Some((*component).clamp(0, 65535) as i64),
            _ => None,
        };
        let Some(red) = component(&rgb[0]) else {
            continue;
        };
        let Some(green) = component(&rgb[1]) else {
            continue;
        };
        let Some(blue) = component(&rgb[2]) else {
            continue;
        };
        result = Some((red, green, blue));
    }
    result
}

fn color_distance_components(
    i: &mut Interp,
    color: &Value,
    frame: &crate::editor::FrameRef,
) -> Result<(i64, i64, i64), Flow> {
    let frame_value = Value::Frame(frame.clone());
    let rgb = match color {
        Value::Str(name) => {
            let name = name.borrow().clone();
            if crate::editor::frame_is_graphical(i, frame) {
                let standard = crate::editor::frame_is_nextstep(i, frame)
                    .then(|| crate::lisp::builtins::nsgui::ns_standard_color_rgb(&name))
                    .flatten();
                standard.or_else(|| parse_graphical_color_16(i, color, &frame_value))
            } else if name.is_empty() || name.starts_with('\0')
                || name == "unspecified-fg" || name == "unspecified-bg"
            {
                Some((0, 0, 0))
            } else {
                let description = tty_color_desc(i, color, &frame_value)?;
                desc_rgb3(&description)
                    .map(|(r, g, b)| (i64::from(r as u16), i64::from(g as u16), i64::from(b as u16)))
            }
        }
        Value::Cons(_) => {
            let fields = color.list_to_vec().unwrap_or_default();
            match fields.as_slice() {
                [Value::Int(r), Value::Int(g), Value::Int(b), ..] => {
                    Some((i64::from(*r as u16), i64::from(*g as u16), i64::from(*b as u16)))
                }
                _ => None,
            }
        }
        _ => None,
    };
    rgb.ok_or_else(|| {
        let mut data = vec![Value::string("Invalid color")];
        match color {
            Value::Nil => {}
            Value::Cons(_) => data.extend(color.list_to_vec().unwrap_or_else(|_| vec![color.clone()])),
            _ => data.push(color.clone()),
        }
        let error = i.q("error");
        i.signal_data(error, data)
    })
}

pub(super) fn f_color_distance(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live(i, &arg(&a, 2))?;
    let c1 = color_distance_components(i, &a[0], &frame)?;
    let c2 = color_distance_components(i, &a[1], &frame)?;
    let metric = arg(&a, 3);
    if metric.truthy() {
        let list = |(r, g, b): (i64, i64, i64)| {
            Value::list(vec![Value::Int(r.into()), Value::Int(g.into()), Value::Int(b.into())])
        };
        return i.apply(&metric, vec![list(c1), list(c2)]);
    }
    // Riemersma's colour metric on 16-bit components, as in GNU.
    let r = c1.0 - c2.0;
    let g = c1.1 - c2.1;
    let b = c1.2 - c2.2;
    let r_mean = (c1.0 + c2.0) >> 1;
    let d = ((((2 * 65536 + r_mean) * r * r) >> 16)
        + 4 * g * g
        + (((2 * 65536 + 65535 - r_mean) * b * b) >> 16))
        >> 16;
    Ok(Value::Int(d as i128))
}

pub(super) fn f_glyph_face(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Int(_) => Ok(Value::Nil),
        Value::Cons(c) => Ok(c.borrow().cdr.clone()),
        other => Err(i.wrong_type_mut("numberp", other)),
    }
}

/// Construct a font spec from its Lisp properties.
pub(super) fn f_font_spec(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    crate::editor::fonts::create_font_spec(i, a)
}

pub(super) fn f_set_font_selection_order(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    crate::editor::fonts::set_font_selection_order(i, &a[0])
}

pub(super) fn f_query_fontset(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    crate::editor::fontsets::query_name(i, a)
}

pub(super) fn f_define_fringe_bitmap(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU fringe.c: CHECK_SYMBOL(BITMAP) then CHECK_ARRAY(BITS,
    // Qstringp) — a string bits arg is allowed, nil is not.
    match &a[0] {
        Value::Sym(_) => {}
        other => return Err(i.wrong_type_mut("symbolp", other)),
    }
    match &a[1] {
        Value::Str(_) | Value::Vec(_) => {}
        other => return Err(i.wrong_type_mut("arrayp", other)),
    }
    Ok(a[0].clone())
}

/// Parse a numeric color specification into 16-bit channel values.
pub(super) fn f_color_values_from_color_spec(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let s = want_string(i, &a[0])?;
    Ok(parse_rgb_spec_16(&s).map_or(Value::Nil, |(red, green, blue)| {
        Value::list(vec![
            Value::Int(red as i128),
            Value::Int(green as i128),
            Value::Int(blue as i128),
        ])
    }))
}

/// `face-attributes-as-vector` — GNU maps a plist of `:attr value'
/// onto the 20-slot lface vector; anything else → all unspecified.
pub(super) fn f_face_attributes_as_vector(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    const ATTRS: [&str; 20] = [
        "face",
        "family",
        "foundry",
        "width",
        "height",
        "weight",
        "slant",
        "underline",
        "inverse-video",
        "foreground",
        "background",
        "stipple",
        "overline",
        "strike-through",
        "box",
        "font",
        "inherit",
        "fontset",
        "distant-foreground",
        "extend",
    ];
    let unspec = i.q("unspecified");
    let mut slots = vec![Value::Sym(unspec); 20];
    // Iterate plist pairs: (KEY VAL KEY VAL ...).
    let mut cur = a[0].clone();
    while let Value::Cons(c) = cur {
        let (k, rest) = {
            let b = c.borrow();
            (b.car.clone(), b.cdr.clone())
        };
        let (v, next) = match rest {
            Value::Cons(c2) => {
                let b = c2.borrow();
                (b.car.clone(), b.cdr.clone())
            }
            _ => break,
        };
        if let Value::Sym(s) = &k {
            let name = i.symbol_name(*s);
            let bare = name.strip_prefix(':').unwrap_or(&name);
            if let Some(idx) = ATTRS.iter().position(|x| *x == bare) {
                if idx > 0 {
                    slots[idx] = if idx == 7 && v.truthy() && !v.is_nil() {
                        // GNU normalizes :underline to t/nil/plist.
                        Value::t()
                    } else {
                        v
                    };
                }
            }
        }
        cur = next;
    }
    Ok(Value::vector(slots))
}

#[cfg(test)]
mod wide_color_hex_tests {
    use super::*;
    use crate::lisp::obarray::Obarray;
    use crate::lisp::text::{EmacsChar, EmacsText};

    #[test]
    fn color_name_alist_cell_survives_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let symbol = interp.q("color-name-rgb-alist");
        interp.obarray.symbol_mut(symbol).value = Value::list(vec![Value::cons(
            Value::string("qa-uninterned-color"),
            Value::list(vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
        )]);
        assert!(interp.obarray.unintern_symbol(symbol));

        assert_eq!(
            parse_color_16_with_name_alist(&interp, &Value::string("qa-uninterned-color")),
            Some((1, 2, 3))
        );
    }

    #[test]
    fn ascii_hex_is_checked_without_narrowing_character_codes() {
        assert_eq!(color_hex_value(&EmacsText::from("aF09")), Some(0xaf09));
        assert_eq!(color_hex_value(&EmacsText::from("")), None);
        for code in [0xf0080, 0xd800, 0x1a0000, 0x3fff80, 0xff11] {
            let character = EmacsChar::new(code).unwrap();
            assert_eq!(color_hex_value(&character.to_string()), None);
        }
        assert_eq!(
            color_hex_value(&EmacsText::from("ffffffffffffffffffff")),
            None
        );
    }

    #[test]
    fn font_spec_property_lookup_keeps_the_original_keyword_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let family = interp.q(":family");
        assert!(interp.obarray.unintern_symbol(family));
        let replacement = interp.intern(":family");
        assert_ne!(family, replacement);

        let spec = Value::record_with_kind(
            vec![
                Value::Nil,
                Value::list(vec![Value::Sym(family), Value::string("QA Family")]),
            ],
            crate::lisp::value::RecordKind::FontSpec,
        );
        let actual = font_property_value(&interp, &spec, FontValueKind::Spec, ":family");

        assert!(matches!(actual, Value::Str(ref text) if text.borrow().to_unicode_lossy() == "QA Family"));
    }

    #[test]
    fn font_face_attributes_keeps_the_original_output_keyword_after_unintern() {
        let mut interp = Interp::new();
        let size = interp.q(":size");
        let height = interp.q(":height");
        assert!(interp.obarray.unintern_symbol(height));
        let replacement = interp.intern(":height");
        assert_ne!(height, replacement);

        let spec = crate::editor::fonts::create_font_spec(
            &mut interp,
            vec![Value::Sym(size), Value::Int(12)].into(),
        )
        .unwrap();
        let attributes = f_font_face_attributes(&mut interp, vec![spec].into())
            .unwrap()
            .list_to_vec()
            .unwrap();

        assert!(matches!(attributes.as_slice(), [Value::Sym(key), Value::Int(120)] if *key == height));
    }
}
