//! Lisp font selection backed by the attached native display.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

mod names;
mod properties;
mod selection;
pub(super) use names::font_xlfd_name;
pub(crate) use properties::{create_font_spec, f_font_get, face_style_property};
pub(super) use properties::f_font_put;
pub(crate) use selection::{font_matches, set_font_selection_order};
pub(super) use selection::list_native_entities;

use super::{
    FrameRef, f_face_attribute, font_kind, font_spec_family, font_spec_prop, frame_any,
    frame_is_graphical, frame_is_nextstep, frame_live,
};
use crate::frontend::{
    FontAtStyle, FontGlyph, FontInfo, NativeFontFace, font_family_and_size, font_name_style,
    format_font_xlfd, xlfd_fields,
};
use crate::lisp::builtins::{arg, misc, want_fixnum, want_int_or_mark, want_string};
use crate::lisp::text::EmacsChar;
use crate::lisp::{Argv, EvalResult, Flow, Interp, Value};

const POSTSCRIPT_NAME: usize = 12;
const XLFD_NAME: usize = 13;
const OPENED_FONT_INFO: usize = 14;
// Slot 15 holds extra font properties. Entities store their opened fonts in
// the next slot, and opened fonts use that slot to record closure.
const FONT_OPEN_STATE: usize = 16;
const FACE_FONT_STYLE_ATTRIBUTES: [&str; 6] =
    [":family", ":foundry", ":height", ":weight", ":slant", ":width"];

pub(crate) type DisplayFontObjects = HashMap<(usize, String, String, bool), Weak<RefCell<Vec<Value>>>>;

pub(super) fn is_face_font_attribute(attribute: &str) -> bool {
    attribute == ":font" || FACE_FONT_STYLE_ATTRIBUTES.contains(&attribute)
}

pub(super) fn matching_native_entities(
    i: &mut Interp,
    frame: &FrameRef,
    spec: &Value,
) -> Result<Option<Vec<Value>>, Flow> {
    if !frame_is_nextstep(i, frame) {
        return Ok(None);
    }
    let family = font_spec_family(i, spec).map(|family| family.to_unicode_lossy());
    let Some(faces) = native_faces(i, family.as_deref())? else {
        return Ok(None);
    };
    let properties = [
        ":foundry",
        ":family",
        ":adstyle",
        ":registry",
        ":weight",
        ":slant",
        ":width",
    ];
    let mut entities = Vec::new();
    for face in faces {
        let entity = font_entity(i, face);
        if crate::lisp::builtins::misc::font_properties_match(i, spec, &entity, &properties) {
            entities.push(entity);
        }
    }
    Ok(Some(entities))
}

fn font_entity(i: &mut Interp, face: NativeFontFace) -> Value {
    let xlfd = Value::string(xlfd_name(&face, None, None));
    Value::record(vec![
        Value::Sym(i.q("font-entity")),
        Value::Sym(i.q("mac-ct")),
        Value::Nil,
        Value::Sym(i.intern(&face.family)),
        Value::Nil,
        Value::Sym(i.q("iso10646-1")),
        Value::Sym(i.intern(&face.weight)),
        Value::Sym(i.intern(&face.slant)),
        Value::Sym(i.intern(&face.width)),
        Value::Int(0),
        Value::Nil,
        Value::Int(if face.fixed_pitch { 100 } else { 0 }),
        Value::string(face.postscript_name),
        xlfd,
    ])
}

fn native_faces(i: &mut Interp, family: Option<&str>) -> Result<Option<Vec<NativeFontFace>>, Flow> {
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(None);
    };
    backend.font_faces(family).map_err(|error| i.error(error))
}

pub(super) fn native_xlfd(i: &Interp, font: &Value) -> Option<Value> {
    native_font_field(i, font, XLFD_NAME)
}

pub(crate) fn font_setter_name(
    i: &mut Interp,
    frame: &FrameRef,
    font: &Value,
) -> Result<Option<String>, Flow> {
    if let Value::Str(text) = font {
        return Ok(Some(text.borrow().to_unicode_lossy()));
    }
    if font_kind(i, font).as_deref() == Some("font-spec") {
        let Some(name) = matching_native_entities(i, frame, font)?
            .and_then(|faces| faces.first().and_then(|face| native_xlfd(i, face)))
            .and_then(font_string)
        else {
            return Ok(None);
        };
        return Ok(Some(match font_spec_size(i, font) {
            Some(size) => with_pixel_size(&name, size),
            None => name,
        }));
    }
    Ok(native_xlfd(i, font).and_then(font_string))
}

fn font_spec_size(i: &Interp, font: &Value) -> Option<f64> {
    match font_spec_prop(i, font, ":size") {
        Some(Value::Int(size)) if size > 0 => Some(size as f64),
        Some(Value::Float(size)) if size.is_finite() && *size > 0.0 => Some(*size),
        _ => None,
    }
}

fn native_font_field(i: &Interp, font: &Value, index: usize) -> Option<Value> {
    let Value::Record(record) = font else {
        return None;
    };
    let record = record.borrow();
    if !matches!(record.get(1), Some(Value::Sym(driver)) if i.symbol_name(*driver) == "mac-ct") {
        return None;
    }
    record.get(index).cloned()
}

pub(crate) fn f_font_info(i: &mut Interp, a: Argv) -> EvalResult {
    let kind = font_kind(i, &a[0]);
    if kind.is_none() && !matches!(&a[0], Value::Str(_)) {
        return Err(i.wrong_type_mut("stringp", &a[0]));
    }
    let frame = frame_live(i, &arg(&a, 1))?;
    if !frame_is_graphical(i, &frame) {
        return Err(i.error("Window system frame should be used"));
    }
    if kind.as_deref() == Some("font-object") {
        return Ok(match native_font_field(i, &a[0], OPENED_FONT_INFO) {
            Some(Value::Vec(info)) => Value::vector(info.borrow().clone()),
            _ => Value::Nil,
        });
    }
    let name = match &a[0] {
        Value::Str(name) => Some(name.borrow().to_unicode_lossy()),
        spec if kind.as_deref() == Some("font-spec") => matching_native_entities(i, &frame, spec)?
            .and_then(|faces| faces.first().and_then(|face| native_xlfd(i, face)))
            .and_then(font_string),
        entity => native_xlfd(i, entity).and_then(font_string),
    };
    let Some(name) = name else {
        return Ok(Value::Nil);
    };
    Ok(font_info(i, &frame, name)?.map_or(Value::Nil, info_vector))
}

pub(super) fn f_open_font(i: &mut Interp, a: Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 2))?;
    if font_kind(i, &a[0]).as_deref() != Some("font-entity") {
        return Err(i.wrong_type_mut("font-entity", &a[0]));
    }
    let requested = arg(&a, 1);
    let size = match &requested {
        Value::Nil => 0.0,
        Value::Int(size) => *size as f64,
        Value::Float(size) => size.round(),
        other => return Err(i.wrong_type_mut("numberp", &other)),
    };
    let Some(name) = native_xlfd(i, &a[0]).and_then(font_string) else {
        return Ok(Value::Nil);
    };
    if !frame_is_nextstep(i, &frame) {
        return Ok(Value::Nil);
    }
    if !(0.0..=f64::from(i32::MAX)).contains(&size) {
        let condition = i.q("args-out-of-range");
        return Err(i.signal_data(condition, vec![a[0].clone(), requested]));
    }
    let size = if size == 0.0 && !requested.is_nil() {
        120
    } else {
        size as i32
    };
    let Value::Record(record) = &a[0] else {
        return Ok(Value::Nil);
    };
    let cached = record
        .borrow()
        .get(FONT_OPEN_STATE)
        .cloned()
        .unwrap_or(Value::Nil);
    let mut opened = cached.list_to_vec().unwrap_or_default();
    opened.retain(|font| !font_is_closed(i, font));
    if let Some(font) = opened
        .iter()
        .find(|font| opened_font_pixel_size(i, font) == Some(i128::from(size)))
    {
        return Ok(font.clone());
    }
    for offset in 0..=16 {
        let Some(pixel_size) = size.checked_add(offset) else {
            break;
        };
        let name = if pixel_size == 0 {
            name.clone()
        } else {
            with_pixel_size(&name, pixel_size.into())
        };
        let Some(info) = font_info(i, &frame, name)? else {
            break;
        };
        if cell_size(&info).is_none() {
            continue;
        }
        let mut fields = record.borrow().clone();
        fields.truncate(FONT_OPEN_STATE);
        let font = opened_font_object(i, fields, info, Some(i128::from(size)));
        opened.insert(0, font.clone());
        let mut record = record.borrow_mut();
        record.resize(FONT_OPEN_STATE + 1, Value::Nil);
        record[FONT_OPEN_STATE] = Value::list(opened);
        return Ok(font);
    }
    Ok(Value::Nil)
}

pub(crate) fn f_close_font(i: &mut Interp, a: Argv) -> EvalResult {
    if !is_font_object(i, &a[0]) {
        return Err(i.wrong_type_mut("font-object", &a[0]));
    }
    frame_live(i, &arg(&a, 1))?;
    if let Value::Record(font) = &a[0] {
        let mut font = font.borrow_mut();
        font.resize(FONT_OPEN_STATE + 1, Value::Nil);
        font[FONT_OPEN_STATE] = Value::t();
    }
    i.glyph_strings.remove_font(&a[0]);
    Ok(Value::Nil)
}

fn font_is_closed(i: &Interp, font: &Value) -> bool {
    matches!(
        native_font_field(i, font, FONT_OPEN_STATE),
        Some(Value::Sym(crate::lisp::sym::T))
    )
}

pub(crate) fn display_font_object(
    i: &mut Interp,
    face: NativeFontFace,
    info: FontInfo,
    explicit_size: bool,
) -> Value {
    let Value::Record(entity) = font_entity(i, face) else {
        unreachable!("font_entity constructs a font record");
    };
    let size = explicit_size.then_some(info.size);
    opened_font_object(i, entity.borrow().clone(), info, size)
}

pub(crate) fn cached_display_font_object(
    i: &mut Interp,
    frame_id: usize,
    face: NativeFontFace,
    info: FontInfo,
    explicit_size: bool,
) -> Value {
    let key = (frame_id, face.postscript_name.clone(), info.opened_name.clone(), explicit_size);
    if let Some(record) = i.display_font_objects.get(&key).and_then(Weak::upgrade) {
        let font = Value::Record(record);
        if !font_is_closed(i, &font) {
            return font;
        }
    }
    let font = display_font_object(i, face, info, explicit_size);
    if let Value::Record(record) = &font {
        i.display_font_objects.retain(|_, object| object.strong_count() > 0);
        i.display_font_objects.insert(key, Rc::downgrade(record));
    }
    font
}

fn opened_font_object(
    i: &mut Interp,
    mut fields: Vec<Value>,
    info: FontInfo,
    size: Option<i128>,
) -> Value {
    fields[0] = Value::Sym(i.q("font-object"));
    if let Some(size) = size {
        fields[9] = Value::Int(size);
    }
    fields[XLFD_NAME] = Value::string(&info.opened_name);
    if fields.len() <= OPENED_FONT_INFO {
        fields.resize(OPENED_FONT_INFO + 1, Value::Nil);
    }
    fields[OPENED_FONT_INFO] = info_vector(info);
    Value::record(fields)
}

pub(super) fn f_query_font(i: &mut Interp, a: Argv) -> EvalResult {
    if font_kind(i, &a[0]).as_deref() != Some("font-object") {
        return Err(i.wrong_type_mut("font-object", &a[0]));
    }
    let Some(Value::Vec(info)) = native_font_field(i, &a[0], OPENED_FONT_INFO) else {
        return Ok(Value::Nil);
    };
    let info = info.borrow();
    let fields = [0, 12, 2, 7, 8, 9, 10, 11, 13];
    Ok(Value::vector(
        fields
            .iter()
            .map(|index| info.get(*index).cloned().unwrap_or(Value::Nil))
            .collect(),
    ))
}

pub(crate) fn f_font_has_char_p(i: &mut Interp, a: Argv) -> EvalResult {
    if font_kind(i, &a[0]).is_none() {
        return Err(i.wrong_type_mut("font", &a[0]));
    }
    let character = char::from_u32(character_code(i, &a[1])?);
    let _ = frame_any(i, &arg(&a, 2))?;
    let Some(character) = character else {
        return Ok(Value::Nil);
    };
    if font_is_closed(i, &a[0]) {
        return Ok(Value::Nil);
    }
    let Some(name) = native_font_field(i, &a[0], POSTSCRIPT_NAME).and_then(font_string) else {
        return Ok(Value::Nil);
    };
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(Value::Nil);
    };
    let found = backend
        .font_has_char(&name, character)
        .map_err(|error| i.error(error))?;
    Ok(Value::from_bool(found.unwrap_or(false)))
}

pub(crate) fn f_font_variation_glyphs(i: &mut Interp, a: Argv) -> EvalResult {
    if font_kind(i, &a[0]).as_deref() != Some("font-object") {
        return Err(i.wrong_type_mut("font-object", &a[0]));
    }
    let Some(character) = char::from_u32(character_code(i, &a[1])?) else {
        return Ok(Value::Nil);
    };
    if font_is_closed(i, &a[0]) {
        return Ok(Value::Nil);
    }
    let Some(name) = native_font_field(i, &a[0], POSTSCRIPT_NAME).and_then(font_string) else {
        return Ok(Value::Nil);
    };
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(Value::Nil);
    };
    let glyphs = backend
        .font_variation_glyphs(&name, character)
        .map_err(|error| i.error(error))?;
    Ok(Value::list(
        glyphs.into_iter().map(|(selector, glyph)| {
            Value::cons(Value::Int(selector.into()), Value::Int(glyph.into()))
        }).collect(),
    ))
}

pub(crate) fn f_font_get_glyphs(i: &mut Interp, a: Argv) -> EvalResult {
    if font_kind(i, &a[0]).as_deref() != Some("font-object") {
        return Err(i.wrong_type_mut("font-object", &a[0]));
    }
    let mut from = a[1].clone();
    let mut to = a[2].clone();
    let mut object = arg(&a, 3);
    if object.is_nil() {
        let start = Value::Int(want_int_or_mark(i, &from)?);
        let end = Value::Int(want_int_or_mark(i, &to)?);
        object = crate::buffer::primitives::f_buffer_substring_no_properties(
            i,
            vec![start, end].into(),
        )?;
        from = Value::Nil;
        to = Value::Nil;
    }
    let characters = glyph_characters(i, &object, &from, &to)?;
    if characters.is_empty() {
        return Ok(Value::Nil);
    }
    let Some(glyphs) = native_font_glyphs(i, &a[0], &characters)? else {
        return Ok(Value::Nil);
    };
    let values =
        characters
            .into_iter()
            .zip(glyphs)
            .enumerate()
            .map(|(index, (character, glyph))| {
                glyph.map_or(Value::Nil, |glyph| {
                    let index = Value::Int(index as i128);
                    Value::vector(vec![
                        index.clone(),
                        index,
                        Value::Int(character as i128),
                        Value::Int(glyph.code as i128),
                        Value::Int(glyph.width as i128),
                        Value::Int(glyph.left_bearing as i128),
                        Value::Int(glyph.right_bearing as i128),
                        Value::Int(glyph.ascent as i128),
                        Value::Int(glyph.descent as i128),
                        Value::Nil,
                    ])
                })
            });
    Ok(Value::vector(values.collect()))
}

pub(crate) fn is_font_object(i: &Interp, font: &Value) -> bool {
    font_kind(i, font).as_deref() == Some("font-object")
}

pub(crate) fn native_font_name_and_size(i: &Interp, font: &Value) -> Option<(String, f64)> {
    if font_is_closed(i, font) {
        return None;
    }
    let name = native_font_field(i, font, POSTSCRIPT_NAME).and_then(font_string)?;
    let size = opened_font_pixel_size(i, font)?;
    Some((name, size as f64))
}

fn opened_font_pixel_size(i: &Interp, font: &Value) -> Option<i128> {
    let Value::Vec(info) = native_font_field(i, font, OPENED_FONT_INFO)? else {
        return None;
    };
    info.borrow().get(2).and_then(Value::int)
}

pub(crate) fn opened_font_line_extents(i: &Interp, font: &Value) -> Option<(usize, usize, usize)> {
    let Value::Vec(info) = native_font_field(i, font, OPENED_FONT_INFO)? else {
        return None;
    };
    let info = info.borrow();
    let get = |index: usize| usize::try_from(info.get(index)?.int()?).ok();
    Some((get(8)?, get(9)?, get(10)?))
}

pub(crate) fn native_font_glyphs(
    i: &mut Interp,
    font: &Value,
    characters: &[u32],
) -> Result<Option<Vec<Option<FontGlyph>>>, Flow> {
    let Some((name, size)) = native_font_name_and_size(i, font) else {
        return Ok(None);
    };
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(None);
    };
    backend.font_glyphs(&name, size, characters).map_err(|error| i.error(error))
}

fn glyph_characters(
    i: &mut Interp,
    object: &Value,
    from: &Value,
    to: &Value,
) -> Result<Vec<u32>, Flow> {
    use crate::lisp::builtins::strfn::validate_subarray;
    if i.is_overlay(object) {
        return Err(i.wrong_type_mut("arrayp", object));
    }
    match object {
        Value::Str(text) => {
            let unibyte = i.is_unibyte_str(text);
            let text = text.borrow();
            let (start, end) = validate_subarray(i, object, from, to, text.len())?;
            Ok(text
                .chars()
                .skip(start)
                .take(end - start)
                .map(|character| {
                    if unibyte && let Some(byte) = character.byte8() {
                        u32::from(byte)
                    } else {
                        character.code()
                    }
                })
                .collect())
        }
        Value::Vec(values) => {
            let values = values.borrow();
            let (start, end) = validate_subarray(i, object, from, to, values.len())?;
            values[start..end]
                .iter()
                .map(|value| character_code(i, value))
                .collect()
        }
        other => Err(i.wrong_type_mut("arrayp", other)),
    }
}

fn character_code(i: &mut Interp, value: &Value) -> Result<u32, Flow> {
    match value {
        Value::Int(code) if (0..=i128::from(EmacsChar::MAX)).contains(code) => Ok(*code as u32),
        other => Err(i.wrong_type_mut("characterp", other)),
    }
}

fn font_string(value: Value) -> Option<String> {
    match value {
        Value::Str(text) => Some(text.borrow().to_unicode_lossy()),
        _ => None,
    }
}

pub(crate) fn font_info(
    i: &mut Interp,
    frame: &FrameRef,
    mut name: String,
) -> Result<Option<FontInfo>, Flow> {
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(None);
    };
    if frame_is_nextstep(i, frame)
        && font_family_and_size(&name).1.is_none()
        && let Some((_, size)) = backend
            .default_fixed_pitch_font()
            .map_err(|error| i.error(error))?
    {
        name = with_pixel_size(&name, size);
    }
    backend
        .font_info(frame.borrow().id, &name)
        .map_err(|error| i.error(error))
}

pub(super) fn install_frame_font(i: &mut Interp, frame: &FrameRef, font: &Value) -> Result<(), Flow> {
    misc::set_frame_font(
        i,
        vec![
            font.clone(),
            Value::Nil,
            Value::list(vec![Value::Frame(frame.clone())]),
            Value::t(),
        ].into(),
        None,
    )?;
    Ok(())
}

pub(super) fn apply_frame_parameter(i: &mut Interp, frame: &FrameRef, requested: &Value) -> EvalResult {
    let value = if let Some(opened) = super::fontsets::apply_frame_fontset(i, frame, requested)? {
        opened
    } else {
        let (font, fontset) = if let Value::Cons(pair) = requested {
            let pair = pair.borrow();
            match &pair.car {
                Value::Str(name) if font_kind(i, &pair.cdr).as_deref() == Some("font-object") => {
                    let name = name.borrow();
                    let fontset = super::fontsets::full_name(i, &name)
                        .ok_or_else(|| i.error_q("Unknown fontset: %s", &[&*name]))?;
                    (pair.cdr.clone(), Some(fontset))
                }
                _ => (requested.clone(), None),
            }
        } else {
            (requested.clone(), None)
        };
        let is_font_object = font_kind(i, &font).as_deref() == Some("font-object");
        let name = if let Value::Str(name) = &font {
            name.borrow().clone()
        } else if is_font_object && let Some(Value::Str(name)) = native_xlfd(i, &font) {
            name.borrow().clone()
        } else if requested.is_nil() {
            return Err(i.error("Invalid font"));
        } else {
            return Err(i.signal_data(crate::lisp::sym::ERROR, vec![
                Value::string("Invalid font"), requested.clone(),
            ]));
        };
        let Some(info) = font_info(i, frame, name.to_unicode_lossy())? else {
            return Err(i.error_q("Font `%s' is not defined", &[&name]));
        };
        let selected_fontset = fontset.or_else(|| {
            let previous = super::frame_parameter_value(i, frame, "font");
            if is_font_object && matches!(previous, Value::Str(previous)
                if previous.borrow().eq_ignore_ascii_case(&info.opened_name))
            {
                super::fontsets::selected_fontset_name(i, frame)
            } else {
                None
            }
        });
        let opened = Value::string(info.opened_name);
        install_frame_font(i, frame, &opened)?;
        if let Some(fontset) = selected_fontset {
            super::fontsets::select_for_frame(i, frame, fontset);
        } else if let Value::Str(name) = &opened {
            super::fontsets::select_automatic_for_frame(i, frame, &name.borrow().to_unicode_lossy(), false);
        }
        opened
    };
    let parameter = Value::Sym(i.q("font-parameter"));
    let mut frame = frame.borrow_mut();
    frame.params = crate::lisp::eval::plist_put_front(&frame.params, &parameter, requested.clone());
    Ok(value)
}

pub(crate) fn cell_size(info: &FontInfo) -> Option<(usize, usize)> {
    let width = usize::try_from(info.average_width).ok()?;
    let height = usize::try_from(info.height).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

pub(super) fn realize_default_face_font(i: &mut Interp, frame: &FrameRef) -> Result<(), Flow> {
    let style = crate::frontend::default_face_font_style(i, frame);
    let current = font_string(super::frame_parameter_value(i, frame, "font"));
    let (family, size) = current
        .as_deref()
        .map_or_else(|| (String::new(), None), font_family_and_size);
    let family = style.family.as_deref().unwrap_or(&family);
    if family.is_empty() {
        return Ok(());
    }
    let size = style.height.map(|height| f64::from(height) / 10.0).or(size);
    let [weight, slant, width] = face_style_names(&style);
    let name = face_font_name(family, size, [weight, slant, width]);
    let Some(info) = font_info(i, frame, name)? else {
        return Ok(());
    };
    let metrics = cell_size(&info);
    if current
        .as_deref()
        .is_none_or(|name| !name.eq_ignore_ascii_case(&info.opened_name))
    {
        store_face_opened_font(i, frame, &info.opened_name);
        let face = i.q("default");
        let object = face_font_object(i, info, true);
        super::set_frame_face_attr(i, frame, &face, ":font", object);
    }
    if let Some(metrics) = metrics {
        super::ns_frame::change_font_metrics(i, frame, metrics, false);
    }
    Ok(())
}

fn face_style_names(style: &FontAtStyle) -> [&'static str; 3] {
    let weight = match style.weight {
        Some(100) => "ultra-light",
        Some(200) => "extra-light",
        Some(300) => "light",
        Some(380) => "semi-light",
        Some(500) => "medium",
        Some(600) => "semi-bold",
        Some(700) => "bold",
        Some(800) => "extra-bold",
        Some(900) => "black",
        _ if style.bold => "bold",
        _ => "normal",
    };
    let slant = if style.italic { "italic" } else { "normal" };
    let width = match style.width {
        Some(75) => "condensed",
        Some(87) => "semi-condensed",
        Some(112) => "semi-expanded",
        Some(125) => "expanded",
        _ => "normal",
    };
    [weight, slant, width]
}

fn face_font_name(family: &str, size: Option<f64>, [weight, slant, width]: [&str; 3]) -> String {
    let name = format!("{family}:weight={weight}:slant={slant}:width={width}");
    if let Some(size) = size {
        with_pixel_size(&name, size)
    } else {
        name
    }
}

pub(super) fn prepare_default_face_font(
    i: &mut Interp,
    frame: &FrameRef,
    request: &Value,
) -> Result<FontInfo, Flow> {
    let style = crate::frontend::default_face_font_style(i, frame);
    prepare_face_font(i, frame, request, style)
}

pub(crate) fn prepare_frame_font(
    i: &mut Interp,
    frame: &FrameRef,
    request: &Value,
) -> Result<FontInfo, Flow> {
    let mut style = crate::frontend::default_face_font_style(i, frame);
    style.bold = false;
    style.italic = false;
    style.weight = None;
    style.width = None;
    prepare_face_font(i, frame, request, style)
}

pub(super) fn prepare_future_default_face_font(
    i: &mut Interp,
    frame: &FrameRef,
    request: &Value,
    defaults: &Value,
) -> Result<FontInfo, Flow> {
    let style = crate::frontend::future_default_face_font_style(i, frame, defaults);
    prepare_face_font(i, frame, request, style)
}

fn prepare_face_font(
    i: &mut Interp,
    frame: &FrameRef,
    request: &Value,
    style: FontAtStyle,
) -> Result<FontInfo, Flow> {
    let named = match request {
        Value::Str(name) => super::fontsets::ascii_font_name(i, &name.borrow()).map(Value::string),
        _ => None,
    };
    let requested = named.as_ref().unwrap_or(request);
    let font_spec = font_kind(i, requested).as_deref() == Some("font-spec");
    // New specs keep the parsed fields separately from the extra name.
    // Resolve name-only records from older runtimes as before.
    let spec_name = (font_spec && font_spec_prop(i, requested, ":family").is_none())
        .then(|| font_spec_prop(i, requested, ":name").and_then(font_string))
        .flatten();
    let name = if let Some(name) = &spec_name {
        let size = font_spec_size(i, requested);
        Some(size.map_or_else(|| name.clone(), |size| with_pixel_size(name, size)))
    } else {
        let inherited = if font_spec
            && font_spec_prop(i, requested, ":family").is_none_or(|value| value.is_nil())
        {
            let family = if let Some(family) = &style.family {
                Some(family.clone())
            } else if let Some(backend) = i.font_family_list_backend.clone() {
                backend.default_fixed_pitch_font()
                    .map_err(|error| i.error(error))?
                    .map(|(family, _)| family)
            } else {
                None
            };
            family.map(|family| font_spec_with_family(i, requested, &family))
        } else {
            None
        };
        font_setter_name(i, frame, inherited.as_ref().unwrap_or(requested))?
    };
    let Some(name) = name else {
        return Err(face_font_unavailable(i, requested));
    };
    let Some(initial) = font_info(i, frame, name.clone())? else {
        return Err(face_font_unavailable(i, requested));
    };
    if is_font_object(i, requested) {
        return Ok(initial);
    }
    let (requested_family, requested_size) = font_family_and_size(&name);
    let (family, _) = font_family_and_size(&initial.opened_name);
    let size = requested_size
        .or_else(|| style.height.map(|height| f64::from(height) / 10.0))
        .or(Some(initial.size as f64));
    let explicit = if requested_family.eq_ignore_ascii_case(&family) {
        font_name_style(&name)
    } else {
        font_name_style(&initial.opened_name)
    };
    let mut explicit = explicit.map(|entry| entry.map(str::to_owned));
    if font_spec {
        for (style, property) in explicit.iter_mut().zip([":weight", ":slant", ":width"]) {
            match font_spec_prop(i, requested, property) {
                Some(Value::Sym(symbol)) if spec_name.is_some() => {
                    *style = Some(i.symbol_name(symbol));
                }
                None | Some(Value::Nil) if spec_name.is_none() => *style = None,
                _ => {}
            }
        }
    }
    let inherited = face_style_names(&style);
    let properties =
        std::array::from_fn(|index| explicit[index].as_deref().unwrap_or(inherited[index]));
    let pattern = face_font_name(&family, size, properties);
    font_info(i, frame, pattern)?.ok_or_else(|| face_font_unavailable(i, requested))
}

fn font_spec_with_family(i: &mut Interp, font: &Value, family: &str) -> Value {
    let Value::Record(record) = font else {
        return font.clone();
    };
    let Some(properties) = record.borrow().get(1).cloned() else {
        return font.clone();
    };
    let family_key = i.q(":family");
    let properties = crate::lisp::eval::plist_put(&properties, family_key, Value::string(family));
    Value::record_with_kind(
        vec![Value::Sym(i.q("font-spec")), properties],
        crate::lisp::value::RecordKind::FontSpec,
    )
}

pub(super) fn apply_configured_default_face_font(
    i: &mut Interp,
    frame: &FrameRef,
) -> Result<bool, Flow> {
    let Some(backend) = i.font_family_list_backend.clone() else {
        return Ok(false);
    };
    let face = i.q("default");
    let font = i.q(":font");
    let Some((_, properties)) = i.face_t_table.iter().find(|(name, _)| *name == face) else {
        return Ok(false);
    };
    let request = crate::lisp::eval::plist_lookup(properties, font).filter(|request| {
        matches!(request, Value::Str(_)) || font_kind(i, request).is_some()
    });
    let configured: Vec<_> = FACE_FONT_STYLE_ATTRIBUTES
        .into_iter()
        .filter_map(|attribute| {
            let key = i.q_soft(attribute)?;
            let value = crate::lisp::eval::plist_lookup(properties, key)?;
            let specified = match &value {
                Value::Nil => false,
                Value::Sym(symbol) => !matches!(
                    i.symbol_name(*symbol).as_str(),
                    "unspecified" | ":ignore-defface" | "reset"
                ),
                _ => true,
            };
            specified.then_some((attribute, value))
        })
        .collect();
    if request.is_none() && configured.is_empty() {
        return Ok(false);
    }
    // Early init can update the defaults after the primary frame's local
    // faces have been initialized.
    let explicit_size = configured.iter().any(|(name, _)| *name == ":height");
    for (attribute, value) in configured {
        super::set_frame_face_attr(i, frame, &face, attribute, value);
    }
    if let Some(request) = request {
        let opened = prepare_default_face_font(i, frame, &request)?;
        apply_default_face_font(i, frame, opened, &request, true);
        return Ok(true);
    }

    let Some((system_family, system_size)) = backend
        .default_fixed_pitch_font()
        .map_err(|error| i.error(error))?
    else {
        return Ok(false);
    };
    let style = crate::frontend::default_face_font_style(i, frame);
    let family = style.family.as_deref().unwrap_or(&system_family);
    let size = style.height.map_or(system_size, |height| f64::from(height) / 10.0);
    let pattern = face_font_name(family, Some(size), face_style_names(&style));
    let Some(opened) = font_info(i, frame, pattern)? else {
        return Ok(false);
    };
    apply_default_face_font(i, frame, opened, &Value::Nil, explicit_size);
    Ok(true)
}

fn face_font_unavailable(i: &mut Interp, request: &Value) -> Flow {
    let requested = if let Value::Str(name) = request {
        let family = font_family_and_size(&name.borrow().to_unicode_lossy()).0;
        let symbol = Value::Sym(i.q("font-spec"));
        let properties = Value::list(vec![
            Value::Sym(i.q(":family")),
            Value::Sym(i.intern(&family)),
            Value::Sym(i.q(":name")),
            request.clone(),
            Value::Sym(i.q(":user-spec")),
            request.clone(),
        ]);
        Value::record_with_kind(
            vec![symbol, properties],
            crate::lisp::value::RecordKind::FontSpec,
        )
    } else {
        request.clone()
    };
    i.signal_data(
        crate::lisp::sym::ERROR,
        vec![Value::string("Font not available"), requested],
    )
}

pub(super) fn apply_default_face_font(
    i: &mut Interp,
    frame: &FrameRef,
    info: FontInfo,
    request: &Value,
    explicit_size: bool,
) {
    let name = info.opened_name.clone();
    let face = i.q("default");
    for (attribute, value) in resolved_face_font_attributes(i, &info) {
        super::set_frame_face_attr(i, frame, &face, attribute, value);
    }
    let metrics = cell_size(&info);
    let object = if is_font_object(i, request) {
        request.clone()
    } else {
        face_font_object(i, info, explicit_size)
    };
    super::set_frame_face_attr(i, frame, &face, ":font", object);
    store_face_opened_font(i, frame, &name);
    if let Some(metrics) = metrics {
        super::ns_frame::change_font_metrics(i, frame, metrics, false);
    }
}

fn resolved_face_font_attributes(
    i: &mut Interp,
    info: &FontInfo,
) -> [(&'static str, Value); 5] {
    let name = &info.opened_name;
    let (family, _) = font_family_and_size(&name);
    let [weight, slant, width] = font_name_style(&name);
    [
        (":family", Value::string(family)),
        (":height", Value::Int(info.size * 10)),
        (":weight", Value::Sym(i.q(weight.unwrap_or("normal")))),
        (":slant", Value::Sym(i.q(slant.unwrap_or("normal")))),
        (":width", Value::Sym(i.q(width.unwrap_or("normal")))),
    ]
}

pub(super) fn store_future_face_font(
    i: &mut Interp,
    mut defaults: Value,
    info: FontInfo,
    request: &Value,
) -> Value {
    for (attribute, value) in resolved_face_font_attributes(i, &info) {
        let key = i.q(attribute);
        defaults = crate::lisp::eval::plist_put(&defaults, key, value);
    }
    let object = if is_font_object(i, request) {
        request.clone()
    } else {
        face_font_object(i, info, true)
    };
    crate::lisp::eval::plist_put(&defaults, i.q(":font"), object)
}

pub(super) fn clear_future_face_font_property(
    i: &mut Interp,
    defaults: Value,
    attribute: &str,
) -> EvalResult {
    let key = i.q(":font");
    let Some(font) = crate::lisp::eval::plist_lookup(&defaults, key) else {
        return Ok(defaults);
    };
    if font_kind(i, &font).is_none() {
        return Ok(defaults);
    }
    let clears = |property| {
        property == attribute
            || match attribute {
                ":family" | ":foundry" => {
                    matches!(property, ":adstyle" | ":registry" | ":size" | ":dpi" | ":spacing" | ":avgwidth")
                        || (attribute == ":family" && matches!(property, ":foundry" | ":width"))
                }
                ":height" => matches!(property, ":size" | ":dpi" | ":spacing" | ":avgwidth"),
                ":width" => property == ":avgwidth",
                _ => false,
            }
    };
    let mut properties = Vec::new();
    for property in [
        ":type", ":family", ":foundry", ":adstyle", ":registry", ":weight", ":slant",
        ":width", ":size", ":dpi", ":spacing", ":avgwidth", ":lang", ":script", ":otf", ":user-spec",
    ] {
        if clears(property) {
            continue;
        }
        let symbol = Value::Sym(i.q(property));
        let value = super::f_font_get(i, vec![font.clone(), symbol.clone()].into())?;
        if !value.is_nil() {
            properties.extend([symbol, value]);
        }
    }
    let spec = Value::record_with_kind(
        vec![Value::Sym(i.q("font-spec")), Value::list(properties)],
        crate::lisp::value::RecordKind::FontSpec,
    );
    Ok(crate::lisp::eval::plist_put(&defaults, key, spec))
}

pub(crate) fn face_font_object(i: &mut Interp, info: FontInfo, explicit_size: bool) -> Value {
    let (family, _) = font_family_and_size(&info.opened_name);
    let [weight, slant, width] = font_name_style(&info.opened_name);
    let native = NativeFontFace {
        family,
        postscript_name: info.full_name.clone(),
        weight: weight.unwrap_or("normal").to_owned(),
        slant: slant.unwrap_or("normal").to_owned(),
        width: width.unwrap_or("normal").to_owned(),
        fixed_pitch: xlfd_fields(&info.opened_name).is_some_and(|fields| fields[10] == "m"),
    };
    display_font_object(i, native, info, explicit_size)
}

fn store_face_opened_font(i: &mut Interp, frame: &FrameRef, name: &str) {
    let font = Value::Sym(i.q("font"));
    let request = Value::Sym(i.q("font-parameter"));
    let mut params =
        crate::lisp::eval::plist_put_front(&frame.borrow().params, &font, Value::string(name));
    params = crate::lisp::eval::plist_put_front(&params, &request, Value::Nil);
    frame.borrow_mut().params = params;
    if !super::fontsets::selected_fontset_matches(i, frame, name) {
        super::fontsets::select_automatic_for_frame(i, frame, name, false);
    }
}

fn with_pixel_size(name: &str, size: f64) -> String {
    let size = size.to_string();
    if let Some(mut fields) = xlfd_fields(name) {
        fields[6] = &size;
        fields[7] = "*";
        format!("-{}", fields.join("-"))
    } else if name.contains(':') {
        format!("{name}:pixelsize={size}")
    } else {
        format!("{name}-{size}")
    }
}

fn info_vector(info: FontInfo) -> Value {
    Value::vector(vec![
        Value::string(info.opened_name),
        Value::string(info.full_name),
        Value::Int(info.size),
        Value::Int(info.height),
        Value::Int(info.baseline_offset),
        Value::Int(info.relative_compose),
        Value::Int(info.default_ascent),
        Value::Int(info.max_width),
        Value::Int(info.ascent),
        Value::Int(info.descent),
        Value::Int(info.space_width),
        Value::Int(info.average_width),
        info.filename.map(Value::string).unwrap_or(Value::Nil),
        Value::Nil,
    ])
}

pub(crate) fn f_x_family_fonts(i: &mut Interp, a: Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 1))?;
    let family = arg(&a, 0);
    let pattern = if family.is_nil() {
        None
    } else {
        Some(want_string(i, &family)?.to_unicode_lossy())
    };
    if !frame_is_nextstep(i, &frame) {
        return Ok(Value::Nil);
    }
    let faces = native_faces(i, pattern.as_deref())?.unwrap_or_default();
    let mut result = Vec::new();
    for face in faces {
        result.push(Value::vector(vec![
            Value::Sym(i.intern(&face.family)),
            Value::Sym(i.intern(&face.width)),
            Value::Int(0),
            Value::Sym(i.intern(&face.weight)),
            Value::Sym(i.intern(&face.slant)),
            Value::from_bool(face.fixed_pitch),
            Value::string(xlfd_name(&face, None, None)),
            Value::Sym(i.q("iso10646-1")),
        ]));
    }
    Ok(Value::list(result))
}

pub(super) fn f_x_list_fonts(i: &mut Interp, a: Argv) -> EvalResult {
    if i.ns_terminal.is_none() || i.font_family_list_backend.is_none() {
        return Err(i.error("Window system is not in use or not initialized"));
    }
    let pattern = want_string(i, &a[0])?.to_unicode_lossy();
    let maximum = arg(&a, 3);
    let maximum = match maximum {
        Value::Nil => usize::MAX,
        Value::Int(limit) if (0..=((1i128 << 61) - 1)).contains(&limit) => limit as usize,
        value => return Err(i.wrong_type_mut("wholenump", &value)),
    };
    let width = arg(&a, 4);
    if !width.is_nil() {
        want_fixnum(i, &width)?;
    }
    let frame = frame_live(i, &arg(&a, 2))?;
    let xlfd = xlfd_fields(&pattern);
    if xlfd.is_none()
        && pattern != "*"
        && (pattern.starts_with('-') || pattern.contains(['*', '?']))
    {
        return Err(i.signal_data(
            crate::lisp::obarray::sym::ERROR,
            vec![Value::string("Invalid font name"), a[0].clone()],
        ));
    }
    let (family, size) = font_family_and_size(&pattern);
    let face = arg(&a, 1);
    let face_size = if !face.is_nil() && frame_is_nextstep(i, &frame) {
        let attribute = Value::Sym(i.q(":height"));
        let args = vec![face, attribute.clone(), Value::Frame(frame.clone())];
        let height = match f_face_attribute(i, args.into()) {
            Ok(height) => height,
            Err(Flow::Signal(_)) => {
                let default = Value::Sym(i.q("default"));
                f_face_attribute(i, vec![default, attribute, Value::Frame(frame)].into())?
            }
            Err(flow) => return Err(flow),
        };
        height
            .int()
            .map(|height| ((height as f64 / 10.0).round()) as i64)
    } else {
        None
    };
    let (pixels, points) = if let Some(size) = face_size {
        (Some(size), None)
    } else if let Some(fields) = xlfd {
        (fields[6].parse().ok(), fields[7].parse().ok())
    } else if pattern.contains(":pixelsize=") {
        (size.map(|size| size.round() as i64), None)
    } else {
        (None, size.map(|size| (size * 10.0).round() as i64))
    };
    let exact_family = (xlfd.is_some() && !family.contains(['*', '?'])).then_some(family.as_str());
    let faces = native_faces(i, exact_family)?.unwrap_or_default();
    let style = font_name_style(&pattern);
    let matches = faces.into_iter().filter_map(|face| {
        let name = xlfd_name(&face, pixels, points);
        let matches = if let Some(pattern) = xlfd {
            let fields = xlfd_fields(&name)?;
            pattern
                .iter()
                .zip(fields)
                .enumerate()
                .all(|(index, (pattern, field))| {
                    (face_size.is_some() && matches!(index, 6 | 7))
                        || wildcard_matches(pattern, field)
                })
        } else {
            let family_matches = pattern == "*"
                || family.eq_ignore_ascii_case(&face.family)
                || family.eq_ignore_ascii_case(&face.postscript_name);
            family_matches
                && style
                    .into_iter()
                    .zip([&face.weight, &face.slant, &face.width])
                    .all(|(wanted, actual)| {
                        wanted.is_none_or(|wanted| wanted.eq_ignore_ascii_case(actual))
                    })
        };
        matches.then(|| Value::string(name))
    });
    Ok(Value::list(matches.take(maximum).collect()))
}

fn xlfd_name(face: &NativeFontFace, pixels: Option<i64>, points: Option<i64>) -> String {
    format_font_xlfd(
        &face.family,
        [&face.weight, &face.slant, &face.width],
        pixels,
        points,
        face.fixed_pitch,
    )
}

pub(super) fn wildcard_matches(pattern: &str, name: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return pattern.eq_ignore_ascii_case(name);
    }
    let name = name.to_lowercase().chars().collect::<Vec<_>>();
    let mut matches = vec![false; name.len() + 1];
    matches[0] = true;
    for character in pattern.to_lowercase().chars() {
        if character == '*' {
            for index in 1..matches.len() {
                matches[index] |= matches[index - 1];
            }
        } else {
            for index in (1..matches.len()).rev() {
                matches[index] =
                    matches[index - 1] && (character == '?' || character == name[index - 1]);
            }
            matches[0] = false;
        }
    }
    matches[name.len()]
}
