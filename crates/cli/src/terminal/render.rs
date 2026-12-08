//! ANSI output for the runtime's device-independent screen grid.
use crossterm::{
    cursor, queue,
    style::{Attribute, SetAttribute},
    terminal,
};
use remacs_runtime::frontend::{CellColor, CellStyle, Grid, UnderlineStyle, fit_text_to_cells};
use std::io::{self, Write};

/// Terminfo sequences ordered by their SGR codes (2 through 5).
pub(super) type StyledUnderlines = [Vec<u8>; 4];

#[derive(Clone, Copy, Default)]
pub(super) struct DecorationSequences<'a> {
    pub(super) styled_underlines: Option<&'a StyledUnderlines>,
    pub(super) bold: &'a [u8],
    pub(super) italic: &'a [u8],
    pub(super) underline: &'a [u8],
    pub(super) strike: &'a [u8],
    pub(super) overline: &'a [u8],
    pub(super) no_color_video: u32,
}


pub(super) const TRUE_COLOR_CELLS: usize = 1 << 24;

// Bits in terminfo's no_color_video capability, as used by GNU Emacs.
const NC_UNDERLINE: u32 = 1 << 1;
const NC_REVERSE: u32 = 1 << 2;
const NC_ITALIC: u32 = 1 << 3;
const NC_BOLD: u32 = 1 << 5;
const NC_STRIKE: u32 = 1 << 6;
const NC_OVERLINE: u32 = 1 << 8;


impl DecorationSequences<'_> {
    fn allows(self, color_cells: usize, attribute: u32) -> bool {
        color_cells == 0 || self.no_color_video & attribute == 0
    }

    pub(super) fn face_capabilities(
        self,
        color_cells: usize,
        has_italic: bool,
        has_standout: bool,
    ) -> remacs_runtime::frontend::TerminalFaceCapabilities {
        let underline = self.allows(color_cells, NC_UNDERLINE);
        remacs_runtime::frontend::TerminalFaceCapabilities {
            bold: self.allows(color_cells, NC_BOLD) && !self.bold.is_empty(),
            italic: self.allows(color_cells, NC_ITALIC) && has_italic,
            underline: underline && !self.underline.is_empty(),
            styled_underlines: self.styled_underlines.map_or([false; 4], |styles| {
                std::array::from_fn(|index| underline && !styles[index].is_empty())
            }),
            strike: self.allows(color_cells, NC_STRIKE) && !self.strike.is_empty(),
            overline: self.allows(color_cells, NC_OVERLINE) && !self.overline.is_empty(),
            inverse: self.allows(color_cells, NC_REVERSE) && has_standout,
        }
    }
}

const ANSI_PALETTE: [(u8, u8, u8); 16] = [
    (0, 0, 0), (205, 0, 0), (0, 205, 0), (205, 205, 0),
    (0, 0, 238), (205, 0, 205), (0, 205, 205), (229, 229, 229),
    (127, 127, 127), (255, 0, 0), (0, 255, 0), (255, 255, 0),
    (92, 92, 255), (255, 0, 255), (0, 255, 255), (255, 255, 255),
];

fn palette_color(index: usize, color_cells: usize) -> (u8, u8, u8) {
    if let Some(&color) = ANSI_PALETTE.get(index) {
        return color;
    }

    let (levels, grays): (&[u8], &[u8]) = if color_cells == 88 {
        (&[0, 139, 205, 255], &[46, 92, 115, 139, 162, 185, 208, 231])
    } else {
        (
            &[0, 95, 135, 175, 215, 255],
            &[
                8, 18, 28, 38, 48, 58, 68, 78, 88, 98, 108, 118,
                128, 138, 148, 158, 168, 178, 188, 198, 208, 218, 228, 238,
            ],
        )
    };
    let side = levels.len();
    let offset = index - ANSI_PALETTE.len();
    let cube_size = side * side * side;
    if offset < cube_size {
        (
            levels[offset / (side * side)],
            levels[(offset / side) % side],
            levels[offset % side],
        )
    } else {
        let gray = grays[offset - cube_size];
        (gray, gray, gray)
    }
}

fn emit_color(
    out: &mut dyn Write,
    color: Option<CellColor>,
    terminal_index: Option<u32>,
    color_cells: usize,
    foreground: bool,
) -> io::Result<()> {
    if color_cells == 0 {
        return Ok(());
    }
    let extended = if foreground { 38 } else { 48 };
    if color_cells >= TRUE_COLOR_CELLS {
        let color = terminal_index
            .map(|index| CellColor((index >> 16) as u8, (index >> 8) as u8, index as u8))
            .or(color);
        if let Some(CellColor(r, g, b)) = color {
            write!(out, "\x1b[{extended};2;{r};{g};{b}m")?;
        }
        return Ok(());
    }

    let index = if let Some(index) = terminal_index {
        index as usize
    } else if let Some(CellColor(r, g, b)) = color {
        (0..color_cells.min(256))
            .min_by_key(|&index| {
                let (pr, pg, pb) = palette_color(index, color_cells);
                let distance = |source: u8, target: u8| (i32::from(source) - i32::from(target)).pow(2);
                distance(r, pr) + distance(g, pg) + distance(b, pb)
            })
            .unwrap_or(0)
    } else {
        return Ok(());
    };
    if index >= color_cells.min(256) {
        return Ok(());
    }
    let base = if foreground { 30 } else { 40 };
    match index {
        0..=7 => write!(out, "\x1b[{}m", base + index),
        8..=15 => write!(out, "\x1b[{}m", base + 60 + index - 8),
        _ => write!(out, "\x1b[{extended};5;{index}m"),
    }
}

/// Emit the SGR state for one cell style: reset, then foreground /
/// background colors, then the attribute bits.  `:inverse-video'
/// swaps the two colors; when only one side is set the terminal's
/// own swap does the right thing via SGR 7, so the swap is done in
/// the emitted colors only when both are explicit.
fn emit_style(
    out: &mut dyn Write,
    st: CellStyle,
    color_cells: usize,
    decorations: DecorationSequences<'_>,
) -> io::Result<()> {
    write!(out, "\x1b[0m")?;
    let fg = (st.fg, st.tty_fg);
    let bg = (st.bg, st.tty_bg);
    let (fg, bg, rev) = if color_cells > 0
        && st.inverse
        && (fg.0.is_some() || fg.1.is_some())
        && (bg.0.is_some() || bg.1.is_some())
    {
        (bg, fg, false)
    } else {
        (fg, bg, st.inverse)
    };
    emit_color(out, fg.0, fg.1, color_cells, true)?;
    emit_color(out, bg.0, bg.1, color_cells, false)?;
    let allowed = |attribute| decorations.allows(color_cells, attribute);
    if st.bold && allowed(NC_BOLD) {
        out.write_all(decorations.bold)?;
    }
    if st.italic && allowed(NC_ITALIC) {
        out.write_all(decorations.italic)?;
    }
    if st.underline && allowed(NC_UNDERLINE) {
        let sequence = decorations.styled_underlines
            .filter(|_| st.underline_style != UnderlineStyle::Single)
            .map(|sequences| sequences[st.underline_style as usize - 2].as_slice())
            .filter(|sequence| !sequence.is_empty())
            .unwrap_or(decorations.underline);
        out.write_all(sequence)?;
        if !sequence.is_empty() && decorations.styled_underlines.is_some() && color_cells > 0 {
            let color = st.tty_underline_color
                .map(|index| CellColor((index >> 16) as u8, (index >> 8) as u8, index as u8))
                .or(st.underline_color);
            if let Some(CellColor(r, g, b)) = color {
                write!(out, "\x1b[58:2::{r}:{g}:{b}m")?;
            }
        }
    }
    if st.overline && allowed(NC_OVERLINE) {
        out.write_all(decorations.overline)?;
    }
    if st.strike && allowed(NC_STRIKE) {
        out.write_all(decorations.strike)?;
    }
    if rev && allowed(NC_REVERSE) {
        write!(out, "\x1b[7m")?;
    }
    Ok(())
}

pub(super) fn draw_grid(
    out: &mut impl Write,
    grid: &Grid,
    (physical_width, physical_height): (usize, usize),
    color_cells: usize,
    decorations: DecorationSequences<'_>,
) -> io::Result<()> {
    queue!(out, cursor::MoveTo(0, 0))?;
    let default = CellStyle::default();
    for (y, row) in grid.rows.iter().enumerate() {
        queue!(out, cursor::MoveTo(0, y as u16))?;
        let cells = grid.attrs.get(y).map(|v| v.as_slice()).unwrap_or(&[]);
        let char_cells = grid.char_attrs.get(y).map(|v| v.as_slice()).unwrap_or(&[]);
        // Emit contiguous same-style runs; SGR state resets at
        // each boundary so only the style's own escapes are live.
        let mut cur = None;
        let mut run = String::new();
        for (x, ch) in row.chars().enumerate() {
            let st = char_cells
                .get(x)
                .or_else(|| cells.get(x))
                .copied()
                .unwrap_or(default);
            if Some(st) != cur {
                if !run.is_empty() {
                    emit_style(out, cur.unwrap(), color_cells, decorations)?;
                    write!(out, "{run}")?;
                    run.clear();
                }
                cur = Some(st);
            }
            run.push(ch);
        }
        if !run.is_empty() || cur.is_some() {
            emit_style(out, cur.unwrap_or(default), color_cells, decorations)?;
            write!(out, "{run}")?;
        }
        // Reset trailing state so nothing leaks past the row.
        queue!(out, SetAttribute(Attribute::Reset))?;
        if cells.len() < physical_width {
            queue!(out, terminal::Clear(terminal::ClearType::UntilNewLine))?;
        }
    }
    if grid.rows.len() < physical_height {
        queue!(
            out,
            cursor::MoveTo(0, grid.rows.len() as u16),
            terminal::Clear(terminal::ClearType::FromCursorDown)
        )?;
    }
    if !grid.popup_menu_items.is_empty() {
        queue!(out, cursor::Hide)?;
    } else if let Some((x, y)) = grid.cursor {
        queue!(out, cursor::MoveTo(x as u16, y as u16), cursor::Show)?;
    }
    out.flush()
}

pub(super) fn draw_echo(
    out: &mut impl Write,
    width: usize,
    height: usize,
    text: &str,
) -> io::Result<()> {
    let y = height.saturating_sub(1) as u16;
    queue!(
        out,
        cursor::MoveTo(0, y),
        terminal::Clear(terminal::ClearType::CurrentLine)
    )?;
    let (shown, columns, _) = fit_text_to_cells(text, width);
    write!(out, "{shown}")?;
    let cx = columns.min(width.saturating_sub(1));
    queue!(out, cursor::MoveTo(cx as u16, y), cursor::Show)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_style_uses_colors_supported_by_the_device() {
        let style = CellStyle {
            fg: Some(CellColor(255, 0, 0)),
            bg: Some(CellColor(0, 0, 255)),
            ..CellStyle::default()
        };
        for (cells, expected) in [
            (0, "\x1b[0m"),
            (8, "\x1b[0m\x1b[31m\x1b[44m"),
            (88, "\x1b[0m\x1b[91m\x1b[48;5;19m"),
            (256, "\x1b[0m\x1b[91m\x1b[48;5;21m"),
            (TRUE_COLOR_CELLS, "\x1b[0m\x1b[38;2;255;0;0m\x1b[48;2;0;0;255m"),
        ] {
            let mut bytes = Vec::new();
            emit_style(&mut bytes, style, cells, DecorationSequences::default()).unwrap();
            assert_eq!(bytes, expected.as_bytes(), "color cells {cells}");
        }
        let mut bytes = Vec::new();
        emit_style(&mut bytes, CellStyle { inverse: true, ..style }, 0, DecorationSequences::default()).unwrap();
        assert_eq!(bytes, b"\x1b[0m\x1b[7m");
        bytes.clear();
        let named = CellStyle {
            tty_fg: Some(2),
            tty_bg: Some(4),
            ..style
        };
        emit_style(&mut bytes, named, 256, DecorationSequences::default()).unwrap();
        assert_eq!(bytes, b"\x1b[0m\x1b[32m\x1b[44m");
    }

    #[test]
    fn styled_underlines_and_color_require_terminal_support() {
        let style = CellStyle {
            underline: true,
            underline_style: UnderlineStyle::Wave,
            underline_color: Some(CellColor(18, 52, 86)),
            ..CellStyle::default()
        };
        let sequences = std::array::from_fn(|index| format!("\x1b[4:{}m", index + 2).into_bytes());
        let decorations = DecorationSequences { styled_underlines: Some(&sequences), ..Default::default() };
        let mut bytes = Vec::new();
        let plain = DecorationSequences { underline: b"\x1b[4m", ..Default::default() };
        emit_style(&mut bytes, style, TRUE_COLOR_CELLS, plain).unwrap();
        assert_eq!(bytes, b"\x1b[0m\x1b[4m");
        for underline_style in [
            UnderlineStyle::Double, UnderlineStyle::Wave, UnderlineStyle::Dots, UnderlineStyle::Dashes,
        ] {
            bytes.clear();
            let styled = CellStyle { underline_style, ..style };
            emit_style(&mut bytes, styled, TRUE_COLOR_CELLS, decorations).unwrap();
            let expected = format!("\x1b[0m\x1b[4:{}m\x1b[58:2::18:52:86m", underline_style as u8);
            assert_eq!(bytes, expected.as_bytes());
        }
        bytes.clear();
        let indexed = CellStyle { tty_underline_color: Some(4), ..style };
        emit_style(&mut bytes, indexed, 256, decorations).unwrap();
        assert_eq!(bytes, b"\x1b[0m\x1b[4:3m\x1b[58:2::0:0:4m");
    }

    #[test]
    fn strike_and_overline_use_device_sequences() {
        let style = CellStyle { strike: true, overline: true, ..Default::default() };
        let mut bytes = Vec::new();
        emit_style(&mut bytes, style, 256, DecorationSequences::default()).unwrap();
        assert_eq!(bytes, b"\x1b[0m");

        bytes.clear();
        let decorations = DecorationSequences {
            strike: b"\x1b[9m",
            overline: b"\x1b[53m",
            ..Default::default()
        };
        emit_style(&mut bytes, style, 256, decorations).unwrap();
        assert_eq!(bytes, b"\x1b[0m\x1b[53m\x1b[9m");
    }


    #[test]
    fn italic_uses_the_terminfo_sequence_or_its_dim_fallback() {
        let style = CellStyle { italic: true, ..Default::default() };
        for sequence in [b"\x1b[3m".as_slice(), b"\x1b[2m".as_slice(), b"".as_slice()] {
            let decorations = DecorationSequences { italic: sequence, ..Default::default() };
            let mut bytes = Vec::new();
            emit_style(&mut bytes, style, 256, decorations).unwrap();
            assert_eq!(bytes, [b"\x1b[0m".as_slice(), sequence].concat());
        }
    }


    #[test]
    fn bold_and_single_underline_use_device_sequences() {
        let style = CellStyle { bold: true, underline: true, ..Default::default() };
        let mut bytes = Vec::new();
        emit_style(&mut bytes, style, 256, DecorationSequences::default()).unwrap();
        assert_eq!(bytes, b"\x1b[0m");

        bytes.clear();
        let decorations = DecorationSequences {
            bold: b"\x1b[1m",
            underline: b"\x1b[4m",
            ..Default::default()
        };
        emit_style(&mut bytes, style, 256, decorations).unwrap();
        assert_eq!(bytes, b"\x1b[0m\x1b[1m\x1b[4m");
    }


    #[test]
    fn no_color_video_preserves_color_and_only_blocks_marked_attributes() {
        let style = CellStyle {
            fg: Some(CellColor(255, 0, 0)),
            bold: true,
            italic: true,
            underline: true,
            inverse: true,
            ..Default::default()
        };
        let decorations = DecorationSequences {
            bold: b"\x1b[1m",
            italic: b"\x1b[3m",
            underline: b"\x1b[4m",
            no_color_video: NC_BOLD | NC_UNDERLINE | NC_REVERSE,
            ..Default::default()
        };
        let mut bytes = Vec::new();
        emit_style(&mut bytes, style, 256, decorations).unwrap();
        assert_eq!(bytes, b"\x1b[0m\x1b[91m\x1b[3m");

        bytes.clear();
        emit_style(&mut bytes, style, 0, decorations).unwrap();
        assert_eq!(bytes, b"\x1b[0m\x1b[1m\x1b[3m\x1b[4m\x1b[7m");
    }

}
