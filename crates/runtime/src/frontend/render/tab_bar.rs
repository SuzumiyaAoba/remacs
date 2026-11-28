use super::{
    CellStyle, DisplaySpace, FaceCtx, FontGlyphKey, GridImage, GridTabBarItem, GridTabBarRow,
    display_char_width, ensure_frame_glyph_metrics, font_at_style, image_margins,
    toolbar_grid_image,
};
use crate::editor::{
    FrameRef, frame_char_height, frame_char_width, frame_internal_border_width, ns_frame,
};
use crate::frontend::menu_commands::PreparedTabBarItem;
use crate::lisp::{Interp, Value};

pub(in crate::frontend) fn native_tab_bar_width(i: &Interp, frame: &FrameRef) -> usize {
    let width = ns_frame::dimensions(i, frame).map_or_else(
        || crate::editor::frame_pixel_width(i, frame),
        |size| size.native.0,
    );
    width.saturating_sub(frame_internal_border_width(i, frame).saturating_mul(2))
}

struct Glyph {
    character: char,
    style: CellStyle,
    width: usize,
    height: usize,
    left_inset: usize,
    box_width: usize,
    close: bool,
    space: Option<DisplaySpace>,
    relative_character: Option<char>,
    image: Option<Box<(GridImage, usize)>>,
}

impl Glyph {
    fn font_key(&self, faces: &FaceCtx) -> Option<FontGlyphKey> {
        let character = self.relative_character.or_else(|| {
            (self.space.is_none() && self.image.is_none()).then_some(self.character)
        })?;
        (!character.is_control()).then(|| FontGlyphKey {
            style: font_at_style(faces, self.style),
            character,
        })
    }
}

#[derive(Default)]
struct Row {
    width: usize,
    height: usize,
    glyphs: Vec<(usize, Glyph)>,
}

fn caption_glyphs(
    i: &Interp,
    frame: &FrameRef,
    faces: &mut FaceCtx,
    item: &PreparedTabBarItem,
    width: usize,
    buffer: usize,
) -> Vec<Glyph> {
    let Value::Str(caption) = &item.caption else {
        return Vec::new();
    };
    let mut base = faces.builtin(i, "default", 0);
    let base_height = usize::from(base.finish().font_height.unwrap_or(140)).max(1);
    base.merge(&faces.builtin(i, "tab-bar", 0));
    let col = frame_char_width(i, frame);
    let line = frame_char_height(i, frame);
    let metrics = i.frame_font_metrics.get(&frame.borrow().id);
    let display_property = i.q_soft("display");
    let close_property = i.q_soft("close-tab");
    let mut glyphs = Vec::<Glyph>::new();
    let mut last_replacement = Value::Nil;
    for (index, character) in caption.borrow().chars().enumerate() {
        let mut mix = base;
        let mut display = Value::Nil;
        let mut close = false;
        for (start, end, plist) in i.str_props(caption) {
            if index < *start || index >= *end {
                continue;
            }
            for pair in plist.chunks_exact(2) {
                let Value::Sym(property) = pair[0] else {
                    continue;
                };
                if property == faces.face || property == faces.font_lock_face {
                    mix.merge(&faces.face_value(i, &pair[1], 0));
                } else if Some(property) == display_property {
                    display = pair[1].clone();
                } else if Some(property) == close_property {
                    close = pair[1].truthy();
                }
            }
        }
        let style = mix.finish();
        let font_height = style.font_height.map_or(base_height, usize::from);
        let height = (line
            .saturating_mul(font_height)
            .saturating_add(base_height / 2)
            / base_height)
            .max(1);
        let border = style
            .box_style
            .map_or(0, |style| style.horizontal_width.max(0) as usize);
        let height = height.saturating_add(border * 2);
        let make_glyph = |character: char| {
            let width = metrics
                .and_then(|metrics| {
                    metrics.glyph_widths_64.get(&FontGlyphKey {
                        style: font_at_style(faces, style),
                        character,
                    })
                })
                .map(|pixels| (*pixels as usize + 32) / 64)
                .unwrap_or_else(|| {
                    col.saturating_mul(display_char_width(character))
                        .saturating_mul(font_height)
                        .saturating_add(base_height / 2)
                        / base_height
                });
            Glyph {
                character,
                style,
                width,
                height,
                close,
                left_inset: 0,
                box_width: 0,
                space: None,
                relative_character: None,
                image: None,
            }
        };
        if display.truthy() && crate::lisp::eq_values(&display, &last_replacement) {
            continue;
        }
        last_replacement = Value::Nil;
        if let Some(mut glyph) = display_glyph(
            i,
            &display,
            make_glyph(' '),
            buffer,
            font_height,
            width,
            col,
        ) {
            if let Value::Str(text) = &display {
                glyphs.extend(
                    text.borrow()
                        .chars()
                        .map(|character| make_glyph(character.unicode().unwrap_or('\u{fffd}'))),
                );
            } else {
                if glyph.space.is_some_and(DisplaySpace::relative) {
                    let source = character.unicode().unwrap_or('\u{fffd}');
                    glyph.relative_character = Some(source);
                    glyph.width = make_glyph(source).width;
                }
                glyph.height = glyph.height.max(height);
                glyphs.push(glyph);
            }
            last_replacement = display;
        } else {
            glyphs.push(make_glyph(character.unicode().unwrap_or('\u{fffd}')));
        }
    }
    for index in 0..glyphs.len() {
        let Some(style) = glyphs[index].style.box_style else {
            continue;
        };
        let border = usize::from(style.vertical_width.unsigned_abs());
        let starts = index == 0 || glyphs[index - 1].style.box_style != Some(style);
        let ends = index + 1 == glyphs.len() || glyphs[index + 1].style.box_style != Some(style);
        glyphs[index].left_inset = border * usize::from(starts);
        glyphs[index].box_width = border * (usize::from(starts) + usize::from(ends));
        glyphs[index].width = glyphs[index].width.saturating_add(glyphs[index].box_width);
    }
    glyphs
}

fn display_glyph(
    i: &Interp,
    display: &Value,
    mut glyph: Glyph,
    buffer: usize,
    font_height: usize,
    width: usize,
    col: usize,
) -> Option<Glyph> {
    if matches!(display, Value::Str(_)) {
        return Some(glyph);
    }
    let Value::Cons(spec) = display else {
        return None;
    };
    let spec = spec.borrow();
    let Value::Sym(kind) = spec.car else {
        return None;
    };
    match i.symbol_name(kind).as_str() {
        "space" => {
            glyph.space = Some(DisplaySpace::new(i, &spec.cdr, width, col));
        }
        "image" => {
            let image = toolbar_grid_image(i, display, buffer, font_height as u16)?;
            let (horizontal, vertical) = image_margins(i, display);
            glyph.width = image.width?.saturating_add(horizontal.saturating_mul(2));
            glyph.height = image
                .height?
                .saturating_add(vertical.saturating_mul(2))
                .saturating_add(
                    glyph
                        .style
                        .box_style
                        .map_or(0, |style| style.horizontal_width.max(0) as usize * 2),
                );
            glyph.image = Some(Box::new((image, horizontal)));
        }
        _ => return None,
    }
    Some(glyph)
}

fn bar_glyphs(
    i: &Interp,
    frame: &FrameRef,
    faces: &mut FaceCtx,
    items: &[PreparedTabBarItem],
    width: usize,
) -> Vec<(usize, Glyph)> {
    let buffer = frame.borrow().selected.borrow().buffer;
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| !item.close)
        .flat_map(|(index, item)| {
            caption_glyphs(i, frame, faces, item, width, buffer)
                .into_iter()
                .map(move |glyph| (index, glyph))
        })
        .collect()
}

fn layout(glyphs: Vec<(usize, Glyph)>, width: usize, truncate: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut row = Row::default();
    for (item_index, mut glyph) in glyphs {
        if let Some(space) = &glyph.space {
            let reference = glyph.width.saturating_sub(glyph.box_width);
            let advance = space.advance(row.width, width, reference);
            glyph.width = advance.saturating_add(glyph.box_width).min(width);
        }
        if glyph.character == '\n' || row.width.saturating_add(glyph.width) > width {
            let filled = !row.glyphs.is_empty();
            if filled {
                rows.push(std::mem::take(&mut row));
            }
            if truncate && filled {
                return rows;
            }
            if glyph.character == '\n' || glyph.width > width {
                continue;
            }
        }
        row.width = row.width.saturating_add(glyph.width);
        row.height = row.height.max(glyph.height);
        row.glyphs.push((item_index, glyph));
    }
    if !row.glyphs.is_empty() {
        rows.push(row);
    }
    rows
}

pub(in crate::frontend) fn measure_native_tab_bar(
    i: &mut Interp,
    frame: &FrameRef,
    items: &[PreparedTabBarItem],
    truncate: bool,
) -> ns_frame::TabBarSize {
    let width = native_tab_bar_width(i, frame);
    let mut faces = FaceCtx::new(i, Some(frame));
    faces.default_style = Some(faces.builtin(i, "default", 0).finish());
    let mut glyphs = bar_glyphs(i, frame, &mut faces, items, width);
    let keys = glyphs
        .iter()
        .filter_map(|(_, glyph)| glyph.font_key(&faces));
    if ensure_frame_glyph_metrics(i, frame, keys)
        && let Some(metrics) = i.frame_font_metrics.get(&frame.borrow().id)
    {
        for (_, glyph) in &mut glyphs {
            if let Some(key) = glyph.font_key(&faces)
                && let Some(advance) = metrics.glyph_widths_64.get(&key)
            {
                glyph.width = ((*advance as usize + 32) / 64).saturating_add(glyph.box_width);
            }
        }
    }
    let rows = layout(glyphs, width, truncate);
    ns_frame::TabBarSize {
        rows: rows.len(),
        pixels: rows
            .iter()
            .map(|row| row.height)
            .fold(0, usize::saturating_add),
    }
}

pub(super) struct RenderedRow {
    pub(super) layout: GridTabBarRow,
    pub(super) text: String,
    pub(super) styles: Vec<CellStyle>,
    pub(super) height: usize,
}

pub(super) fn render(
    i: &Interp,
    frame: &FrameRef,
    faces: &mut FaceCtx,
    bar: &crate::frontend::menu_commands::PreparedTabBar,
    first_row: usize,
    row_count: usize,
    images: &mut Vec<GridImage>,
) -> (Vec<RenderedRow>, Vec<GridTabBarItem>) {
    let width = native_tab_bar_width(i, frame);
    let col = frame_char_width(i, frame);
    let mut background = faces.builtin(i, "default", 0);
    background.merge(&faces.builtin(i, "tab-bar", 0));
    let background = background.finish();
    let mut items = Vec::new();
    let mut rendered = Vec::new();
    let rows = layout(
        bar_glyphs(i, frame, faces, &bar.items, width),
        width,
        bar.truncate,
    );
    for (row, contents) in rows
        .into_iter()
        .chain(std::iter::repeat_with(Row::default))
        .take(row_count)
        .enumerate()
    {
        let row = first_row.saturating_add(row);
        let mut text = String::new();
        let mut styles = Vec::new();
        let mut positions = Vec::new();
        let mut image_positions = Vec::new();
        let mut x = 0usize;
        let mut runs = Vec::<((usize, bool), usize, usize, usize, usize)>::new();
        for (index, glyph) in contents.glyphs {
            let start = text.len();
            positions.push((start, x));
            text.push(glyph.character);
            styles.push(glyph.style);
            let end = text.len();
            let right = x.saturating_add(glyph.width);
            if let Some((key, _, run_end, _, run_right)) = runs.last_mut()
                && *key == (index, glyph.close)
            {
                *run_end = end;
                *run_right = right;
            } else {
                runs.push(((index, glyph.close), start, end, x, right));
            }
            if let Some(image) = glyph.image {
                let (mut image, margin) = *image;
                image.row = row;
                image.column = image_positions.len();
                image_positions.push((
                    images.len(),
                    x.saturating_add(glyph.left_inset).saturating_add(margin),
                ));
                images.push(image);
            }
            x = right;
        }
        for ((index, close), start, end, left, right) in runs {
            if left == right {
                continue;
            }
            let item = &bar.items[index];
            let (command, command_id, argument) = if close && let Some(tab) = item.tab_index {
                let binding = bar
                    .items
                    .iter()
                    .find(|item| item.close && item.tab_index == Some(tab));
                let command = binding
                    .and_then(|item| item.item.command.clone())
                    .unwrap_or_else(|| "tab-bar-close-tab".to_owned());
                let command_id = binding.and_then(|item| item.item.command_id.clone());
                (
                    command,
                    command_id,
                    binding.and_then(|item| item.argument).or(Some(tab)),
                )
            } else if item.item.command.is_some()
                || item.item.command_id.is_some()
                || item.tab_index.is_some()
            {
                let command = item.item.command.clone().unwrap_or_else(|| {
                    item.tab_index
                        .map_or_else(String::new, |_| "tab-bar-select-tab".to_owned())
                });
                (
                    command,
                    item.item.command_id.clone(),
                    item.argument.or(item.tab_index),
                )
            } else {
                continue;
            };
            items.push(GridTabBarItem {
                row,
                byte_range: Some((start, end)),
                left: left / col,
                width: (right - left).div_ceil(col),
                command,
                command_id,
                argument,
            });
        }
        positions.push((text.len(), x));
        if x < width {
            text.push(' ');
            styles.push(background);
            positions.push((text.len(), width));
        }
        rendered.push(RenderedRow {
            layout: GridTabBarRow {
                row,
                positions,
                image_positions,
            },
            text,
            styles,
            height: contents.height,
        });
    }
    (rendered, items)
}
