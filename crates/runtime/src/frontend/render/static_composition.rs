use super::{
    CellStyle, FaceCtx, GridBidiDirection, LineExtents, Visibility, WindowFaces, bidi_visual_order,
    display_replacement_span, font_at_style, style_at_pos, visibility_at_pos,
};
use crate::editor::FrameRef;
use crate::frontend::{FontAtStyle, FontGlyph, FontGlyphKey, OpenedFont};
use crate::lisp::builtins::misc::StaticCompositionMethod;
use crate::lisp::text::{EmacsChar, EmacsText};
use crate::lisp::{Interp, Value, value::StrRef};
use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    rc::Rc,
};

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridCompositionComponent {
    pub character: char,
    pub x: i64,
    /// Pixels above the composition baseline.
    pub y: i64,
    pub family: Option<String>,
    pub size: Option<usize>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridCompositionLayout {
    pub components: Vec<GridCompositionComponent>,
    pub shaped: Option<GridCompositionGlyphRun>,
    pub ascent: usize,
    pub descent: usize,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridCompositionGlyphRun {
    pub postscript_name: String,
    pub size: usize,
    pub glyphs: Vec<GridCompositionGlyph>,
    pub fallback_text: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridCompositionGlyph {
    pub code: u16,
    pub x: i64,
    pub y: i64,
}

#[derive(PartialEq, Eq)]
pub(super) struct NativeComposition {
    pub(super) length: usize,
    pub(super) width: usize,
    pub(super) layout: GridCompositionLayout,
}

#[derive(Clone)]
pub(super) struct DisplayStringComposition {
    pub(super) layout: Rc<NativeComposition>,
    pub(super) columns: usize,
}

impl NativeComposition {
    pub(super) fn vertical(&self) -> LineExtents {
        LineExtents {
            ascent: self.layout.ascent,
            descent: self.layout.descent,
        }
    }
}

struct ComponentMetrics {
    glyph: FontGlyph,
    font: OpenedFont,
}

#[derive(Default)]
pub(super) struct NativeCompositionFonts(HashMap<FontGlyphKey, Option<ComponentMetrics>>);

impl NativeCompositionFonts {
    fn get(
        &mut self,
        i: &Interp,
        frame: &FrameRef,
        character: char,
        style: &FontAtStyle,
    ) -> Option<&ComponentMetrics> {
        let key = FontGlyphKey {
            character,
            style: style.clone(),
        };
        self.0
            .entry(key)
            .or_insert_with_key(|key| {
                let backend = i.font_family_list_backend.as_ref()?;
                let candidates =
                    crate::editor::fontsets::fallbacks_for_characters(i, frame, [character]);
                let fallbacks = candidates.get(&character).map_or(&[][..], Vec::as_slice);
                let font = backend
                    .native_font_at(frame.borrow().id, &key.style, Some(character), fallbacks)
                    .ok()
                    .flatten()?;
                let glyph = backend
                    .font_glyphs(
                        &font.face.postscript_name,
                        font.info.size as f64,
                        &[character.into()],
                    )
                    .ok()
                    .flatten()?
                    .into_iter()
                    .next()
                    .flatten()?;
                Some(ComponentMetrics { glyph, font })
            })
            .as_ref()
    }
}

fn composition_char(code: i128) -> Option<char> {
    EmacsChar::new(u32::try_from(code).ok()?)
        .map(|character| character.unicode().unwrap_or('\u{fffd}'))
}

fn composition_components(
    value: &Value,
    source: &EmacsText,
    method: StaticCompositionMethod,
) -> Option<Vec<(char, Option<i32>)>> {
    let rules = |fields: &[Value]| {
        let mut glyphs = Vec::with_capacity(fields.len().div_ceil(2));
        glyphs.push((composition_char(fields.first()?.int()?)?, None));
        for pair in fields[1..].chunks(2) {
            let [rule, character] = pair else { return None };
            glyphs.push((
                composition_char(character.int()?)?,
                Some(rule.int()? as i32),
            ));
        }
        Some(glyphs)
    };
    match value {
        Value::Nil => Some(
            source
                .chars()
                .map(|character| (character.unicode().unwrap_or('\u{fffd}'), None))
                .collect(),
        ),
        Value::Int(code) => Some(vec![(composition_char(*code)?, None)]),
        Value::Str(string) => Some(
            string
                .borrow()
                .chars()
                .map(|character| (character.unicode().unwrap_or('\u{fffd}'), None))
                .collect(),
        ),
        Value::Vec(fields) if method == StaticCompositionMethod::Rules => rules(&fields.borrow()),
        Value::Vec(fields) => fields
            .borrow()
            .iter()
            .map(|character| Some((composition_char(character.int()?)?, None)))
            .collect(),
        Value::Cons(_) => rules(&value.list_to_vec().ok()?),
        _ => None,
    }
}

fn rule_position(
    rule: i32,
    bounds: [i64; 4],
    glyph: &FontGlyph,
    font_height: i64,
    baseline: i64,
) -> (i64, i64) {
    let [left, right, bottom, top] = bounds;
    let [global, new] = [(rule & 0xff) / 12, (rule & 0xff) % 12];
    let global = if global > 12 { 11 } else { global };
    let offset = |value: i32| {
        if value == 0 {
            0
        } else {
            font_height * i64::from(value - 128) / 256
        }
    };
    let x = left + i64::from(global % 3) * (right - left) / 2
        - i64::from(new % 3) * glyph.width / 2
        + offset(rule >> 16);
    let global_y = match global / 3 {
        0 => top,
        1 => 0,
        2 => bottom,
        _ => (top + bottom) / 2,
    };
    let new_y = match new / 3 {
        0 => glyph.ascent + glyph.descent,
        1 => glyph.descent - baseline,
        2 => 0,
        _ => (glyph.ascent + glyph.descent) / 2,
    };
    (x, global_y - new_y + offset((rule >> 8) & 0xff))
}

fn measure(
    i: &Interp,
    frame: &FrameRef,
    font: &FontAtStyle,
    fonts: &mut NativeCompositionFonts,
    source: &EmacsText,
    input: &Value,
    method: StaticCompositionMethod,
    string_face_character: Option<char>,
) -> Option<NativeComposition> {
    let mut components = composition_components(input, source, method)?;
    if !components.is_empty() && components.iter().all(|(character, _)| *character == '\t') {
        // An all-padding composition occupies the first font's space width.
        components[0].0 = ' ';
    }
    let first = components
        .iter()
        .position(|(character, _)| *character != '\t')?;
    let last = components
        .iter()
        .rposition(|(character, _)| *character != '\t')?;
    let first_character = components[first].0;
    let face_character = string_face_character.unwrap_or(first_character);
    let metrics = fonts.get(i, frame, face_character, font)?;
    let first_glyph = if face_character == first_character {
        metrics.glyph.clone()
    } else {
        i.font_family_list_backend
            .as_ref()?
            .font_glyphs(
                &metrics.font.face.postscript_name,
                metrics.font.info.size as f64,
                &[first_character.into()],
            )
            .ok()
            .flatten()
            .and_then(|glyphs| glyphs.into_iter().next().flatten())
            .unwrap_or_else(|| {
                let width = metrics.font.info.space_width as i64;
                FontGlyph {
                    code: 0,
                    width,
                    left_bearing: 0,
                    right_bearing: width,
                    ascent: metrics.font.info.ascent as i64,
                    descent: metrics.font.info.descent as i64,
                }
            })
    };
    let baseline = metrics.font.info.baseline_offset as i64;
    let font_ascent = metrics.font.info.ascent as i64 + baseline;
    let font_descent = metrics.font.info.descent as i64 - baseline;
    let font_height = font_ascent + font_descent;
    let mut left = 0;
    let mut right = first_glyph.width;
    let mut bottom = baseline - first_glyph.descent;
    let mut top = baseline + first_glyph.ascent;
    let char_setting = |setting: &str, character: char| {
        use crate::lisp::builtins::misc::{char_table_ref, is_char_table};
        i.q_soft(setting).is_some_and(|symbol| {
            let table = i.symbol_value(symbol);
            is_char_table(i, &table) && char_table_ref(i, &table, character as usize).truthy()
        })
    };
    let default_ascent = metrics.font.info.default_ascent as i64;
    if default_ascent != 0
        && source
            .chars()
            .next()
            .and_then(EmacsChar::unicode)
            .is_some_and(|character| char_setting("use-default-ascent", character))
    {
        top = baseline + default_ascent;
    }
    let mut left_bearing = first_glyph.left_bearing;
    let mut right_bearing = first_glyph.right_bearing;
    let mut positioned = Vec::with_capacity(last - first + 1);
    positioned.push(GridCompositionComponent {
        character: first_character,
        x: 0,
        y: baseline,
        family: Some(metrics.font.face.family.clone()),
        size: usize::try_from(metrics.font.info.size).ok(),
    });

    for &(character, rule) in &components[first + 1..=last] {
        let character = if character == '\t' { ' ' } else { character };
        let Some(metrics) = fonts.get(i, frame, character, font) else {
            positioned.push(GridCompositionComponent {
                character,
                x: 0,
                y: 0,
                family: None,
                size: None,
            });
            continue;
        };
        let glyph = &metrics.glyph;
        let (x, y_bottom) = if let Some(rule) = rule {
            rule_position(
                rule,
                [left, right, bottom, top],
                glyph,
                font_height,
                baseline,
            )
        } else {
            let relative = metrics.font.info.relative_compose as i64;
            let relative =
                if relative != 0 && char_setting("ignore-relative-composition", character) {
                    0
                } else {
                    relative
                };
            let y = if relative != 0 && -glyph.descent >= relative {
                top + 1
            } else if relative != 0 && glyph.ascent <= 0 {
                bottom - 1 - glyph.ascent - glyph.descent
            } else {
                baseline - glyph.descent
            };
            ((left + right - glyph.width) / 2, y)
        };
        let y = y_bottom + glyph.descent;
        positioned.push(GridCompositionComponent {
            character,
            x,
            y,
            family: Some(metrics.font.face.family.clone()),
            size: usize::try_from(metrics.font.info.size).ok(),
        });
        if glyph.width > 0 {
            left = left.min(x);
            right = right.max(x + glyph.width);
        }
        bottom = bottom.min(y_bottom);
        top = top.max(y + glyph.ascent);
        left_bearing = left_bearing.min(x + glyph.left_bearing);
        right_bearing = right_bearing.max(x + glyph.right_bearing);
    }

    if last + 1 < components.len() {
        right = right.max(right_bearing);
    }
    let origin = if first > 0 {
        left.min(left_bearing)
    } else {
        left
    };
    for component in &mut positioned {
        component.x -= origin;
    }
    Some(NativeComposition {
        length: source.chars().count(),
        width: (right - origin).max(0) as usize,
        layout: GridCompositionLayout {
            components: positioned,
            shaped: None,
            ascent: top.max(font_ascent).max(0) as usize,
            descent: (-bottom).max(font_descent).max(0) as usize,
        },
    })
}

pub(super) fn for_range(
    i: &Interp,
    frame: &FrameRef,
    context: &mut FaceCtx,
    faces: &WindowFaces,
    fonts: &mut NativeCompositionFonts,
    range: Range<usize>,
) -> HashMap<usize, Rc<NativeComposition>> {
    let mut candidates = faces
        .composition_props
        .iter()
        .filter(|(start, end, _, _)| range.start <= *start && *start < *end && *end <= range.end)
        .peekable();
    if candidates.peek().is_none() {
        return HashMap::new();
    }
    let Some(buffer) = i.buffers.get(faces.buffer_id) else {
        return HashMap::new();
    };
    let buffer = buffer.borrow();
    let properties = buffer.text.props.borrow();
    candidates
        .filter_map(|(start, end, fallback, index)| {
            let (_, _, selected) = display_replacement_span(faces, *start)?;
            if !std::ptr::eq(selected, fallback.as_ref()?)
                || visibility_at_pos(i, faces, *start) != Visibility::Visible
            {
                return None;
            }
            let (length, components, method) =
                crate::lisp::builtins::misc::static_composition_display_components(
                    i,
                    &properties.get(*index)?.value,
                )?;
            if length != end - start {
                return None;
            }
            let text = buffer.text.substring(*start, *end);
            let style = style_at_pos(i, context, faces, *start);
            let font = font_at_style(context, style);
            measure(i, frame, &font, fonts, &text, &components, method, None)
                .map(|layout| (*start, Rc::new(layout)))
        })
        .collect()
}

pub(super) fn for_display_string(
    i: &Interp,
    context: &FaceCtx,
    string: &StrRef,
    style_at: impl Fn(usize) -> CellStyle,
) -> BTreeMap<usize, DisplayStringComposition> {
    let (Some(frame), Some(composition)) = (&context.native_frame, i.q_soft("composition")) else {
        return BTreeMap::new();
    };
    let mut ranges: Vec<(Range<usize>, &Value)> = Vec::new();
    for (start, end, plist) in i.str_props(string) {
        let Some(property) = plist.chunks_exact(2).find_map(|pair| {
            (i.sym_id(&pair[0]) == Some(composition) && !pair[1].is_nil()).then_some(&pair[1])
        }) else {
            continue;
        };
        if let Some((range, previous)) = ranges.last_mut()
            && range.end == *start
            && crate::lisp::eq_values(previous, property)
        {
            range.end = *end;
        } else {
            ranges.push((*start..*end, property));
        }
    }
    if ranges.is_empty() {
        return BTreeMap::new();
    }
    let mut fonts = context.native_string_composition_fonts.borrow_mut();
    let cell_width = crate::editor::frame_char_width(i, frame).max(1);
    let string = string.borrow();
    ranges
        .into_iter()
        .filter_map(|(range, property)| {
            let (length, input, method) =
                crate::lisp::builtins::misc::static_composition_display_components(i, property)?;
            if length == 0 || length != range.len() {
                return None;
            }
            let source: EmacsText = string.chars().skip(range.start).take(length).collect();
            if source.chars().count() != length {
                return None;
            }
            let font = font_at_style(context, style_at(range.start));
            let character = source.chars().next().and_then(EmacsChar::unicode);
            let layout = Rc::new(measure(
                i, frame, &font, &mut fonts, &source, &input, method, character,
            )?);
            let columns = layout.width.div_ceil(cell_width);
            Some((range.start, DisplayStringComposition { layout, columns }))
        })
        .collect()
}

pub(super) fn display_font_line(
    i: &Interp,
    context: &FaceCtx,
    character: char,
    style: CellStyle,
) -> Option<LineExtents> {
    let frame = context.native_frame.as_ref()?;
    let font = font_at_style(context, style);
    let mut fonts = context.native_string_composition_fonts.borrow_mut();
    let info = &fonts.get(i, frame, character, &font)?.font.info;
    Some(LineExtents {
        ascent: usize::try_from(info.ascent).ok()?,
        descent: usize::try_from(info.descent).ok()?,
    })
}

pub(super) fn display_font_advance(
    i: &Interp,
    context: &FaceCtx,
    character: char,
    style: CellStyle,
) -> Option<usize> {
    let frame = context.native_frame.as_ref()?;
    let font = font_at_style(context, style);
    let mut fonts = context.native_string_composition_fonts.borrow_mut();
    usize::try_from(fonts.get(i, frame, character, &font)?.glyph.width).ok()
}

pub(super) fn override_advances(
    compositions: &HashMap<usize, Rc<NativeComposition>>,
    advances: &mut Vec<Option<usize>>,
    line_pos: usize,
    line_len: usize,
) {
    if compositions.is_empty() {
        return;
    }
    advances.resize(line_len, None);
    for (&position, composition) in compositions {
        let first = position - line_pos;
        advances[first..first + composition.length].fill(Some(0));
        advances[first] = Some(composition.width);
    }
}

pub(super) fn omit_backward_runs(
    compositions: &mut HashMap<usize, Rc<NativeComposition>>,
    line: &EmacsText,
    line_pos: usize,
    direction: Option<GridBidiDirection>,
) -> Vec<Range<usize>> {
    let Some(direction) = direction.filter(|_| !compositions.is_empty()) else {
        return Vec::new();
    };
    let text = line
        .chars()
        .map(|character| match character.unicode() {
            Some('\n') => ' ',
            Some(character) => character,
            None => '\u{fffd}',
        })
        .collect::<String>();
    let mut order = bidi_visual_order(&text, direction);
    if direction == GridBidiDirection::RightToLeft {
        order.reverse();
    }
    let mut rank = vec![usize::MAX; order.len()];
    for (position, source) in order.into_iter().enumerate() {
        rank[source] = position;
    }
    let mut omitted = Vec::new();
    compositions.retain(|&position, composition| {
        let first = position - line_pos;
        let end = first + composition.length;
        // GNU's static-composition iterator starts a composition only when
        // it reaches the property's first character in display scan order.
        let first_seen = rank
            .get(first..end)
            .is_some_and(|positions| positions[1..].iter().all(|&rank| positions[0] < rank));
        if !first_seen {
            omitted.push(position..position + composition.length);
        }
        first_seen
    });
    omitted
}

pub(crate) fn display_line_bounds(
    i: &Interp,
    text: &crate::buffer::SharedText,
    accessible: Range<usize>,
    position: usize,
) -> Range<usize> {
    let mut start = text
        .line_start(text.line_of_pos(position))
        .max(accessible.start);
    let mut end = text.line_end(position).min(accessible.end);
    let Some(composition) = i.q_soft("composition") else {
        return start..end;
    };
    let display = i.q_soft("display");
    let properties = text.props.borrow();
    let composing = |newline| {
        let property = properties.iter().rev().find(|property| {
            property.prop == composition && property.start <= newline && newline < property.end
        })?;
        let (length, _, _) =
            crate::lisp::builtins::misc::static_composition_display_components(i, &property.value)?;
        let overridden = properties
            .iter()
            .rev()
            .find(|candidate| {
                Some(candidate.prop) == display
                    && candidate.start <= property.start
                    && property.start < candidate.end
            })
            .is_some_and(|candidate| !candidate.value.is_nil());
        (property.start >= accessible.start
            && property.end <= accessible.end
            && length == property.end - property.start
            && !overridden)
            .then_some(property.start..property.end)
    };
    while start > accessible.start {
        let Some(composition) = composing(start - 1) else {
            break;
        };
        start = text
            .line_start(text.line_of_pos(composition.start))
            .max(accessible.start);
    }
    while end < accessible.end {
        let Some(composition) = composing(end) else {
            break;
        };
        end = text.line_end(composition.end).min(accessible.end);
    }
    start..end
}
