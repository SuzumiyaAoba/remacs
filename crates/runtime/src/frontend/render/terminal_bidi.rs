use super::{
    CellStyle, GridBidiDirection, RenderedRow, ScreenCell, VisualWrapRow, WindowFaces,
    bidi_visual_levels, display_char_width, place_text_row, plain_bidi_line,
    visual_word_wrap_end,
};
use crate::lisp::Interp;
use crate::lisp::text::EmacsText;
use unicode_bidi::{BidiInfo, Level};

pub(super) struct Layout {
    pub(super) rows: Vec<VisualWrapRow>,
    pub(super) levels: Vec<Level>,
}

pub(super) struct Options {
    pub(super) direction: GridBidiDirection,
    pub(super) reorder: bool,
    pub(super) width: usize,
    pub(super) prefix_columns: [usize; 2],
    pub(super) tab_width: usize,
    pub(super) wrap: bool,
    pub(super) word_wrap: bool,
    pub(super) word_wrap_by_category: bool,
    pub(super) hscroll: usize,
    pub(super) start_source: Option<usize>,
    pub(super) initial_column: Option<i32>,
}

pub(super) fn layout(
    i: &Interp,
    line: &EmacsText,
    line_pos: usize,
    faces: &WindowFaces,
    options: Options,
) -> Option<Layout> {
    if line.is_empty() || !plain_bidi_line(i, line, line_pos, faces, None, true, false) {
        return None;
    }
    let characters = line.chars().collect::<Vec<_>>();
    let mut widths = vec![None; characters.len()];
    let (levels, mut order) = if options.reorder {
        let levels = bidi_visual_levels(&line.to_unicode_lossy(), options.direction);
        let mut order = BidiInfo::reorder_visual(&levels);
        order.retain(|&index| index < widths.len());
        (levels, order)
    } else {
        (vec![Level::ltr(); widths.len()], (0..widths.len()).collect())
    };
    if options.direction == GridBidiDirection::RightToLeft {
        order.reverse();
    }
    // An explicit starting column describes the glyph at point. At the
    // logical beginning, iteration still enters at the visual leading edge.
    let mut first = options.start_source.filter(|&source| source != 0).map_or(0, |source| {
        order.iter().position(|&index| index == source).unwrap_or(order.len())
    });
    if let Some(column) = options.initial_column
        && options.wrap
        && !options.word_wrap
        && order[first..].iter().any(|&source| characters[source].unicode() == Some('\t'))
    {
        return Some(Layout {
            rows: layout_hinted_tabs(&characters, &order, first, column, &options, |ch| {
                display_char_width(ch.unicode().unwrap_or('\u{fffd}'))
            }),
            levels,
        });
    }
    let mut column = options.initial_column.map_or(options.prefix_columns[0] as i128, i128::from);
    let tab_width = options.tab_width.max(1);
    for &source in &order[first..] {
        let character = characters[source].unicode().unwrap_or('\u{fffd}');
        let advance = if character == '\t' {
            tab_width - column.rem_euclid(tab_width as i128) as usize
        } else {
            display_char_width(character)
        };
        widths[source] = Some(advance as f32);
        column += advance as i128;
    }
    let cluster_ends = (1..=widths.len()).collect::<Vec<_>>();
    let mut rows = Vec::new();
    let scroll_start = first;
    let mut skipped = 0usize;
    while first < order.len() && skipped < options.hscroll {
        skipped += widths[order[first]].unwrap_or_default() as usize;
        first += 1;
    }
    let mut prefix = options.prefix_columns[0];
    let mut initial_column = options.initial_column;
    loop {
        let mut end = first;
        let origin = initial_column.take();
        let mut used = origin.map_or(prefix as i128, i128::from);
        while end < order.len() {
            let advance = widths[order[end]].unwrap_or_default() as usize;
            let may_wrap = end > first || options.wrap && origin.is_some_and(|column| column != 0);
            if may_wrap && used + advance as i128 > options.width as i128 {
                break;
            }
            used += advance as i128;
            end += 1;
        }
        let word_break = if options.wrap && options.word_wrap && first < end && end < order.len() {
            let (word_end, word_break) = visual_word_wrap_end(
                &characters, &order, first, end, options.word_wrap_by_category,
            );
            end = word_end;
            word_break
        } else {
            false
        };
        let next = (options.wrap || options.initial_column.is_some())
            .then(|| order.get(end).copied()).flatten();
        let mut row = VisualWrapRow::new(
            &order[first..end], &cluster_ends, &widths, next, options.direction,
        );
        if rows.is_empty() && options.direction == GridBidiDirection::RightToLeft {
            let mut remaining = skipped;
            for &source in &order[scroll_start..first] {
                row.terminal_hscrolled_sources.push((source, remaining));
                remaining = remaining.saturating_sub(widths[source].unwrap_or_default() as usize);
            }
        }
        row.prefix_columns = prefix;
        row.word_break = word_break;
        row.clipped_end = !options.wrap && end < order.len();
        if row.clipped_end {
            row.terminal_truncated_sources.extend_from_slice(&order[end..]);
            row.terminal_truncated_width = widths[order[end]].unwrap_or_default() as usize;
        }
        rows.push(row);
        if !options.wrap || end == order.len() {
            break;
        }
        first = end;
        prefix = options.prefix_columns[1];
    }
    Some(Layout { rows, levels })
}

pub(super) fn minibuffer_tab_rows(
    characters: &[crate::lisp::text::EmacsChar],
    width: usize,
    tab_width: usize,
    ctl_arrow: bool,
) -> Vec<VisualWrapRow> {
    let order: Vec<_> = (0..characters.len()).collect();
    let options = Options {
        direction: GridBidiDirection::LeftToRight,
        reorder: false,
        width,
        prefix_columns: [0, 0],
        tab_width,
        wrap: true,
        word_wrap: false,
        word_wrap_by_category: false,
        hscroll: 0,
        start_source: None,
        initial_column: None,
    };
    layout_hinted_tabs(characters, &order, 0, 0, &options, |ch| {
        super::display_advance_at_column(ch, 0, tab_width.max(1) as i128, ctl_arrow) as usize
    })
}

fn layout_hinted_tabs(
    characters: &[crate::lisp::text::EmacsChar],
    order: &[usize],
    first: usize,
    initial_column: i32,
    options: &Options,
    glyph_width: impl Fn(crate::lisp::text::EmacsChar) -> usize,
) -> Vec<VisualWrapRow> {
    let mut rows = Vec::new();
    let mut widths = vec![None; characters.len()];
    let cluster_ends = (1..=characters.len()).collect::<Vec<_>>();
    let right_edge = options.width as i128;
    let tab_width = options.tab_width.max(1) as i128;
    let mut continued_columns = 0;
    let mut prefix = options.prefix_columns[0];
    let mut column = i128::from(initial_column);
    let mut start = first;
    let mut index = first;

    while let Some(&source) = order.get(index) {
        let character = characters[source].unicode().unwrap_or('\u{fffd}');
        let tab = character == '\t';
        let advance = if tab {
            let absolute = if rows.is_empty() {
                column
            } else {
                continued_columns + column - prefix as i128
            };
            (absolute + tab_width) / tab_width * tab_width - absolute
        } else {
            glyph_width(characters[source]) as i128
        };
        let may_wrap = index > start || rows.is_empty() && initial_column != 0;
        if column + advance > right_edge && (may_wrap || tab) {
            // A terminal tab is a run of space glyphs. Keep the part
            // that fits here and resume at the same source in the next row.
            let split_tab = tab && column < right_edge;
            if split_tab {
                widths[source] = Some((right_edge - column) as f32);
            }
            let end = index + usize::from(split_tab);
            let mut row = VisualWrapRow::new(
                &order[start..end], &cluster_ends, &widths, Some(source), options.direction,
            );
            row.prefix_columns = prefix;
            rows.push(row);
            continued_columns += if tab { right_edge } else { column };
            prefix = options.prefix_columns[1];
            column = prefix as i128;
            start = index;
            continue;
        }
        widths[source] = Some(advance as f32);
        column += advance;
        index += 1;
    }
    let mut row = VisualWrapRow::new(
        &order[start..], &cluster_ends, &widths, None, options.direction,
    );
    row.prefix_columns = prefix;
    rows.push(row);
    rows
}

pub(super) struct PaintedRow {
    text: String,
    cell_styles: Vec<CellStyle>,
    character_styles: Vec<CellStyle>,
    columns: Vec<(usize, usize, usize)>,
    offset: usize,
    end_column: usize,
}

impl PaintedRow {
    pub(super) fn new(
        rendered: &RenderedRow,
        visual: &VisualWrapRow,
        levels: &[Level],
        direction: GridBidiDirection,
        width: usize,
        inhibit_mirroring: bool,
    ) -> Option<Self> {
        let prefix = rendered.prefix_characters;
        let characters = rendered
            .text
            .char_indices()
            .zip(&rendered.char_attrs)
            .take(rendered.padding_char_start)
            .collect::<Vec<_>>();
        if characters.len() != prefix + visual.source_indices.len() {
            return None;
        }
        let rtl = direction == GridBidiDirection::RightToLeft;
        let prefix_text = characters[..prefix]
            .iter()
            .map(|((_, c), _)| *c)
            .collect::<String>();
        let prefix_levels = bidi_visual_levels(&prefix_text, direction);
        let mut prefix_order = BidiInfo::reorder_visual(&prefix_levels);
        prefix_order.retain(|&index| index < prefix);
        let prefix_order = prefix_order.into_iter().map(|index| {
            (
                index,
                prefix_levels[index].is_rtl(),
                display_char_width(characters[index].0.1),
            )
        });
        let body_order =
            visual
                .glyph_order
                .iter()
                .zip(&visual.glyph_advances)
                .map(|(&index, &advance)| {
                    (
                        prefix + index,
                        levels[visual.source_indices[index]].is_rtl(),
                        advance,
                    )
                });
        let order: Vec<_> = if rtl {
            body_order.rev().chain(prefix_order).collect()
        } else {
            prefix_order.chain(body_order).collect()
        };
        let mut result = Self {
            text: String::new(),
            cell_styles: Vec::new(),
            character_styles: Vec::new(),
            columns: Vec::new(),
            offset: 0,
            end_column: 0,
        };
        for (index, mirror, advance) in order {
            let ((byte, character), style) = characters[index];
            let character = if mirror && !inhibit_mirroring {
                unicode_bidi_mirroring::get_mirrored(character).unwrap_or(character)
            } else {
                character
            };
            result.columns.push((byte, result.cell_styles.len(), advance));
            let copies = if character == ' ' { advance } else { 1 };
            result.text.extend(std::iter::repeat_n(character, copies));
            result
                .character_styles
                .extend(std::iter::repeat_n(*style, copies));
            result
                .cell_styles
                .extend(std::iter::repeat_n(*style, advance));
        }
        result.offset = if rtl {
            width.saturating_sub(result.cell_styles.len())
        } else {
            0
        };
        for (_, column, _) in &mut result.columns {
            *column += result.offset;
        }
        result.columns.sort_unstable_by_key(|(byte, _, _)| *byte);
        result.end_column = if rtl {
            result.offset.saturating_sub(1)
        } else {
            result.cell_styles.len().min(width.saturating_sub(1))
        };
        Some(result)
    }

    pub(super) fn column_at(&self, byte: usize) -> usize {
        self.cell_at(byte).0
    }

    pub(super) fn cell_at(&self, byte: usize) -> (usize, usize) {
        self.columns
            .binary_search_by_key(&byte, |&(byte, _, _)| byte)
            .map_or((self.end_column, 1), |index| {
                let (_, column, width) = self.columns[index];
                (column, width)
            })
    }

    pub(super) fn place(&self, screen: &mut [ScreenCell], left: usize) {
        place_text_row(
            screen,
            left.saturating_add(self.offset),
            &self.text,
            &self.cell_styles,
            &self.character_styles,
            false,
        );
    }
}
