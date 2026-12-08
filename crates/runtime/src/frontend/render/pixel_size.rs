use super::{
    Baseline, BoxStyle, CellStyle, DisplayReplacement, DisplaySpace, DisplayText, FaceCtx, FontGlyphKey,
    FrameFontMetrics, GlyphHeight, LineExtents, LineHeightProperty, MouseObject, MouseObjectSource, Visibility,
    buffer_setting, ctl_arrow_replacement, display_char_width, display_replacement_span,
    display_space_height, display_table_replacement, ensure_frame_glyph_metrics, font_at_style,
    display_text_from_string, image_visible_dimensions, line_height_at_pos, line_spacing_at_pos,
    line_spacing_pixels, nonempty_display_string, overlay_strings_at, prefix_value_at_pos, raw_byte_replacement, wrap_prefix_changes,
    static_composition, style_at_pos, visibility_at_pos, window_faces,
};
use crate::editor::{frame_char_height, frame_char_width, frame_of_window, win_body_width};
use crate::lisp::{
    Flow, Interp, Value,
    builtins::misc::CompositionPixelCluster,
    value::{BufferRef, EmacsChar, WindowRef},
};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::rc::Rc;

enum Advance {
    Text(TextAdvance),
    Image(usize),
    Space {
        space: DisplaySpace,
        reference: Option<TextAdvance>,
    },
    Tab(TextAdvance),
    Newline {
        height: Option<LineHeightProperty>,
        spacing: Option<usize>,
    },
}

struct TextAdvance {
    glyph: FontGlyphKey,
    fallback: usize,
}

impl TextAdvance {
    fn width(&self, metrics: Option<&FrameFontMetrics>) -> usize {
        metrics
            .and_then(|metrics| metrics.glyph_widths_64.get(&self.glyph))
            .map_or(self.fallback, |width| ((*width as usize) + 32) / 64)
    }
}

struct Glyph {
    advance: Advance,
    height: GlyphHeight,
    border: Option<BoxStyle>,
    continuation_prefix: Option<usize>,
    line_prefix: bool,
    word_width: Option<WordWidth>,
    word_wrap: bool,
    native_tab_line: bool,
}

enum WordWidth {
    Pixels(usize),
    Tabs {
        before: usize,
        after: Box<[(usize, usize)]>,
    },
}

impl WordWidth {
    fn advance(&self, mut row: Row, continued_width: usize, options: LayoutOptions<'_>) -> usize {
        match self {
            Self::Pixels(width) => *width,
            Self::Tabs { before, after } => {
                let start = row.width;
                row.width = row.width.saturating_add(*before);
                for &(space, width) in after.iter().rev() {
                    row.width = row.width.saturating_add(native_tab_advance(row, continued_width, space, options));
                    row.width = row.width.saturating_add(width);
                }
                row.width.saturating_sub(start)
            }
        }
    }
}

#[derive(Default)]
struct WordWidthBuilder {
    pixels: usize,
    after_tabs: Vec<(usize, usize)>,
}

impl WordWidthBuilder {
    fn prepend(&mut self, glyph: &Glyph, metrics: Option<&FrameFontMetrics>) {
        if let Advance::Tab(space) = &glyph.advance {
            self.after_tabs.push((space.width(metrics), std::mem::take(&mut self.pixels)));
        } else {
            self.pixels = self.pixels.saturating_add(glyph.width_in_word(metrics));
        }
    }

    fn take(&mut self) -> WordWidth {
        let pixels = std::mem::take(&mut self.pixels);
        if self.after_tabs.is_empty() {
            WordWidth::Pixels(pixels)
        } else {
            WordWidth::Tabs { before: pixels, after: std::mem::take(&mut self.after_tabs).into_boxed_slice() }
        }
    }
}

struct WordCategories<Lookup> {
    lookup: Option<Lookup>,
    flags: HashMap<char, (bool, bool)>,
}

impl<Lookup: Fn(EmacsChar, u8) -> bool> WordCategories<Lookup> {
    fn flags(&mut self, character: char) -> (bool, bool) {
        *self.flags.entry(character).or_insert_with(|| {
            let character = EmacsChar::from(character);
            super::word_wrap_character_flags(character, |category| self.lookup.as_ref()
                .is_some_and(|lookup| lookup(character, category)))
        })
    }

    fn boundary(&mut self, left: &Glyph, right: &Glyph) -> bool {
        !left.line_prefix && right.is_word_character()
            && left.text_character().is_some_and(|character| self.flags(character).1)
            && right.text_character().is_none_or(|character| self.flags(character).0)
    }
}

struct StartingDisplayString {
    glyphs: Range<usize>,
    replacement: Option<Range<usize>>,
    has_newline: bool,
}

impl Glyph {
    fn composition(layout: &static_composition::NativeComposition, style: CellStyle) -> Self {
        Self {
            advance: Advance::Image(layout.width),
            height: GlyphHeight::Stretch {
                height: layout.layout.ascent.saturating_add(layout.layout.descent),
                ascent: Some(layout.layout.ascent),
            },
            border: style.box_style,
            continuation_prefix: None,
            line_prefix: false,
            word_width: None,
            word_wrap: false,
            native_tab_line: false,
        }
    }

    fn automatic(layout: &CompositionPixelCluster, style: CellStyle) -> Self {
        Self {
            advance: Advance::Image(layout.width),
            height: GlyphHeight::Stretch {
                height: layout.ascent.saturating_add(layout.descent),
                ascent: Some(layout.ascent),
            },
            border: style.box_style,
            continuation_prefix: None,
            line_prefix: false,
            word_width: None,
            word_wrap: false,
            native_tab_line: false,
        }
    }
}

struct TextMetrics {
    cell: usize,
    line: usize,
    point_size: usize,
    terminal: bool,
}

impl TextMetrics {
    fn height(&self, style: CellStyle) -> usize {
        if self.terminal {
            return 1;
        }
        let font = style.font_height.map_or(self.point_size, usize::from);
        let line = self
            .line
            .saturating_mul(font)
            .saturating_add(self.point_size / 2)
            / self.point_size;
        line.max(1).saturating_add(
            style
                .box_style
                .map_or(0, BoxStyle::line_height_padding),
        )
    }

    fn glyph(&self, ctx: &FaceCtx, style: CellStyle, character: char) -> Glyph {
        let advance = match character {
            '\n' => Advance::Newline {
                height: None,
                spacing: None,
            },
            '\t' => Advance::Tab(self.text_advance(ctx, style, ' ')),
            character => Advance::Text(self.text_advance(ctx, style, character)),
        };
        Glyph {
            advance,
            height: GlyphHeight::Ordinary(self.height(style)),
            border: if self.terminal { None } else { style.box_style },
            continuation_prefix: None,
            line_prefix: false,
            word_width: None,
            word_wrap: false,
            native_tab_line: false,
        }
    }

    fn text_advance(&self, ctx: &FaceCtx, style: CellStyle, character: char) -> TextAdvance {
        let font_size = if self.terminal { self.point_size } else {
            style.font_height.map_or(self.point_size, usize::from)
        };
        TextAdvance {
            glyph: FontGlyphKey {
                style: font_at_style(ctx, style),
                character,
            },
            fallback: self.cell
                .saturating_mul(display_char_width(character))
                .saturating_mul(font_size)
                .saturating_add(self.point_size / 2) / self.point_size,
        }
    }

    fn display_glyph(&self, i: &Interp, ctx: &FaceCtx, mut style: CellStyle, character: char) -> Glyph {
        if self.terminal {
            return self.glyph(ctx, style, character);
        }
        let tab = character == '\t';
        if tab {
            style.box_style = None;
            style.font_height = style.font_height.map(super::appkit_tab_font_height);
        }
        let mut glyph = self.glyph(ctx, style, character);
        let styled_tab = tab && ctx.default_style.is_some_and(|default| {
            font_at_style(ctx, style) != font_at_style(ctx, default)
        });
        if (!character.is_ascii() || styled_tab)
            && let Some(vertical) = static_composition::display_font_line(i, ctx, if tab { ' ' } else { character }, style)
        {
            glyph.height = GlyphHeight::Stretch { height: vertical.height(), ascent: Some(vertical.ascent) };
        }
        glyph
    }

    fn append_display_text(&self, i: &Interp, ctx: &FaceCtx, base: CellStyle, text: &DisplayText, glyphs: &mut Vec<Glyph>) {
        glyphs.extend(text.atoms().map(|atom| {
            let style = text.face_styles[atom.range.start].overlay_on(base);
            atom.composition.map_or_else(
                || self.display_glyph(i, ctx, style, atom.character),
                |composition| Glyph::composition(&composition.layout, style),
            )
        }));
    }

}

pub(crate) fn graphical_buffer_pixel_size(
    i: &mut Interp,
    window: &WindowRef,
    buffer: &BufferRef,
    max_x: &Value,
    max_y: &Value,
) -> Result<Option<(i128, usize)>, Flow> {
    window_text_layout_pixel_size(i, window, buffer, None, max_x, max_y, false, false)
}

pub(crate) fn window_layout_pixel_size(
    i: &mut Interp,
    window: &WindowRef,
    range: Range<usize>,
    max_x: &Value,
    max_y: &Value,
    ignore_last_line: bool,
) -> Result<Option<(i128, usize)>, Flow> {
    let Some(buffer) = i.buffers.get(window.borrow().buffer) else { return Ok(None) };
    window_text_layout_pixel_size(
        i,
        window,
        &buffer,
        Some(range),
        max_x,
        max_y,
        ignore_last_line,
        true,
    )
}

fn window_text_layout_pixel_size(
    i: &mut Interp,
    window: &WindowRef,
    buffer: &BufferRef,
    range: Option<Range<usize>>,
    max_x: &Value,
    max_y: &Value,
    ignore_last_line: bool,
    allow_terminal: bool,
) -> Result<Option<(i128, usize)>, Flow> {
    let Some(frame) = frame_of_window(i, window) else { return Ok(None) };
    let terminal = !crate::editor::frame_is_graphical(i, &frame);
    if terminal && !allow_terminal {
        return Ok(None);
    }
    let native_layout = crate::editor::ns_frame::has_native_layout(&frame);
    let buffer_id = buffer.borrow().id;
    let horizontal_clip = {
        let window = window.borrow();
        let frame = frame.borrow();
        let root_width = frame.root.as_ref().map_or(frame.width, |root| root.borrow().width);
        window.hscroll != 0 || super::truncate_for_partial_width(i, buffer_id, window.width, root_width)
    };
    let truncate_lines = if terminal {
        let symbol = i.q("truncate-lines");
        i.symbol_value_in_buffer(symbol, buffer_id)
    } else {
        buffer_setting(i, "truncate-lines", buffer_id)
    };
    let truncate = truncate_lines.truthy() || (terminal && horizontal_clip);
    let wrap_layout = (native_layout || terminal) && !truncate && !horizontal_clip;
    let word_wrap = wrap_layout && buffer_setting(i, "word-wrap", buffer_id).truthy();
    let native_tabs = native_layout && wrap_layout;
    let (layout_start, layout_end, range, text, following_char, starts_at_newline, has_source_newline, preceding_tab_line) = {
        let buffer = buffer.borrow();
        let range = range.unwrap_or(buffer.begv..buffer.text_len());
        let expanded_bounds = |position| {
            static_composition::display_line_bounds(i, &buffer.text, buffer.begv..buffer.zv, position)
        };
        let mut layout_start = if native_layout { expanded_bounds(range.start).start }
            else { buffer.text.line_start(buffer.text.line_of_pos(range.start)).max(buffer.begv) };
        let preceding_tab_line = if native_tabs
            && range.start == layout_start && layout_start > buffer.begv
            && buffer.text.char_at(layout_start - 1) == '\n'
            && (word_wrap || {
                let (left, right) = crate::editor::native_window_text_edges(i, &frame, window);
                super::buffer_tab_width(i, buffer_id).saturating_mul(frame_char_width(i, &frame).max(1))
                    > (right - left).max(0) as usize
            })
        {
            let previous_start = expanded_bounds(layout_start - 1).start;
            let has_tab = (previous_start..layout_start).any(|position| buffer.text.char_at(position) == '\t');
            if has_tab {
                layout_start = previous_start;
            }
            has_tab
        } else {
            false
        };
        let following_char = (range.end < buffer.zv).then(|| buffer.text.char_at(range.end));
        let text = buffer.text.substring(layout_start, range.end);
        let layout_end = if native_layout { expanded_bounds(range.end).end }
            else { buffer.text.line_end(range.end).min(buffer.zv) }.max(range.end);
        let starts_at_newline = range.start < buffer.zv && buffer.text.char_at(range.start) == '\n';
        let has_source_newline = buffer.text.line_end(range.start) < buffer.zv;
        (layout_start, layout_end, range, text, following_char, starts_at_newline, has_source_newline, preceding_tab_line)
    };
    let automatic = if native_layout {
        super::automatic_composition::measure(
            i, window, buffer_id, layout_start..layout_end, range.end.saturating_add(1), false,
        )?
    } else {
        BTreeMap::new()
    };
    let mut ctx = FaceCtx::new(i, Some(&frame));
    let default = ctx.builtin(i, "default", 0).finish();
    ctx.default_style = Some(default);
    let faces = window_faces(i, &mut ctx, buffer, &Value::Window(window.clone()), None);
    let compositions = if native_layout {
        static_composition::for_range(
            i, &frame, &mut ctx, &faces, &mut static_composition::NativeCompositionFonts::default(),
            layout_start..layout_end,
        )
    } else {
        Default::default()
    };
    let metrics = TextMetrics {
        cell: frame_char_width(i, &frame).max(1),
        line: frame_char_height(i, &frame).max(1),
        point_size: usize::from(default.font_height.unwrap_or(140)).max(1),
        terminal,
    };
    let pixels = |limit: &Value| {
        limit
            .int()
            .filter(|value| (0..=i128::from(i32::MAX)).contains(value))
            .map(|value| value as usize)
    };
    let body_width = if native_layout {
        crate::editor::native_window_pixel_bounds(i, &frame, window, true)
            .ok()
            .map(|(left, _, right, _)| (right - left).max(0) as usize)
    } else {
        None
    }
    .unwrap_or_else(|| win_body_width(i, window).saturating_mul(metrics.cell));
    let body_width = if terminal {
        body_width.saturating_sub(1).saturating_add(window.borrow().hscroll)
    } else {
        body_width
    };
    let requested_width = if max_x.is_nil() {
        body_width
    } else {
        pixels(max_x).unwrap_or(i32::MAX as usize)
    };
    let width = if terminal { requested_width.max(1) } else { requested_width };
    let height = HeightLimit {
        pixels: if max_y.is_nil() {
            usize::MAX
        } else {
            pixels(max_y).unwrap_or(0)
        },
        include_partial_row_width: !max_x.is_nil(),
    };
    let tab_width = super::buffer_tab_width(i, buffer_id);
    let ctl_arrow = buffer_setting(i, "ctl-arrow", buffer_id).truthy();
    let mut word_categories = WordCategories {
        lookup: (word_wrap && buffer_setting(i, "word-wrap-by-category", buffer_id).truthy())
            .then(|| crate::editor::re_category_in_buffer(i, buffer_id)),
        flags: HashMap::new(),
    };
    let mut spacing_value = buffer_setting(i, "line-spacing", buffer_id);
    if spacing_value.is_nil()
        && let Some(parameter) = i.q_soft("line-spacing")
    {
        spacing_value = crate::lisp::eval::plist_get(&frame.borrow().params, parameter);
    }
    let spacing = if terminal { 0 } else {
        line_spacing_pixels(&spacing_value, metrics.line).unwrap_or(0)
    };
    let mut glyphs = Vec::<Glyph>::new();
    let mut prefix_len = 0;
    let mut drawing_ellipsis = false;
    let mut at_line_start = true;
    let native_overlay_strings = (native_layout || terminal) && !faces.overlay_strings.is_empty();
    let before = i.q_soft("before-string");
    let mut starting_string = None;
    let mut first_source_newline = None;
    let mut automatic_end = layout_start;
    let mut starting_automatic = None;
    let window_value = Value::Window(window.clone());
    let append_line_prefix = |i: &Interp, ctx: &mut FaceCtx, position, glyphs: &mut Vec<Glyph>| {
        let prefix = prefix_value_at_pos(i, buffer_id, &window_value, position, "line-prefix");
        if nonempty_display_string(&prefix)
            && let Value::Str(string) = &prefix
        {
            let display = display_text_from_string(i, ctx, string, false).0;
            let first = glyphs.len();
            metrics.append_display_text(i, ctx, default, &display, glyphs);
            for glyph in &mut glyphs[first..] {
                glyph.line_prefix = true;
            }
        }
    };
    let mut continuations = Vec::<Vec<Glyph>>::new();
    let mut continuation_strings = HashMap::new();
    let mut continuation_changes = if wrap_layout {
        wrap_prefix_changes(i, buffer, &window_value, layout_start, if word_wrap { layout_end } else { range.end })
    } else {
        Vec::new()
    }.into_iter().peekable();
    let mut cached_continuation = None;
    let mut continuation_at = |ctx: &mut FaceCtx, position| {
        if continuation_changes.next_if(|&change| change <= position).is_none() {
            return cached_continuation;
        }
        while continuation_changes.next_if(|&change| change <= position).is_some() {}
        let Value::Str(string) = prefix_value_at_pos(i, buffer_id, &window_value, position, "wrap-prefix") else {
            cached_continuation = None;
            return None;
        };
        if string.borrow().is_empty() {
            cached_continuation = None;
            return None;
        }
        cached_continuation = Some(*continuation_strings.entry(Rc::as_ptr(&string)).or_insert_with(|| {
            let display = display_text_from_string(i, ctx, &string, false).0;
            let index = continuations.len();
            let mut glyphs = Vec::new();
            metrics.append_display_text(i, ctx, default, &display, &mut glyphs);
            continuations.push(glyphs);
            index
        }));
        cached_continuation
    };
    let mut continuation_start = 0;
    let mut continuation = None;
    for (offset, character) in text.chars().enumerate() {
        for glyph in &mut glyphs[continuation_start..] {
            glyph.continuation_prefix = continuation;
        }
        continuation_start = glyphs.len();
        let position = layout_start + offset;
        if position < automatic_end {
            continue;
        }
        let glyph_start = glyphs.len();
        let style = style_at_pos(i, &mut ctx, &faces, position);
        if native_layout && at_line_start {
            append_line_prefix(i, &mut ctx, position, &mut glyphs);
            continuation_start = glyphs.len();
        }
        at_line_start = false;
        continuation = continuation_at(&mut ctx, position);
        if native_overlay_strings {
            for display in overlay_strings_at(&faces, position) {
                let start = glyphs.len();
                metrics.append_display_text(i, &ctx, style, &display, &mut glyphs);
                if position == range.start && starting_string.is_none()
                    && matches!(display.mouse_objects.first(), Some(Some(MouseObject::String {
                        source: MouseObjectSource::OverlayProperty { property, .. }, ..
                    })) if Some(*property) == before)
                {
                    starting_string = Some(StartingDisplayString {
                        glyphs: start..glyphs.len(), replacement: None, has_newline: display.contains_newline(),
                    });
                }
            }
            if position == range.start && position > layout_start {
                prefix_len = glyphs.len();
            }
        }
        match visibility_at_pos(i, &faces, position) {
            Visibility::Hidden => continue,
            Visibility::Ellipsis => {
                if !drawing_ellipsis {
                    glyphs.extend("...".chars().map(|ch| metrics.glyph(&ctx, style, ch)));
                }
                drawing_ellipsis = true;
                if position < range.start {
                    prefix_len = glyphs.len();
                }
                continue;
            }
            Visibility::Visible => drawing_ellipsis = false,
        }
        let span = display_replacement_span(&faces, position);
        if let Some(composition) = automatic.get(&position)
            && !compositions.contains_key(&position)
            && span.is_none()
            && composition.source.clone().all(|source| {
                visibility_at_pos(i, &faces, source) == Visibility::Visible
                    && display_replacement_span(&faces, source).is_none()
                    && !compositions.contains_key(&source)
                    && (source == position || !faces.overlay_strings.contains_key(&source))
            })
        {
            let index = glyphs.len();
            glyphs.push(Glyph::automatic(composition, style));
            automatic_end = composition.source.end;
            if position < range.start {
                prefix_len = glyphs.len();
                if range.start < automatic_end {
                    starting_automatic = Some((composition, index));
                }
            }
            continue;
        }
        let replacement = compositions.get(&position)
            .map(|layout| DisplayReplacement::NativeComposition(layout.clone()))
            .or_else(|| span.map(|(start, _, replacement)| {
                if start == position {
                    replacement.clone()
                } else {
                    DisplayReplacement::Hidden
                }
            }))
            .or_else(|| display_table_replacement(i, buffer_id, &faces, character))
            .or_else(|| raw_byte_replacement(i, buffer_id, character))
            .or_else(|| ctl_arrow_replacement(character, ctl_arrow));
        let starting_replacement = if native_layout && starting_string.is_none()
            && replacement.as_ref().is_some_and(DisplayReplacement::is_text)
            && let Some((start, end, source)) = span
            && start == position && (start..end).contains(&range.start) && source.is_text()
        {
            Some((start..end, source.contains_newline(), glyphs.len()))
        } else {
            None
        };
        match replacement {
            None => {
                let character = character.unicode().unwrap_or('\u{fffd}');
                let mut glyph = if native_layout {
                    metrics.display_glyph(i, &ctx, style, character)
                } else {
                    metrics.glyph(&ctx, style, character)
                };
                if let Advance::Newline {
                    height,
                    spacing: line_spacing,
                } = &mut glyph.advance
                {
                    at_line_start = true;
                    if position >= range.start && first_source_newline.is_none() {
                        first_source_newline = Some(glyphs.len());
                    }
                    if !terminal {
                        *height = line_height_at_pos(i, &faces, &mut ctx, position, metrics.line);
                        *line_spacing = Some(line_spacing_at_pos(
                            i, &faces, position, spacing, metrics.line,
                        ));
                    }
                }
                glyphs.push(glyph);
            }
            Some(DisplayReplacement::Text(text)) => {
                glyphs.extend(text.chars().map(|ch| metrics.display_glyph(i, &ctx, style, ch)));
            }
            Some(DisplayReplacement::GlyphlessText(text, style)) => {
                glyphs.extend(text.chars().map(|ch| metrics.glyph(&ctx, style, ch)));
            }
            Some(DisplayReplacement::StyledText(text)) => {
                metrics.append_display_text(i, &ctx, style, &text, &mut glyphs);
            }
            Some(DisplayReplacement::Space { spec, .. }) => {
                let space = DisplaySpace::new(i, &spec, width, metrics.cell);
                let reference = space.relative().then(|| {
                    metrics.text_advance(&ctx, style, character.unicode().unwrap_or('\u{fffd}'))
                });
                glyphs.push(Glyph {
                    advance: Advance::Space { space, reference },
                    height: display_space_height(i, &spec, metrics.height(style), metrics.line),
                    border: style.box_style,
                    continuation_prefix: None,
                    line_prefix: false,
                    word_width: None,
                    word_wrap: false,
                    native_tab_line: false,
                });
            }
            Some(DisplayReplacement::Image {
                width,
                height,
                margins,
                intrinsic_width,
                intrinsic_height,
                slice,
                ..
            }) => {
                let (width, height) = image_visible_dimensions(
                    width,
                    height,
                    intrinsic_width,
                    intrinsic_height,
                    slice,
                );
                glyphs.push(Glyph {
                    advance: Advance::Image(
                        width
                            .unwrap_or(metrics.cell)
                            .saturating_add(margins.0.saturating_mul(2)),
                    ),
                    height: GlyphHeight::Ordinary(metrics.height(style).max(
                        height.unwrap_or(metrics.line).saturating_add(margins.1.saturating_mul(2)),
                    )),
                    border: style.box_style,
                    continuation_prefix: None,
                    line_prefix: false,
                    word_width: None,
                    word_wrap: false,
                    native_tab_line: false,
                });
            }
            Some(DisplayReplacement::CompositionDefault(columns)) => glyphs.push(Glyph {
                advance: Advance::Image(columns.saturating_mul(metrics.cell)),
                height: GlyphHeight::Ordinary(metrics.height(style)),
                border: style.box_style,
                continuation_prefix: None,
                line_prefix: false,
                word_width: None,
                word_wrap: false,
                native_tab_line: false,
            }),
            Some(DisplayReplacement::NativeComposition(composition)) => glyphs.push(Glyph::composition(&composition, style)),
            Some(DisplayReplacement::Fringe(_) | DisplayReplacement::Hidden) => {}
        }
        if let Some((source, has_newline, first)) = starting_replacement {
            starting_string = Some(StartingDisplayString {
                glyphs: first..glyphs.len(), replacement: Some(source), has_newline,
            });
        }
        if glyphs.len() != glyph_start {
            let string_end = span
                .filter(|(start, _, replacement)| {
                    *start == position
                        && matches!(
                            replacement,
                            DisplayReplacement::Text(_) | DisplayReplacement::StyledText(_)
                        )
                })
                .map(|(_, end, _)| end);
            if !native_layout && string_end.is_some_and(|end| range.end < end) {
                glyphs.truncate(glyph_start.saturating_add(range.end - position));
            }
            if position < range.start {
                prefix_len = if string_end.is_some_and(|end| range.start < end) {
                    glyphs.len().min(glyph_start + range.start - position)
                } else {
                    glyphs.len()
                };
            }
        }
    }
    for glyph in &mut glyphs[continuation_start..] {
        glyph.continuation_prefix = continuation;
    }
    if native_layout && at_line_start {
        append_line_prefix(i, &mut ctx, range.end, &mut glyphs);
    }
    if native_overlay_strings {
        let after = i.q_soft("after-string");
        for display in overlay_strings_at(&faces, range.end) {
            if matches!(display.mouse_objects.first(), Some(Some(MouseObject::String {
                source: MouseObjectSource::OverlayProperty { property, .. }, ..
            })) if Some(*property) == after) {
                let style = style_at_pos(i, &mut ctx, &faces, range.end);
                metrics.append_display_text(i, &ctx, style, &display, &mut glyphs);
            }
        }
    }
    let mut following_glyph = following_char.and_then(|ch| ch.unicode()).filter(|ch| *ch != '\n')
        .map(|character| {
            let style = style_at_pos(i, &mut ctx, &faces, range.end);
            let mut glyph = automatic.get(&range.end).map_or_else(
                || metrics.display_glyph(i, &ctx, style, character),
                |composition| Glyph::automatic(composition, style),
            );
            glyph.continuation_prefix = continuation_at(&mut ctx, range.end);
            glyph
        });
    if native_tabs {
        let following_tab = || {
            following_glyph.as_ref().is_some_and(|glyph| matches!(glyph.advance, Advance::Tab(_)))
                || (native_tabs && range.end < layout_end && {
                    let buffer = buffer.borrow();
                    (range.end..layout_end).any(|position| buffer.text.char_at(position) == '\t')
                })
        };
        let mut last_has_tab = false;
        for (index, line) in glyphs.rsplit_mut(|glyph| matches!(glyph.advance, Advance::Newline { .. })).enumerate() {
            let has_tab = line.iter().any(|glyph| matches!(glyph.advance, Advance::Tab(_)))
                || index == 0 && following_tab();
            if index == 0 {
                last_has_tab = has_tab;
            }
            if has_tab {
                for glyph in line {
                    glyph.native_tab_line = true;
                }
            }
        }
        if last_has_tab && let Some(glyph) = &mut following_glyph {
            glyph.native_tab_line = true;
        }
    }
    // Row motion may move past TO while locating the screen row for FROM.
    let tab_needs_tail = word_wrap && (preceding_tab_line
        || glyphs[..prefix_len].iter().any(|glyph| matches!(glyph.advance, Advance::Tab(_)))
        || range.is_empty() && following_glyph.as_ref().is_some_and(|glyph| matches!(glyph.advance, Advance::Tab(_))));
    let mut tail = Vec::new();
    let mut trailing_word_len = 0;
    let mut tail_end = range.end;
    if word_wrap
        && let Some(following) = following_glyph.as_ref()
        && (tab_needs_tail || following.is_word_character() || following.is_word_space())
    {
        let buffer = buffer.borrow();
        let mut in_trailing_word = following.is_word_character() || following.is_word_space();
        let mut previous_breaks = following.text_character().is_some_and(|character| word_categories.flags(character).1);
        let mut position = automatic.get(&range.end)
            .map_or(range.end.saturating_add(1), |composition| composition.source.end);
        while position < layout_end {
            let Some(character) = buffer.text.char_at(position).unicode() else { break };
            let (can_begin, can_end) = word_categories.flags(character);
            in_trailing_word &= !(previous_breaks && can_begin);
            if character == '\n' || !tab_needs_tail && !in_trailing_word {
                break;
            }
            previous_breaks = can_end;
            let style = style_at_pos(i, &mut ctx, &faces, position);
            let (mut glyph, end) = if let Some(composition) = automatic.get(&position) {
                (Glyph::automatic(composition, style), composition.source.end)
            } else {
                (metrics.display_glyph(i, &ctx, style, character), position + 1)
            };
            glyph.continuation_prefix = continuation_at(&mut ctx, position);
            tail.push(glyph);
            trailing_word_len += usize::from(in_trailing_word);
            position = end;
        }
        tail_end = position;
    }
    let (following_newline, tail_at_buffer_end) = {
        let buffer = buffer.borrow();
        let newline = following_char.is_some_and(|character| character == '\n')
            || tab_needs_tail && tail_end == layout_end && tail_end < buffer.zv
                && buffer.text.char_at(tail_end) == '\n';
        (newline, tab_needs_tail && tail_end >= buffer.zv)
    };
    let keys = glyphs.iter().chain(following_glyph.iter()).chain(&tail)
        .chain(continuations.iter().flatten()).filter_map(|glyph| {
        let reference = match &glyph.advance {
            Advance::Text(reference) | Advance::Tab(reference) => reference,
            Advance::Space { reference: Some(reference), .. } => reference,
            _ => return None,
        };
        Some(reference.glyph.clone())
    });
    ensure_frame_glyph_metrics(i, &frame, keys);
    let cached = i.frame_font_metrics.get(&frame.borrow().id);
    if word_wrap {
        if tab_needs_tail {
            mark_word_widths(&mut word_categories, &mut tail, following_glyph.as_ref(), None, &[], cached);
        }
        mark_word_widths(
            &mut word_categories, &mut glyphs, None, following_glyph.as_mut(), &tail[..trailing_word_len], cached,
        );
    }
    let baseline = if glyphs.iter().chain(continuations.iter().flatten())
        .any(|glyph| matches!(glyph.height, GlyphHeight::Stretch { .. }))
    {
        Baseline::native(i, frame.borrow().id, &font_at_style(&ctx, default), metrics.line)
    } else {
        Baseline { ascent: metrics.line, line: metrics.line }
    };
    let right_fringe = window.borrow().fringes
        .and_then(|(_, right, _, _)| right)
        .unwrap_or_else(|| super::frame_fringe_pixels(i, &frame.borrow().params, "right-fringe")) > 0;
    let options = LayoutOptions {
        width,
        height,
        tab_width,
        spacing,
        baseline,
        truncate,
        terminal,
        ignore_last_line,
        stop_at_word_edge: word_wrap && !max_x.is_nil() && right_fringe,
        continuation_prefixes: &[],
    };
    let continuation_options = LayoutOptions {
        width: usize::MAX,
        height: HeightLimit { pixels: usize::MAX, include_partial_row_width: true },
        truncate: true,
        ..options
    };
    let continuation_prefixes = continuations.iter().map(|glyphs| {
        let (_, cursor) = measure(glyphs, cached, continuation_options, Cursor::default(), None, None);
        cursor.row
    }).collect::<Vec<_>>();
    let options = LayoutOptions { continuation_prefixes: &continuation_prefixes, ..options };
    let prefix_options = LayoutOptions {
        width: body_width,
        stop_at_word_edge: false,
        height: HeightLimit {
            pixels: usize::MAX,
            include_partial_row_width: true,
        },
        ..options
    };
    let mut origin_reset = false;
    let mut empty_height = 0;
    if let Some(string) = starting_string {
        // The native iterator reseats to a screen-line start using the
        // window width before applying the caller's X-LIMIT.
        if string.has_newline {
            prefix_len = prefix_len.max(string.glyphs.end);
            origin_reset = true;
            empty_height = usize::from(string.replacement.is_some()) * metrics.line;
        } else if !truncate {
            let (size, _) = measure(
                &glyphs[string.glyphs], cached,
                LayoutOptions { width: usize::MAX, ..prefix_options },
                Cursor::default(), None, None,
            );
            if size.width > body_width {
                if string.replacement.as_ref().is_some_and(|source| {
                    source.start < range.start && range.end <= source.end
                }) {
                    return Ok(Some((0, if ignore_last_line { 0 } else { metrics.line.min(height.pixels) })));
                }
                origin_reset = true;
                prefix_len = first_source_newline.map_or(glyphs.len(), |newline| newline + 1);
                empty_height = usize::from(!has_source_newline) * metrics.line;
            }
        }
    }
    if !max_x.is_nil() && !truncate
        && let Some((composition, index)) = starting_automatic
        && range.start == composition.source.start + 1
    {
        // Reseating just inside the cluster leaves the iterator before
        // its glyph. Measure that glyph if X-LIMIT moves it to a new row.
        let (_, before) = measure(
            &glyphs[..index], cached, prefix_options, Cursor::default(), None, None,
        );
        if before.row.width.saturating_add(composition.width) > width {
            prefix_len = index;
        }
    }
    let (prefix, mut selected) = glyphs.split_at(prefix_len);
    if selected.is_empty() && (!range.is_empty() || prefix.is_empty() || origin_reset)
        && starting_automatic.is_none()
        && !compositions.iter().any(|(&start, composition)| {
        start < range.start && range.start < start + composition.length
    })
    {
        return Ok(Some((0, if ignore_last_line { 0 } else { empty_height.min(height.pixels) })));
    }
    let prefix = if origin_reset { &[][..] } else { prefix };
    let (_, mut cursor) = measure(
        prefix,
        cached,
        prefix_options,
        Cursor::default(),
        None,
        selected.first().and_then(Glyph::box_run),
    );
    let follows_display_string = |position: usize| {
        native_layout && !origin_reset && position.checked_sub(1)
            .and_then(|previous| display_replacement_span(&faces, previous))
            .is_some_and(|(start, end, display)| end == position && display.is_text() && !compositions.contains_key(&start))
    };
    if !truncate && follows_display_string(range.start)
        && let Some(Glyph { advance: Advance::Text(glyph), .. }) = selected.first()
        && cursor.row.width > 0 && cursor.row.width.saturating_add(glyph.width(cached)) > body_width
    {
        cursor.row = Row::default();
    }
    let next = selected.first().or(following_glyph.as_ref());
    let start_wrap = if !starts_at_newline
        && (starting_automatic.is_none() || !selected.is_empty())
    {
        next.and_then(|glyph| glyph.wrap_row(&cursor, cached, prefix_options, true))
    } else {
        None
    };
    let tab_row = cursor.wrapped_rows + usize::from(start_wrap.is_some());
    let tab_at_start = next.is_some_and(|glyph| matches!(glyph.advance, Advance::Tab(_)));
    let tab_before_start = prefix.iter().any(|glyph| !glyph.line_prefix && matches!(glyph.advance, Advance::Tab(_)));
    let tab_reseat = (native_tabs && !origin_reset && tab_row > 0 && (tab_at_start || tab_before_start))
        .then(|| tab_screen_row_start(
            &glyphs, following_glyph.as_ref(), if tab_needs_tail { &tail } else { &[] },
            following_newline, tab_row, cached, prefix_options,
        ))
        .flatten()
        .filter(|anchor| !preceding_tab_line || anchor.crossed_line && anchor.glyph > prefix_len);
    if let Some(anchor) = &tab_reseat {
        let row = if anchor.crossed_line && anchor.continued_width == 0 {
            Row::default()
        } else {
            glyphs.get(anchor.glyph)
                .or_else(|| {
                    let offset = anchor.glyph.checked_sub(glyphs.len() + 1)?;
                    tab_needs_tail.then(|| tail.get(offset)).flatten()
                })
                .or(following_glyph.as_ref()).or(next)
                .and_then(|glyph| glyph.continuation_row(prefix_options)).unwrap_or_default()
        };
        let origin = Cursor { row, continued_width: anchor.continued_width, ..Cursor::default() };
        if anchor.glyph < prefix_len {
            (_, cursor) = measure(&prefix[anchor.glyph..], cached, prefix_options, origin, None,
                next.and_then(Glyph::box_run));
        } else {
            cursor = origin;
            cursor.include_row_prefix = true;
            selected = glyphs.get(anchor.glyph..).unwrap_or_default();
            if selected.is_empty() && anchor.crossed_line {
                let next_start = {
                    let buffer = buffer.borrow();
                    if preceding_tab_line {
                        range.start
                    } else {
                        buffer.text.line_end(range.start).saturating_add(1).min(buffer.zv)
                    }
                };
                let mut prefix = Vec::new();
                append_line_prefix(i, &mut ctx, next_start, &mut prefix);
                let (mut extent, _) = measure(&prefix, cached, options, Cursor::default(), None, None);
                let reached_buffer_end = !range.is_empty() && following_char.is_none();
                let width = if !max_x.is_nil() || reached_buffer_end { extent.width } else { 0 };
                if tail_at_buffer_end && !ignore_last_line && anchor.terminal_height != 0 {
                    extent.height = extent.height.max(anchor.terminal_height.saturating_add(spacing).min(height.pixels));
                }
                return Ok(Some((width as i128, extent.height)));
            }
            if selected.is_empty() && anchor.glyph > prefix_len && (range.is_empty() || max_x.is_nil()) {
                let width = if max_x.is_nil() && (range.is_empty() || anchor.glyph > glyphs.len()) {
                    0
                } else {
                    cursor.row.width.min(width)
                };
                let height = if ignore_last_line || cursor.row.width == 0 {
                    0
                } else {
                    cursor.row.vertical.height().saturating_add(spacing).min(height.pixels)
                };
                return Ok(Some((width as i128, height)));
            }
        }
    } else if let Some(row) = start_wrap {
        let native_tab = next.is_some_and(|glyph| glyph.native_tab_line && matches!(glyph.advance, Advance::Tab(_)));
        let completed_width = if native_tab { body_width } else { cursor.row.width };
        cursor.continued_width = cursor.continued_width.saturating_add(completed_width);
        cursor.row = row;
        cursor.include_row_prefix = !(native_tab && range.is_empty() && max_x.is_nil());
    }
    if tab_reseat.is_none() && native_tabs && cursor.wrapped_tab_end && range.is_empty() {
        let height = if ignore_last_line || cursor.row.prefix_width == 0 {
            0
        } else {
            cursor.row.vertical.height().saturating_add(spacing).min(height.pixels)
        };
        return Ok(Some((cursor.row.prefix_width.min(width) as i128, height)));
    }
    let newline_origin = if starts_at_newline {
        let x = cursor.row.width;
        cursor.row.width = 0;
        cursor.logical_x = 0;
        cursor.continued_width = 0;
        x
    } else {
        0
    };
    cursor.native_tab_origin = native_tabs && (tab_before_start || next.is_some_and(|glyph| glyph.native_tab_line));
    let start_x = cursor.row.width;
    let (mut extent, end_cursor) = measure(
        selected,
        cached,
        options,
        cursor,
        prefix.last().and_then(Glyph::box_run),
        following_glyph.as_ref().and_then(Glyph::box_run),
    );
    // At the right fringe, the iterator can finish the preceding row
    // before consuming any source glyph on the measured continuation.
    let exact_word_edge = end_cursor.word_reached_edge && following_glyph.is_some()
        && !end_cursor.height_limited && !range.is_empty();
    if exact_word_edge && !ignore_last_line {
        extent.height = extent.height.saturating_sub(end_cursor.row.vertical.height().saturating_add(spacing));
    }
    if !truncate && follows_display_string(range.end)
        && let Some(Glyph { advance: Advance::Text(glyph), .. }) = &following_glyph
        && (extent.height > 0 || height.include_partial_row_width)
        && end_cursor.row.width < width && end_cursor.row.width.saturating_add(glyph.width(cached)) > width
    {
        extent.width = width;
    }
    let ends_inside_automatic = automatic.range(..range.end).next_back()
        .is_some_and(|(_, composition)| range.end < composition.source.end);
    let word_ends_at_tab_in_fringe = end_cursor.prefixed_word_reached_edge
        && following_glyph.as_ref().is_some_and(|glyph| matches!(glyph.advance, Advance::Tab(_)));
    let check_end_wrap = !word_ends_at_tab_in_fringe
        && (tab_reseat.is_none() || !range.is_empty() || !max_x.is_nil());
    let ends_in_continuation = if check_end_wrap && !exact_word_edge && !ends_inside_automatic
        && let Some(next) = &following_glyph
        && (!end_cursor.height_limited || !next.word_wrap)
        && let Some(prefix) = next.wrap_row(&end_cursor, cached, options, !range.is_empty())
        && height.pixels > 0
    {
        extent.width = width;
        let row = if ignore_last_line { end_cursor.row } else { prefix };
        let mut row_height = row.vertical.height();
        if row_height == 0 && !ignore_last_line && !max_x.is_nil()
            && next.native_tab_line && let Some(space) = next.tab_space_width(cached)
        {
            let advance = native_tab_advance(prefix, end_cursor.continued_width.saturating_add(width), space, options);
            if advance > width || (right_fringe && advance == width) {
                row_height = next.height.vertical(baseline).height();
            }
        }
        let extra = if row_height == 0 { 0 } else { row_height.saturating_add(spacing) };
        extent.height = extent.height.saturating_add(extra).min(height.pixels);
        true
    } else {
        false
    };
    if check_end_wrap && !ends_in_continuation && (!max_x.is_nil() || automatic_end > layout_start) && !truncate && width > 0 {
        if !max_x.is_nil()
            && let Some((composition, _)) = starting_automatic
            && range.start > composition.source.start + 1
            && range.end < composition.source.end
            && start_x > width
        {
            return Ok(Some((width as i128 - start_x as i128, extent.height)));
        }
        if !ends_inside_automatic
            && end_cursor.row.width > 0
            && let Some(glyph) = &following_glyph
        {
            let advance = match &glyph.advance {
                Advance::Text(text) => text.width(cached),
                Advance::Image(width) => *width,
                _ => 0,
            };
            if end_cursor.row.width.saturating_add(advance) > width {
                extent.width = width;
                if advance > width && !ignore_last_line {
                    let height = glyph.height.vertical(baseline).height().saturating_add(spacing);
                    extent.height = extent.height.saturating_add(height).min(options.height.pixels);
                }
            }
        }
    }
    let starts_inside_composition = starting_automatic.is_some_and(|(composition, _)| {
        range.start == composition.source.start + 1
    });
    let starts_after_box = !range.is_empty() && prefix.last().and_then(Glyph::box_run).is_some_and(|border| {
        selected.first().and_then(Glyph::box_run) != Some(border)
    });
    let width = if word_wrap && (starts_inside_composition || starts_after_box)
        && end_cursor.height_limited && !end_cursor.continued
        && !height.include_partial_row_width && extent.width == 0 && !starts_at_newline
    {
        -(start_x as i128)
    } else if native_layout && range.is_empty() && selected.is_empty() {
        extent.width as i128 - newline_origin as i128
    } else {
        extent.width as i128
    };
    let width = if terminal { width.min(requested_width as i128) } else { width };
    Ok(Some((width, extent.height)))
}

impl Glyph {
    fn tab_space_width(&self, metrics: Option<&FrameFontMetrics>) -> Option<usize> {
        match &self.advance {
            Advance::Tab(space) => Some(space.width(metrics)),
            _ => None,
        }
    }

    fn advance_at(
        &self,
        row_width: usize,
        logical_x: usize,
        metrics: Option<&FrameFontMetrics>,
        options: LayoutOptions<'_>,
    ) -> usize {
        match &self.advance {
            Advance::Text(text) => text.width(metrics),
            Advance::Image(width) => *width,
            Advance::Space { space, reference } => {
                let reference = reference.as_ref().map_or(0, |text| text.width(metrics));
                space.advance(row_width, options.width.max(1), reference)
            }
            Advance::Tab(space) => {
                let space = space.width(metrics);
                if space == 0 {
                    return 0;
                }
                let stop = options.tab_stop(space);
                stop - logical_x % stop
            }
            Advance::Newline { .. } => 0,
        }
    }

    fn continuation_row(&self, options: LayoutOptions<'_>) -> Option<Row> {
        let row = *options.continuation_prefixes.get(self.continuation_prefix?)?;
        (row.width < options.width).then_some(Row { prefix_width: row.width, ..row })
    }

    fn wrap_row(
        &self,
        cursor: &Cursor,
        metrics: Option<&FrameFontMetrics>,
        options: LayoutOptions<'_>,
        consider_word: bool,
    ) -> Option<Row> {
        let prefix = self.continuation_row(options);
        if cursor.row.width == 0 || (prefix.is_none() && !(self.word_wrap && consider_word || self.native_tab_line)) {
            return None;
        }
        let advance = if self.native_tab_line && let Some(space) = self.tab_space_width(metrics) {
            if cursor.row.width <= cursor.row.prefix_width {
                return None;
            }
            native_tab_advance(cursor.row, cursor.continued_width, space, options)
        } else if consider_word && let Some(width) = &self.word_width {
            width.advance(cursor.row, cursor.continued_width, options)
        } else if matches!(self.advance, Advance::Text(_) | Advance::Image(_)) {
            self.advance_at(cursor.row.width, cursor.logical_x, metrics, options)
        } else {
            return None;
        };
        (cursor.row.width.saturating_add(advance) > options.width).then(|| prefix.unwrap_or_default())
    }

    fn is_word_space(&self) -> bool {
        !self.line_prefix && matches!(self.text_character(), Some(' ' | '\t'))
    }

    fn is_word_character(&self) -> bool {
        !self.line_prefix && !self.is_word_space() && matches!(self.advance, Advance::Text(_) | Advance::Image(_))
    }

    fn text_character(&self) -> Option<char> {
        match &self.advance {
            Advance::Text(text) => Some(text.glyph.character),
            Advance::Tab(_) => Some('\t'),
            _ => None,
        }
    }

    fn width_in_word(&self, metrics: Option<&FrameFontMetrics>) -> usize {
        match &self.advance {
            Advance::Text(text) => text.width(metrics),
            Advance::Image(width) => *width,
            _ => 0,
        }
    }

    fn box_run(&self) -> Option<BoxStyle> {
        if matches!(self.advance, Advance::Newline { .. }) {
            None
        } else {
            self.border
        }
    }
}

fn mark_word_widths(
    categories: &mut WordCategories<impl Fn(EmacsChar, u8) -> bool>,
    glyphs: &mut [Glyph],
    preceding: Option<&Glyph>,
    following: Option<&mut Glyph>,
    trailing_word: &[Glyph],
    metrics: Option<&FrameFontMetrics>,
) {
    let mut width = WordWidthBuilder::default();
    if let Some(following) = following {
        following.word_wrap = true;
        for glyph in trailing_word.iter().rev().chain(std::iter::once(&*following)) {
            width.prepend(glyph, metrics);
        }
        if glyphs.last().is_some_and(|previous| categories.boundary(previous, following)) {
            following.word_width = Some(width.take());
        }
    }
    for line in glyphs.rsplit_mut(|glyph| matches!(glyph.advance, Advance::Newline { .. })) {
        for index in (0..line.len()).rev() {
            let glyph = &line[index];
            if glyph.is_word_character() || glyph.is_word_space() {
                width.prepend(glyph, metrics);
                let previous = index.checked_sub(1).map(|index| &line[index]).or(preceding);
                if previous.is_some_and(|previous| categories.boundary(previous, glyph)) {
                    line[index].word_width = Some(width.take());
                }
                line[index].word_wrap = true;
            } else {
                width = WordWidthBuilder::default();
            }
        }
        width = WordWidthBuilder::default();
    }
}

#[derive(Clone, Copy, Default)]
struct Extent {
    width: usize,
    height: usize,
}

#[derive(Clone, Copy, Default)]
struct Row {
    width: usize,
    vertical: LineExtents,
    prefix_width: usize,
}

#[derive(Default)]
struct Cursor {
    row: Row,
    logical_x: usize,
    continued_width: usize,
    wrapped_rows: usize,
    wrapped_tab_end: bool,
    native_tab_origin: bool,
    include_row_prefix: bool,
    continued: bool,
    height_limited: bool,
    word_reached_edge: bool,
    prefixed_word_reached_edge: bool,
}

#[derive(Clone, Copy)]
struct LayoutOptions<'a> {
    width: usize,
    height: HeightLimit,
    tab_width: usize,
    spacing: usize,
    baseline: Baseline,
    truncate: bool,
    terminal: bool,
    ignore_last_line: bool,
    stop_at_word_edge: bool,
    continuation_prefixes: &'a [Row],
}

impl LayoutOptions<'_> {
    fn tab_stop(self, space: usize) -> usize {
        self.tab_width.saturating_mul(space).max(1)
    }
}

#[derive(Clone, Copy)]
struct HeightLimit {
    pixels: usize,
    include_partial_row_width: bool,
}

impl Extent {
    fn add_rows(&mut self, width: usize, height: usize, count: usize, limit: HeightLimit) -> bool {
        let remaining = limit.pixels.saturating_sub(self.height);
        let accepted = count.min(remaining / height.max(1));
        if accepted != 0 || (accepted < count && limit.include_partial_row_width) {
            self.width = self.width.max(width);
        }
        self.height = self.height.saturating_add(height.saturating_mul(accepted));
        if accepted < count {
            self.height = limit.pixels;
            return false;
        }
        true
    }
}

fn native_tab_advance(row: Row, continued_width: usize, space: usize, options: LayoutOptions<'_>) -> usize {
    if space == 0 {
        return 0;
    }
    let x = if continued_width == 0 {
        row.width
    } else {
        continued_width.saturating_add(row.width.saturating_sub(row.prefix_width))
    };
    let stop = options.tab_stop(space);
    let width = stop - x % stop;
    if width < space { width.saturating_add(stop) } else { width }
}

struct TabRowStart {
    glyph: usize,
    continued_width: usize,
    crossed_line: bool,
    terminal_height: usize,
}

fn tab_screen_row_start(
    glyphs: &[Glyph],
    following: Option<&Glyph>,
    tail: &[Glyph],
    following_newline: bool,
    mut rows: usize,
    metrics: Option<&FrameFontMetrics>,
    options: LayoutOptions<'_>,
) -> Option<TabRowStart> {
    let mut row = Row::default();
    let mut continued_width = 0usize;
    let mut carried = 0;
    let mut at_continuation = false;
    let mut has_source_glyph = false;
    let mut skipping_line = false;
    let mut crossed_line = false;
    for (index, glyph) in glyphs.iter().chain(following).chain(tail).enumerate() {
        if matches!(glyph.advance, Advance::Newline { .. }) {
            crossed_line = true;
            rows -= 1;
            if rows == 0 {
                return Some(TabRowStart { glyph: index + 1, continued_width: 0, crossed_line, terminal_height: 0 });
            }
            row = Row::default();
            continued_width = 0;
            has_source_glyph = false;
            at_continuation = false;
            skipping_line = false;
            continue;
        }
        if skipping_line {
            continue;
        }
        if glyph.border.is_some() || !matches!(glyph.advance, Advance::Text(_) | Advance::Tab(_)) {
            return None;
        }
        if at_continuation {
            row = glyph.continuation_row(options).unwrap_or_default();
            row.width = row.width.saturating_add(carried);
            if row.prefix_width != 0 {
                row.prefix_width = row.width;
                if row.width >= options.width {
                    // The native iterator truncates the prefix's row when a
                    // carried tab leaves no space for the prefix.
                    crossed_line = true;
                    skipping_line = true;
                    continue;
                }
            }
            at_continuation = false;
        }
        let tab_space = glyph.tab_space_width(metrics).filter(|_| !glyph.line_prefix);
        let mut advance = if let Some(space) = tab_space {
            native_tab_advance(row, continued_width, space, options)
        } else {
            glyph.advance_at(row.width, row.width, metrics, options)
        };
        let required = glyph.word_width.as_ref().map_or(advance, |width| {
            width.advance(row, continued_width, options)
        });
        if has_source_glyph && row.width.saturating_add(required) > options.width
        {
            // Vertical row motion consumes the visible piece of a tab.
            // Position-based measurement sees the same tab on the next row.
            let split_tab = tab_space.filter(|&space| space != 0 && row.width != options.width);
            continued_width = continued_width.saturating_add(if tab_space.is_some() { options.width } else { row.width });
            rows -= 1;
            if rows == 0 {
                return Some(TabRowStart {
                    glyph: index + usize::from(split_tab.is_some()), continued_width, crossed_line, terminal_height: 0,
                });
            }
            if let Some(space) = split_tab {
                carried = row.width.saturating_add(advance).saturating_sub(options.width);
                if carried < space {
                    carried = carried.saturating_add(options.tab_stop(space));
                }
                at_continuation = true;
                has_source_glyph = false;
                continue;
            }
            row = glyph.continuation_row(options).unwrap_or_default();
            if let Some(space) = tab_space {
                advance = native_tab_advance(row, continued_width, space, options);
            }
        }
        row.width = row.width.saturating_add(advance);
        row.vertical.include(glyph.height.vertical(options.baseline));
        if glyph.line_prefix {
            row.prefix_width = row.width;
        } else {
            has_source_glyph = true;
        }
    }
    Some(TabRowStart {
        glyph: glyphs.len() + usize::from(following.is_some()) + tail.len() + usize::from(following_newline),
        continued_width: if following_newline { 0 } else { continued_width },
        crossed_line: crossed_line || following_newline,
        terminal_height: if following_newline || skipping_line { 0 } else { row.vertical.height() },
    })
}

fn measure(
    glyphs: &[Glyph],
    metrics: Option<&FrameFontMetrics>,
    options: LayoutOptions<'_>,
    cursor: Cursor,
    preceding_box: Option<BoxStyle>,
    following_box: Option<BoxStyle>,
) -> (Extent, Cursor) {
    let LayoutOptions {
        width: max_width,
        height: max_height,
        spacing,
        baseline,
        truncate,
        ignore_last_line,
        ..
    } = options;
    let mut total = Extent::default();
    let Cursor {
        mut row,
        mut logical_x,
        mut continued_width,
        native_tab_origin,
        include_row_prefix,
        ..
    } = cursor;
    if !native_tab_origin {
        row.width = row.width.min(max_width);
        row.prefix_width = row.prefix_width.min(row.width);
    }
    let start_x = if include_row_prefix { 0 } else { row.width };
    let wrap = max_width.max(1);
    let mut continued = false;
    let mut height_limited = false;
    let mut word_x_before_wrap: Option<(usize, bool)> = None;
    let mut wrapped_tab_end = false;
    let mut wrapped_rows = 0;
    for (index, glyph) in glyphs.iter().enumerate() {
        wrapped_tab_end = false;
        let vertical = glyph.height.vertical(baseline);
        if let Advance::Newline {
            height,
            spacing: line_spacing,
        } = glyph.advance
        {
            word_x_before_wrap = None;
            if max_width == 0 && row.vertical.height() != 0 {
                if !total.add_rows(0, row.vertical.height().saturating_add(spacing), 1, max_height) {
                    height_limited = true;
                    break;
                }
                row = Row::default();
            }
            row.vertical.include(vertical);
            let base = row.vertical.height();
            let line_spacing = line_spacing.unwrap_or(spacing);
            let height = match height {
                Some(LineHeightProperty::ContentsOnly) => base,
                Some(LineHeightProperty::Total { height, total }) => base.max(height).max(total),
                Some(LineHeightProperty::Minimum(height)) => {
                    base.max(height).saturating_add(line_spacing)
                }
                None => base.saturating_add(line_spacing),
            };
            if !total.add_rows(row.width, height, 1, max_height) {
                height_limited = true;
                break;
            }
            row = Row::default();
            logical_x = 0;
            continued_width = 0;
            continued = true;
            wrapped_rows += 1;
            continue;
        }
        let pad = glyph.border.map_or(0, |border| {
            let before = if index == 0 {
                preceding_box
            } else {
                glyphs[index - 1].box_run()
            };
            let after = glyphs.get(index + 1).map_or(following_box, Glyph::box_run);
            border.glyph_width_padding(before, after)
        });
        if glyph.native_tab_line && !glyph.line_prefix && !truncate && max_width > 0
            && let Some(space) = glyph.tab_space_width(metrics)
        {
            word_x_before_wrap = None;
            let mut advance = native_tab_advance(row, continued_width, space, options).saturating_add(pad);
            if row.width > row.prefix_width && row.width.saturating_add(advance) > wrap {
                if !total.add_rows(wrap, row.vertical.height().saturating_add(spacing), 1, max_height) {
                    height_limited = true;
                    break;
                }
                continued = true;
                wrapped_tab_end = true;
                wrapped_rows += 1;
                continued_width = continued_width.saturating_add(wrap);
                row = glyph.continuation_row(options).unwrap_or_default();
                advance = native_tab_advance(row, continued_width, space, options).saturating_add(pad);
            }
            row.width = row.width.saturating_add(advance);
            row.vertical.include(vertical);
            logical_x = logical_x.saturating_add(advance);
            continue;
        }
        if let Some(word_width) = &glyph.word_width {
            word_x_before_wrap = None;
            if !truncate && index > 0 && row.width > 0
                && row.width.saturating_add(word_width.advance(row, continued_width, options)) > wrap
            {
                if !total.add_rows(wrap, row.vertical.height().saturating_add(spacing), 1, max_height) {
                    height_limited = true;
                    break;
                }
                continued = true;
                wrapped_rows += 1;
                continued_width = continued_width.saturating_add(row.width);
                let prefix = glyph.continuation_row(options);
                if options.stop_at_word_edge {
                    word_x_before_wrap = Some((row.width, prefix.is_some()));
                }
                row = prefix.unwrap_or_default();
            }
        }
        let advance = glyph.advance_at(row.width, logical_x, metrics, options)
            .saturating_add(pad);
        word_x_before_wrap = word_x_before_wrap.map(|(x, prefixed)| (x.saturating_add(advance), prefixed));
        logical_x = logical_x.saturating_add(advance);
        if truncate {
            if row.width < wrap {
                row.width = row.width.saturating_add(advance).min(wrap);
                row.vertical.include(vertical);
            }
            continue;
        }
        if options.terminal && matches!(glyph.advance, Advance::Tab(_))
            && row.width.saturating_add(advance) > wrap
        {
            // The terminal iterator clips a tab to a single screen row.
            // The following glyph still starts at the logical tab stop.
            if row.width != 0 {
                if !total.add_rows(
                    wrap, row.vertical.height().saturating_add(spacing), 1, max_height,
                ) {
                    height_limited = true;
                    break;
                }
                continued = true;
                wrapped_rows += 1;
                row = glyph.continuation_row(options).unwrap_or_default();
            }
            row.width = match logical_x % wrap {
                0 => wrap,
                remaining => remaining,
            };
            row.vertical.include(vertical);
            if max_height.include_partial_row_width
                || max_height.pixels.saturating_sub(total.height)
                    >= row.vertical.height().saturating_add(spacing)
            {
                total.width = total.width.max(wrap);
            }
            continue;
        }
        let stretch = matches!(glyph.advance, Advance::Space { .. } | Advance::Tab(_));
        if (row.width > 0 || stretch) && row.width.saturating_add(advance) > wrap {
            word_x_before_wrap = None;
            let occupied = if stretch { wrap.saturating_sub(row.width) } else { 0 };
            if stretch {
                row.vertical.include(vertical);
            }
            let row_height = row.vertical.height();
            if !total.add_rows(wrap, row_height.saturating_add(spacing), 1, max_height) {
                height_limited = true;
                break;
            }
            continued = true;
            wrapped_rows += 1;
            continued_width = continued_width.saturating_add(row.width);
            row = glyph.continuation_row(options).unwrap_or_default();
            row.vertical.include(vertical);
            let remaining = advance - occupied;
            let available = wrap.saturating_sub(row.width).max(1);
            if stretch && remaining > available {
                let full_rows = (remaining - 1) / available;
                if !total.add_rows(
                    wrap,
                    row.vertical.height().saturating_add(spacing),
                    full_rows,
                    max_height,
                ) {
                    height_limited = true;
                    break;
                }
                row.width += remaining - full_rows * available;
                wrapped_rows += full_rows;
                continued_width = continued_width.saturating_add(full_rows.saturating_mul(wrap));
            } else {
                row.width += remaining.min(available);
            }
        } else {
            row.width = row.width.saturating_add(advance).min(wrap);
            if glyph.line_prefix {
                row.prefix_width = row.width;
            }
            row.vertical.include(vertical);
        }
    }
    if row.vertical.height() != 0 {
        let previous_height = total.height;
        height_limited |= !total.add_rows(row.width, row.vertical.height().saturating_add(spacing), 1, max_height);
        if ignore_last_line {
            total.height = previous_height;
        }
    }
    if !continued {
        total.width = total.width.saturating_sub(start_x);
    }
    total.width = total.width.min(max_width);
    (total, Cursor {
        row, logical_x, continued_width, wrapped_rows, wrapped_tab_end, native_tab_origin,
        include_row_prefix: false, continued, height_limited,
        word_reached_edge: word_x_before_wrap == Some((max_width, false)),
        prefixed_word_reached_edge: word_x_before_wrap == Some((max_width, true)),
    })
}
