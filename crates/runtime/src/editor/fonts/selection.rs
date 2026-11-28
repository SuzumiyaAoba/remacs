//! AppKit font listing, preference sorting, and entity reuse.

use super::super::{FrameRef, font_spec_prop, frame_is_nextstep};
use super::{matching_native_entities, properties::style_number};
use crate::lisp::builtins::{eq_values, equal_values, misc};
use crate::lisp::text::EmacsChar;
use crate::lisp::{EvalResult, Flow, Interp, Value};

const SELECTION_ORDER: &str = "remacs--font-selection-order";
const DEFAULT_ORDER: [&str; 4] = [":width", ":height", ":weight", ":slant"];
const FILTERED_PROPERTIES: [&str; 6] =
    [":weight", ":slant", ":width", ":size", ":dpi", ":avgwidth"];

pub(crate) fn set_font_selection_order(i: &mut Interp, order: &Value) -> EvalResult {
    if !order.is_nil() && !matches!(order, Value::Cons(_)) {
        return Err(i.wrong_type_mut("listp", order));
    }
    let fields = order.list_to_vec().unwrap_or_default();
    if fields.len() != DEFAULT_ORDER.len()
        || !fields.iter().all(|field| {
            i.sym_id(field).is_some_and(|symbol| {
                DEFAULT_ORDER
                    .iter()
                    .any(|name| i.q_soft(name) == Some(symbol))
            })
        })
    {
        let error = i.q("error");
        return Err(i.signal_data(
            error,
            vec![Value::string("Invalid font sort order"), order.clone()],
        ));
    }
    let key = i.q(SELECTION_ORDER);
    i.store_internal_value(key, Value::list(fields));
    Ok(Value::Nil)
}

pub(in crate::editor) fn list_native_entities(
    i: &mut Interp,
    frame: &FrameRef,
    spec: &Value,
    prefer: &Value,
) -> Result<Option<Vec<Value>>, Flow> {
    if !frame_is_nextstep(i, frame) || i.font_family_list_backend.is_none() {
        return Ok(None);
    }
    let catalog = catalog_spec(i, spec);
    let index = catalog_index(i, frame, catalog)?;
    let mut entities = i.native_font_entity_cache[index].1.clone();
    let needs_filter = FILTERED_PROPERTIES
        .iter()
        .any(|property| font_spec_prop(i, spec, property).is_some_and(|value| value.truthy()));
    if needs_filter {
        entities.retain(|entity| includes_entity(i, spec, entity));
    }
    if !prefer.is_nil() && entities.len() > 1 {
        let order = preference_order(i);
        entities.sort_by_key(|entity| preference_score(i, prefer, entity, order));
        // The driver vector is shared for unfiltered queries. Filtering
        // creates a separate result and leaves the catalog order intact.
        if !needs_filter {
            i.native_font_entity_cache[index].1 = entities.clone();
        }
    }
    Ok(Some(entities))
}

fn catalog_spec(i: &mut Interp, spec: &Value) -> Value {
    let properties = match spec {
        Value::Record(record) => record.borrow().get(1).cloned().unwrap_or(Value::Nil),
        _ => Value::Nil,
    };
    let entries = properties.list_to_vec().unwrap_or_default();
    let mut fields = Vec::new();
    for pair in entries.chunks_exact(2) {
        let name = i.sym_id(&pair[0]).map(|id| i.symbol_name(id));
        if name
            .as_deref()
            .is_some_and(|name| FILTERED_PROPERTIES.contains(&name))
        {
            continue;
        }
        fields.push((name, pair[0].clone(), pair[1].clone()));
    }
    fields.sort_by(|left, right| left.0.cmp(&right.0));
    Value::record_with_kind(
        vec![
            Value::Sym(i.q("font-spec")),
            Value::list(
                fields
                    .into_iter()
                    .flat_map(|(_, key, value)| [key, value])
                    .collect(),
            ),
        ],
        crate::lisp::value::RecordKind::FontSpec,
    )
}

fn catalog_index(i: &mut Interp, frame: &FrameRef, spec: Value) -> Result<usize, Flow> {
    for (index, (key, _)) in i.native_font_entity_cache.iter().enumerate() {
        if equal_values(i, key, &spec)? {
            return Ok(index);
        }
    }
    let mut entities = matching_native_entities(i, frame, &spec)?.unwrap_or_default();
    if font_spec_prop(i, &spec, ":spacing").is_some_and(|value| value.truthy()) {
        entities.retain(|entity| misc::font_properties_match(i, &spec, entity, &[":spacing"]));
    }
    let index = i.native_font_entity_cache.len();
    i.native_font_entity_cache.push((spec, entities));
    Ok(index)
}

fn preferred_pixels(i: &Interp, spec: &Value) -> Option<i128> {
    match font_spec_prop(i, spec, ":size")? {
        Value::Int(size) => Some(size),
        Value::Float(points) => {
            let dpi = match font_spec_prop(i, spec, ":dpi") {
                Some(Value::Int(dpi)) if dpi > 0 => dpi as f64,
                _ => 72.0,
            };
            Some((*points * dpi / 72.27).round() as i128)
        }
        _ => None,
    }
}

fn includes_entity(i: &Interp, spec: &Value, entity: &Value) -> bool {
    if !misc::font_properties_match(i, spec, entity, &[":weight", ":slant", ":width"]) {
        return false;
    }
    let size = misc::font_object_property(i, entity, ":size")
        .int()
        .unwrap_or(0);
    if size > 0
        && let Some(pixels) = preferred_pixels(i, spec).filter(|size| *size > 0)
        && size.abs_diff(pixels) > 1
    {
        return false;
    }
    [":dpi", ":avgwidth"].into_iter().all(|property| {
        let actual = misc::font_object_property(i, entity, property)
            .int()
            .unwrap_or(0);
        actual == 0
            || font_spec_prop(i, spec, property)
                .and_then(|wanted| wanted.int())
                .is_none_or(|wanted| wanted == actual)
    })
}

fn preference_order(i: &Interp) -> [usize; 4] {
    let order = i
        .q_soft(SELECTION_ORDER)
        .and_then(|key| i.symbol_value(key).list_to_vec().ok());
    let Some(order) = order else {
        return [0, 1, 2, 3];
    };
    std::array::from_fn(|index| {
        order
            .get(index)
            .and_then(|field| i.sym_id(field))
            .and_then(|field| {
                DEFAULT_ORDER
                    .iter()
                    .position(|name| i.q_soft(name) == Some(field))
            })
            .unwrap_or(index)
    })
}

fn preference_score(i: &Interp, prefer: &Value, entity: &Value, order: [usize; 4]) -> [u8; 4] {
    let scores = DEFAULT_ORDER.map(|property| {
        if property == ":height" {
            let entity_size = misc::font_object_property(i, entity, ":size")
                .int()
                .unwrap_or(0);
            if entity_size <= 0 {
                return 0;
            }
            let Some(size) = preferred_pixels(i, prefer) else {
                return 0;
            };
            if size.saturating_mul(2) < entity_size || entity_size.saturating_mul(2) < size {
                return u8::MAX;
            }
            let mismatch = [":dpi", ":avgwidth"].into_iter().any(|property| {
                let actual = misc::font_object_property(i, entity, property).int();
                font_spec_prop(i, prefer, property)
                    .and_then(|value| value.int())
                    .is_some_and(|preferred| Some(preferred) != actual)
            });
            return size
                .abs_diff(entity_size)
                .saturating_mul(2)
                .saturating_add(u128::from(mismatch))
                .min(127) as u8;
        }
        let wanted =
            font_spec_prop(i, prefer, property).and_then(|value| style_number(i, property, &value));
        let actual = style_number(
            i,
            property,
            &misc::font_object_property(i, entity, property),
        );
        match (wanted, actual) {
            (Some(wanted), Some(actual)) => wanted.abs_diff(actual).min(127) as u8,
            _ => 0,
        }
    });
    if scores.contains(&u8::MAX) {
        [u8::MAX; 4]
    } else {
        order.map(|index| scores[index])
    }
}

pub(crate) fn font_matches(i: &mut Interp, spec: &Value, font: &Value) -> Result<bool, Flow> {
    for property in [":foundry", ":family", ":adstyle", ":registry"] {
        let Some(wanted) = font_spec_prop(i, spec, property).filter(Value::truthy) else {
            continue;
        };
        let actual = misc::font_object_property(i, font, property);
        if actual.truthy() && !same_font_name(i, &wanted, &actual) {
            return Ok(false);
        }
    }
    let actual_size = misc::font_object_property(i, font, ":size")
        .int()
        .unwrap_or(0);
    if actual_size > 0
        && matches!(font_spec_prop(i, spec, ":size"), Some(Value::Float(_)))
        && misc::font_object_property(i, font, ":dpi")
            .int()
            .is_none_or(|dpi| dpi <= 0)
    {
        // AppKit fonts report a pixel size without a font DPI. The point
        // specification cannot be matched to that pixel-sized object.
        return Ok(false);
    }
    if preference_score(i, spec, font, [0, 1, 2, 3]) != [0; 4] {
        return Ok(false);
    }
    if let Some(language) = font_spec_prop(i, spec, ":lang") {
        let key = Value::Sym(i.q(":lang"));
        let actual = super::f_font_get(i, vec![font.clone(), key].into())?;
        let supported = match actual {
            Value::Nil => false,
            Value::Cons(languages) => {
                languages.borrow().cdr.list_to_vec().is_ok_and(|languages| {
                    languages.iter().any(|value| eq_values(value, &language))
                })
            }
            value => eq_values(&value, &language),
        };
        if !supported {
            return Ok(false);
        }
    }
    if font_spec_prop(i, spec, ":otf").is_some() {
        return Ok(false);
    }
    if let Some(script) = font_spec_prop(i, spec, ":script") {
        return font_matches_script(i, font, &script);
    }
    Ok(true)
}

fn same_font_name(i: &Interp, left: &Value, right: &Value) -> bool {
    // Font specs from older runtimes can still contain string-valued names.
    eq_values(left, right)
        || match (left, right) {
            (Value::Str(left), Value::Str(right)) => *left.borrow() == *right.borrow(),
            (Value::Str(text), Value::Sym(symbol)) | (Value::Sym(symbol), Value::Str(text)) => {
                text.borrow().to_unicode_lossy() == i.symbol_name(*symbol)
            }
            _ => false,
        }
}

fn font_matches_script(i: &mut Interp, font: &Value, script: &Value) -> Result<bool, Flow> {
    let Some(alist) = i.q_soft("script-representative-chars") else {
        return Ok(true);
    };
    let representatives = i
        .symbol_value(alist)
        .list_to_vec()
        .ok()
        .and_then(|entries| {
            entries.into_iter().find_map(|entry| {
                let Value::Cons(entry) = entry else {
                    return None;
                };
                let entry = entry.borrow();
                eq_values(&entry.car, script).then(|| entry.cdr.clone())
            })
        });
    let (require_all, representatives) = match representatives {
        Some(Value::Vec(characters)) => (false, characters.borrow().clone()),
        Some(characters @ Value::Cons(_)) => (true, characters.list_to_vec().unwrap_or_default()),
        _ => return Ok(true),
    };
    if !super::is_font_object(i, font) {
        return Ok(false);
    }
    let characters: Vec<_> = representatives
        .into_iter()
        .filter_map(|value| {
            u32::try_from(value.int()?)
                .ok()
                .filter(|code| *code <= EmacsChar::MAX)
        })
        .collect();
    if characters.is_empty() {
        return Ok(require_all);
    }
    let Some(glyphs) = super::native_font_glyphs(i, font, &characters)? else {
        return Ok(false);
    };
    Ok(if require_all {
        glyphs.len() == characters.len() && glyphs.iter().all(Option::is_some)
    } else {
        glyphs.iter().any(Option::is_some)
    })
}
