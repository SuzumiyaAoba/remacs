//! Font property access and mutation for Lisp font records.

use super::super::{font_kind, font_spec_family};
use crate::lisp::builtins::{eq_values, misc, want_fixnum};
use crate::lisp::eval::{plist_get_v, plist_lookup_v};
use crate::lisp::{Argv, EvalResult, Interp, Value};

const BASIC_PROPERTIES: &[&str] = &[
    ":type",
    ":foundry",
    ":family",
    ":adstyle",
    ":registry",
    ":weight",
    ":slant",
    ":width",
    ":size",
    ":dpi",
    ":spacing",
    ":avgwidth",
];
const SPEC_EXTRAS: &[&str] = &[":name", ":script", ":lang", ":otf"];
// The preceding slot holds native metrics for opened font objects.
const NATIVE_EXTRAS: usize = 15;

pub(crate) fn create_font_spec(i: &mut Interp, args: Argv) -> EvalResult {
    let mut properties = Value::Nil;
    for pair in args.as_slice().chunks(2) {
        let Some(symbol) = i.sym_id(&pair[0]) else {
            return Err(i.wrong_type_mut("symbolp", &pair[0]));
        };
        let Some(value) = pair.get(1) else {
            return Err(i.error(&format!("No value for key ‘{}’", i.symbol_name(symbol))));
        };
        let name = conventional_property(i, &pair[0]);
        let value = if name.as_deref() == Some(":name") {
            let Value::Str(request) = value else {
                return Err(i.wrong_type_mut("stringp", value));
            };
            super::names::parse_font_name(
                i,
                &mut properties,
                &request.borrow().to_unicode_lossy(),
            )?;
            value.clone()
        } else {
            validate_property(i, &pair[0], name.as_deref(), value)?
        };
        properties = crate::lisp::eval::plist_put(&properties, symbol, value);
    }
    Ok(Value::record_with_kind(
        vec![Value::Sym(i.q("font-spec")), properties],
        crate::lisp::value::RecordKind::FontSpec,
    ))
}

pub(crate) fn f_font_get(i: &mut Interp, args: Argv) -> EvalResult {
    let Some(kind) = font_kind(i, &args[0]) else {
        return Err(i.wrong_type_mut("font", &args[0]));
    };
    let Some(key) = i.sym_id(&args[1]) else {
        return Err(i.wrong_type_mut("symbolp", &args[1]));
    };
    let property = i.symbol_name(key);
    let conventional = i.q_soft(&property) == Some(key);
    let Value::Record(record) = &args[0] else {
        return Ok(Value::Nil);
    };
    if kind == "font-spec" {
        if conventional && property == ":family" {
            return Ok(font_spec_family(i, &args[0])
                .map_or(Value::Nil, |family| Value::Sym(i.intern(&family))));
        }
        let properties = record.borrow().get(1).cloned().unwrap_or(Value::Nil);
        return Ok(plist_get_v(&properties, &args[1]));
    }
    let extras = record
        .borrow()
        .get(NATIVE_EXTRAS)
        .cloned()
        .unwrap_or(Value::Nil);
    if let Some(extra) = plist_lookup_v(&extras, &args[1]) {
        return Ok(extra);
    }
    let value = if conventional {
        misc::font_object_property(i, &args[0], &property)
    } else {
        Value::Nil
    };
    Ok(match value {
        Value::Str(family) if property == ":family" => Value::Sym(i.intern(&family.borrow())),
        value => value,
    })
}

pub(in crate::editor) fn f_font_put(i: &mut Interp, args: Argv) -> EvalResult {
    let font = &args[0];
    let key = &args[1];
    let value = &args[2];
    let property = conventional_property(i, key);
    let basic = property
        .as_deref()
        .is_some_and(|name| BASIC_PROPERTIES.contains(&name));
    let spec_only = basic
        || property
            .as_deref()
            .is_some_and(|name| SPEC_EXTRAS.contains(&name));
    let is_spec = font.record_kind() == Some(crate::lisp::value::RecordKind::FontSpec);
    if spec_only && !is_spec {
        return Err(i.wrong_type_mut("font-spec", font));
    }
    if font_kind(i, font).is_none() {
        return Err(i.wrong_type_mut("font", font));
    }
    let Value::Record(record) = font else {
        unreachable!("font_kind recognizes only font records");
    };

    let stored = validate_property(i, key, property.as_deref(), value)?;
    let slot = if is_spec { 1 } else { NATIVE_EXTRAS };
    let properties = record.borrow().get(slot).cloned().unwrap_or(Value::Nil);
    let mut items = properties
        .list_to_vec()
        .map_err(|_| i.wrong_type_mut("plistp", &properties))?;
    let existing = items
        .chunks_exact(2)
        .position(|pair| eq_values(&pair[0], key));
    if !basic && existing.is_none() {
        check_extra_key(i, &items, key, is_spec)?;
    }
    if let Some(index) = existing {
        items[2 * index + 1] = stored;
    } else {
        items.extend([key.clone(), stored]);
    }
    // Older specs can derive their family from their constructor's name.
    // Setting the extra name property leaves that family intact.
    if is_spec && property.as_deref() == Some(":name") {
        let family_key = i.q(":family");
        if plist_lookup_v(&properties, &Value::Sym(family_key)).is_none() {
            let family = font_spec_family(i, font)
                .map_or(Value::Nil, |family| Value::Sym(i.intern(&family)));
            items.extend([Value::Sym(family_key), family]);
        }
    }
    let mut record = record.borrow_mut();
    if record.len() <= slot {
        record.resize(slot + 1, Value::Nil);
    }
    record[slot] = Value::list(items);
    Ok(value.clone())
}

fn conventional_property(i: &Interp, key: &Value) -> Option<String> {
    let symbol = i.sym_id(key)?;
    let name = i.symbol_name(symbol);
    (i.q_soft(&name) == Some(symbol)).then_some(name)
}

fn check_extra_key(
    i: &mut Interp,
    items: &[Value],
    new_key: &Value,
    is_spec: bool,
) -> Result<(), crate::lisp::Flow> {
    let comparable =
        |i: &Interp, key: &Value| i.sym_id(key).is_some() || matches!(key, Value::Str(_));
    for previous in items.chunks_exact(2).map(|pair| &pair[0]) {
        if is_spec
            && conventional_property(i, previous)
                .as_deref()
                .is_some_and(|name| BASIC_PROPERTIES.contains(&name))
        {
            continue;
        }
        if !comparable(i, new_key) {
            return Err(i.wrong_type_mut("stringp", new_key));
        }
        if !comparable(i, previous) {
            return Err(i.wrong_type_mut("stringp", previous));
        }
    }
    Ok(())
}

pub(super) fn validate_property(
    i: &mut Interp,
    key: &Value,
    property: Option<&str>,
    value: &Value,
) -> EvalResult {
    if value.is_nil() {
        return Ok(Value::Nil);
    }
    let validated = match property {
        Some(
            property @ (":type" | ":foundry" | ":family" | ":adstyle" | ":registry" | ":lang"
            | ":script"),
        ) => match value {
            Value::Sym(_) if property != ":registry" => Some(value.clone()),
            Value::Sym(symbol) => {
                Some(Value::Sym(i.intern(&i.symbol_name(*symbol).to_lowercase())))
            }
            Value::Str(name) if property == ":registry" => {
                Some(Value::Sym(i.intern(&name.borrow().to_lowercase())))
            }
            Value::Str(name) => Some(Value::Sym(i.intern(&name.borrow()))),
            _ => None,
        },
        Some(property @ (":weight" | ":slant" | ":width")) => style_property(i, property, value),
        Some(":size" | ":dpi" | ":avgwidth") => match value {
            Value::Float(number) => (**number >= 0.0).then(|| value.clone()),
            _ => want_fixnum(i, value)
                .ok()
                .filter(|number| *number >= 0)
                .map(Value::Int),
        },
        Some(":spacing") => match value {
            Value::Int(number) if (0..=110).contains(number) => Some(value.clone()),
            Value::Sym(symbol) => match i.symbol_name(*symbol).as_str() {
                "c" | "C" => Some(Value::Int(110)),
                "m" | "M" => Some(Value::Int(100)),
                "p" | "P" => Some(Value::Int(0)),
                "d" | "D" => Some(Value::Int(90)),
                _ => None,
            },
            _ => None,
        },
        Some(":otf") => valid_otf(i, value).then(|| value.clone()),
        _ => Some(value.clone()),
    };
    validated.ok_or_else(|| {
        i.signal_data(
            crate::lisp::sym::ERROR,
            vec![
                Value::string("invalid font property"),
                Value::cons(key.clone(), value.clone()),
            ],
        )
    })
}

fn valid_otf(i: &Interp, value: &Value) -> bool {
    let Value::Cons(spec) = value else {
        return false;
    };
    let spec = spec.borrow();
    if i.sym_id(&spec.car).is_none() {
        return false;
    }
    if spec.cdr.is_nil() {
        return true;
    }
    let Value::Cons(language) = &spec.cdr else {
        return false;
    };
    let mut features = language.borrow().cdr.clone();
    for _ in 0..2 {
        if features.is_nil() {
            return true;
        }
        let Value::Cons(group) = features else {
            return false;
        };
        let group = group.borrow();
        if !group
            .car
            .list_to_vec()
            .is_ok_and(|tags| tags.iter().all(|tag| i.sym_id(tag).is_some()))
        {
            return false;
        }
        features = group.cdr.clone();
    }
    true
}

type StyleTable = &'static [(i128, &'static [&'static str])];

const WEIGHT: StyleTable = &[
    (0, &["thin"]),
    (
        40,
        &["ultra-light", "ultralight", "extra-light", "extralight"],
    ),
    (50, &["light"]),
    (55, &["semi-light", "semilight", "demilight"]),
    (80, &["regular", "normal", "unspecified", "book"]),
    (100, &["medium"]),
    (
        180,
        &["semi-bold", "semibold", "demibold", "demi-bold", "demi"],
    ),
    (200, &["bold"]),
    (205, &["extra-bold", "extrabold", "ultra-bold", "ultrabold"]),
    (210, &["black", "heavy"]),
    (250, &["ultra-heavy", "ultraheavy"]),
];

const SLANT: StyleTable = &[
    (0, &["reverse-oblique", "ro"]),
    (10, &["reverse-italic", "ri"]),
    (100, &["normal", "r", "unspecified"]),
    (200, &["italic", "i", "ot"]),
    (210, &["oblique", "o"]),
];

const WIDTH: StyleTable = &[
    (50, &["ultra-condensed", "ultracondensed"]),
    (63, &["extra-condensed", "extracondensed"]),
    (75, &["condensed", "compressed", "narrow"]),
    (87, &["semi-condensed", "semicondensed", "demicondensed"]),
    (100, &["normal", "medium", "regular", "unspecified"]),
    (113, &["semi-expanded", "semiexpanded", "demiexpanded"]),
    (125, &["expanded"]),
    (150, &["extra-expanded", "extraexpanded"]),
    (200, &["ultra-expanded", "ultraexpanded", "wide"]),
];

pub(super) fn style_property(i: &mut Interp, property: &str, value: &Value) -> Option<Value> {
    let (_, names, alias) = style_alias(i, property, value)?;
    Some(Value::Sym(i.q(names[alias])))
}

pub(crate) fn face_style_property(i: &mut Interp, property: &str, value: &Value) -> Option<Value> {
    let (_, names, _) = style_alias(i, property, value)?;
    Some(Value::Sym(i.q(names[0])))
}

pub(super) fn style_number(i: &Interp, property: &str, value: &Value) -> Option<i128> {
    style_alias(i, property, value).map(|(number, _, _)| number)
}

fn style_alias(
    i: &Interp,
    property: &str,
    value: &Value,
) -> Option<(i128, &'static [&'static str], usize)> {
    let table = match property {
        ":weight" => WEIGHT,
        ":slant" => SLANT,
        ":width" => WIDTH,
        _ => return None,
    };
    match value {
        Value::Sym(symbol) => table.iter().find_map(|(number, names)| {
            let alias = names
                .iter()
                .position(|name| i.q_soft(name) == Some(*symbol))?;
            Some((*number, *names, alias))
        }),
        Value::Int(number) => {
            let (style, names) = table.get(((number >> 4) & 15) as usize)?;
            let alias = (number & 15) as usize;
            (*style == number >> 8 && alias < names.len()).then_some((*style, *names, alias))
        }
        _ => None,
    }
}
