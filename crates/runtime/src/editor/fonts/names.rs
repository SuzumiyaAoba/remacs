//! Font name parsing used by Lisp font specs.

use super::properties::{style_property, validate_property};
use crate::lisp::{EvalResult, Flow, Interp, Value};

pub(super) fn parse_font_name(
    i: &mut Interp,
    properties: &mut Value,
    name: &str,
) -> Result<(), Flow> {
    if name.is_empty() {
        return Err(invalid_name(i, name));
    }
    if name.starts_with('-') || name.contains(['*', '?']) {
        parse_xlfd(i, properties, name)
    } else {
        parse_fontconfig(i, properties, name)
    }
}

fn invalid_name(i: &mut Interp, name: &str) -> Flow {
    i.error(format!("Invalid font name: {name}"))
}

fn put(i: &mut Interp, properties: &mut Value, key: &str, value: Value) {
    *properties = crate::lisp::eval::plist_put(properties, i.q(key), value);
}

fn symbol(i: &mut Interp, name: &str) -> Value {
    if name == "*" {
        Value::Nil
    } else {
        Value::Sym(i.intern(name))
    }
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn atom(i: &mut Interp, value: &str) -> Result<Value, Flow> {
    if !digits(value) {
        return Ok(symbol(i, value));
    }
    if let Ok(number) = value.parse::<i128>()
        && number <= (1 << 61) - 1
    {
        return Ok(Value::Int(number));
    }
    let overflow = i.q("overflow-error");
    Err(i.signal_data(overflow, vec![Value::string(value)]))
}

fn parse_xlfd(i: &mut Interp, properties: &mut Value, name: &str) -> Result<(), Flow> {
    let body = if name == "*" || name.starts_with("*-") {
        name
    } else {
        let Some((_, body)) = name.split_once('-') else {
            return Err(invalid_name(i, name));
        };
        body
    };
    let segments: Vec<_> = body.split('-').collect();
    let mut fields = ["*"; 14];
    let complete = segments.len() >= fields.len();
    // A family name itself may contain dashes.
    let extra = segments.len().saturating_sub(fields.len());
    let joined_family;
    if !complete {
        if !segments.contains(&"*")
            || segments
                .iter()
                .any(|segment| segment.starts_with('*') && *segment != "*")
        {
            return Err(invalid_name(i, name));
        }
        let masks = segments
            .iter()
            .enumerate()
            .map(|(index, field)| compact_field_mask(i, field, index, segments.len()))
            .collect::<Result<Vec<_>, _>>()?;
        if !expand_xlfd(&segments, &masks, 0, 0, &mut fields) {
            return Err(invalid_name(i, name));
        }
    } else if extra == 0 {
        fields.copy_from_slice(&segments);
    } else {
        joined_family = segments[1..=extra + 1].join("-");
        fields[0] = segments[0];
        fields[1] = &joined_family;
        fields[2..].copy_from_slice(&segments[extra + 2..]);
    }
    for (key, text) in [
        (":foundry", fields[0]),
        (":family", fields[1]),
        (":adstyle", fields[5]),
    ] {
        let value = symbol(i, text);
        put(i, properties, key, value);
    }
    for (key, text) in [":weight", ":slant", ":width"]
        .into_iter()
        .zip(&fields[2..5])
    {
        let value = symbol(i, text);
        if !value.is_nil() {
            let value = style_property(i, key, &value).ok_or_else(|| invalid_name(i, name))?;
            put(i, properties, key, value);
        }
    }
    let registry = if fields[12..] == ["*", "*"] {
        Value::Nil
    } else {
        Value::Sym(i.intern(&format!("{}-{}", fields[12], fields[13])))
    };
    if complete || !registry.is_nil() {
        put(i, properties, ":registry", registry);
    }
    let pixel_size = if let Some(size) = matrix_size(fields[6]) {
        Value::Int(size)
    } else {
        atom(i, fields[6])?
    };
    if matches!(pixel_size, Value::Int(_)) {
        put(i, properties, ":size", pixel_size);
    } else if let Some(size) = point_size(fields[7]) {
        put(i, properties, ":size", Value::float(size));
    }
    for (key, text) in [
        (":dpi", fields[9]),
        (":avgwidth", fields[11].trim_start_matches('~')),
    ] {
        if !complete
            && ((key == ":dpi" && !digits(fields[8])) || (key == ":avgwidth" && !digits(text)))
        {
            continue;
        }
        let value = atom(i, text)?;
        if !matches!(&value, Value::Int(_) | Value::Nil) {
            return Err(invalid_name(i, name));
        }
        put(i, properties, key, value);
    }
    let spacing = atom(i, fields[10])?;
    let spacing_key = Value::Sym(i.q(":spacing"));
    let spacing = validate_property(i, &spacing_key, Some(":spacing"), &spacing)
        .map_err(|_| invalid_name(i, name))?;
    if complete || !spacing.is_nil() {
        put(i, properties, ":spacing", spacing);
    }
    Ok(())
}

fn compact_field_mask(
    i: &mut Interp,
    field: &str,
    index: usize,
    count: usize,
) -> Result<u16, Flow> {
    let slots = |positions: &[usize]| {
        positions
            .iter()
            .fold(0, |mask, position| mask | (1 << position))
    };
    let last = index + 1 == count;
    let value = atom(i, field)?;
    if value.is_nil() {
        return Ok(u16::MAX);
    }
    if let Value::Int(number) = value {
        return Ok(if last {
            slots(&[13])
        } else if number == 0 {
            slots(&[6, 7, 8, 9, 11])
        } else if number <= 48 {
            slots(&[6])
        } else {
            slots(&[7, 8, 9, 11])
        });
    }
    if field.is_empty() {
        return Ok(slots(&[0, 5]));
    }
    if index == 0 {
        return Ok(slots(&[0]));
    }
    if last {
        return Ok(if field.ends_with('*') {
            slots(&[12, 13])
        } else {
            slots(&[13])
        });
    }
    for (position, property) in [(2, ":weight"), (3, ":slant"), (4, ":width")] {
        if (index..=index + 14 - count).contains(&position)
            && style_property(i, property, &value).is_some()
        {
            return Ok(slots(&[position]));
        }
    }
    Ok(if matches!(field, "m" | "p" | "d" | "c") {
        slots(&[10])
    } else {
        slots(&[0, 1, 5, 12])
    })
}

fn expand_xlfd<'a>(
    segments: &[&'a str],
    masks: &[u16],
    index: usize,
    position: usize,
    fields: &mut [&'a str; 14],
) -> bool {
    let Some(&segment) = segments.get(index) else {
        return position >= 12 || segments.last() == Some(&"*");
    };
    if position == fields.len() {
        return false;
    }
    if segment == "*" {
        let remaining = segments.len() - index - 1;
        return (position + 1..=fields.len() - remaining)
            .any(|next| expand_xlfd(segments, masks, index + 1, next, fields));
    }
    if masks[index] & (1 << position) == 0 {
        return false;
    }
    fields[position] = segment;
    if expand_xlfd(segments, masks, index + 1, position + 1, fields) {
        return true;
    }
    fields[position] = "*";
    false
}

fn matrix_size(field: &str) -> Option<i128> {
    let matrix = field.strip_prefix('[')?.strip_suffix(']')?;
    let entries = matrix.split_whitespace().collect::<Vec<_>>();
    if entries.len() != 4 {
        return None;
    }
    let value = entries[3].parse::<f64>().ok()?;
    (value.is_finite() && value >= 0.0 && value < (1i128 << 61) as f64).then_some(value as i128)
}

fn point_size(field: &str) -> Option<f64> {
    if let Some(size) = matrix_size(field) {
        return Some(size as f64);
    }
    digits(field)
        .then_some(field)?
        .parse::<f64>()
        .ok()
        .filter(|size| size.is_finite())
        .map(|size| size / 10.0)
}

fn split_escaped(input: &str, separator: char) -> Vec<&str> {
    let mut start = 0;
    let mut fields = Vec::new();
    let mut escaped = false;
    for (position, character) in input.char_indices() {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == separator {
            fields.push(&input[start..position]);
            start = position + 1;
        }
    }
    fields.push(&input[start..]);
    fields
}

fn parse_fontconfig(i: &mut Interp, properties: &mut Value, name: &str) -> Result<(), Flow> {
    let fields = split_escaped(name, ':');
    let head = fields[0];
    let words = split_escaped(head, '-');
    let point = words.last().filter(|_| words.len() > 1).and_then(|size| {
        size.bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
            .then_some(size)?
            .parse::<f64>()
            .ok()
            .filter(|size| size.is_finite())
    });
    if fields.len() == 1 && point.is_none() {
        parse_display_name(i, properties, head);
        return Ok(());
    }
    let family = if let Some(size) = point {
        put(i, properties, ":size", Value::float(size));
        &head[..head.len() - words.last().unwrap_or(&"").len() - 1]
    } else {
        head
    };
    if !family.is_empty() {
        let value = symbol(i, family);
        put(i, properties, ":family", value);
    }
    for attribute in &fields[1..] {
        let Some((key, text)) = attribute.split_once('=') else {
            put_short_style(i, properties, attribute);
            continue;
        };
        let key = if key == "pixelsize" {
            ":size".to_owned()
        } else {
            format!(":{key}")
        };
        if !matches!(
            key.as_str(),
            ":foundry"
                | ":family"
                | ":adstyle"
                | ":registry"
                | ":weight"
                | ":slant"
                | ":width"
                | ":size"
                | ":dpi"
                | ":spacing"
                | ":avgwidth"
        ) {
            continue;
        }
        let value = atom(i, text)?;
        let property = Value::Sym(i.q(&key));
        let value = validate_property(i, &property, Some(&key), &value)?;
        put(i, properties, &key, value);
    }
    Ok(())
}

fn put_short_style(i: &mut Interp, properties: &mut Value, word: &str) {
    let property = match word {
        "thin" | "ultra-light" | "light" | "semi-light" | "book" | "medium" | "normal"
        | "semibold" | "demibold" | "bold" | "ultra-bold" | "black" | "heavy" | "ultra-heavy" => {
            ":weight"
        }
        "italic" | "oblique" => ":slant",
        "mono" | "proportional" | "charcell" => {
            let spacing = match word {
                "mono" => 100,
                "charcell" => 110,
                _ => 0,
            };
            put(i, properties, ":spacing", Value::Int(spacing));
            return;
        }
        "roman" => {
            let value = symbol(i, "normal");
            put(i, properties, ":slant", value);
            return;
        }
        _ => return,
    };
    let value = symbol(i, word);
    put(i, properties, property, value);
}

fn parse_display_name(i: &mut Interp, properties: &mut Value, mut family: &str) {
    let (prefix, last) = family.rsplit_once(' ').unwrap_or(("", family));
    if digits(last)
        && let Ok(size) = last.parse::<f64>()
        && size.is_finite()
    {
        put(i, properties, ":size", Value::float(size));
        family = prefix;
    }
    let mut style = [None; 3];
    while !family.is_empty() {
        let (prefix, word) = family.rsplit_once(' ').unwrap_or(("", family));
        let (index, value) = match word {
            "Ultra-Light" => (0, "ultra-light"),
            "Light" => (0, "light"),
            "Book" => (0, "book"),
            "Medium" => (0, "medium"),
            "Semi-Bold" => (0, "semi-bold"),
            "Bold" => (0, "bold"),
            "Italic" => (1, "italic"),
            "Oblique" => (1, "oblique"),
            "Semi-Condensed" => (2, "semi-condensed"),
            "Condensed" => (2, "condensed"),
            _ => break,
        };
        style[index].get_or_insert(value);
        family = prefix;
    }
    if !family.is_empty() {
        let value = symbol(i, family);
        put(i, properties, ":family", value);
    }
    for (property, name) in [":weight", ":slant", ":width"].into_iter().zip(style) {
        if let Some(name) = name {
            let value = symbol(i, name);
            put(i, properties, property, value);
        }
    }
}

pub(in crate::editor) fn font_xlfd_name(
    i: &mut Interp,
    font: &Value,
    fold: bool,
    long: bool,
) -> EvalResult {
    let opened = super::is_font_object(i, font);
    let stored = super::native_xlfd(i, font);
    let stored_opened_name = opened && matches!(&stored, Some(Value::Str(_)));
    if stored_opened_name && !fold {
        return Ok(stored.unwrap_or(Value::Nil));
    }
    let mut name = if let Some(Value::Str(name)) = stored {
        name.borrow().to_unicode_lossy()
    } else {
        unparse_xlfd(i, font)?
    };
    if !long && !stored_opened_name && name.len() > 255 {
        return Ok(Value::Nil);
    }
    if fold {
        while name.contains("-*-*") {
            name = name.replace("-*-*", "-*");
        }
    }
    Ok(Value::string(name))
}

fn unparse_xlfd(i: &mut Interp, font: &Value) -> Result<String, Flow> {
    let get = |i: &mut Interp, key| {
        let key = Value::Sym(i.q(key));
        super::f_font_get(i, vec![font.clone(), key].into())
    };
    let name_field = |i: &mut Interp, key| -> Result<String, Flow> {
        Ok(match get(i, key)? {
            Value::Sym(name) => i.symbol_name(name),
            Value::Str(name) => name.borrow().to_unicode_lossy(),
            _ => "*".to_owned(),
        })
    };
    let foundry = name_field(i, ":foundry")?;
    let family = name_field(i, ":family")?;
    let adstyle = name_field(i, ":adstyle")?;
    let style_field = |i: &mut Interp, property| -> Result<String, Flow> {
        let mut name = name_field(i, property)?;
        name.retain(|character| !matches!(character, '-' | '?' | ',' | '"'));
        Ok(name)
    };
    let weight = style_field(i, ":weight")?;
    let slant = style_field(i, ":slant")?;
    let width = style_field(i, ":width")?;
    let size = match get(i, ":size")? {
        Value::Int(size) => {
            let size = if size > 0 {
                size
            } else {
                super::native_font_name_and_size(i, font).map_or(0, |(_, size)| size as i128)
            };
            if size > 0 {
                format!("{size}-*")
            } else {
                "*-*".to_owned()
            }
        }
        Value::Float(size) => format!("*-{:.0}", *size * 10.0),
        _ => "*-*".to_owned(),
    };
    let resolution = match get(i, ":dpi")? {
        Value::Int(dpi) => format!("{dpi}-{dpi}"),
        _ => "*-*".to_owned(),
    };
    let spacing = match get(i, ":spacing")? {
        Value::Int(spacing) if spacing <= 0 => "p",
        Value::Int(spacing) if spacing <= 90 => "d",
        Value::Int(spacing) if spacing <= 100 => "m",
        Value::Int(_) => "c",
        _ => "*",
    };
    let average = match get(i, ":avgwidth")? {
        Value::Int(value) => value.to_string(),
        _ => "*".to_owned(),
    };
    let mut registry = name_field(i, ":registry")?;
    if registry.is_empty() {
        registry.push('*');
    }
    if !registry.contains('-') {
        if !registry.ends_with('*') {
            registry.push('*');
        }
        registry.push_str("-*");
    }
    Ok(format!(
        "-{foundry}-{family}-{weight}-{slant}-{width}-{adstyle}-{size}-{resolution}-{spacing}-{average}-{registry}",
    ))
}
