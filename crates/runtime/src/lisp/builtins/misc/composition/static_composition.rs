//! Static text compositions and their registered glyph sequences.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::buffer::primitives::f_get_text_property;
use crate::lisp::{EvalResult, Flow, Interp, Value};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum StaticCompositionMethod {
    Relative,
    AlternateCharacters,
    Rules,
}

#[derive(Clone)]
pub(crate) struct StaticComposition {
    pub(crate) method: StaticCompositionMethod,
    pub(crate) components: Value,
    pub(crate) width: usize,
}

struct CompositionProperty {
    length: i128,
    components: Value,
    modification: Value,
    registered: Option<usize>,
}

fn composition_property(value: &Value) -> Option<CompositionProperty> {
    let Value::Cons(property) = value else {
        return None;
    };
    let (head, tail) = {
        let property = property.borrow();
        (property.car.clone(), property.cdr.clone())
    };
    if let Value::Cons(spec) = head {
        let spec = spec.borrow();
        if !matches!(
            spec.cdr,
            Value::Nil | Value::Int(_) | Value::Str(_) | Value::Vec(_) | Value::Cons(_)
        ) {
            return None;
        }
        return Some(CompositionProperty {
            length: spec.car.int()?,
            components: spec.cdr.clone(),
            modification: tail,
            registered: None,
        });
    }
    let id_or_length = head.int()?;
    if let Value::Cons(metadata) = &tail {
        let metadata = metadata.borrow();
        if let (Some(length), Value::Cons(rest)) = (metadata.car.int(), &metadata.cdr) {
            let rest = rest.borrow();
            return Some(CompositionProperty {
                length,
                components: rest.car.clone(),
                modification: rest.cdr.clone(),
                registered: Some(usize::try_from(id_or_length).ok()?),
            });
        }
    }
    // Older Remacs compose-region stored a relative composition as a
    // length in the outer car. Its buffer intervals are still readable.
    Some(CompositionProperty {
        length: id_or_length,
        components: Value::Nil,
        modification: tail,
        registered: None,
    })
}

pub(crate) fn display_components(
    i: &Interp,
    value: &Value,
) -> Option<(usize, Value, StaticCompositionMethod)> {
    let property = composition_property(value)?;
    let method = if let Some(id) = property.registered {
        i.static_compositions.get(id)?.method
    } else {
        match &property.components {
            Value::Nil => StaticCompositionMethod::Relative,
            Value::Vec(_) | Value::Cons(_) => StaticCompositionMethod::Rules,
            _ => StaticCompositionMethod::AlternateCharacters,
        }
    };
    let components = if method == StaticCompositionMethod::Relative {
        Value::Nil
    } else {
        property.components
    };
    Some((usize::try_from(property.length).ok()?, components, method))
}

pub(crate) fn static_ranges(
    i: &mut Interp,
    object: &Value,
) -> Result<Vec<(Range<i128>, Value)>, Flow> {
    let symbol = i.q("composition");
    let mut edges = if let Value::Str(string) = object {
        i.str_props(string)
            .iter()
            .flat_map(|(start, end, _)| [*start as i128, *end as i128])
            .collect::<Vec<_>>()
    } else {
        let buffer = crate::buffer::primitives::cur(i);
        let buffer = buffer.borrow();
        let properties = buffer.text.props.borrow();
        properties
            .iter()
            .filter(|property| {
                property.prop == symbol && property.start < buffer.zv && property.end > buffer.begv
            })
            .flat_map(|property| {
                [
                    property.start.max(buffer.begv) as i128 + 1,
                    property.end.min(buffer.zv) as i128 + 1,
                ]
            })
            .collect()
    };
    edges.sort_unstable();
    edges.dedup();
    let mut ranges: Vec<(Range<i128>, Value)> = Vec::new();
    for edge in edges.windows(2) {
        let (start, end) = (edge[0], edge[1]);
        let property = f_get_text_property(
            i,
            vec![Value::Int(start), Value::Sym(symbol), object.clone()].into(),
        )?;
        if property.is_nil() {
            continue;
        }
        if let Some((range, previous)) = ranges.last_mut()
            && range.end == start
            && crate::lisp::builtins::eq_values(previous, &property)
        {
            range.end = end;
        } else {
            ranges.push((start..end, property));
        }
    }
    Ok(ranges)
}

fn valid_property(
    i: &Interp,
    range: &Range<i128>,
    property: &Value,
) -> Option<CompositionProperty> {
    composition_property(property).filter(|spec| {
        spec.length == range.end - range.start
            && spec
                .registered
                .is_none_or(|id| id < i.static_compositions.len())
    })
}

pub(crate) fn column_width(
    i: &mut Interp,
    range: &Range<i128>,
    property: &Value,
) -> Result<Option<usize>, Flow> {
    let Some(spec) = valid_property(i, range, property) else {
        return Ok(None);
    };
    let id = if let Some(id) = spec.registered {
        Some(id)
    } else {
        register(i, property, range, &Value::Nil, &spec)?
    };
    Ok(id
        .and_then(|id| i.static_compositions.get(id))
        .map(|composition| composition.width))
}

pub(crate) fn find_composition(
    i: &mut Interp,
    position: i128,
    limit: i128,
    object: &Value,
    detail: bool,
) -> EvalResult {
    let ranges = static_ranges(i, object)?;
    let find_at = |point| ranges.iter().find(|(range, _)| range.contains(&point));
    let candidate = find_at(position).or_else(|| {
        if limit > position {
            ranges
                .iter()
                .find(|(range, _)| position < range.start && range.start < limit)
        } else if limit >= 0 && limit < position {
            find_at(position - 1).or_else(|| {
                ranges
                    .iter()
                    .rev()
                    .find(|(range, _)| limit < range.end && range.end <= position)
            })
        } else {
            None
        }
    });
    let Some((range, property)) = candidate else {
        return super::find_native_composition(i, position, limit, object);
    };
    if !range.contains(&position) {
        let automatic = super::find_native_composition(i, position, limit, object)?;
        if let Ok(fields) = automatic.list_to_vec()
            && let [Value::Int(from), Value::Int(to), _] = &fields[..]
            && (if *to <= position {
                *to > range.end
            } else {
                *from < range.start
            })
        {
            return Ok(automatic);
        }
    }
    let mut result = vec![Value::Int(range.start), Value::Int(range.end)];
    let Some(spec) = valid_property(i, range, property) else {
        result.push(Value::Nil);
        return Ok(Value::list(result));
    };
    if !detail {
        result.push(Value::t());
        return Ok(Value::list(result));
    }
    let id = if let Some(id) = spec.registered {
        Some(id)
    } else {
        register(i, property, range, object, &spec)?
    };
    if let Some(composition) = id.and_then(|id| i.static_compositions.get(id))
        && let Value::Vec(components) = &composition.components
    {
        result.extend([
            Value::vector(components.borrow().clone()),
            Value::from_bool(composition.method != StaticCompositionMethod::Rules),
            spec.modification,
            Value::Int(composition.width as i128),
        ]);
    }
    Ok(Value::list(result))
}

fn register(
    i: &mut Interp,
    property: &Value,
    range: &Range<i128>,
    object: &Value,
    spec: &CompositionProperty,
) -> Result<Option<usize>, Flow> {
    let (method, glyphs) = match &spec.components {
        Value::Nil => {
            let text = if let Value::Str(string) = object {
                string
                    .borrow()
                    .chars()
                    .skip(range.start as usize)
                    .take(spec.length as usize)
                    .map(|character| character.code())
                    .collect::<Vec<_>>()
            } else {
                let buffer = crate::buffer::primitives::cur(i);
                let buffer = buffer.borrow();
                buffer
                    .text
                    .substring(range.start as usize - 1, range.end as usize - 1)
                    .chars()
                    .map(|character| character.code())
                    .collect()
            };
            (
                StaticCompositionMethod::Relative,
                text.into_iter()
                    .map(|code| Value::Int(code.into()))
                    .collect(),
            )
        }
        Value::Int(_) => (
            StaticCompositionMethod::AlternateCharacters,
            vec![spec.components.clone()],
        ),
        Value::Str(string) => (
            StaticCompositionMethod::AlternateCharacters,
            string
                .borrow()
                .chars()
                .map(|character| Value::Int(character.code().into()))
                .collect(),
        ),
        Value::Vec(values) => (StaticCompositionMethod::Rules, values.borrow().clone()),
        Value::Cons(_) => {
            let Ok(values) = spec.components.list_to_vec() else {
                return Ok(None);
            };
            (StaticCompositionMethod::Rules, values)
        }
        _ => return Ok(None),
    };
    if (method == StaticCompositionMethod::Rules && glyphs.len() % 2 == 0)
        || glyphs.iter().any(|glyph| glyph.int().is_none())
    {
        return Ok(None);
    }
    let Value::Cons(property) = property else {
        return Ok(None);
    };
    let width = composition_width(i, method, &glyphs);
    let components = if let Value::Vec(_) = &spec.components {
        spec.components.clone()
    } else {
        Value::vector(glyphs)
    };
    let mut id = i.static_compositions.len();
    for (index, composition) in i.static_compositions.iter().enumerate() {
        if crate::lisp::builtins::equal_values(i, &composition.components, &components)? {
            id = index;
            break;
        }
    }
    if id == i.static_compositions.len() {
        i.static_compositions.push(StaticComposition {
            method,
            components,
            width,
        });
    }
    let mut property = property.borrow_mut();
    property.car = Value::Int(id as i128);
    property.cdr = Value::cons(
        Value::Int(spec.length),
        Value::cons(
            i.static_compositions[id].components.clone(),
            spec.modification.clone(),
        ),
    );
    Ok(Some(id))
}

fn composition_width(i: &Interp, method: StaticCompositionMethod, glyphs: &[Value]) -> usize {
    let width = |value: &Value| {
        let code = value
            .int()
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0);
        if code == u32::from('\t') {
            1
        } else {
            crate::lisp::builtins::strfn::gnu_char_code_width(i, code)
        }
    };
    if method != StaticCompositionMethod::Rules {
        return glyphs.iter().map(width).max().unwrap_or(0);
    }
    let mut left = 0.0f64;
    let mut right = width(&glyphs[0]) as f64;
    for rule_index in (1..glyphs.len().div_ceil(2)).step_by(2) {
        let rule = (glyphs[rule_index].int().unwrap_or(0) & 0xff) as usize;
        let width = width(&glyphs[rule_index + 1]) as f64;
        let global = ((rule / 12) % 3) as f64;
        let local = ((rule % 12) % 3) as f64;
        let position = left + (global * (right - left) - local * width) / 2.0;
        left = left.min(position);
        right = right.max(position + width);
    }
    (right - left).ceil() as usize
}
