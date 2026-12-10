//! Frontend-independent rendering, input protocol, and editor command loop.
//!
//! Non-blocking design: the loop polls input with a timeout, redraws
//! after input or runtime activity, and executes commands. Front-ends
//! can request periodic idle renders when they need them. Long Lisp
//! operations can interleave with repaints because `sit-for`/`sleep-for`
//! hand control back to this loop rather than blocking inside the evaluator.

use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use crate::lisp::{Interp, Value, value::SymId};

/// Clipboard metadata exposed to Lisp selection queries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardInfo {
    /// Whether the host clipboard currently advertises any data types.
    pub has_data: bool,
    /// Lisp-facing target names for the host clipboard's known data types.
    pub targets: Vec<String>,
}

/// Platform clipboard access used by window-system selection primitives.
pub trait ClipboardBackend {
    fn read_text(&self) -> Result<Option<String>, String>;
    fn write_text(&self, text: String) -> Result<(), String>;

    /// Remove the clipboard payload without publishing an empty text value.
    /// Backends that cannot clear native data types may write an empty string.
    fn clear_text(&self) -> Result<(), String> {
        self.write_text(String::new())
    }

    /// Return native clipboard metadata when the host exposes it.
    fn clipboard_info(&self) -> Result<Option<ClipboardInfo>, String> {
        Ok(None)
    }

    /// Return the host clipboard generation when the platform exposes one.
    /// Implementations use this to distinguish identical data from a new owner.
    fn clipboard_change_count(&self) -> Result<Option<u64>, String> {
        Ok(None)
    }

    /// Write clipboard text and return the generation produced by that write.
    /// GUI backends should perform both operations on their UI thread.
    fn write_text_with_change_count(&self, text: String) -> Result<Option<u64>, String> {
        self.write_text(text)?;
        self.clipboard_change_count()
    }

    /// Clear the clipboard only when it still has the generation we own.
    fn clear_text_if_change_count(&self, expected: u64) -> Result<(), String> {
        if self.clipboard_change_count()? == Some(expected) {
            self.clear_text()?;
        }
        Ok(())
    }

    /// Whether the host has a PRIMARY selection separate from its clipboard.
    fn supports_primary_selection(&self) -> bool {
        false
    }

    fn read_primary_text(&self) -> Result<Option<String>, String> {
        Err("PRIMARY selection is unavailable".to_owned())
    }

    fn write_primary_text(&self, _text: String) -> Result<(), String> {
        Err("PRIMARY selection is unavailable".to_owned())
    }
}

/// Host bell used by graphical front-ends for audible and visible feedback.
pub trait BellBackend {
    fn ring_bell(&self, frame_id: Option<usize>, visible: bool);
}

/// Native About panel used by graphical front-ends.
pub trait AboutPanelBackend {
    fn show(&self, frame_id: usize, version: &str) -> Result<(), String>;
}

/// A selectable choice or nonselectable text in a graphical dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogItem {
    Button(String),
    Text(String),
    /// Boundary between the left and right dialog groups.
    Separator,
}

/// Layout origin used by a popup menu's pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupMenuAnchor {
    Frame,
    TerminalMenuBar,
    Window(usize),
    TextArea(usize),
}

/// A popup menu's target frame, layout origin, and pixel offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PopupMenuPosition {
    pub frame_id: usize,
    pub anchor: PopupMenuAnchor,
    pub from_event: bool,
    pub x: i128,
    pub y: i128,
}

/// Host dialog backend used by interactive graphical front-ends. The logic
/// thread blocks until the UI returns the selected button index.
pub trait DialogBackend {
    fn choose(
        &self,
        frame_id: usize,
        message: &str,
        detail: Option<&str>,
        buttons: &[String],
    ) -> Result<Option<usize>, String>;

    /// Choose with a Question (false) or Information (true) dialog header.
    /// The default forwards to the existing chooser for older backends.
    fn choose_with_header(
        &self,
        frame_id: usize,
        message: &str,
        detail: Option<&str>,
        buttons: &[String],
        _header: bool,
    ) -> Result<Option<usize>, String> {
        self.choose(frame_id, message, detail, buttons)
    }

    /// Choose from structured items. Returned indices count only Button items.
    /// Older backends receive the selectable labels through their existing API.
    fn choose_with_items(
        &self,
        frame_id: usize,
        message: &str,
        detail: Option<&str>,
        items: &[DialogItem],
        header: bool,
    ) -> Result<Option<usize>, String> {
        let buttons: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                DialogItem::Button(label) => Some(label.clone()),
                DialogItem::Text(_) | DialogItem::Separator => None,
            })
            .collect();
        if buttons.is_empty() {
            return Ok(None);
        }
        self.choose_with_header(frame_id, message, detail, &buttons, header)
    }
}

/// Host file panel used by graphical file-name primitives.
pub trait FileDialogBackend {
    fn read_file_name(
        &self,
        prompt: &str,
        directory: Option<&str>,
        must_match: bool,
        initial: Option<&str>,
        directory_only: bool,
    ) -> Result<Option<std::path::PathBuf>, String>;

    fn read_file_name_for_frame(
        &self,
        _frame_id: Option<usize>,
        prompt: &str,
        directory: Option<&str>,
        must_match: bool,
        initial: Option<&str>,
        directory_only: bool,
    ) -> Result<Option<std::path::PathBuf>, String> {
        self.read_file_name(prompt, directory, must_match, initial, directory_only)
    }
}

/// Host font chooser used by graphical font-selection primitives. The
/// implementation may block the logic thread until the user selects or
/// dismisses the native chooser.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSelection {
    pub family: String,
    pub size: f64,
    pub weight: u16,
    pub slant: String,
    pub width: String,
}

pub trait FontSelectionBackend {
    fn select_font(
        &self,
        frame_id: usize,
        current: FontSelection,
    ) -> Result<Option<FontSelection>, String>;
}

/// Resolved face attributes for the character passed to `font-at`.
/// Font names are resolved by the graphical front-end so the returned
/// font object describes the face that its text system actually opened.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontAtStyle {
    pub family: Option<String>,
    pub weight: Option<u16>,
    pub width: Option<u8>,
    pub height: Option<u16>,
    pub bold: bool,
    pub italic: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontsetCandidate {
    pub family: Option<String>,
    pub languages: Vec<String>,
    pub sample: String,
    pub match_any_sample: bool,
}

pub struct OpenedFont {
    pub face: NativeFontFace,
    pub info: FontInfo,
    pub fallback_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OpenedFontsetCandidate {
    pub character: char,
    pub index: usize,
    pub name: String,
}

pub(crate) struct FontAtPosition {
    pub(crate) style: FontAtStyle,
    pub(crate) character: Option<char>,
    pub(crate) explicit_height: bool,
}

/// The graphical width of one character under a resolved face style.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontGlyphKey {
    pub style: FontAtStyle,
    pub character: char,
}

/// Measured text metrics for one graphical frame.
///
/// Widths use 1/64-pixel units so the runtime can perform deterministic wrap
/// decisions without depending on a window-system font library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameFontMetrics {
    /// Changes whenever the frame's default font identity or size changes.
    pub signature: u64,
    /// Width of the default face's `0' glyph, used as one Emacs text column.
    pub default_cell_width_64: u32,
    /// Widths known to the front-end. Missing glyphs fall back to Unicode cell widths.
    pub glyph_widths_64: HashMap<FontGlyphKey, u32>,
    /// Ascent and descent in pixels for glyphs with native baseline metrics.
    pub glyph_line_metrics: HashMap<FontGlyphKey, (usize, usize)>,
    pub fontset_revision: u64,
    pub opened_fontset_candidates: Vec<OpenedFontsetCandidate>,
}

/// Record the graphical font metrics published by the frontend for FRAME.
pub fn update_frame_font_metrics(
    interp: &mut Interp,
    frame_id: usize,
    mut metrics: FrameFontMetrics,
) {
    if metrics.fontset_revision != crate::editor::fontsets::revision(interp) {
        return;
    }
    let opened = std::mem::take(&mut metrics.opened_fontset_candidates);
    crate::editor::fontsets::remember_frame_openings(interp, frame_id, opened);
    if let Some(previous) = interp.frame_font_metrics.get_mut(&frame_id)
        && previous.signature == metrics.signature
    {
        previous.default_cell_width_64 = metrics.default_cell_width_64;
        previous.glyph_widths_64.extend(metrics.glyph_widths_64);
        previous.glyph_line_metrics.extend(metrics.glyph_line_metrics);
    } else {
        interp.frame_font_metrics.insert(frame_id, metrics);
    }
}

/// Font-family names available to a graphical front-end. Implementations
/// may query the native text system on its owning UI thread.
pub trait FontFamilyListBackend {
    fn list_families(&self, frame_id: usize) -> Result<Vec<String>, String>;

    /// The platform's default fixed-pitch family and point size.
    fn default_fixed_pitch_font(&self) -> Result<Option<(String, f64)>, String> {
        Ok(None)
    }

    /// Enumerate the actual styles installed for a family, or all families.
    fn font_faces(&self, _family: Option<&str>) -> Result<Option<Vec<NativeFontFace>>, String> {
        Ok(None)
    }

    fn font_has_char(&self, _name: &str, _character: char) -> Result<Option<bool>, String> {
        Ok(None)
    }

    fn font_glyphs(
        &self,
        _name: &str,
        _size: f64,
        _characters: &[u32],
    ) -> Result<Option<Vec<Option<FontGlyph>>>, String> {
        Ok(None)
    }

    fn font_variation_glyphs(&self, _name: &str, _character: char) -> Result<Vec<(u32, u16)>, String> {
        Ok(Vec::new())
    }

    fn shape_font_glyphs(
        &self,
        _name: &str,
        _size: f64,
        _characters: &[u32],
    ) -> Result<Option<Vec<ShapedFontGlyph>>, String> {
        Ok(None)
    }

    /// Resolve a rendered face to the font actually opened by the host text
    /// system. A missing result means no usable font is available.
    fn resolve_font_at(
        &self,
        _frame_id: usize,
        _style: &FontAtStyle,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// Measure glyph advances in 1/64 pixels, including glyphs outside the current grid.
    fn glyph_advances(
        &self,
        _frame_id: usize,
        _glyphs: &[FontGlyphKey],
        _family_alternatives: &[Vec<String>],
        _fontset_fallbacks: &HashMap<char, Vec<FontsetCandidate>>,
    ) -> Result<Vec<Option<u32>>, String> {
        Ok(Vec::new())
    }

    /// Return the native font used for a character and its opened metrics.
    fn native_font_at(
        &self,
        _frame_id: usize,
        _style: &FontAtStyle,
        _character: Option<char>,
        _fallbacks: &[FontsetCandidate],
    ) -> Result<Option<OpenedFont>, String> {
        Ok(None)
    }

    /// Information for an opened font family, or `None` when it cannot be
    /// opened. Metrics use integer pixel units like GNU's `font-info` vector.
    fn font_info(&self, _frame_id: usize, _name: &str) -> Result<Option<FontInfo>, String> {
        Ok(None)
    }

    /// Reinitialize the font resources used to render FRAME after the
    /// operating system reports that its font configuration has changed.
    fn reconsider_frame_fonts(&self, _frame_id: usize) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeFontFace {
    pub family: String,
    pub postscript_name: String,
    pub weight: String,
    pub slant: String,
    pub width: String,
    pub fixed_pitch: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontGlyph {
    pub code: u16,
    pub width: i64,
    pub left_bearing: i64,
    pub right_bearing: i64,
    pub ascent: i64,
    pub descent: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapedFontGlyph {
    /// Inclusive character indices of the cluster this glyph belongs to.
    pub from: usize,
    pub to: usize,
    pub character: u32,
    pub metrics: FontGlyph,
    /// Horizontal offset, vertical offset and replacement advance in pixels.
    pub adjustment: Option<[i64; 3]>,
}

/// The fourteen fields after an XLFD name's leading separator.
pub fn xlfd_fields(name: &str) -> Option<[&str; 14]> {
    name.strip_prefix('-')?
        .split('-')
        .collect::<Vec<_>>()
        .try_into()
        .ok()
}

/// Parse the family and size of the font names used by the frontend.
pub fn font_family_and_size(name: &str) -> (String, Option<f64>) {
    let positive_size = |value: &str| {
        value.parse::<f64>().ok().filter(|size| size.is_finite() && *size > 0.0)
    };
    if let Some(fields) = xlfd_fields(name) {
        let family = fields[1].replace('$', "-").replace('_', " ");
        let size = positive_size(fields[6]).or_else(|| positive_size(fields[7]).map(|size| size / 10.0));
        (family, size)
    } else if let Some((family, attributes)) = name.split_once(':') {
        let size = attributes.split(':').find_map(|attribute| {
            positive_size(attribute.strip_prefix("pixelsize=")?)
        });
        (family.to_owned(), size)
    } else if let Some((family, size)) = name.rsplit_once('-')
        && !family.is_empty()
        && let Some(size) = positive_size(size)
    {
        (family.to_owned(), Some(size))
    } else {
        (name.to_owned(), None)
    }
}

/// The weight, slant, and width explicitly named by a font specification.
pub fn font_name_style(name: &str) -> [Option<&str>; 3] {
    if let Some(fields) = xlfd_fields(name) {
        return [fields[2], fields[3], fields[4]].map(|field| {
            (!field.is_empty() && !field.contains(['*', '?'])).then_some(field)
        });
    }
    let Some((_, attributes)) = name.split_once(':') else {
        return [None; 3];
    };
    ["weight=", "slant=", "width="].map(|prefix| {
        attributes.split(':').find_map(|attribute| attribute.strip_prefix(prefix))
    })
}

pub fn format_font_xlfd(
    family: &str,
    [weight, slant, width]: [&str; 3],
    pixel_size: Option<i64>,
    point_size: Option<i64>,
    fixed_pitch: bool,
) -> String {
    let family = family.replace('-', "$").replace(' ', "_");
    let field = |size: Option<i64>| size.map_or_else(|| "*".to_owned(), |size| size.to_string());
    let pixels = field(pixel_size);
    let points = field(point_size);
    let spacing = if fixed_pitch { 'm' } else { 'p' };
    let weight = weight.replace('-', "");
    let slant = slant.replace('-', "");
    let width = width.replace('-', "");
    format!("-*-{family}-{weight}-{slant}-{width}-*-{pixels}-{points}-*-*-{spacing}-0-iso10646-1")
}

/// Font metrics exposed to Lisp by `font-info`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontInfo {
    pub opened_name: String,
    pub full_name: String,
    pub size: i128,
    pub height: i128,
    pub baseline_offset: i128,
    pub relative_compose: i128,
    pub default_ascent: i128,
    pub max_width: i128,
    pub ascent: i128,
    pub descent: i128,
    pub space_width: i128,
    pub average_width: i128,
    pub filename: Option<String>,
}

/// Metadata read from an image by the host renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageInfo {
    pub width: usize,
    pub height: usize,
    pub has_mask: bool,
    pub frame_count: usize,
    pub frame_delay: Option<f64>,
}

/// Host image decoder and cache operations used by window-system primitives.
pub trait ImageBackend {
    fn image_info(
        &self,
        _frame_id: usize,
        _source: GridImageSource,
        _index: Option<usize>,
        _max_image_size: Option<GridImageSizeLimit>,
    ) -> Result<Option<ImageInfo>, String> {
        Ok(None)
    }

    fn flush_image(&self, _frame_ids: Vec<usize>, _source: GridImageSource) -> Result<(), String> {
        Ok(())
    }

    /// `frame_ids` is `None` for every GUI frame; a filename restricts the
    /// operation to resources that refer to that file.
    fn clear_image_cache(
        &self,
        _frame_ids: Option<Vec<usize>>,
        _filename: Option<String>,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Requested native visibility of a graphical frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameVisibility {
    Visible,
    Hidden,
    Iconified,
}

/// Host devices used by text frames attached to a running daemon.
pub trait AttachedTerminalBackend {
    fn open(&self, name: &str, terminal_type: &str) -> io::Result<AttachedTerminalInfo>;
    fn close(&self, name: &str);
    fn set_frame(&self, name: &str, frame_id: Option<usize>);
    fn size(&self, name: &str) -> Option<(usize, usize)>;
    fn set_suspended(&self, name: &str, suspended: bool) -> io::Result<()>;
    fn set_mode_sequence(&self, name: &str, reset: bool, bytes: Vec<u8>);
    fn set_coding(&self, _name: &str, _coding: TerminalCoding) {}
    fn set_input_interrupt_mode(&self, _enabled: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_meta_mode(&self, _name: &str, _mode: TerminalMetaMode) {}
    fn set_output_flow_control(&self, _name: &str, _enabled: bool) -> io::Result<()> {
        Ok(())
    }
    /// Consume a quit event while Lisp owns the selected terminal.
    fn take_quit(&self, name: &str, discard_pending: bool) -> bool;
    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()>;
    fn ring_bell(&self, name: &str, _visible: bool) -> io::Result<()> {
        self.write(name, b"\x07")
    }
    fn disable_plain_underline(&self, _name: &str) {}
    fn set_termscript(&self, _name: &str, _file: Option<&std::path::Path>) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Face attributes available on a particular terminal device.
#[derive(Clone, Copy, Debug, Default)]
pub struct TerminalFaceCapabilities {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub styled_underlines: [bool; 4],
    pub strike: bool,
    pub overline: bool,
    pub inverse: bool,
}

pub struct AttachedTerminalInfo {
    pub face_capabilities: TerminalFaceCapabilities,
    pub output_buffer_size: std::rc::Rc<std::cell::Cell<usize>>,
    pub size: (usize, usize),
    pub color_cells: usize,
    /// The terminal's raw key sequences and corresponding Emacs key names.
    pub key_bindings: Vec<(Vec<u8>, String)>,
}

mod terminal_coding;
pub use terminal_coding::{TerminalCharset, TerminalCoding, TerminalDecoder, TerminalDesignation, TerminalEncoder};
pub(crate) use terminal_coding::{Iso2022Jp, TerminalLeadByte};

/// Interpretation of the high bit on terminal keyboard input.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TerminalMetaMode {
    Strip,
    Meta,
    Encoded,
    #[default]
    EightBit,
}

/// The host terminal used by a foreground text session.
pub struct LocalTerminal {
    pub face_capabilities: TerminalFaceCapabilities,
    pub name: String,
    pub controlling: bool,
    pub device_output: Option<LocalTerminalOutput>,
    pub hover_help_visible: bool,
    pub output_flow_control: bool,
    pub meta_mode: TerminalMetaMode,
    pub quit_char: u8,
    pub set_quit_char: Box<dyn Fn(u8)>,
    pub set_meta_mode: Option<Box<dyn Fn(TerminalMetaMode)>>,
    pub set_output_flow_control: Option<Box<dyn Fn(bool) -> io::Result<()>>>,
    pub set_input_interrupt_mode: Option<Box<dyn Fn(bool) -> io::Result<()>>>,
    pub kind: String,
    pub color_cells: usize,
    pub size: Box<dyn Fn() -> (usize, usize)>,
    pub suspend: std::rc::Rc<dyn Fn() -> std::io::Result<Option<u8>>>,
    pub take_quit: Box<dyn Fn(bool) -> bool>,
    pub write: Option<Box<dyn Fn(&[u8]) -> std::io::Result<()>>>,
    pub set_mode_sequence: Option<Box<dyn Fn(bool, Vec<u8>)>>,
    pub set_coding: Option<std::rc::Rc<dyn Fn(TerminalCoding)>>,
}

pub struct LocalTerminalOutput {
    pub buffer_size: std::rc::Rc<std::cell::Cell<usize>>,
    pub suspended: bool,
    pub set_suspended: Box<dyn Fn(bool) -> io::Result<()>>,
    pub set_termscript: Box<dyn Fn(Option<&std::path::Path>) -> io::Result<()>>,
    pub disable_plain_underline: Box<dyn Fn()>,
    pub ring_bell: Box<dyn Fn(bool) -> io::Result<()>>,
}

/// Host native window bridge used by GUI frame primitives.
pub trait FrameWindowBackend {
    /// Initialize the platform display even before its first frame is made.
    fn open_display(&self) -> Result<(), String> {
        Ok(())
    }

    fn display_metrics(&self) -> Result<Option<DisplayMetrics>, String> {
        Ok(None)
    }

    fn display_monitors(&self) -> Result<Option<DisplayMonitors>, String> {
        Ok(None)
    }

    fn frame_geometry(
        &self,
        _interp: &Interp,
        _frame_id: usize,
    ) -> Result<Option<NativeFrameGeometry>, String> {
        Ok(None)
    }

    /// Make FRAME available to a synchronous native operation. A GUI can
    /// publish its current frame state and wait until the window is created.
    fn prepare_frame(&self, _interp: &Interp, _frame_id: usize) -> Result<(), String> {
        Ok(())
    }
    fn set_visible(&self, frame_id: usize, visible: bool) -> Result<(), String>;
    fn set_visibility(&self, frame_id: usize, visibility: FrameVisibility) -> Result<(), String> {
        self.set_visible(frame_id, visibility == FrameVisibility::Visible)
    }
    fn raise(&self, frame_id: usize) -> Result<(), String>;
    fn lower(&self, frame_id: usize) -> Result<(), String>;
    fn restack(&self, _frame_id: usize, _relative_to: usize, _above: bool) -> Result<(), String> {
        Err("native relative frame restacking is unavailable".to_owned())
    }
    /// Return native frame IDs from topmost to bottommost.
    fn frame_list_z_order(&self) -> Result<Vec<usize>, String> {
        Err("native frame stacking order is unavailable".to_owned())
    }
    /// Open the native sharing picker for ITEMS, anchored to FRAME.
    fn send_items(&self, _frame_id: usize, _items: Vec<String>) -> Result<(), String> {
        Err("native item sharing is unavailable".to_owned())
    }
    /// Move the pointer relative to FRAME's native area and report its
    /// desktop position when the backend can provide it.
    fn warp_pointer_in_frame(
        &self,
        frame_id: usize,
        x: i128,
        y: i128,
    ) -> Result<Option<(i128, i128)>, String>;
    /// Move the pointer relative to FRAME's display and report its
    /// desktop position when the backend can provide it.
    fn warp_pointer_absolute(
        &self,
        frame_id: usize,
        x: i128,
        y: i128,
    ) -> Result<Option<(i128, i128)>, String>;
    /// Query the current pointer position in pixels relative to FRAME's display.
    fn current_mouse_absolute_pixel_position(
        &self,
        _frame_id: usize,
    ) -> Result<Option<(i128, i128)>, String> {
        Ok(None)
    }
    /// Query the current pointer position in FRAME's native area.
    fn current_mouse_frame_pixel_position(
        &self,
        _frame_id: usize,
    ) -> Result<Option<(i128, i128)>, String> {
        Ok(None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMetrics {
    pub pixel_width: i128,
    pub pixel_height: i128,
    pub mm_width: Option<i128>,
    pub mm_height: Option<i128>,
    pub planes: usize,
    pub color: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeFrameGeometry {
    pub outer_position: (i128, i128),
    pub outer_size: (i128, i128),
    pub viewport_size: (i128, i128),
    pub title_bar_height: i128,
    pub tool_bar_height: i128,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorGeometry {
    pub display_id: u32,
    pub name: String,
    pub geometry: [i128; 4],
    pub workarea: [i128; 4],
    pub mm_size: [Option<i128>; 2],
    /// AppKit screen origin used to translate GPUI window bounds.
    pub native_origin: [i128; 2],
}

#[derive(Debug)]
pub struct DisplayMonitors {
    pub monitors: Vec<MonitorGeometry>,
    pub frames: Vec<(usize, u32)>,
}

#[derive(Clone, Copy)]
pub struct MonitorAttributeSymbols {
    pub name: SymId,
    pub geometry: SymId,
    pub workarea: SymId,
    pub mm_size: SymId,
    pub frames: SymId,
    pub source: SymId,
}

impl MonitorAttributeSymbols {
    pub fn intern(i: &mut Interp) -> Self {
        Self {
            name: i.intern("name"),
            geometry: i.intern("geometry"),
            workarea: i.intern("workarea"),
            mm_size: i.intern("mm-size"),
            frames: i.intern("frames"),
            source: i.intern("source"),
        }
    }

    pub fn record(
        &self,
        monitor: &MonitorGeometry,
        frames: Value,
        source: Option<&str>,
    ) -> Value {
        let rectangle = |key, values: [i128; 4]| {
            let mut fields = Vec::with_capacity(5);
            fields.push(Value::Sym(key));
            fields.extend(values.into_iter().map(Value::Int));
            Value::list(fields)
        };
        let mut fields = vec![
            Value::cons(Value::Sym(self.name), Value::string(&monitor.name)),
            rectangle(self.geometry, monitor.geometry),
            rectangle(self.workarea, monitor.workarea),
            Value::list(vec![
                Value::Sym(self.mm_size),
                monitor.mm_size[0].map_or(Value::Nil, Value::Int),
                monitor.mm_size[1].map_or(Value::Nil, Value::Int),
            ]),
            Value::cons(Value::Sym(self.frames), frames),
        ];
        if let Some(source) = source {
            fields.push(Value::cons(Value::Sym(self.source), Value::string(source)));
        }
        Value::list(fields)
    }
}

/// Host color panel used by native GUI faces.
pub trait ColorPanelBackend {
    fn show(&self, frame_id: usize) -> Result<(), String>;
    fn show_character_palette(&self, frame_id: usize) -> Result<(), String>;
}

/// A quit request raised by a front-end thread while the interpreter is busy.
///
/// The pending count is consumed by `Interp::maybe_quit`. Requests consumed
/// there correspond to key events that are still in the front-end queue, so
/// `KeyIo` suppresses those events when it eventually receives them. Requests
/// whose key events reach `KeyIo` first are cleared there and keep their normal
/// command-loop meaning.
#[derive(Debug, Default)]
pub struct QuitRequest {
    pending: AtomicUsize,
    consumed: AtomicUsize,
    power_off_pending: AtomicBool,
}

impl QuitRequest {
    /// Record a quit key received by the front-end.
    pub fn request(&self) {
        let _ = self
            .pending
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(n.saturating_add(1))
            });
    }

    /// Record a power-off event so synchronous front-end waits can unwind.
    pub fn request_power_off(&self) {
        self.power_off_pending.store(true, Ordering::Release);
    }

    /// Check whether a power-off event is waiting to be consumed by the front-end.
    pub fn power_off_pending(&self) -> bool {
        self.power_off_pending.load(Ordering::Acquire)
    }

    /// Clear the power-off latch after its queued event reaches the command loop.
    pub fn clear_power_off(&self) {
        self.power_off_pending.store(false, Ordering::Release);
    }

    /// Transfer all pending host requests to the interpreter and arrange for
    /// their queued key events to be discarded later.
    pub(crate) fn take_for_eval(&self) -> bool {
        let count = self.pending.swap(0, Ordering::AcqRel);
        if count == 0 {
            return false;
        }
        let _ = self
            .consumed
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(n.saturating_add(count))
            });
        true
    }

    /// Return true when this key event belongs to a quit already delivered to
    /// the interpreter. Otherwise clear its not-yet-delivered request.
    pub fn discard_queued_key(&self) -> bool {
        if decrement_if_positive(&self.consumed) {
            true
        } else {
            decrement_if_positive(&self.pending);
            false
        }
    }
}

fn decrement_if_positive(counter: &AtomicUsize) -> bool {
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
        .is_ok()
}

/// Operation requested for an outgoing drag-and-drop session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragAction {
    /// Copy the dragged data at the destination.
    Copy,
    /// Move the dragged data to the destination.
    Move,
    /// Create a link to the dragged data at the destination.
    Link,
    /// The drop target chose an unspecified action.
    Private,
}

/// When an outgoing drag should return the frame the pointer enters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DragReturnFrameMode {
    /// Keep the drag in the native system until it is dropped or cancelled.
    #[default]
    Never,
    /// Return a frame as soon as the pointer enters it.
    Now,
    /// Wait until the pointer first leaves the source frame, then return a
    /// frame that it enters.
    Eventually,
}

/// Result of an outgoing drag session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DragResult {
    #[default]
    Cancelled,
    Action(DragAction),
    ReturnFrame(usize),
}

/// Host operating-system bridge for outgoing GUI drags.
pub trait DragBackend {
    /// Begin dragging the supplied TEXT and file PATHS from FRAME, then wait
    /// for the destination's action.
    fn begin_drag(
        &self,
        frame_id: usize,
        text: Option<&str>,
        paths: &[String],
        action: DragAction,
        return_frame: DragReturnFrameMode,
        allow_same_frame: bool,
        follow_tooltip: bool,
        tooltip: Option<&str>,
    ) -> Result<DragResult, String>;
}

/// Host application visibility bridge for NS hide commands.
pub trait ApplicationVisibilityBackend {
    fn hide(&self) -> Result<(), String>;
    fn activate(&self) -> Result<(), String>;
    /// Unhide the application, activate it, and optionally raise FRAME.
    /// Backends without distinct activation modes can fall back to `activate`.
    fn activate_unhidden(
        &self,
        _frame_id: Option<usize>,
        _bring_frame_to_front: bool,
    ) -> Result<(), String> {
        self.activate()
    }
    /// Restore a hidden application without requesting activation.
    fn unhide(&self) -> Result<(), String> {
        self.activate()
    }
    fn hide_other_apps(&self) -> Result<(), String>;
    fn set_dock_badge(&self, badge: Option<&str>) -> Result<(), String>;
    fn set_dock_progress(&self, progress: Option<f64>) -> Result<(), String>;
    fn request_user_attention(&self, urgency: Option<UserAttentionUrgency>) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserAttentionUrgency {
    Informational,
    Critical,
}

/// Result of executing an AppleScript from a native GUI front-end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppleScriptResult {
    Nil,
    String(String),
    Integer(i128),
    Other,
}

/// Native AppleScript bridge used by the macOS GUI front-end.
pub trait AppleScriptBackend {
    fn execute(&self, script: &str) -> Result<AppleScriptResult, String>;
}

/// Native macOS Services bridge used by NS frontend primitives.
pub trait NativeServiceBackend {
    fn perform_service(&self, service: &str, send: Option<&str>) -> Result<Option<String>, String>;
}

/// Host GUI resource database used by `x-get-resource`.
pub trait XResourceBackend {
    fn get_string_resource(&self, name: &str, class: &str) -> Result<Option<String>, String>;
}

/// Direction of a wheel or trackpad scroll event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseWheelDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Input from a front-end: key events, committed text, or mouse actions.
pub enum InputEvent {
    Key(i128),
    Text(String),
    /// One bracketed paste, retained as bytes until the frame's keyboard
    /// coding system is known.
    TerminalPaste { frame_id: Option<usize>, bytes: Vec<u8> },
    /// Execute a command selected from a native GUI menu.
    Command(String),
    /// Execute the command object retained by a native menu snapshot.
    NativeMenuCommand(NativeMenuCommandId),
    NativeToolBarCommand { command: NativeMenuCommandId, modifiers: i128 },
    /// A choice or dismissal of a specific popup, never a command dispatch.
    PopupMenuSelection { menu_id: usize, index: Option<usize> },
    /// Scroll a specific popup without dispatching a buffer wheel command.
    PopupMenuScroll { menu_id: usize, delta_lines: f32 },
    /// Point at an item in one displayed popup level without selecting it.
    PopupMenuHover { menu_id: usize, parent: Option<usize>, index: Option<usize> },
    /// Scroll a specific displayed submenu; None denotes the root level.
    PopupMenuScrollAt { menu_id: usize, parent: Option<usize>, delta_lines: f32 },
    /// Execute a GUI action with pre-supplied interactive arguments.
    CommandArgs { command: String, args: Vec<i128> },
    ReplaceText { range: Range<usize>, text: String },
    Drop {
        position: Option<MousePosition>,
        urls: Vec<String>,
        action: String,
    },
    /// Files opened by the operating system, optionally at a requested line.
    OpenFiles(Vec<(String, Option<usize>)>),
    /// A request from a native macOS Services provider.
    NativeService { name: String, argument: String },
    Xwidget(xwidget::XwidgetNotice),
    /// A native system sleep or wake event.
    SystemSleep { sleeping: bool },
    /// Apply a color dragged from the native color panel to the face under the pointer.
    ColorDrop {
        position: Option<MousePosition>,
        color: String,
        background: bool,
    },
    MouseDown(MouseInput),
    Mouse(MouseInput),
    /// Pointer movement while a mouse button is held.
    MouseMovement {
        position: Option<MousePosition>,
        /// Emacs keyboard modifier bits held while the pointer moved.
        modifiers: i128,
    },
    /// Pointer movement outside a drag, including movement over blank areas.
    MouseMoved {
        frame_id: Option<usize>,
        /// Window whose visible text rectangle contains the pointer, including blank space.
        text_window_id: Option<usize>,
        /// Frame-relative character-cell coordinates for `mouse-position`.
        frame_position: Option<(i128, i128)>,
        /// Frame-relative pixel coordinates for `mouse-pixel-position`.
        frame_pixel_position: Option<(i128, i128)>,
        position: Option<MousePosition>,
        /// Emacs keyboard modifier bits held while the pointer moved.
        modifiers: i128,
    },
    /// A wheel/trackpad event, with direction and available deltas from the front-end.
    MouseWheel {
        direction: MouseWheelDirection,
        modifiers: i128,
        position: MousePosition,
        /// Whole screen lines, or None for a pixel-only movement.
        line_count: Option<usize>,
        /// Pixel delta (x, y) from a precise wheel/trackpad event.
        pixel_delta: Option<(i128, i128)>,
    },
    /// A touchpad gesture ended, distinct from the final wheel delta.
    TouchEnd {
        modifiers: i128,
        position: MousePosition,
    },
    /// A native window manager moved a graphical frame.
    FrameMoved {
        frame_id: usize,
        left: i128,
        top: i128,
    },
    /// Native X11 window ID for a graphical frame.
    FrameOuterWindowId {
        frame_id: usize,
        outer_window_id: u32,
    },
    /// Update the runtime's graphical glyph widths for one frame.
    FrameFontMetrics {
        frame_id: usize,
        metrics: FrameFontMetrics,
    },
    /// Move a window's vertical or horizontal scroll bar to a logical offset.
    ScrollBar {
        window_id: usize,
        orientation: GridScrollBarOrientation,
        offset: usize,
        max_offset: usize,
        text_width: usize,
        /// Mouse click or completed drag associated with this scroll update.
        mouse: Option<MouseInput>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    /// GUI back navigation button, delivered as mouse-8.
    Back,
    /// GUI forward navigation button, delivered as mouse-9.
    Forward,
}

impl MouseButton {
    fn number(self) -> u8 {
        match self {
            Self::Left => 1,
            Self::Middle => 2,
            Self::Right => 3,
            Self::Back => 8,
            Self::Forward => 9,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseArea {
    ModeLine,
    HeaderLine,
    TabBar,
    TabLine,
    LeftMargin,
    RightMargin,
    LeftFringe,
    RightFringe,
    RightDivider,
    BottomDivider,
    VerticalLine,
    VerticalScrollBar,
    HorizontalScrollBar,
    ImageMap(SymId),
}

impl MouseArea {
    pub(crate) fn symbol(self, i: &mut Interp) -> Value {
        let name = match self {
            Self::ModeLine => "mode-line",
            Self::HeaderLine => "header-line",
            Self::TabBar => "tab-bar",
            Self::TabLine => "tab-line",
            Self::LeftMargin => "left-margin",
            Self::RightMargin => "right-margin",
            Self::LeftFringe => "left-fringe",
            Self::RightFringe => "right-fringe",
            Self::RightDivider => "right-divider",
            Self::BottomDivider => "bottom-divider",
            Self::VerticalLine => "vertical-line",
            Self::VerticalScrollBar => "vertical-scroll-bar",
            Self::HorizontalScrollBar => "horizontal-scroll-bar",
            Self::ImageMap(id) => return Value::Sym(id),
        };
        Value::Sym(i.q(name))
    }
}

/// Identifies the Lisp value rendered as a mouse event object. These are
/// stable references into the source buffer snapshot, rather than Lisp values,
/// so a position can cross the GUI thread boundary safely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseObjectSource {
    TextProperty { position: usize, property: SymId },
    OverlayProperty { index: usize, property: SymId },
}

/// Lisp object and character position under a mouse event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseObject {
    Image { source: MouseObjectSource },
    TabBarItem { number: i128, close: bool },
    String {
        source: MouseObjectSource,
        position: usize,
    },
}

/// Sentinel for mouse locations that are outside buffer text.
pub const MOUSE_POSITION_NO_BUFFER: usize = usize::MAX;

/// A text position mapped from the front-end's most recent grid snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MousePosition {
    pub buffer_id: usize,
    /// Zero-based position in BUFFER, or `MOUSE_POSITION_NO_BUFFER` if the
    /// mouse location is not in buffer text.  Mode-line position is in its
    /// identification string when `mode_line_buffer_name` is true.
    pub buffer_position: usize,
    /// UTF-16 offset used by the native text input APIs.
    pub utf16_offset: usize,
    /// Pixel coordinates relative to the target window's text area.
    pub x: i128,
    pub y: i128,
    /// Display row and character column.
    pub row: usize,
    pub column: usize,
    /// Target window for nonselected buffer rows or non-buffer areas such as
    /// mode lines.
    pub window_id: Option<usize>,
    /// Window area under the pointer; nil denotes buffer text.
    pub area: Option<MouseArea>,
    /// Display image or string under the pointer, if any.
    pub object: Option<MouseObject>,
    /// Milliseconds since this front-end's monotonic mouse-event epoch.
    pub timestamp: i128,
    /// The pointer is over the mode-line buffer-identification field.
    pub mode_line_buffer_name: bool,
}

/// Convert an absolute pointer position to content-relative frame pixels and cells.
pub fn frame_relative_mouse_position(
    absolute: (i128, i128),
    frame_origin: (i128, i128),
    content_top_offset: i128,
    cell_size: (i128, i128),
) -> ((i128, i128), (i128, i128)) {
    let pixel_position = (
        absolute.0.saturating_sub(frame_origin.0),
        absolute
            .1
            .saturating_sub(frame_origin.1)
            .saturating_sub(content_top_offset),
    );
    let cell_position = (
        pixel_position.0.div_euclid(cell_size.0.max(1)),
        pixel_position.1.div_euclid(cell_size.1.max(1)),
    );
    (pixel_position, cell_position)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseInput {
    pub button: MouseButton,
    pub click_count: usize,
    /// The front end observed movement between the press and release.
    pub dragged: bool,
    /// Emacs keyboard modifier bits for the event.
    pub modifiers: i128,
    pub start: MousePosition,
    pub end: MousePosition,
}

pub(crate) enum RedisplayRequest {
    Explicit,
    ProcessOutput,
}

/// Frontend-agnostic key/render interface used by the command loop
/// and the nested minibuffer/isearch loops. The crossterm `Terminal`
/// implements it directly; the gpui front-end implements it over a
/// channel to the UI thread.
pub trait KeyIo {
    /// Poll for a key event, waiting at most `dur`. Returns an Emacs
    /// key code (char + modifier bits).
    fn poll_key(&mut self, dur: Duration) -> io::Result<Option<i128>>;
    /// Poll for input while preserving committed text as text.
    /// Key-only front-ends inherit this implementation.
    fn poll_input(&mut self, dur: Duration) -> io::Result<Option<InputEvent>> {
        self.poll_key(dur).map(|key| key.map(InputEvent::Key))
    }
    /// Read an event before terminal character and escape decoding.
    /// Frontends that only have logical events keep their normal behavior.
    fn poll_raw_terminal_input(&mut self, dur: Duration) -> io::Result<Option<InputEvent>> {
        self.poll_input(dur)
    }
    /// Decode terminal characters while leaving command sequences as keys.
    fn poll_terminal_character(&mut self, dur: Duration) -> io::Result<Option<InputEvent>> {
        self.poll_input(dur)
    }
    /// Wait for input, reporting undecoded terminal input separately from
    /// any already available frontend event.
    fn poll_wait_input(&mut self, dur: Duration) -> io::Result<(bool, Option<InputEvent>)> {
        self.poll_input(dur).map(|event| (false, event))
    }
    /// Poll keyboard and click events in a nested search loop. Front-ends
    /// retain their key-polling policy for other events, such as deferring
    /// operating-system file-open requests until the outer command loop.
    fn poll_key_or_mouse(&mut self, dur: Duration) -> io::Result<Option<InputEvent>> {
        self.poll_key(dur).map(|key| key.map(InputEvent::Key))
    }
    /// A close/shutdown request that must release a nested popup input loop.
    fn popup_should_cancel(&self) -> bool {
        false
    }
    /// Push a key back onto the pending queue.
    fn unread(&mut self, k: i128);
    /// Discard currently pending frontend input without waiting for new input.
    fn discard_input(&mut self) -> io::Result<()> {
        while self.poll_input(Duration::ZERO)?.is_some() {}
        Ok(())
    }
    /// Run the pre-redisplay callback for a specific set of windows.
    fn run_pre_redisplay_for_windows(
        &mut self,
        i: &mut Interp,
        windows: Vec<crate::editor::WindowRef>,
    ) -> Result<(), crate::lisp::error::Flow> {
        crate::lisp::builtins::xwidget::prune_views(i);
        crate::editor::winxtra::run_pre_redisplay_function(i, windows.clone())?;
        crate::editor::winxtra::apply_window_start_requests(i, &windows)?;
        crate::editor::winxtra::reveal_clipped_cursor_lines(i, &windows);
        mode_line::prepare(i, &windows)?;
        render::prepare_mode_line_remote(i, windows)
    }
    /// Run the configured pre-redisplay function for the windows this
    /// front-end will draw. Multi-window front-ends can override this.
    fn run_pre_redisplay_functions(
        &mut self,
        i: &mut Interp,
    ) -> Result<(), crate::lisp::error::Flow> {
        let windows = i
            .selected_frame
            .as_ref()
            .map(crate::editor::changes::frame_windows)
            .unwrap_or_default();
        self.run_pre_redisplay_for_windows(i, windows)
    }
    /// Repaint the whole frame.
    fn render(&mut self, i: &Interp) -> io::Result<()>;
    /// Repaint an idle animation without processing unrelated frame changes.
    /// Front-ends that do not specialize this path use the regular mutable render.
    fn render_idle_animation(&mut self, i: &mut Interp) -> io::Result<()> {
        self.render_mut(i)
    }
    /// Buffer positions currently hovered by this front-end, paired with
    /// their owning frames. Used to evaluate dynamic help properties before
    /// the read-only renderer consumes the corresponding snapshot.
    fn dynamic_help_echo_positions(
        &self,
        _i: &Interp,
    ) -> Vec<(crate::editor::FrameRef, MousePosition)> {
        Vec::new()
    }
    /// Dispatch help found under the current pointer after the grid is built.
    fn update_hover_help(
        &mut self,
        _i: &mut Interp,
    ) -> Result<bool, crate::lisp::error::Flow> {
        Ok(false)
    }
    /// Repaint with mutable runtime access for redisplay forms that evaluate Lisp.
    /// Existing front-ends keep the read-only renderer unless they override this.
    fn render_mut(&mut self, i: &mut Interp) -> io::Result<()> {
        render::update_tty_echo_area(i);
        let targets = self.dynamic_help_echo_positions(i);
        let _render_cache = render::prepare_frontend_render_cache(i, &targets)
            .map_err(|flow| io::Error::other(format!("redisplay: {flow:?}")))?;
        self.render(i)?;
        if self
            .update_hover_help(i)
            .map_err(|flow| io::Error::other(format!("hover help: {flow:?}")))?
        {
            self.render(i)?;
        }
        Ok(())
    }
    /// Finish sending queued output for a synchronous redisplay request.
    fn finish_redisplay(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// Most recently observed native pointer position, in the display-relative
    /// pixel coordinates of the selected frame, when the frontend has one.
    fn mouse_absolute_pixel_position(&self, _i: &Interp) -> Option<(i128, i128)> {
        None
    }
    /// Whether this front-end needs periodic renders without input or
    /// runtime activity (for example, a terminal cursor animation).
    fn render_on_idle(&self) -> bool {
        true
    }
    /// Consume a front-end event that requires redisplay without being
    /// represented as a key or text input, such as a resize.
    fn take_render_request(&mut self) -> bool {
        false
    }
    /// Frame selected by the most recent native input or focus-in event.
    /// Multi-window front-ends use this to select the corresponding Lisp
    /// frame before handling that event. Single-window front-ends inherit
    /// the default.
    fn take_frame_selection(&mut self) -> Option<usize> {
        None
    }
    /// Native frame position change consumed by a key-only nested loop.
    fn take_frame_moved(&mut self) -> Option<(usize, i128, i128)> {
        None
    }
    /// Native X11 window ID reported for a graphical frame.
    fn take_frame_outer_window_id(&mut self) -> Option<(usize, u32)> {
        None
    }
    /// Visibility change reported by the native window manager.
    fn take_frame_visibility_update(&mut self) -> Option<(usize, FrameVisibility)> {
        None
    }
    /// Fullscreen/maximized mode reported by the native window manager.
    /// `None` as the inner value means that the frame returned to windowed mode.
    fn take_frame_fullscreen_update(&mut self) -> Option<(usize, Option<&'static str>)> {
        None
    }
    /// Effective appearance reported for a native frame.
    fn take_frame_appearance(&mut self) -> Option<(usize, &'static str)> {
        None
    }
    /// Focus change reported by the native window manager.
    fn take_frame_focus_update(&mut self) -> Option<(usize, bool)> {
        None
    }
    /// Frame whose native window received a close request.
    fn take_frame_delete_request(&mut self) -> Option<usize> {
        None
    }
    /// Whether a native sleep or wake notification is pending.
    fn take_system_sleep_update(&mut self) -> Option<bool> {
        None
    }
    /// Whether the operating system is asking the editor to save and quit.
    fn take_power_off_request(&mut self) -> bool {
        false
    }
    /// Show TEXT in the echo area (minibuffer prompt/status).
    fn draw_echo(&mut self, text: &str) -> io::Result<()>;
    /// Show minibuffer text while retaining front-end style information.
    /// Key-only front-ends inherit the plain echo-area implementation.
    fn draw_echo_with_state(&mut self, _i: &Interp, text: &str) -> io::Result<()> {
        self.draw_echo(text)
    }
    /// Show an echo-area message while preserving the displayed buffer cursor
    /// unless `cursor-in-echo-area` requests moving it into the message.
    fn draw_echo_message_with_state(&mut self, _i: &Interp, text: &str) -> io::Result<()> {
        self.draw_echo(text)
    }
    /// Current frame size in text cells.
    fn size(&self) -> (usize, usize);
    /// Native pixel geometry for the frames currently known to this
    /// front-end. The shared command loop publishes these dimensions before
    /// running frame-size change hooks.
    fn frame_pixel_geometry(&self) -> Vec<(usize, i128, i128)> {
        Vec::new()
    }
}

mod bitmap;
pub mod xwidget;
mod fringe;
pub(crate) mod mode_line;
pub(crate) use mode_line::{FormattedLine, FormattedLineGlyph, FormattedWindowLines};
pub(crate) use mode_line::format_for_lisp as format_mode_line;
mod command;
#[cfg(unix)]
pub use command::shutdown_disconnected_terminal;
mod render;
pub(crate) use render::{update_tty_echo_area, update_tty_echo_area_after_resize};
mod popup;
mod menus;
mod menu_commands;
pub use menu_commands::{NativeMenuCommandId, PreparedToolBarItem, WeakNativeMenuCommandId};
pub(crate) use menu_commands::NativeMenuCommands;
pub use menus::prepare_native_menus;

pub fn prepared_tool_bar(i: &crate::lisp::Interp, frame_id: usize) -> &[PreparedToolBarItem] {
    i.native_menu_commands.tool_bar(frame_id).unwrap_or_default()
}
pub use popup::{PopupMenu, PopupMenuEntry, PopupMenuNavigation};
pub(crate) use popup::{PopupSelection, show_popup_menu};
pub(crate) use command::{
    KeyTranslation, event_key_code, key_event_lisp_value, minibuf_dispatch_key,
    mouse_event_position, mouse_object_value, queue_tool_bar_event,
    translate_command_sequence,
};
pub use command::{
    batch_command_error, dispatch_key_core, install_minibuf_reader, nonblocking_sleep,
    check_shutdown_signal, replay_macro_events, run_batch_editor, run_daemon_editor, run_editor_with,
    run_editor_with_shared,
};
pub use render::{
    BoxStyle, BoxStyleKind, CellColor, CellStyle, UnderlineStyle, Grid, GridBottomDivider, GridCursor,
    GUI_DEFAULT_BACKGROUND_RGB, GUI_DEFAULT_FOREGROUND_RGB,
    GridCursorShape, GridFringeBitmap, GridFringeBitmapAlign, GridHelpEcho, GridHelpEchoSource,
    GridImage,
    GridImageConversion, GridImageMapArea, GridImageMapShape, GridImageSizeLimit,
    GridImageSlice, GridImageSlicePart, GridImageSlicePixels, GridImageSource, GridInput,
    GridInputPosition,
    GridInputRow,
    GridBidiDirection, GridBidiDisabledRange, GridBidiGlyphRow, GridBidiParagraphRange, GridComposition,
    GridCompositionComponent, GridCompositionGlyph, GridCompositionGlyphRun, GridCompositionLayout,
    GridInputSelection, GridMenu, GridPixelwiseSegment, GridStipple, GridStretchGlyph, GridTextOffset, GridPointerShape,
    GridPointerRegion,
    GridTooltipPosition,
    GridTooltip, GridTooltipRun,
    GridModeLine, GridHeaderLine, GridTabLine, GridVScroll, GridVerticalLine, GridWindowRowHeights,
    GridWindowTextArea, GridWindowTextPixels,
    GridMenuItem, GridPopupMenuItem, GridRightDivider, GridScrollBar, GridScrollBarOrientation, GridTabBarItem,
    GridTabBarRow,
    GridToolBarItem, character_uses_rtl_metrics, fit_text_to_cells, fit_text_to_cells_with_tab_width,
    dispatch_hover_help,
    render_frame_grid_with_input_cached, render_frame_grid_with_mouse_position_cached,
    render_frame_grid_with_mouse_position_cached_mut,
    render_grid, render_grid_mut, render_grid_with_input_cached, render_terminal_frame,
    render_grid_with_mouse_position_cached, render_grid_with_mouse_position_cached_mut,
};
pub(crate) use render::effective_scroll_margin;
pub(crate) use render::{measure_window_end, position_at_display_cell, position_display_cell, window_text_rows_for_lisp};
pub(crate) use render::{dispatch_hover_help_value, tty_hover_help};
pub(crate) use render::TtyDisplayRow;
pub(crate) use render::composed_display_line_bounds;
pub(crate) use render::{
    display_glyph_character, invisibly_displayed, invisibility_for_property, Visibility,
    motion_line_rows_for_window, native_motion_rows_from_column, native_tab_motion_line_rows,
    terminal_motion_rows_from_column,
    truncated_terminal_line_rows_for_motion, window_display_table,
};
pub(crate) use render::position_at_vertical_scrollbar_row;
pub(crate) use render::{ImageSpecInfo, image_spec_info, parse_image_spec};
pub(crate) use render::{graphical_buffer_pixel_size, window_layout_pixel_size};
pub(crate) use render::grid_tooltip_from_string;
pub(crate) use render::{
    default_face_font_style, future_default_face_font_style, window_face_font_styles,
};
pub(crate) use render::{frame_chrome_layout, frame_chrome_rows};
pub(crate) use menus::native_tab_bar_height;
pub(crate) use render::{tool_bar_pixel_height_for_frame, tool_bar_rows_for_frame};
pub(crate) use render::frame_fringe_pixels;
pub(crate) use render::{native_cursor_ascent, window_rendered_row_metrics, window_text_geometry, window_text_pixel_rows};
pub(crate) use render::window_text_display_pixel_size;
pub(crate) use render::{
    font_at_style_for_buffer_position, font_at_style_for_string_position,
};
pub(crate) use render::visual_line_ranges_for_window;
pub(crate) use render::{
    WindowLineRows, normalize_visual_window_start, rtl_vertical_motion_offset, visual_line_rows_for_window,
};
pub(crate) use render::{
    buffer_setting, buffer_tab_width, line_number_display_settings, line_number_gutter_at_position,
};
pub(crate) use render::line_face_style;
pub(crate) use render::{hidden_text_end, visible_fontification_ranges};
pub(crate) use render::automatic_composition::{
    prepare_motion as prepare_motion_automatic_compositions,
    prepare_window as prepare_window_automatic_compositions,
};

pub(crate) use render::tty_face_attributes_supported;

pub(crate) fn gui_face_attributes_supported(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    attributes: &crate::lisp::Value,
) -> bool {
    render::gui_face_attributes_supported(i, frame, attributes)
}
