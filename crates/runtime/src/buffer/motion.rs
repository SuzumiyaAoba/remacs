use crate::buffer::SharedText;
use crate::buffer::primitives::{char_prop_at_overlay_for_window, char_width_with_ctl};
use crate::editor::{WindowRef, frame_is_graphical, frame_of_window, win_body_width};
use crate::frontend::{buffer_setting, buffer_tab_width, window_display_tables};
use crate::lisp::builtins::misc::{
    CT_MAX_CHAR, MotionCompositionStop, char_table_extra_slot_value, char_table_ref,
    motion_automatic_clusters, motion_automatic_stop, static_composition_column_width,
    static_composition_ranges,
};
use crate::lisp::builtins::strfn::gnu_char_code_width;
use crate::lisp::error::Flow;
use crate::lisp::text::EmacsChar;
use crate::lisp::value::BufferRef;
use crate::lisp::{Interp, Value};
use rustc_hash::FxHashMap;
use std::collections::VecDeque;
use std::ops::Range;

#[derive(Clone, Copy, Default)]
pub(super) struct Coordinates {
    pub column: i128,
    pub row: i128,
}

impl Coordinates {
    fn has_reached(self, goal: Self) -> bool {
        (self.row, self.column) >= (goal.row, goal.column)
    }
}

pub(super) struct MotionPosition {
    pub offset: usize,
    pub coordinates: Coordinates,
    pub previous_column: i128,
    pub continued: bool,
}

pub(super) struct LegacyMotion<'a> {
    interp: &'a mut Interp,
    buffer: BufferRef,
    text: SharedText,
    accessible: Range<usize>,
    window: WindowRef,
    property_window: Option<Value>,
    pub text_width: i128,
    width: i128,
    tab_width: i128,
    hscroll: i128,
    marker_width: i128,
    truncates: bool,
    ctl_arrow: bool,
    multibyte: bool,
    display_table: Value,
    overlay_widths: FxHashMap<usize, i128>,
    compositions: Vec<(Range<i128>, Value)>,
    automatic_composition: bool,
    selective: i128,
    selective_ellipsis_width: i128,
    hidden_property: Option<u32>,
    invisibility_spec: Value,
}

impl<'a> LegacyMotion<'a> {
    pub(super) fn new(
        interp: &'a mut Interp,
        buffer_ref: &BufferRef,
        window: &WindowRef,
        width: Option<i128>,
        hscroll: i128,
    ) -> Result<Self, Flow> {
        let compositions = static_composition_ranges(interp, &Value::Nil)?;
        let buffer = buffer_ref.borrow();
        let frame = frame_of_window(interp, window);
        let graphical = frame
            .as_ref()
            .is_some_and(|frame| frame_is_graphical(interp, frame));
        let marker_width = i128::from(!graphical);
        let text_width = win_body_width(interp, window) as i128 - marker_width;
        let width = width.filter(|width| *width >= 0).unwrap_or(text_width);
        let frame_width = frame
            .as_ref()
            .map_or(0, |frame| frame.borrow().width as i128);
        let total_width = width + marker_width;
        let partial = total_width < frame_width
            && match buffer_setting(interp, "truncate-partial-width-windows", buffer.id) {
                Value::Int(columns) => total_width < columns,
                setting => setting.truthy(),
            };
        let truncates =
            hscroll != 0 || partial || buffer_setting(interp, "truncate-lines", buffer.id).truthy();
        let selective = match buffer_setting(interp, "selective-display", buffer.id) {
            Value::Int(column) => column,
            value if value.truthy() => -1,
            _ => 0,
        };
        let window_value = Value::Window(window.clone());
        let multibyte = buffer.text.is_multibyte();
        let ctl_arrow = buffer_setting(interp, "ctl-arrow", buffer.id).truthy();
        let display_table = window_display_tables(interp, buffer.id, &window_value)
            .into_iter()
            .next()
            .unwrap_or(Value::Nil);
        let selective_ellipsis_width = match char_table_extra_slot_value(&display_table, 4) {
            Some(Value::Vec(glyphs)) => glyphs.borrow().len() as i128,
            _ => 0,
        };
        let mut overlay_widths = FxHashMap::default();
        let before = interp.q_soft("before-string").map(Value::Sym);
        let after = interp.q_soft("after-string").map(Value::Sym);
        for overlay in &buffer.overlays {
            if overlay.buffer != Some(buffer.id) || !overlay.matches_window(interp, &window_value) {
                continue;
            }
            for (position, property) in [(overlay.start, &before), (overlay.end, &after)] {
                if let Some(property) = property
                    && let Value::Str(text) = overlay.property(interp, property)
                {
                    let text = text.borrow();
                    let width = if multibyte {
                        text.chars()
                            .map(|character| char_width_with_ctl(character, ctl_arrow))
                            .sum()
                    } else {
                        text.chars().count() as i128
                    };
                    *overlay_widths.entry(position).or_default() += width;
                }
            }
        }
        let property_window = (window.borrow().buffer == buffer.id).then_some(window_value);
        Ok(Self {
            buffer: buffer_ref.clone(),
            text: buffer.text.clone(),
            accessible: buffer.begv..buffer.zv,
            window: window.clone(),
            property_window,
            text_width,
            width,
            truncates,
            hscroll,
            marker_width,
            selective,
            selective_ellipsis_width,
            tab_width: buffer_tab_width(interp, buffer.id) as i128,
            ctl_arrow,
            multibyte,
            display_table,
            overlay_widths,
            compositions,
            automatic_composition: multibyte
                && buffer_setting(interp, "auto-composition-mode", buffer.id).truthy(),
            hidden_property: interp.q_soft("invisible"),
            invisibility_spec: buffer_setting(interp, "buffer-invisibility-spec", buffer.id),
            interp,
        })
    }

    fn is_hidden(&mut self, offset: usize) -> bool {
        let Some(property) = self.hidden_property else {
            return false;
        };
        let (value, _) = char_prop_at_overlay_for_window(
            self.interp,
            &self.buffer.borrow(),
            offset,
            property,
            self.property_window.as_ref(),
        );
        crate::frontend::invisibly_displayed(&value, &self.invisibility_spec)
    }

    fn over_indent(&self, start: usize) -> bool {
        if self.selective <= 0 {
            return false;
        }
        let mut indentation = 0;
        let end = self.text.line_end(start).min(self.accessible.end);
        for pos in start..end {
            match self.text.char_at(pos).unicode() {
                Some(' ') => indentation += 1,
                Some('\t') => indentation += self.tab_width - indentation % self.tab_width,
                _ => break,
            }
        }
        indentation >= self.selective
    }

    pub(super) fn scan(
        &mut self,
        from: usize,
        initial: Coordinates,
        limit: usize,
        goal: Coordinates,
        mut tab_offset: i128,
        mut overlay_already_counted: bool,
    ) -> Result<MotionPosition, Flow> {
        let mut offset = from;
        let mut current = initial;
        let mut previous_offset = from;
        let mut previous = Coordinates::default();
        let mut continuation_column = 0;
        let mut wide_end = 0;
        let mut clusters = VecDeque::new();
        let mut auto_stop = None;
        loop {
            self.check_quit_at(offset)?;
            if offset <= limit && !current.has_reached(goal) {
                if !overlay_already_counted {
                    current.column += self.overlay_widths.get(&offset).copied().unwrap_or(0);
                }
                overlay_already_counted = false;
                if offset < limit && self.is_hidden(offset) {
                    clusters.clear();
                    offset += 1;
                    if offset == limit {
                        break;
                    }
                    continue;
                }
            }
            if current.column > self.width {
                if self.truncates {
                    if offset <= limit {
                        clusters.clear();
                        offset = self.text.line_end(offset).min(limit);
                        current.column = self.width;
                        previous = current;
                    }
                } else {
                    let occupied = if wide_end > self.width {
                        previous.column
                    } else {
                        self.width
                    };
                    current.column -= occupied;
                    tab_offset += occupied;
                    current.row += 1;
                    continuation_column = previous.column;
                    previous = Coordinates {
                        column: 0,
                        row: current.row,
                    };
                }
            }

            if offset > limit {
                offset = previous_offset;
                current = previous;
                if continuation_column != 0
                    && previous.column == 0
                    && continuation_column < self.width
                    && wide_end == 0
                {
                    current = Coordinates {
                        column: continuation_column,
                        row: previous.row - 1,
                    };
                }
                break;
            }
            if current.has_reached(goal) {
                if continuation_column != 0
                    && previous.column == 0
                    && current.column > goal.column
                    && (continuation_column == self.width || wide_end > self.width)
                {
                    offset = previous_offset;
                    current = previous;
                }
                break;
            }
            if offset >= self.accessible.end {
                break;
            }

            // One character of lookahead determines whether the end
            // position belongs to this row or the next continuation.
            previous_offset = offset;
            previous = current;
            wide_end = 0;
            if offset < limit && clusters.is_empty() {
                let position = offset as i128 + 1;
                let next = self
                    .compositions
                    .partition_point(|(range, _)| range.start < position);
                if let Some((range, property)) = self.compositions.get(next)
                    && range.start == position
                    && let Some(width) =
                        static_composition_column_width(self.interp, range, property)?
                {
                    offset = (range.end - 1) as usize;
                    current.column += width as i128;
                    continue;
                }
                if self.automatic_composition {
                    let next_static = self.compositions[next..]
                        .iter()
                        .find(|(range, _)| range.start > position)
                        .map_or(limit, |(range, _)| (range.start - 1) as usize);
                    let composition_limit = limit.min(next_static);
                    let search = match &auto_stop {
                        None => true,
                        Some(MotionCompositionStop::RetryAt(position)) => offset >= *position,
                        Some(MotionCompositionStop::Rule { start, .. }) => offset > *start,
                    };
                    if search {
                        auto_stop = Some(motion_automatic_stop(
                            self.interp,
                            &self.text,
                            offset,
                            composition_limit,
                        )?);
                    }
                    if matches!(&auto_stop, Some(MotionCompositionStop::Rule { start, .. }) if offset == *start)
                        && let Some(rule) = auto_stop.take()
                    {
                        clusters = motion_automatic_clusters(
                            self.interp,
                            &self.window,
                            &self.text,
                            &self.accessible,
                            rule,
                            composition_limit,
                        )?;
                    }
                }
            }
            if let Some((characters, width)) = clusters.pop_front() {
                offset += characters;
                current.column += width;
                continue;
            }
            let character = self.text.char_at(offset);
            offset += 1;
            let replacement = if self.display_table.is_nil() {
                None
            } else {
                match char_table_ref(self.interp, &self.display_table, character.code() as usize) {
                    Value::Vec(glyphs) => Some(glyphs),
                    _ => None,
                }
            };
            if self.multibyte && character.code() >= 128 {
                let advance = replacement.as_ref().map_or_else(
                    || gnu_char_code_width(self.interp, character.code()) as i128,
                    |glyphs| glyphs.borrow().len() as i128,
                );
                current.column += advance;
                if advance > 1 {
                    wide_end = current.column;
                }
                continue;
            }
            let glyphs = replacement.as_ref().map(|glyphs| {
                glyphs
                    .borrow()
                    .iter()
                    .map(display_glyph_character)
                    .collect::<Vec<_>>()
            });
            let source = glyphs
                .as_deref()
                .unwrap_or(std::slice::from_ref(&character));
            for &glyph in source {
                match glyph.unicode() {
                    Some('\n') => {
                        if self.over_indent(offset) {
                            if offset < limit {
                                let mut next_line = offset;
                                loop {
                                    let end = self.text.line_end(next_line).min(limit);
                                    if end >= limit {
                                        offset = limit - 1;
                                        break;
                                    }
                                    offset = end;
                                    next_line = end + 1;
                                    self.check_quit_at(next_line)?;
                                    if next_line >= limit || !self.over_indent(next_line) {
                                        break;
                                    }
                                }
                                if self.selective_ellipsis_width > 0 {
                                    current.column = (current.column
                                        + self.selective_ellipsis_width)
                                        .min(self.width);
                                }
                            }
                        } else {
                            current.row += 1;
                            current.column =
                                -self.hscroll + i128::from(self.hscroll > 0) * self.marker_width;
                            tab_offset = 0;
                        }
                        continuation_column = 0;
                    }
                    Some('\t') => {
                        let tab_column = current.column + tab_offset + self.hscroll
                            - i128::from(self.hscroll > 0);
                        current.column += self.tab_width - tab_column.rem_euclid(self.tab_width);
                    }
                    Some('\r') if self.selective < 0 => {
                        if offset < limit {
                            offset = self.text.line_end(offset).min(limit);
                        }
                        if self.selective_ellipsis_width > 0 {
                            current.column =
                                (current.column + self.selective_ellipsis_width).min(self.width);
                        }
                    }
                    _ if replacement.is_some() => current.column += 1,
                    _ if !self.multibyte && glyph.code() >= 128 => current.column += 4,
                    _ => current.column += char_width_with_ctl(glyph, self.ctl_arrow),
                }
            }
        }

        let continued = continuation_column != 0 && previous.column == 0;
        let previous_column = if continued {
            continuation_column
        } else {
            previous.column
        };
        Ok(MotionPosition {
            offset,
            coordinates: current,
            previous_column,
            continued,
        })
    }

    pub(super) fn vertical(
        &mut self,
        origin: usize,
        target_row: i128,
    ) -> Result<(usize, i128), Flow> {
        let left = 0 - self.hscroll + i128::from(self.hscroll > 0);
        let mut from = origin;
        let mut row = 0;
        if target_row <= 0 {
            let mut first = true;
            while (row > target_row || first) && from > self.accessible.start {
                let mut start = self.line_start(from - 1);
                while start > self.accessible.start
                    && (self.over_indent(start) || self.is_hidden(start - 1))
                {
                    start = self.line_start(start - 1);
                }
                let scanned = self.scan(
                    start,
                    Coordinates {
                        column: left,
                        row: 0,
                    },
                    from,
                    Coordinates {
                        column: i128::MAX,
                        row: i128::MAX,
                    },
                    0,
                    false,
                )?;
                row -= scanned.coordinates.row;
                from = start;
                first = false;
            }
            if row >= target_row {
                return Ok((from, row));
            }
        }
        let mut column = left;
        let from_middle = from > self.accessible.start && self.text.char_at(from - 1) != '\n';
        if from_middle {
            let mut start = self.line_start(from);
            while start > self.accessible.start
                && (self.over_indent(start) || self.is_hidden(start))
            {
                start = self.line_start(start - 1);
            }
            column = self
                .scan(
                    start,
                    Coordinates {
                        column: left,
                        row: 0,
                    },
                    from,
                    Coordinates {
                        column: i128::MAX,
                        row: i128::MAX,
                    },
                    0,
                    false,
                )?
                .coordinates
                .column;
        }
        let motion = self.scan(
            from,
            Coordinates { column, row },
            self.accessible.end,
            Coordinates {
                column: i128::MIN,
                row: target_row,
            },
            0,
            from_middle,
        )?;
        Ok((motion.offset, motion.coordinates.row))
    }

    fn check_quit_at(&mut self, offset: usize) -> Result<(), Flow> {
        if offset % 1024 == 0 {
            self.interp.maybe_quit()?;
        }
        Ok(())
    }

    fn line_start(&self, offset: usize) -> usize {
        self.text
            .line_start(self.text.line_of_pos(offset))
            .max(self.accessible.start)
    }
}

fn display_glyph_character(glyph: &Value) -> EmacsChar {
    let code = match glyph {
        Value::Int(code) if *code >= 0 => Some(*code & CT_MAX_CHAR as i128),
        Value::Cons(pair) => pair.borrow().car.int(),
        _ => None,
    };
    code.and_then(|value| u32::try_from(value).ok())
        .and_then(EmacsChar::new)
        .unwrap_or_else(|| EmacsChar::from(' '))
}
