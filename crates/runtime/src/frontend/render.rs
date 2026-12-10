//! Resolve faces and render editor state into a frontend-neutral grid.
use super::{
    FontAtPosition, FontAtStyle, FontGlyphKey, FrameFontMetrics, MouseArea, MouseObject, MouseObjectSource,
    MousePosition,
};
use crate::lisp::text::{EmacsChar, EmacsStr, EmacsText};
use crate::{
    buffer::Buffer,
    lisp::{Interp, Value, value::{BufferRef, StrRef, SymId}},
};
use num_traits::{Signed, ToPrimitive};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ops::Range,
    rc::Rc,
    sync::Arc,
};
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};
use unicode_width::UnicodeWidthChar;

mod tab_bar;
pub(super) use tab_bar::{measure_native_tab_bar, native_tab_bar_width};

mod pixel_size;
mod static_composition;
pub(crate) mod automatic_composition;
mod terminal_bidi;
pub use static_composition::{
    GridCompositionComponent, GridCompositionGlyph, GridCompositionGlyphRun, GridCompositionLayout,
};
pub(crate) use static_composition::display_line_bounds as composed_display_line_bounds;
use static_composition::{DisplayStringComposition, NativeComposition, NativeCompositionFonts};
pub(crate) use pixel_size::{graphical_buffer_pixel_size, window_layout_pixel_size};

/// A terminal color: RGB. Face color specs (names, `#rgb' forms) are
/// resolved to this at render time; the crossterm front-end emits
/// true-color SGR, the gpui front-end paints it directly.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct CellColor(pub u8, pub u8, pub u8);

/// Default GUI colors used when a frame does not specify face colors.
pub const GUI_DEFAULT_FOREGROUND_RGB: u32 = 0xc5c8c6;
pub const GUI_DEFAULT_BACKGROUND_RGB: u32 = 0x1d1f21;
pub const GUI_DEFAULT_FOREGROUND: CellColor = CellColor(0xc5, 0xc8, 0xc6);
pub const GUI_DEFAULT_BACKGROUND: CellColor = CellColor(0x1d, 0x1f, 0x21);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BoxStyleKind {
    #[default]
    Flat,
    Released,
    Pressed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BoxStyle {
    /// Left and right border widths. Negative widths are drawn inside.
    pub vertical_width: i16,
    /// Top and bottom border widths. Negative widths are drawn inside.
    pub horizontal_width: i16,
    pub color: Option<CellColor>,
    pub kind: BoxStyleKind,
}

impl Default for BoxStyle {
    fn default() -> Self {
        BoxStyle {
            vertical_width: 1,
            horizontal_width: 1,
            color: None,
            kind: BoxStyleKind::Flat,
        }
    }
}

impl BoxStyle {
    fn line_height_padding(self) -> usize {
        2 * self.horizontal_width.max(0) as usize
    }

    fn glyph_width_padding(self, before: Option<Self>, after: Option<Self>) -> usize {
        usize::from(self.vertical_width.unsigned_abs())
            * (usize::from(before != Some(self)) + usize::from(after != Some(self)))
    }
}

/// The merged face attributes for one screen cell.  `Option' fields
/// are tri-state during merging (None = unspecified, Some(false) =
/// explicitly cleared) and collapsed to plain bools once merged.
/// Underline shapes recognized by the face system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum UnderlineStyle {
    #[default]
    Single = 1,
    Double = 2,
    Wave = 3,
    Dots = 4,
    Dashes = 5,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct CellStyle {
    pub fg: Option<CellColor>,
    pub bg: Option<CellColor>,
    pub tty_fg: Option<u32>,
    pub tty_bg: Option<u32>,
    /// Deferred until the final foreground/background pair is known.
    pub distant_foreground: Option<CellColor>,
    /// Index into `Grid::font_families` for an explicit face family.
    pub font_family: Option<u16>,
    /// Explicit font weight, in GNU's 100–900 scale.
    pub font_weight: Option<u16>,
    /// Explicit font width as a percentage of normal width.
    pub font_width: Option<u8>,
    /// Explicit font height in tenths of a point.
    pub font_height: Option<u16>,
    pub box_style: Option<BoxStyle>,
    /// Index into `Grid::stipples` for a bitmap background pattern.
    pub stipple: Option<u16>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub underline_color: Option<CellColor>,
    pub tty_underline_color: Option<u32>,
    pub underline_style: UnderlineStyle,
    pub overline: bool,
    pub overline_color: Option<CellColor>,
    pub strike: bool,
    pub strike_color: Option<CellColor>,
    /// `:inverse-video': swap foreground/background.  Front-ends invert
    /// themselves (so a colored inverse cell keeps its colors swapped
    /// rather than emitting SGR 7 on top of them).
    pub inverse: bool,
    /// The face's `:extend' flag: the face's background covers the
    /// empty cells past the end of the line (region-face semantics).
    pub extend: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GridCursorShape {
    Block,
    Hollow,
    Bar,
    HBar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridCursor {
    pub window_id: usize,
    pub row: usize,
    pub column: usize,
    /// UTF-8 start offset in the rendered row.
    pub index: usize,
    /// UTF-8 end offset when the cursor should stretch over the next glyph.
    pub after_index: Option<usize>,
    pub shape: GridCursorShape,
    /// Pixel width for bar/hbar cursors and explicit cursor widths.
    pub thickness: usize,
    pub color: Option<CellColor>,
    pub selected: bool,
}

#[derive(Clone, Copy)]
struct CursorStyle {
    shape: GridCursorShape,
    thickness: usize,
    box_size: Option<usize>,
}

/// A 1-bit bitmap used as a face background stipple.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GridStipple {
    pub width: u16,
    pub height: u16,
    pub data: Arc<[u8]>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridImage {
    pub row: usize,
    pub column: usize,
    /// Source Lisp property for `posn-image` hit testing.
    pub object_source: Option<MouseObjectSource>,
    /// Pointer shape requested by the image descriptor's `:pointer` property.
    pub pointer: Option<GridPointerShape>,
    pub source: GridImageSource,
    /// Selected zero-based frame for multi-frame images.
    pub index: Option<usize>,
    /// Conversion requested by the image descriptor.
    pub conversion: Option<GridImageConversion>,
    /// Whether transformed pixels should be smoothed, when explicitly set.
    pub transform_smoothing: Option<bool>,
    /// Source pixel limit captured from `max-image-size` for this render.
    pub max_image_size: Option<GridImageSizeLimit>,
    /// Dimensions explicitly requested by the image descriptor.
    pub width: Option<usize>,
    pub height: Option<usize>,
    /// Intrinsic dimensions available for SVG images.
    pub intrinsic_width: Option<usize>,
    pub intrinsic_height: Option<usize>,
    /// Image-map hotspots, in the displayed image's pixel coordinates.
    pub map: Vec<GridImageMapArea>,
    /// Optional source rectangle selected by a `display` slice specification.
    pub slice: Option<GridImageSlice>,
}

/// One coordinate in GNU's `(slice X Y WIDTH HEIGHT)` image specification.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GridImageSlicePart {
    Pixels(usize),
    /// IEEE-754 bits for a fraction of the corresponding image dimension.
    Fraction(u64),
}

impl GridImageSlicePart {
    fn resolve(self, extent: Option<usize>) -> Option<usize> {
        match self {
            Self::Pixels(pixels) => Some(pixels),
            Self::Fraction(bits) => {
                let extent = extent?;
                let fraction = f64::from_bits(bits);
                (fraction.is_finite() && (0.0..=1.0).contains(&fraction))
                    .then(|| (extent as f64 * fraction).round() as usize)
            }
        }
    }
}

/// Source rectangle selected by a `display` slice specification.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridImageSlice {
    pub x: GridImageSlicePart,
    pub y: GridImageSlicePart,
    pub width: GridImageSlicePart,
    pub height: GridImageSlicePart,
}

/// Pixel coordinates resolved against an image's displayed dimensions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridImageSlicePixels {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl GridImageSlice {
    pub fn resolve(
        self,
        image_width: Option<usize>,
        image_height: Option<usize>,
    ) -> Option<GridImageSlicePixels> {
        let pixels = GridImageSlicePixels {
            x: self.x.resolve(image_width)?,
            y: self.y.resolve(image_height)?,
            width: self.width.resolve(image_width)?,
            height: self.height.resolve(image_height)?,
        };
        (pixels.width > 0 && pixels.height > 0).then_some(pixels)
    }
}

impl GridImage {
    /// Full displayed size before applying an optional source slice.
    pub fn display_dimensions(&self) -> (Option<usize>, Option<usize>) {
        image_display_dimensions(
            self.width,
            self.height,
            self.intrinsic_width,
            self.intrinsic_height,
        )
    }

    /// Visible size after applying an optional source slice.
    pub fn visible_dimensions(&self) -> (Option<usize>, Option<usize>) {
        image_visible_dimensions(
            self.width,
            self.height,
            self.intrinsic_width,
            self.intrinsic_height,
            self.slice,
        )
    }

    /// Resolve the source rectangle against the full displayed image size.
    pub fn resolved_slice(&self) -> Option<GridImageSlicePixels> {
        let dimensions = self.display_dimensions();
        self.slice?.resolve(dimensions.0, dimensions.1)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GridImageConversion {
    Disabled,
    EdgeDetection {
        matrix: [i32; 9],
        color_adjust: i32,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GridImageSizeLimit {
    Pixels(u64),
    /// The IEEE-754 bits of the frame width/height ratio.
    FrameRatioBits(u64),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridImageMapArea {
    pub id: SymId,
    pub shape: GridImageMapShape,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum GridImageMapShape {
    Rectangle {
        left: i128,
        top: i128,
        right: i128,
        bottom: i128,
    },
    Circle {
        x: i128,
        y: i128,
        radius_bits: u64,
    },
    Polygon(Vec<(i128, i128)>),
}

impl GridImageMapArea {
    pub fn contains(&self, x: i128, y: i128) -> bool {
        match &self.shape {
            GridImageMapShape::Rectangle {
                left,
                top,
                right,
                bottom,
            } => x >= *left && y >= *top && x <= *right && y <= *bottom,
            GridImageMapShape::Circle {
                x: center_x,
                y: center_y,
                radius_bits,
            } => {
                let radius = f64::from_bits(*radius_bits);
                let dx = (center_x - x) as f64;
                let dy = (center_y - y) as f64;
                dx * dx + dy * dy <= radius * radius
            }
            GridImageMapShape::Polygon(points) => {
                let Some(&(mut x0, mut y0)) = points.last() else {
                    return false;
                };
                let mut inside = false;
                for &(x1, y1) in points {
                    let previous_x = x0;
                    let previous_y = y0;
                    x0 = x1;
                    y0 = y1;
                    if x0 >= x {
                        if previous_x >= x {
                            continue;
                        }
                    } else if previous_x < x {
                        continue;
                    }
                    if y > y0 && y > previous_y {
                        continue;
                    }
                    if y < y0 + ((previous_y - y0) * (x - x0)) / (previous_x - x0) {
                        inside = !inside;
                    }
                }
                inside
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GridFringeBitmapAlign {
    Center,
    Top,
    Bottom,
}

/// A monochrome fringe bitmap. Each byte holds one row, most significant bit
/// on the left, matching GNU's standard eight-pixel fringe bitmaps.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridFringeBitmap {
    pub row: usize,
    pub column: usize,
    pub pixel_width: usize,
    pub bits: Arc<[u8]>,
    pub align: GridFringeBitmapAlign,
    pub repeat: bool,
    pub style: CellStyle,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum GridImageSource {
    /// A native view using the same inline display geometry as an image.
    Xwidget(u64),
    File {
        path: String,
        format: Option<String>,
    },
    FileWithSvgOptions {
        path: String,
        base_uri: Option<String>,
        css: Option<String>,
    },
    Data {
        format: String,
        bytes: Arc<[u8]>,
    },
    DataWithBaseUri {
        format: String,
        bytes: Arc<[u8]>,
        base_uri: String,
    },
    DataWithSvgOptions {
        format: String,
        bytes: Arc<[u8]>,
        base_uri: Option<String>,
        css: Option<String>,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridMenu {
    pub label: String,
    pub items: Vec<GridMenuItem>,
    /// Direct top-level command by symbol name.
    pub command: Option<String>,
    /// Runtime-owned command object, used instead of a symbol name.
    pub command_id: Option<super::NativeMenuCommandId>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridMenuItem {
    pub label: String,
    /// Prepared constant help text for the native menu tooltip.
    pub help: Option<String>,
    pub command: Option<String>,
    /// Runtime-owned command object, used instead of a symbol name.
    pub command_id: Option<super::NativeMenuCommandId>,
    pub items: Vec<GridMenuItem>,
    pub separator: bool,
    /// Selected state of a toggle or radio leaf item.
    pub checked: bool,
    /// Display-only equivalent key sequence or explicit menu hint.
    pub key_hint: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridToolBarItem {
    pub row: usize,
    pub left: usize,
    pub width: usize,
    /// Whether the menu item can be activated in the current Lisp state.
    pub enabled: bool,
    /// UTF-8 byte range of the painted button in the composed row.
    pub byte_range: Option<(usize, usize)>,
    pub command: String,
    /// Runtime-owned command object; the symbol-name field remains compatible.
    pub command_id: Option<super::NativeMenuCommandId>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridTabBarItem {
    pub row: usize,
    pub left: usize,
    pub width: usize,
    /// UTF-8 byte range of the visible item in the composed row.
    pub byte_range: Option<(usize, usize)>,
    pub command: String,
    /// Runtime-owned command object for function-valued format items.
    pub command_id: Option<super::NativeMenuCommandId>,
    pub argument: Option<i128>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridTabBarRow {
    pub row: usize,
    /// UTF-8 byte boundaries and their horizontal offsets in pixels.
    pub positions: Vec<(usize, usize)>,
    /// Image indices in `Grid::images` and their horizontal offsets in pixels.
    pub image_positions: Vec<(usize, usize)>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridPopupMenuItem {
    pub menu_id: usize,
    /// The submenu owning this column; None denotes the root.
    pub parent: Option<usize>,
    pub selection: Option<usize>,
    pub row: usize,
    pub left: usize,
    pub width: usize,
    /// UTF-8 byte range in the composed row, resolved after cell composition.
    pub byte_range: Option<(usize, usize)>,
    pub command: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridHelpEchoSource {
    pub buffer_id: usize,
    pub window_id: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridHelpEcho {
    pub row: usize,
    pub left: usize,
    pub width: usize,
    pub text: String,
    pub inhibit_substitution: bool,
    pub source: Option<GridHelpEchoSource>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct GridTooltipPosition {
    /// Absolute screen coordinate of the tooltip's left edge.
    pub left: Option<i128>,
    /// Absolute screen coordinate of the tooltip's right edge.
    pub right: Option<i128>,
    /// Absolute screen coordinate of the tooltip's top edge.
    pub top: Option<i128>,
    /// Absolute screen coordinate of the tooltip's bottom edge.
    pub bottom: Option<i128>,
    /// Pointer location captured when `x-show-tip' was called.
    pub pointer: Option<(i128, i128)>,
    /// Pointer-relative offsets used on axes without a position parameter.
    pub dx: i128,
    pub dy: i128,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridTooltipRun {
    /// Number of UTF-8 bytes in this run.
    pub len: usize,
    pub style: CellStyle,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridTooltip {
    pub text: String,
    /// The `tooltip` face used for the tooltip background and default text.
    pub style: CellStyle,
    /// Font families referenced by the run styles.
    pub font_families: Vec<String>,
    pub runs: Vec<GridTooltipRun>,
    /// Maximum width and height in canonical columns and lines.
    pub max_size: (u32, u32),
}

fn help_echo_sources_mergeable(
    previous: Option<&GridHelpEchoSource>,
    next: Option<&GridHelpEchoSource>,
) -> bool {
    match (previous, next) {
        (None, None) => true,
        (Some(previous), Some(next)) => {
            previous.buffer_id == next.buffer_id
                && previous.window_id == next.window_id
                && next.start <= previous.end
                && previous.start <= next.end
        }
        _ => false,
    }
}

fn push_help_echo(regions: &mut Vec<GridHelpEcho>, next: GridHelpEcho) {
    if let Some(previous) = regions.last_mut()
        && previous.row == next.row
        && previous.text == next.text
        && previous.inhibit_substitution == next.inhibit_substitution
        && help_echo_sources_mergeable(previous.source.as_ref(), next.source.as_ref())
        && next.left <= previous.left.saturating_add(previous.width)
    {
        let end = previous
            .left
            .saturating_add(previous.width)
            .max(next.left.saturating_add(next.width));
        previous.width = end.saturating_sub(previous.left);
        if let (Some(previous_source), Some(next_source)) =
            (&mut previous.source, next.source.as_ref())
        {
            previous_source.start = previous_source.start.min(next_source.start);
            previous_source.end = previous_source.end.max(next_source.end);
        }
    } else {
        regions.push(next);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GridScrollBarOrientation {
    Vertical,
    Horizontal,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridScrollBar {
    pub window_id: usize,
    pub buffer_id: usize,
    pub orientation: GridScrollBarOrientation,
    /// Number of text columns in the viewport, used to map wrapped rows.
    pub text_width: usize,
    /// Foreground colors the thumb; background colors the track.
    pub style: CellStyle,
    /// Frame-local pixel position and extent.
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
    /// Thumb position and extent along the track's scrolling axis.
    pub thumb_start: usize,
    pub thumb_size: usize,
    /// Maximum logical scroll offset represented by the track.
    pub max_offset: usize,
}

enum PendingScrollBarGeometry {
    Vertical {
        index: usize,
        window_id: usize,
        top_row: usize,
        bottom_row: usize,
        total: usize,
        visible: usize,
        offset: usize,
        minimum_thumb_size: usize,
    },
    Horizontal {
        index: usize,
        row: usize,
        subtract_bar_height: bool,
    },
}

/// A bottom divider between a window and the screen area below it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridBottomDivider {
    pub window_id: usize,
    pub buffer_id: usize,
    pub native_window_edges: Option<(i128, i128, i128, i128)>,
    /// Row immediately below the divider.
    pub row_boundary: usize,
    pub top: usize,
    /// Horizontal position and extent in frame cells.
    pub left: usize,
    pub width: usize,
    /// Pixelwise offset from the cell-aligned left edge.
    pub x_offset: i128,
    /// Pixelwise adjustment to the cell-aligned width.
    pub width_adjustment: i128,
    /// Pixelwise offset of the bottom edge from the frame row boundary.
    pub bottom_offset: i128,
    pub top_offset: i128,
    /// Divider thickness in pixels.
    pub thickness: usize,
    pub style: CellStyle,
    pub first_pixel_style: CellStyle,
    pub last_pixel_style: CellStyle,
}

/// A right divider between a window and an adjacent window to its right.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridRightDivider {
    pub window_id: usize,
    pub buffer_id: usize,
    /// Window edges in frame pixels, ending above its bottom divider.
    pub native_window_edges: Option<(i128, i128, i128, i128)>,
    /// Column boundary at the window's right edge.
    pub column_boundary: usize,
    pub left: usize,
    /// Top and bottom row boundaries covered by the divider.
    pub top: usize,
    pub bottom: usize,
    /// Pixelwise offsets from the window's cell-aligned horizontal edges.
    pub x_offset: i128,
    pub right_offset: i128,
    /// Pixelwise offset from the cell-aligned top edge.
    pub y_offset: i128,
    /// Pixelwise offset from the cell-aligned bottom edge.
    pub bottom_offset: i128,
    /// Divider thickness in pixels.
    pub thickness: usize,
    pub style: CellStyle,
    pub first_pixel_style: CellStyle,
    pub last_pixel_style: CellStyle,
}

/// The grabbable edge of a native window without a right divider.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridVerticalLine {
    pub window_id: usize,
    pub buffer_id: usize,
    pub bounds: (i128, i128, i128, i128),
    pub window_origin: (i128, i128),
}

/// A window's mode-line hit area and buffer-identification local-map extent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridModeLine {
    pub window_id: usize,
    pub buffer_id: usize,
    pub row: usize,
    pub left: usize,
    pub width: usize,
    pub buffer_name_range: Option<(usize, usize)>,
    /// Window origin and the mode line's right and bottom edges in frame pixels.
    pub native_window_edges: Option<(i128, i128, i128, i128)>,
}

/// A window's visible header-line hit area.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridHeaderLine {
    pub window_id: usize,
    pub buffer_id: usize,
    pub row: usize,
    pub left: usize,
    pub width: usize,
}

/// A window's visible tab-line hit area.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridTabLine {
    pub window_id: usize,
    pub buffer_id: usize,
    pub row: usize,
    pub left: usize,
    pub width: usize,
}

/// A visible window text rectangle, including blank space and margins.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridWindowTextArea {
    pub window_id: usize,
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub rows: usize,
    /// Left and right fringe widths in display cells.
    pub left_fringe: usize,
    pub right_fringe: usize,
    /// First cell occupied by buffer text, after margins and line-number gutter.
    pub text_left: usize,
    /// Number of cells available to buffer text.
    pub text_width: usize,
    /// Buffer-local margins in display cells.
    pub left_margin: usize,
    pub right_margin: usize,
    /// Exact decoration and text boundaries on native frames.
    pub native_pixels: Option<GridWindowTextPixels>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridWindowTextPixels {
    /// Bounds of the body, including the margins and fringes.
    pub bounds: (i128, i128, i128, i128),
    pub window_left: i128,
    pub text_edges: (i128, i128),
    pub left_margin_edges: (i128, i128),
    pub right_margin_edges: (i128, i128),
}

impl GridWindowTextPixels {
    pub(crate) fn new(
        window_left: i128,
        bounds: (i128, i128, i128, i128),
        fringes: (i128, i128),
        margins: (i128, i128),
        fringes_outside_margins: bool,
    ) -> Self {
        let text_left = bounds.0 + fringes.0 + margins.0;
        let text_right = (bounds.2 - fringes.1 - margins.1).max(text_left);
        let left_margin_start = bounds.0 + if fringes_outside_margins { fringes.0 } else { 0 };
        let right_margin_end = bounds.2 - if fringes_outside_margins { fringes.1 } else { 0 };
        Self {
            bounds,
            window_left,
            text_edges: (text_left, text_right),
            left_margin_edges: (left_margin_start, left_margin_start + margins.0),
            right_margin_edges: (right_margin_end - margins.1, right_margin_end),
        }
    }

    pub fn area_at_x(self, x: i128) -> Option<super::MouseArea> {
        use super::MouseArea;

        if x < self.text_edges.0 {
            Some(if (self.left_margin_edges.0..self.left_margin_edges.1).contains(&x) {
                MouseArea::LeftMargin
            } else {
                MouseArea::LeftFringe
            })
        } else if x >= self.text_edges.1 {
            Some(if (self.right_margin_edges.0..self.right_margin_edges.1).contains(&x) {
                MouseArea::RightMargin
            } else {
                MouseArea::RightFringe
            })
        } else {
            None
        }
    }
}

/// Pixel heights for the body rows of one window in a shared frame grid.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridWindowRowHeights {
    pub window_id: usize,
    pub top: usize,
    pub heights: Vec<usize>,
    /// Extra pixels above each row's text, relative to the row's top.
    pub text_offsets: Vec<usize>,
}

/// A window body whose contents are raised by a pixel scroll offset.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridVScroll {
    pub window_id: usize,
    /// Window text area in frame cells.
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub rows: usize,
    /// Pixel amount to raise the contents.
    pub pixels: usize,
}

/// A display composition whose additional components are painted together.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridComposition {
    pub row: usize,
    pub column: usize,
    /// UTF-8 byte offset of the base component in `Grid::rows[row]`.
    pub byte_index: usize,
    pub components: Vec<char>,
    pub style: CellStyle,
    pub layout: Option<GridCompositionLayout>,
    pub baseline: usize,
}

/// A text range in a grid row whose source buffer disables bidirectional
/// display reordering. Offsets are UTF-8 byte offsets in `Grid::rows[row]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridBidiDisabledRange {
    pub row: usize,
    pub start: usize,
    pub end: usize,
}

/// Paragraph base direction requested by a buffer for one rendered row.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum GridBidiDirection {
    LeftToRight,
    RightToLeft,
}

/// A rendered row range with an explicit `bidi-paragraph-direction` value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridBidiParagraphRange {
    pub row: usize,
    pub start: usize,
    pub end: usize,
    pub direction: GridBidiDirection,
}

/// A rendered window region whose horizontal pixel bounds differ from its
/// character-cell bounds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridPixelwiseSegment {
    pub row: usize,
    pub start: usize,
    pub end: usize,
    pub left_column: usize,
    pub right_column: usize,
    pub x_offset: i128,
    pub width_adjustment: i128,
}

/// A stretch glyph's replacement width within one window's rendered text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridStretchGlyph {
    pub row: usize,
    pub start: usize,
    pub end: usize,
    pub text_end: usize,
    pub width: usize,
}

/// Aligns a text run with the native pixel origin inside its window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridTextOffset {
    pub row: usize,
    pub start: usize,
    pub end: usize,
    pub pixels: i128,
}

/// Native horizontal positions of the visual glyphs in a bidirectional row.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GridBidiGlyphRow {
    pub row: usize,
    pub positions: Vec<(usize, i128)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FaceColor {
    rgb: Option<CellColor>,
    tty_index: Option<u32>,
}

impl FaceColor {
    fn from_cell(rgb: Option<CellColor>, tty_index: Option<u32>) -> Option<Self> {
        (rgb.is_some() || tty_index.is_some()).then_some(Self { rgb, tty_index })
    }
}

fn nearest_tty_color(palette: &[FaceColor], CellColor(r, g, b): CellColor) -> Option<FaceColor> {
    let [r, g, b] = [r, g, b].map(i32::from);
    let length = f64::from(3 * (r * r + g * g + b * b)).sqrt();
    // Match tty-color-approximate: prefer chromatic colors away from gray.
    let prefer_chromatic = length > 0.0 && f64::from(r + g + b) / length <= 0.065_f64.cos();
    palette
        .iter()
        .filter_map(|color| color.rgb.map(|rgb| (color, rgb)))
        .min_by_key(|(_, CellColor(pr, pg, pb))| {
            let distance = (r - i32::from(*pr)).pow(2)
                + (g - i32::from(*pg)).pow(2)
                + (b - i32::from(*pb)).pow(2);
            (prefer_chromatic && pr == pg && pg == pb, distance)
        })
        .map(|(color, _)| *color)
}

/// Builder state for CellStyle while face specs merge — each field is
/// Option so an explicitly-nil attribute clears a lower layer.
#[derive(Clone, Copy, Default)]
struct StyleMix {
    fg: Option<Option<FaceColor>>,
    bg: Option<Option<FaceColor>>,
    distant_foreground: Option<Option<CellColor>>,
    font_family: Option<Option<u16>>,
    font_weight: Option<Option<u16>>,
    font_width: Option<Option<u8>>,
    font_height: Option<Option<u16>>,
    /// Relative heights remain composable until a lower face supplies a size.
    font_height_scale: Option<f64>,
    box_style: Option<Option<BoxStyle>>,
    stipple: Option<Option<u16>>,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    underline_color: Option<Option<FaceColor>>,
    underline_style: Option<UnderlineStyle>,
    overline: Option<bool>,
    overline_color: Option<Option<CellColor>>,
    strike: Option<bool>,
    strike_color: Option<Option<CellColor>>,
    inverse: Option<bool>,
    extend: Option<bool>,
}

impl StyleMix {
    fn from_cell_style(style: CellStyle) -> StyleMix {
        StyleMix {
            fg: Some(FaceColor::from_cell(style.fg, style.tty_fg)),
            bg: Some(FaceColor::from_cell(style.bg, style.tty_bg)),
            distant_foreground: Some(style.distant_foreground),
            font_family: Some(style.font_family),
            font_weight: Some(style.font_weight),
            font_width: Some(style.font_width),
            font_height: Some(style.font_height),
            font_height_scale: None,
            box_style: Some(style.box_style),
            stipple: Some(style.stipple),
            bold: Some(style.bold),
            italic: Some(style.italic),
            underline: Some(style.underline),
            underline_color: Some(FaceColor::from_cell(style.underline_color, style.tty_underline_color)),
            underline_style: Some(style.underline_style),
            overline: Some(style.overline),
            overline_color: Some(style.overline_color),
            strike: Some(style.strike),
            strike_color: Some(style.strike_color),
            inverse: Some(style.inverse),
            extend: Some(style.extend),
        }
    }

    fn overlay_on(&self, base: CellStyle) -> CellStyle {
        let mut mix = Self::from_cell_style(base);
        mix.merge(self);
        mix.finish()
    }

    /// Later (higher-priority) layer wins wherever it specifies a value.
    fn merge(&mut self, other: &StyleMix) {
        if other.font_height.is_some() {
            self.font_height = other.font_height;
            self.font_height_scale = None;
        }
        if let Some(scale) = other.font_height_scale {
            if let Some(height) = self.font_height.flatten() {
                self.font_height = Some(scale_font_height(height, scale).or(Some(height)));
                self.font_height_scale = None;
            } else {
                self.font_height_scale = Some(self.font_height_scale.unwrap_or(1.0) * scale);
            }
        }
        macro_rules! m {
            ($($f:ident),*) => {
                $(if let Some(v) = other.$f { self.$f = Some(v); })*
            };
        }
        m!(
            fg,
            bg,
            distant_foreground,
            font_family,
            font_weight,
            font_width,
            box_style,
            stipple,
            bold,
            italic,
            underline,
            underline_color,
            underline_style,
            overline,
            overline_color,
            strike,
            strike_color,
            inverse,
            extend
        );
    }

    fn finish(&self) -> CellStyle {
        CellStyle {
            fg: self.fg.flatten().and_then(|color| color.rgb),
            bg: self.bg.flatten().and_then(|color| color.rgb),
            tty_fg: self.fg.flatten().and_then(|color| color.tty_index),
            tty_bg: self.bg.flatten().and_then(|color| color.tty_index),
            distant_foreground: self.distant_foreground.flatten(),
            font_family: self.font_family.flatten(),
            font_weight: self.font_weight.flatten(),
            font_width: self.font_width.flatten(),
            font_height: self.resolved_font_height(140),
            box_style: self.box_style.flatten(),
            stipple: self.stipple.flatten(),
            bold: self.bold.unwrap_or(false),
            italic: self.italic.unwrap_or(false),
            underline: self.underline.unwrap_or(false),
            underline_color: self.underline_color.flatten().and_then(|color| color.rgb),
            tty_underline_color: self.underline_color.flatten().and_then(|color| color.tty_index),
            underline_style: self.underline_style.unwrap_or_default(),
            overline: self.overline.unwrap_or(false),
            overline_color: self.overline_color.flatten(),
            strike: self.strike.unwrap_or(false),
            strike_color: self.strike_color.flatten(),
            inverse: self.inverse.unwrap_or(false),
            extend: self.extend.unwrap_or(false),
        }
    }

    fn resolved_font_height(&self, default: u16) -> Option<u16> {
        let height = self.font_height.flatten();
        match self.font_height_scale {
            Some(scale) => scale_font_height(height.unwrap_or(default), scale).or(height),
            None => height,
        }
    }
}

impl PartialEq for StyleMix {
    fn eq(&self, o: &Self) -> bool {
        self.fg == o.fg
            && self.bg == o.bg
            && self.distant_foreground == o.distant_foreground
            && self.font_family == o.font_family
            && self.font_weight == o.font_weight
            && self.font_width == o.font_width
            && self.font_height == o.font_height
            && self.font_height_scale == o.font_height_scale
            && self.box_style == o.box_style
            && self.stipple == o.stipple
            && self.bold == o.bold
            && self.italic == o.italic
            && self.underline == o.underline
            && self.underline_color == o.underline_color
            && self.underline_style == o.underline_style
            && self.overline == o.overline
            && self.overline_color == o.overline_color
            && self.strike == o.strike
            && self.strike_color == o.strike_color
            && self.inverse == o.inverse
            && self.extend == o.extend
    }
}

/// A text-mode screen snapshot produced by `render_grid`: one string
/// per row, face attributes by display cell and by character, mode-line
/// rows, and cursor positions for terminals and shaped GUI text.
#[derive(Clone, PartialEq)]
pub struct Grid {
    /// Native title: explicit `title`, or the visible/iconified title format.
    pub title: String,
    /// Face family names referenced by styles in this snapshot.
    pub font_families: Vec<String>,
    /// Requested families followed by their Lisp-configured alternatives.
    pub font_family_alternatives: Vec<Vec<String>>,
    /// Fontset fallback families for characters present in this snapshot.
    pub fontset_fallbacks: HashMap<char, Vec<super::FontsetCandidate>>,
    pub fontset_revision: u64,
    /// The realized default face style for the current frame.
    pub default_style: CellStyle,
    /// The realized `internal-border' face style for the current frame.
    pub internal_border_style: CellStyle,
    pub rows: Vec<String>,
    /// Image runs from `display' properties, positioned in grid cells.
    pub images: Vec<GridImage>,
    pub fringe_bitmaps: Vec<GridFringeBitmap>,
    /// Fill-column indicator glyphs overlaying otherwise blank text cells.
    pub fill_column_indicators: Vec<GridFillColumnIndicator>,
    /// Bitmap face backgrounds referenced by `CellStyle::stipple`.
    pub stipples: Vec<GridStipple>,
    pub menus: Vec<GridMenu>,
    pub tool_bar_items: Vec<GridToolBarItem>,
    pub tab_bar_items: Vec<GridTabBarItem>,
    pub tab_bar_rows: Vec<GridTabBarRow>,
    pub help_echoes: Vec<GridHelpEcho>,
    /// Pointer overrides for formatted mode/header/tab-line cells.
    pub pointer_regions: Vec<GridPointerRegion>,
    pub tooltip: Option<GridTooltip>,
    pub tooltip_position: Option<GridTooltipPosition>,
    pub popup_menu_items: Vec<GridPopupMenuItem>,
    pub scroll_bars: Vec<GridScrollBar>,
    pub bottom_dividers: Vec<GridBottomDivider>,
    pub right_dividers: Vec<GridRightDivider>,
    pub vertical_lines: Vec<GridVerticalLine>,
    pub mode_lines: Vec<GridModeLine>,
    pub header_lines: Vec<GridHeaderLine>,
    pub tab_lines: Vec<GridTabLine>,
    pub window_text_areas: Vec<GridWindowTextArea>,
    pub vscrolls: Vec<GridVScroll>,
    pub compositions: Vec<GridComposition>,
    /// Text ranges whose source buffers have `bidi-display-reordering` nil.
    pub bidi_disabled_ranges: Vec<GridBidiDisabledRange>,
    /// Text ranges whose buffers specify `bidi-paragraph-direction`.
    pub bidi_paragraph_ranges: Vec<GridBidiParagraphRange>,
    /// Whether the GUI native frame may resize by individual pixels.
    pub frame_resize_pixelwise: bool,
    /// The opened font's canonical column width and line height.
    pub frame_font_cell_size: Option<(usize, usize)>,
    /// Monotonic request ID for the most recent `set-frame-font' call.
    pub frame_font_size_request_id: i128,
    /// Whether that font change should preserve the native pixel dimensions.
    pub frame_font_keep_size: bool,
    /// Row-local windows with pixelwise horizontal offsets or widths.
    pub pixelwise_segments: Vec<GridPixelwiseSegment>,
    pub stretch_glyphs: Vec<GridStretchGlyph>,
    pub text_offsets: Vec<GridTextOffset>,
    pub bidi_glyph_rows: Vec<GridBidiGlyphRow>,
    /// Cell styles, one entry for each display column in a row.
    pub attrs: Vec<Vec<CellStyle>>,
    /// Character styles, `char_attrs[y][x]` alongside each row's chars.
    pub char_attrs: Vec<Vec<CellStyle>>,
    pub mode_rows: Vec<usize>,
    pub cursor: Option<(usize, usize)>,
    /// Per-window text cursors; terminal output uses `cursor` only.
    pub cursors: Vec<GridCursor>,
    /// UTF-8 byte offset of the cursor in the rendered row at `cursor.1`.
    pub cursor_index: Option<usize>,
    pub blink_cursor: bool,
    pub blink_interval: f64,
    pub blink_delay: f64,
    pub blink_blinks: i128,
    /// Time since the most recent GUI input event.
    pub blink_elapsed_since_input: f64,
    /// Default face background used outside the visible text rows.
    pub default_bg: Option<CellColor>,
    /// Gamma exponent for the frame's `screen-gamma' parameter. Color
    /// channels in this grid have already been corrected with this value.
    pub gamma_exponent: Option<f64>,
    /// Pixel height for each display row. Empty grids use the frontend default.
    pub row_heights: Vec<usize>,
    /// Per-window body row heights for side-by-side windows with different line spacing.
    pub window_row_heights: Vec<GridWindowRowHeights>,
    /// Base frame line height before line spacing and per-line overrides.
    pub default_line_height: usize,
    /// Default text row height used when the viewport needs more rows.
    pub default_row_height: usize,
    /// Pointer shape at the current mouse position, if it is over buffer text.
    pub hover_cursor: Option<GridPointerShape>,
    /// Pointer shape for blank cells in a window's text area.
    pub void_text_area_pointer: GridPointerShape,
    /// Keep the pointer shape while `track-mouse` has the value `dragging`.
    pub freeze_pointer_shape: bool,
    /// Whether the native mouse pointer should be visible over this frame.
    pub pointer_visible: bool,
    /// RGB color for the native mouse pointer, from the frame's `mouse-color` parameter.
    pub mouse_color: Option<CellColor>,
    /// Unicode text and visible positions for the active OS text client.
    pub input: Option<GridInput>,
}

/// A buffer fill-column glyph positioned in a rendered grid row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GridFillColumnIndicator {
    pub row: usize,
    pub column: usize,
    pub character: char,
    pub style: CellStyle,
}

#[derive(Clone, PartialEq, Eq)]
pub struct GridInputSelection {
    pub range: Range<usize>,
    pub reversed: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct GridInputRow {
    pub row: usize,
    /// Character offset in `GridInput::text` of the first source character.
    pub buffer_start: usize,
    /// Source character boundaries mapped to UTF-8 row byte offsets.
    pub source_offsets: Vec<usize>,
    /// Buffer positions of a visually wrapped row's noncontiguous characters.
    pub source_positions: Option<Vec<usize>>,
    /// Source positions that share a displayed character's caret location.
    pub source_aliases: Vec<(usize, usize)>,
}

fn row_source_index(positions: &[usize], aliases: &[(usize, usize)], position: usize) -> Option<usize> {
    positions.binary_search(&position).ok().or_else(|| {
        let alias = aliases.binary_search_by_key(&position, |(source, _)| *source).ok()?;
        Some(aliases[alias].1)
    })
}

impl GridInputRow {
    pub fn byte_at_buffer_position(&self, position: usize) -> Option<usize> {
        let index = if let Some(source) = &self.source_positions {
            row_source_index(source, &self.source_aliases, position)?
        } else {
            position.checked_sub(self.buffer_start)?
        };
        self.source_offsets.get(index).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridInputPosition {
    pub buffer_id: usize,
    pub buffer_position: usize,
    pub utf16_offset: usize,
    pub column: usize,
    pub window_id: Option<usize>,
    pub object: Option<MouseObject>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GridInputObjectHit {
    left: usize,
    right: usize,
    object: MouseObject,
    buffer_offset: usize,
    clipped: bool,
}

pub(crate) struct TtyDisplayRow {
    row: usize,
    right: usize,
    continues: bool,
    truncation_column: Option<usize>,
    truncated_positions: Option<std::ops::RangeInclusive<usize>>,
    right_to_left: bool,
    indicator_hit: Option<(Range<usize>, usize)>,
    columns: Vec<TtyDisplayColumn>,
    objects: Vec<GridInputObjectHit>,
}

struct TtyDisplayColumn {
    column: i128,
    source: usize,
    cursor_offset: i128,
}

impl TtyDisplayRow {
    pub(crate) fn coordinates_of(&self, position: usize) -> Option<(i128, usize)> {
        if self.truncated_positions.as_ref().is_some_and(|range| range.contains(&position)) {
            return self.truncation_column.map(|column| (column as i128, self.row));
        }
        let last = self.columns.len().saturating_sub(usize::from(self.continues));
        self.columns[..last].iter()
            .filter(|cell| cell.source == position)
            .find_map(|cell| {
                if cell.column < self.right as i128 || self.right_to_left {
                    Some((cell.column + cell.cursor_offset, self.row))
                } else {
                    self.truncation_column.map(|column| (column as i128, self.row))
                }
            })
    }

    pub(crate) fn position_at(
        &self, row: usize, column: usize,
    ) -> Option<(usize, Option<MouseObject>, bool)> {
        if self.row != row || self.columns.is_empty() {
            return None;
        }
        if let Some((indicator, position)) = &self.indicator_hit
            && indicator.contains(&column)
        {
            return Some((*position, None, self.right_to_left));
        }
        if let Some(hit) = self.objects.iter().rev()
            .find(|hit| (hit.left..hit.right).contains(&column))
        {
            return Some((hit.buffer_offset, Some(hit.object), self.right_to_left));
        }
        let index = if self.truncation_column == Some(column) {
            // Clipped characters share the indicator column. The marker
            // points at the first of them, even if the whole tail was clipped.
            self.columns.partition_point(|cell| cell.column < column as i128)
        } else {
            let after = self.columns.partition_point(|cell| cell.column <= column as i128);
            if self.right_to_left {
                after.saturating_sub(1)
            } else {
                after.checked_sub(1)?
            }
        };
        let cell = self.columns.get(index)?;
        Some((cell.source, None, self.right_to_left))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct GridInputHitTestRow {
    row: usize,
    buffer_id: usize,
    buffer_start: usize,
    ends_logical_line: bool,
    source_offsets: Vec<usize>,
    source_positions: Option<Vec<usize>>,
    visual_end: Option<usize>,
    first_visible_source: usize,
    char_offsets: Arc<[usize]>,
    window_id: Option<usize>,
    left: usize,
    right: usize,
    screen_left: usize,
    object_hits: Vec<GridInputObjectHit>,
}

#[derive(Clone, PartialEq)]
pub struct GridInput {
    pub buffer_id: usize,
    pub text: Arc<str>,
    pub mouse_prefer_closest_glyph: bool,
    /// Buffer point as a UTF-16 offset into `text`.
    pub cursor: usize,
    /// Active region as a UTF-16 range into `text`.
    pub selection: Option<GridInputSelection>,
    pub rows: Vec<GridInputRow>,
    mod_tick: u64,
    char_offsets: Arc<[usize]>,
    hit_test_rows: Vec<GridInputHitTestRow>,
    hit_test_char_offsets: HashMap<usize, (u64, Arc<[usize]>)>,
}

impl GridInput {
    /// Number of buffer characters represented by `text`.
    pub fn character_count(&self) -> usize {
        self.char_offsets.len().saturating_sub(1)
    }

    /// Return the UTF-16 offset for a buffer character index in constant time.
    pub fn utf16_offset_for_character(&self, character: usize) -> Option<usize> {
        self.char_offsets.get(character).copied()
    }

    /// Map a UTF-16 offset to a character index without rescanning `text`.
    pub fn character_index_for_utf16_offset(&self, requested: usize, round_up: bool) -> usize {
        let character = self
            .char_offsets
            .partition_point(|offset| *offset < requested);
        if round_up {
            character.min(self.character_count())
        } else if self.char_offsets.get(character) == Some(&requested) {
            character.min(self.character_count())
        } else {
            character.saturating_sub(1).min(self.character_count())
        }
    }

    /// Return the UTF-8 source-byte range covered by the hit-test row at a
    /// grid row and column. Used to reject pointer positions on rendered
    /// decorations instead of buffer text.
    pub fn hit_test_source_range(&self, row: usize, column: usize) -> Option<(usize, usize)> {
        let row = self.hit_test_rows.iter().find(|candidate| {
            candidate.row == row && column >= candidate.left && column < candidate.right
        })?;
        let start = *row.source_offsets.iter().min()?;
        let end = *row.source_offsets.iter().max()?;
        Some((start, end))
    }

    pub fn hit_test_row_ends_logical_line(&self, row: usize, column: usize) -> Option<bool> {
        self.hit_test_rows
            .iter()
            .find(|candidate| {
                candidate.row == row && column >= candidate.left && column < candidate.right
            })
            .map(|row| row.ends_logical_line)
    }

    /// Map a rendered text byte back to its buffer and window position.
    pub fn hit_test_position(
        &self,
        row: usize,
        column: usize,
        source_byte: usize,
    ) -> Option<GridInputPosition> {
        let row = self.hit_test_rows.iter().find(|candidate| {
            candidate.row == row && column >= candidate.left && column < candidate.right
        })?;
        let character = row
            .source_offsets
            .iter()
            .enumerate()
            .skip(row.first_visible_source)
            .min_by_key(|(index, source_offset)| {
                (
                    source_offset.abs_diff(source_byte),
                    std::cmp::Reverse(*index),
                )
            })?
            .0;
        let buffer_position = row.source_positions.as_ref().map_or_else(
            || row.buffer_start.saturating_add(character),
            |positions| positions.get(character).copied().or(row.visual_end).unwrap_or(row.buffer_start),
        );
        let utf16_offset = row.char_offsets.get(buffer_position).copied()?;
        Some(GridInputPosition {
            buffer_id: row.buffer_id,
            buffer_position,
            utf16_offset,
            column: character,
            window_id: row.window_id,
            object: row
                .object_hits
                .iter()
                .rev()
                .find(|hit| column >= hit.left && column < hit.right)
                .map(|hit| hit.object),
        })
    }

    fn add_hit_test_row(
        &mut self,
        i: &Interp,
        row: usize,
        buffer_id: usize,
        buffer_start: usize,
        ends_logical_line: bool,
        source_offsets: Vec<usize>,
        source_positions: Option<Vec<usize>>,
        visual_end: Option<usize>,
        first_visible_source: usize,
        window_id: Option<usize>,
        left: usize,
        right: usize,
        screen_left: usize,
        mut object_hits: Vec<GridInputObjectHit>,
    ) {
        let char_offsets = if buffer_id == self.buffer_id {
            self.char_offsets.clone()
        } else {
            let Some(buffer) = i.buffers.get(buffer_id) else {
                return;
            };
            let mod_tick = buffer.borrow().text.mod_tick.get();
            if let Some((cached_tick, offsets)) = self.hit_test_char_offsets.get(&buffer_id)
                && *cached_tick == mod_tick
            {
                offsets.clone()
            } else {
                let bb = buffer.borrow();
                let source = bb.text.text();
                let mut offsets = Vec::with_capacity(source.chars().count() + 1);
                let mut utf16_offset = 0usize;
                for character in source.chars() {
                    offsets.push(utf16_offset);
                    let character = character.unicode().unwrap_or('\u{fffd}');
                    utf16_offset += character.len_utf16();
                }
                offsets.push(utf16_offset);
                let offsets: Arc<[usize]> = Arc::from(offsets);
                self.hit_test_char_offsets
                    .insert(buffer_id, (mod_tick, offsets.clone()));
                offsets
            }
        };
        for hit in &mut object_hits {
            hit.left = hit.left.saturating_add(screen_left);
            hit.right = hit.right.saturating_add(screen_left);
        }
        object_hits.retain(|hit| !hit.clipped && hit.left < right && hit.right > left);
        self.hit_test_rows.push(GridInputHitTestRow {
            row,
            buffer_id,
            buffer_start,
            ends_logical_line,
            source_offsets,
            source_positions,
            visual_end,
            first_visible_source,
            char_offsets,
            window_id,
            left,
            right,
            screen_left,
            object_hits,
        });
    }
}

/// Cursor shapes that can be requested by text pointer properties.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridPointerShape {
    Text,
    Arrow,
    Hand,
    Hourglass,
    ResizeHorizontal,
    ResizeVertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridPointerRegion {
    pub row: usize,
    pub left: usize,
    pub width: usize,
    pub shape: GridPointerShape,
}

fn push_pointer_region(regions: &mut Vec<GridPointerRegion>, next: GridPointerRegion) {
    if next.width == 0 {
        return;
    }
    if let Some(previous) = regions.last_mut()
        && previous.row == next.row
        && previous.shape == next.shape
        && previous.left.saturating_add(previous.width) == next.left
    {
        previous.width = previous.width.saturating_add(next.width);
    } else {
        regions.push(next);
    }
}

impl Grid {
    /// An all-default grid of WIDTH × HEIGHT cells.
    pub fn blank(width: usize, height: usize) -> Grid {
        Grid {
            title: "Remacs".to_owned(),
            font_families: Vec::new(),
            font_family_alternatives: Vec::new(),
            fontset_fallbacks: HashMap::new(),
            fontset_revision: 0,
            default_style: CellStyle::default(),
            internal_border_style: CellStyle::default(),
            rows: vec![String::new(); height],
            images: Vec::new(),
            fringe_bitmaps: Vec::new(),
            fill_column_indicators: Vec::new(),
            stipples: Vec::new(),
            menus: Vec::new(),
            tool_bar_items: Vec::new(),
            tab_bar_items: Vec::new(),
            tab_bar_rows: Vec::new(),
            help_echoes: Vec::new(),
            pointer_regions: Vec::new(),
            tooltip: None,
            tooltip_position: None,
            popup_menu_items: Vec::new(),
            scroll_bars: Vec::new(),
            bottom_dividers: Vec::new(),
            right_dividers: Vec::new(),
            vertical_lines: Vec::new(),
            mode_lines: Vec::new(),
            header_lines: Vec::new(),
            tab_lines: Vec::new(),
            window_text_areas: Vec::new(),
            vscrolls: Vec::new(),
            compositions: Vec::new(),
            bidi_disabled_ranges: Vec::new(),
            bidi_paragraph_ranges: Vec::new(),
            frame_resize_pixelwise: false,
            frame_font_cell_size: None,
            frame_font_size_request_id: 0,
            frame_font_keep_size: false,
            pixelwise_segments: Vec::new(),
            stretch_glyphs: Vec::new(),
            text_offsets: Vec::new(),
            bidi_glyph_rows: Vec::new(),
            attrs: vec![vec![CellStyle::default(); width]; height],
            char_attrs: vec![Vec::new(); height],
            mode_rows: Vec::new(),
            cursor: None,
            cursors: Vec::new(),
            cursor_index: None,
            blink_cursor: false,
            blink_interval: 0.5,
            blink_delay: 0.5,
            blink_blinks: 10,
            blink_elapsed_since_input: 0.0,
            default_bg: None,
            gamma_exponent: None,
            row_heights: Vec::new(),
            window_row_heights: Vec::new(),
            default_line_height: 19,
            default_row_height: 19,
            hover_cursor: None,
            void_text_area_pointer: GridPointerShape::Arrow,
            freeze_pointer_shape: false,
            pointer_visible: true,
            mouse_color: None,
            input: None,
        }
    }
}

fn input_snapshot(
    i: &Interp,
    frame: Option<&crate::editor::FrameRef>,
    cached: Option<&GridInput>,
) -> Option<GridInput> {
    let selected_frame = frame.is_none_or(|frame| {
        i.selected_frame
            .as_ref()
            .is_some_and(|selected| std::rc::Rc::ptr_eq(selected, frame))
    });
    let (frame_buffer, frame_point) = frame.map_or((i.current_buffer, None), |frame| {
        let frame = frame.borrow();
        let window = frame.selected.borrow();
        (window.buffer, Some(window.point()))
    });
    // Preserve the current-buffer snapshot for the selected frame (including
    // minibuffer input). Other frames need their own selected window's buffer
    // and point so their native views can hit-test mouse input.
    let buffer_id = if selected_frame {
        i.current_buffer
    } else {
        frame_buffer
    };
    let buffer = i.buffers.get(buffer_id)?.clone();
    let bb = buffer.borrow();
    let mod_tick = bb.text.mod_tick.get();
    let (text, char_offsets) = match cached {
        Some(snapshot) if snapshot.buffer_id == bb.id && snapshot.mod_tick == mod_tick => {
            (snapshot.text.clone(), snapshot.char_offsets.clone())
        }
        _ => {
            let source = bb.text.text();
            let mut text = String::with_capacity(source.chars().count());
            let mut char_offsets = Vec::with_capacity(source.chars().count() + 1);
            let mut utf16_offset = 0usize;
            for ch in source.chars() {
                char_offsets.push(utf16_offset);
                let ch = ch.unicode().unwrap_or('\u{fffd}');
                text.push(ch);
                utf16_offset += ch.len_utf16();
            }
            char_offsets.push(utf16_offset);
            (Arc::<str>::from(text), Arc::<[usize]>::from(char_offsets))
        }
    };
    let point = if selected_frame {
        bb.point()
    } else {
        frame_point.unwrap_or_else(|| bb.point())
    }
    .min(char_offsets.len().saturating_sub(1));
    let cursor = char_offsets.get(point).copied().unwrap_or(0);
    let mark_active = i
        .q_soft("mark-active")
        .and_then(|id| {
            i.buffer_local_toplevel_value(id, bb.id)
                .or_else(|| i.default_toplevel_value(id))
                .or_else(|| bb.locals.get(&id).cloned())
        })
        .is_some_and(|value| value.truthy());
    let transient_mark_mode = buffer_setting(i, "transient-mark-mode", bb.id).truthy();
    let selection = if mark_active && transient_mark_mode {
        bb.mark.as_ref().and_then(|mark| {
            let mark = mark.borrow();
            if mark.buffer != Some(bb.id) {
                return None;
            }
            let mark_position = mark.position.min(char_offsets.len().saturating_sub(1));
            (mark_position != point).then(|| {
                let mark_offset = char_offsets.get(mark_position).copied().unwrap_or(0);
                GridInputSelection {
                    range: mark_offset.min(cursor)..mark_offset.max(cursor),
                    reversed: cursor < mark_offset,
                }
            })
        })
    } else {
        None
    };
    let mut hit_test_char_offsets = cached
        .map(|snapshot| snapshot.hit_test_char_offsets.clone())
        .unwrap_or_default();
    hit_test_char_offsets.insert(bb.id, (mod_tick, char_offsets.clone()));
    Some(GridInput {
        buffer_id: bb.id,
        text,
        mouse_prefer_closest_glyph: i
            .q_soft("mouse-prefer-closest-glyph")
            .is_some_and(|symbol| i.symbol_value(symbol).truthy()),
        cursor,
        selection,
        rows: Vec::new(),
        mod_tick,
        char_offsets,
        hit_test_rows: Vec::new(),
        hit_test_char_offsets,
    })
}

fn display_char_width(ch: char) -> usize {
    if matches!(ch as u32, 0x80..=0x9f) {
        4
    } else {
        UnicodeWidthChar::width(ch).unwrap_or(1)
    }
}

fn display_columns(text: &EmacsText, tab_width: usize) -> usize {
    display_columns_of(text.chars(), tab_width)
}

fn display_columns_of(chars: impl Iterator<Item = EmacsChar>, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    let mut columns = 0usize;
    for ch in chars {
        if ch.byte8().is_some() {
            columns = columns.saturating_add(4);
            continue;
        }
        let ch = ch.unicode().unwrap_or('\u{fffd}');
        let width = if ch == '\t' {
            tab_width - columns % tab_width
        } else {
            display_char_width(ch)
        };
        columns = columns.saturating_add(width);
    }
    columns
}

fn wrap_ranges(
    text: &EmacsText,
    width: usize,
    tab_width: usize,
    ctl_arrow: bool,
) -> Vec<Range<usize>> {
    let chars: Vec<_> = text.chars().collect();
    if chars.is_empty() {
        return vec![0..0];
    }
    if width == 0 {
        return vec![0..chars.len()];
    }

    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut column = 0usize;
    let tab_width = tab_width.max(1);
    for (index, character) in chars.iter().enumerate() {
        let byte8 = character.byte8().is_some();
        let code = character.code();
        let character = character.unicode().unwrap_or('\u{fffd}');
        let control_character = code < 0x20 || code == 0x7f;
        let mut character_width = if character == '\t' {
            tab_width - column % tab_width
        } else if byte8 {
            4
        } else if ctl_arrow && control_character {
            2
        } else {
            display_char_width(character)
        };
        if column > 0 && column.saturating_add(character_width) > width {
            ranges.push(start..index);
            start = index;
            column = 0;
            if character == '\t' {
                character_width = tab_width;
            }
        }
        column = column.saturating_add(character_width);
    }
    ranges.push(start..chars.len());
    ranges
}

fn wrap_ranges_with_prefix(
    text: &EmacsText,
    width: usize,
    first_prefix_width: usize,
    continuation_prefix_width: usize,
    tab_width: usize,
    ctl_arrow: bool,
    word_wrap: bool,
    word_wrap_by_category: bool,
) -> Vec<Range<usize>> {
    wrap_ranges_from_column(
        text, width, first_prefix_width as i128, false, continuation_prefix_width,
        tab_width, ctl_arrow, word_wrap, word_wrap_by_category,
    )
}

fn display_advance_at_column(character: EmacsChar, column: i128, tab_width: i128, ctl_arrow: bool) -> i128 {
    let code = character.code();
    let unicode = character.unicode().unwrap_or('\u{fffd}');
    if unicode == '\t' {
        tab_width - column.rem_euclid(tab_width)
    } else if character.byte8().is_some() {
        4
    } else if ctl_arrow && (code < 0x20 || code == 0x7f) {
        2
    } else {
        display_char_width(unicode) as i128
    }
}

fn wrap_ranges_from_column(
    text: &EmacsText,
    width: usize,
    first_column: i128,
    hinted: bool,
    continuation_prefix_width: usize,
    tab_width: usize,
    ctl_arrow: bool,
    word_wrap: bool,
    word_wrap_by_category: bool,
) -> Vec<Range<usize>> {
    if word_wrap {
        return wrap_ranges_by_word(
            text,
            width,
            first_column,
            hinted,
            continuation_prefix_width,
            tab_width,
            ctl_arrow,
            word_wrap_by_category,
        );
    }
    if (first_column == 0 && continuation_prefix_width == 0) || width == 0 {
        return wrap_ranges(text, width, tab_width, ctl_arrow);
    }
    let chars: Vec<_> = text.chars().collect();
    if chars.is_empty() {
        return vec![0..0];
    }

    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut column = first_column;
    let tab_width = tab_width.max(1) as i128;
    for (index, character) in chars.iter().copied().enumerate() {
        let mut character_width = display_advance_at_column(character, column, tab_width, ctl_arrow);
        let may_wrap = index > start && (hinted || column > 0)
            || hinted && ranges.is_empty() && column != 0;
        if may_wrap && column + character_width > width as i128 {
            ranges.push(start..index);
            start = index;
            column = continuation_prefix_width.min(width) as i128;
            character_width = display_advance_at_column(character, column, tab_width, ctl_arrow);
        }
        column += character_width;
    }
    ranges.push(start..chars.len());
    ranges
}

struct RowWrapMetrics<'a> {
    fonts: Option<&'a FrameFontMetrics>,
    cell_width: usize,
    pixel_limit: Option<usize>,
    shaped_widths: &'a [Option<usize>],
    visual: Option<VisualWrapMetrics<'a>>,
    wrap_visual_rows: bool,
    include_clipped_composition: bool,
    word_boundaries: &'a [bool],
    prefix_width_changes: &'a [(usize, usize)],
    tab_wrap: Option<TabWrap>,
    tab_spaces: &'a [Option<usize>],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabWrap {
    Paint,
    Move,
}

struct VisualWrapMetrics<'a> {
    order: &'a [usize],
    clusters: &'a [ShapedCluster],
    direction: GridBidiDirection,
    motion_start: Option<VisualMotionOrigin>,
}

#[derive(Clone, Copy)]
struct VisualMotionOrigin {
    source: usize,
    pixel: i32,
    preceding_pixels: usize,
    skip_prefix: bool,
}

struct VisualWrapOptions<'a> {
    pixel_limit: f32,
    cell_width: f32,
    tab_width: usize,
    tab_spaces: &'a [Option<usize>],
    prefix_columns: [usize; 2],
    prefix_width_changes: &'a [(usize, usize)],
    word_boundaries: &'a [bool],
    tab_wrap: Option<TabWrap>,
    wrap: bool,
    word_wrap: bool,
    word_wrap_by_category: bool,
}

struct PixelWrapRows {
    logical: Vec<Range<usize>>,
    variable_width: bool,
    visual: Vec<VisualWrapRow>,
}

struct WordWrapOverflow {
    source: usize,
    omitted_glyphs: Vec<usize>,
}

struct VisualWrapRow {
    source_indices: Vec<usize>,
    glyph_order: Vec<usize>,
    glyph_advances: Vec<usize>,
    motion_sources: Vec<usize>,
    motion_start_source: Option<usize>,
    tab_prefix_pixels: usize,
    preceding_pixels: usize,
    paint_tabs: bool,
    continuing_tab: Option<usize>,
    next_source: Option<usize>,
    aliases: Vec<(usize, usize)>,
    word_wrap_overflow: Option<WordWrapOverflow>,
    prefix_columns: usize,
    word_break: bool,
    clipped_end: bool,
    terminal_truncated_sources: Vec<usize>,
    terminal_truncated_width: usize,
    terminal_hscrolled_sources: Vec<(usize, usize)>,
}

fn visual_word_wrap_end(
    characters: &[EmacsChar],
    order: &[usize],
    start: usize,
    end: usize,
    by_category: bool,
) -> (usize, bool) {
    let whitespace = |glyph: usize| characters[order[glyph]].unicode().is_some_and(char::is_whitespace);
    let category_equal = |left: usize, right: usize| {
        word_wrap_categories_equal(characters[order[left]], characters[order[right]])
    };
    let boundary = |index: usize| whitespace(index - 1) || by_category && !category_equal(index - 1, index);
    if category_equal(end - 1, end) {
        if let Some(boundary) = (start + 1..end).rev().find(|&index| boundary(index)) {
            return (boundary, true);
        }
    } else if whitespace(end) {
        return (end + 1, true);
    } else {
        return (end, boundary(end));
    }
    (end, false)
}

fn wrap_visual_glyphs(
    metrics: VisualWrapMetrics<'_>,
    characters: &[EmacsChar],
    widths: &[Option<f32>],
    options: VisualWrapOptions<'_>,
) -> Vec<VisualWrapRow> {
    let order = metrics.order;
    let mut cluster_ends = (1..=widths.len()).collect::<Vec<_>>();
    for cluster in metrics.clusters {
        cluster_ends[cluster.characters.start] = cluster.characters.end;
    }
    let mut rows = Vec::new();
    let mut start = metrics.motion_start.map_or(0, |origin| {
        let source = origin.source;
        if source == 0 {
            return 0;
        }
        order.iter().position(|&glyph| (glyph..cluster_ends[glyph]).contains(&source))
            .unwrap_or(order.len())
    });
    let mut motion_pixel = metrics.motion_start.map(|origin| origin.pixel);
    let paint_tabs = options.tab_wrap == Some(TabWrap::Paint);
    let move_tabs = options.tab_wrap == Some(TabWrap::Move);
    let native_tabs = (metrics.motion_start.is_some() || options.tab_wrap.is_some())
        && widths.iter().any(Option::is_none);
    let mut tab_widths = native_tabs.then(|| widths.to_vec());
    let native_words = options.tab_wrap.is_some() && options.word_wrap
        && options.word_boundaries.len() == characters.len();
    let mut continued_pixels = metrics.motion_start.map_or(0, |origin| origin.preceding_pixels) as f32;
    let mut tab_remainder = 0.0;
    let mut previous_overflow: Option<WordWrapOverflow> = None;
    let tab_dimensions = |source: usize| {
        let space = options.tab_spaces.get(source).copied().flatten()
            .map_or(options.cell_width, |width| width as f32);
        (space, (space * options.tab_width as f32).max(1.0))
    };
    while start < order.len() || motion_pixel.is_some() {
        let continuing = !rows.is_empty() || continued_pixels > 0.0;
        let skip_prefix = rows.is_empty() && metrics.motion_start.is_some_and(|origin| origin.skip_prefix);
        let prefix = if skip_prefix {
            0
        } else if !continuing {
            options.prefix_columns[0]
        } else {
            continuation_prefix_at(options.prefix_width_changes, order.get(start).copied().unwrap_or(0),
                options.prefix_columns[1])
        };
        let prefix_pixels = prefix as f32 * options.cell_width;
        let tab_prefix = std::mem::take(&mut tab_remainder);
        let tab_origin = prefix_pixels + if move_tabs && prefix_pixels > 0.0 { tab_prefix } else { 0.0 };
        let origin = motion_pixel.take();
        let mut width = origin.map_or(prefix_pixels + tab_prefix, |pixel| pixel as f32);
        let mut end = start;
        let mut continuing_tab = None;
        let mut word_break = false;
        let advance_at = |source: usize, width: f32| {
            widths[source].unwrap_or_else(|| {
                if !native_tabs {
                    return 0.0;
                }
                let (space, stop_width) = tab_dimensions(source);
                if space == 0.0 {
                    return 0.0;
                }
                let x = if continuing { continued_pixels + width - tab_origin } else { width };
                let stop = ((x + stop_width) / stop_width).trunc() * stop_width;
                let advance = stop - x;
                advance + if advance < space { stop_width } else { 0.0 }
            })
        };
        while let Some(&source) = order.get(end) {
            if native_words && end > start && options.word_boundaries[source] {
                let mut trial = width + advance_at(source, width);
                for &following in &order[end + 1..] {
                    if trial > options.pixel_limit || options.word_boundaries[following] {
                        break;
                    }
                    trial += advance_at(following, trial);
                }
                if trial > options.pixel_limit {
                    word_break = true;
                    break;
                }
            }
            let tab = native_tabs && widths[source].is_none();
            let advance = advance_at(source, width);
            if width + advance > options.pixel_limit
                && (end > start || move_tabs && skip_prefix || !move_tabs && (origin.is_some_and(|pixel| pixel != 0)
                    || tab_prefix > 0.0 || tab && !paint_tabs))
            {
                if let Some(tab_widths) = tab_widths.as_mut().filter(|_| tab && options.wrap)
                    && (width < options.pixel_limit || !paint_tabs && width != options.pixel_limit)
                {
                    tab_widths[source] = Some((options.pixel_limit - width).max(0.0));
                    if paint_tabs {
                        // Paint both pieces. The next row recomputes its
                        // portion from the accumulated pixel width.
                        continuing_tab = Some(source);
                    } else {
                        tab_remainder = width + advance - options.pixel_limit;
                        let (space, stop_width) = tab_dimensions(source);
                        if tab_remainder < space {
                            tab_remainder += stop_width;
                        }
                    }
                    width = options.pixel_limit;
                    end += 1;
                }
                break;
            }
            if tab {
                tab_widths.as_mut().expect("tab widths are available")[source] = Some(advance);
            }
            width += advance;
            end += 1;
        }
        let fitted_end = end;
        if options.word_wrap && !native_words && start < end && end < order.len() {
            let whitespace = |glyph: usize| {
                characters[order[glyph]].unicode().is_some_and(char::is_whitespace)
            };
            if let Some(boundary) = (start + 1..=end).rev().find(|&index| {
                !whitespace(index) && (whitespace(index - 1)
                    || options.word_wrap_by_category && !word_wrap_categories_equal(
                        characters[order[index - 1]], characters[order[index]],
                    ))
            }) {
                end = boundary;
                word_break = true;
            }
        }
        if options.tab_wrap.is_none() && metrics.motion_start.is_none() && start == 0 && end == order.len()
            && options.prefix_columns == [0, 0]
        {
            return Vec::new();
        }
        let mut row = VisualWrapRow::new(
            &order[start..end], &cluster_ends, tab_widths.as_deref().unwrap_or(widths),
            continuing_tab.or_else(|| order.get(end).copied()), metrics.direction,
        );
        if origin.is_some() {
            row.motion_start_source = metrics.motion_start.map(|origin| origin.source);
        }
        row.word_wrap_overflow = previous_overflow
            .filter(|overflow| row.source_indices.binary_search(&overflow.source).is_ok());
        // A word that backs up from an exact right edge can leave the
        // position iterator at the next row's leading glyph.
        previous_overflow = if metrics.direction == GridBidiDirection::LeftToRight
            && end < fitted_end && width == options.pixel_limit
        {
            order.get(fitted_end).map(|&source| WordWrapOverflow {
                source,
                omitted_glyphs: order[end..fitted_end].to_vec(),
            })
        } else {
            None
        };
        row.prefix_columns = prefix;
        row.tab_prefix_pixels = tab_prefix as usize;
        row.preceding_pixels = continued_pixels.max(0.0) as usize;
        row.paint_tabs = paint_tabs;
        row.continuing_tab = continuing_tab;
        row.word_break = word_break;
        row.clipped_end = !options.wrap && end < order.len();
        rows.push(row);
        if !options.wrap {
            break;
        }
        continued_pixels += width;
        start = end - usize::from(continuing_tab.is_some());
    }
    rows
}

fn painted_tab_row_at(rows: &[VisualWrapRow], source: usize, line_len: usize) -> Option<usize> {
    rows.iter().position(|row| row.continuing_tab != Some(source) && row.source_index(source).is_some())
        .or_else(|| (source == line_len).then(|| rows.len().saturating_sub(1)))
}

impl VisualWrapRow {
    fn new(
        order: &[usize],
        cluster_ends: &[usize],
        widths: &[Option<f32>],
        next_source: Option<usize>,
        direction: GridBidiDirection,
    ) -> Self {
        let mut source_indices = order.iter()
            .flat_map(|&source| source..cluster_ends[source])
            .collect::<Vec<_>>();
        source_indices.sort_unstable();
        let glyph_order = order.iter()
            .map(|source| source_indices.binary_search(source).expect("glyph in row"))
            .collect();
        let glyph_advances = order.iter().map(|&source| widths[source].unwrap_or(0.0) as usize).collect();
        // Arabic clusters are scanned backwards in a left-to-right row.
        // Cursor motion enters the cluster at its last source character.
        let motion_sources = order.iter().map(|&source| match direction {
            GridBidiDirection::LeftToRight => cluster_ends[source] - 1,
            GridBidiDirection::RightToLeft => source,
        }).collect();
        Self { source_indices, glyph_order, glyph_advances, motion_sources, next_source,
            motion_start_source: None,
            tab_prefix_pixels: 0, preceding_pixels: 0, paint_tabs: false, continuing_tab: None,
            aliases: Vec::new(), word_wrap_overflow: None,
            prefix_columns: 0, word_break: false, clipped_end: false,
            terminal_truncated_sources: Vec::new(), terminal_truncated_width: 0,
            terminal_hscrolled_sources: Vec::new() }
    }

    fn leading_source(&self) -> usize {
        self.glyph_order.first().map_or(0, |&glyph| self.source_indices[glyph])
    }

    fn source_index(&self, position: usize) -> Option<usize> {
        row_source_index(&self.source_indices, &self.aliases, position)
    }

    fn buffer_aliases(&self, line_pos: usize) -> Vec<(usize, usize)> {
        self.aliases.iter().map(|(source, index)| (line_pos + *source, *index)).collect()
    }

    fn position_at_pixel(&self, pixel: usize) -> Option<usize> {
        let glyph = self.glyph_at_pixel(pixel)?;
        self.source_indices.get(self.glyph_order[glyph]).copied()
    }

    fn glyph_at_pixel(&self, pixel: usize) -> Option<usize> {
        let mut right = 0usize;
        for (glyph, advance) in self.glyph_advances.iter().copied().enumerate() {
            right = right.saturating_add(advance);
            if pixel < right {
                return Some(glyph);
            }
        }
        None
    }

    fn pixel_for_source(&self, source: usize) -> Option<usize> {
        let index = self.source_index(source)?;
        let head = self.glyph_order.iter().copied().filter(|&head| head <= index).max()?;
        let visual_index = self.glyph_order.iter().position(|&index| index == head)?;
        Some(self.glyph_advances[..visual_index].iter().sum())
    }
}

fn visual_row_at_window_start(rows: &[VisualWrapRow], offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    rows.iter().enumerate().skip(1)
        .filter(|(_, row)| row.leading_source() <= offset)
        .max_by_key(|(_, row)| row.leading_source())
        .map_or(0, |(index, _)| index)
}

fn retain_visible_visual_rows(rows: &mut Vec<VisualWrapRow>, offset: usize) -> usize {
    let first = visual_row_at_window_start(rows, offset);
    if first == 0 {
        return 0;
    }
    let (skipped, visible) = rows.split_at_mut(first);
    let mut visible_sources = Vec::new();
    for (row_index, row) in visible.iter().enumerate() {
        visible_sources.extend(row.source_indices.iter().copied().enumerate()
            .map(|(index, position)| (position, row_index, index)));
    }
    visible_sources.sort_unstable();
    // Positions on skipped rows can lie between buffer positions that are
    // still displayed. Their cursor is at the next displayed source position.
    for position in skipped.iter().flat_map(|row| row.source_indices.iter().copied()) {
        if position >= offset {
            let next = visible_sources.partition_point(|(source, _, _)| *source < position);
            if let Some(&(_, row, index)) = visible_sources.get(next) {
                visible[row].aliases.push((position, index));
            }
        }
    }
    for row in visible {
        row.aliases.sort_unstable();
    }
    drop(rows.drain(..first));
    if let Some(row) = rows.first_mut() {
        row.word_wrap_overflow = None;
    }
    first
}

fn wrap_character_widths<F>(
    chars: &[EmacsChar],
    cell_width: f32,
    ctl_arrow: bool,
    integer_pixels: bool,
    metrics: &RowWrapMetrics<'_>,
    mut style_at: F,
) -> (Vec<Option<f32>>, bool)
where
    F: FnMut(usize) -> FontAtStyle,
{
    let mut char_widths = Vec::with_capacity(chars.len());
    let mut variable_width = false;
    for (index, character) in chars.iter().enumerate() {
        let code = character.code();
        let byte8 = character.byte8().is_some();
        let unicode = character.unicode().unwrap_or('\u{fffd}');
        let shaped = metrics.shaped_widths.get(index).copied().flatten();
        let character_width = if let Some(width) = shaped {
            variable_width = true;
            Some(width as f32)
        } else if unicode == '\t' {
            None
        } else if byte8 {
            Some(cell_width * 4.0)
        } else if ctl_arrow && (code < 0x20 || code == 0x7f) {
            Some(cell_width * 2.0)
        } else {
            let fallback = cell_width * display_char_width(unicode) as f32;
            let key = FontGlyphKey {
                style: style_at(index),
                character: unicode,
            };
            metrics
                .fonts.and_then(|fonts| fonts.glyph_widths_64.get(&key))
                .map(|width| {
                    if integer_pixels { (width.saturating_add(32) / 64) as f32 }
                    else { *width as f32 / 64.0 }
                })
                .inspect(|width| {
                    variable_width |= (*width - fallback).abs() > 0.25;
                })
                .or(Some(fallback))
        };
        let character_width = if integer_pixels && shaped.is_none() && arabic_combining_mark(unicode) {
            variable_width = true;
            character_width.map(|width| width.max(1.0))
        } else {
            character_width
        };
        char_widths.push(character_width);
    }
    (char_widths, variable_width)
}

struct NativeWrapAdvances {
    characters: Vec<Option<usize>>,
    tab_spaces: Vec<Option<usize>>,
}

fn native_wrap_advances(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    line: &EmacsText,
    shaped_widths: &[Option<usize>],
    measure_all: bool,
    measure_tabs: bool,
    mut style_at: impl FnMut(usize) -> FontAtStyle,
) -> NativeWrapAdvances {
    let mut advances = shaped_widths.to_vec();
    advances.resize(line.chars().count(), None);
    let mut tab_spaces = if measure_tabs { vec![None; advances.len()] } else { Vec::new() };
    let metrics = i.frame_font_metrics.get(&frame.borrow().id);
    let mut missing = Vec::new();
    let mut slots = HashMap::new();
    let mut pending = Vec::new();
    for (index, character) in line.chars().enumerate() {
        let Some(character) = character.unicode() else { continue };
        let tab = measure_tabs && character == '\t';
        if advances[index].is_some() || !(tab || character_uses_rtl_metrics(character)
            || measure_all && !character.is_control())
        {
            continue;
        }
        let mut style = style_at(index);
        if tab {
            style.height = style.height.map(appkit_tab_font_height);
        }
        let glyph = FontGlyphKey { character: if tab { ' ' } else { character }, style };
        if let Some(width) = metrics.and_then(|metrics| metrics.glyph_widths_64.get(&glyph)) {
            let width = (width.saturating_add(32) / 64) as usize;
            if tab { tab_spaces[index] = Some(width); } else { advances[index] = Some(width); }
        } else {
            let slot = *slots.entry(glyph.clone()).or_insert_with(|| {
                let slot = missing.len();
                missing.push(glyph);
                slot
            });
            pending.push((index, slot, tab));
        }
    }
    if !missing.is_empty()
        && let Some(measured) = measure_glyph_advances(i, frame, &missing)
    {
        for (index, slot, tab) in pending {
            if let Some(Some(width)) = measured.get(slot) {
                let width = (width.saturating_add(32) / 64) as usize;
                if tab { tab_spaces[index] = Some(width); } else { advances[index] = Some(width); }
            }
        }
    }
    NativeWrapAdvances { characters: advances, tab_spaces }
}

fn wrap_ranges_with_pixel_metrics<F>(
    text: &EmacsText,
    width: usize,
    first_prefix_width: usize,
    continuation_prefix_width: usize,
    tab_width: usize,
    ctl_arrow: bool,
    word_wrap: bool,
    word_wrap_by_category: bool,
    metrics: RowWrapMetrics<'_>,
    style_at: F,
) -> PixelWrapRows
where
    F: FnMut(usize) -> FontAtStyle,
{
    let chars: Vec<_> = text.chars().collect();
    if chars.is_empty() {
        return PixelWrapRows { logical: vec![0..0], variable_width: false, visual: Vec::new() };
    }
    if width == 0 {
        return PixelWrapRows { logical: vec![0..chars.len()], variable_width: false, visual: Vec::new() };
    }

    let integer_pixels = metrics.pixel_limit.is_some();
    let cell_width = if integer_pixels {
        metrics.cell_width.max(1) as f32
    } else {
        metrics.fonts.map_or(metrics.cell_width.max(1) as f32, |fonts| {
            fonts.default_cell_width_64.max(1) as f32 / 64.0
        })
    };
    let line_width = metrics.pixel_limit.map_or(width as f32 * cell_width, |pixels| pixels as f32);
    let tab_stop = tab_width.max(1) as f32 * cell_width;
    let tab_stop = tab_stop.max(1.0);
    let (char_widths, variable_width) =
        wrap_character_widths(&chars, cell_width, ctl_arrow, integer_pixels, &metrics, style_at);

    let logical_word_wrap = metrics.visual.is_none() && metrics.word_boundaries.len() == chars.len();
    let visual = metrics.visual.map_or_else(Vec::new, |visual| {
        wrap_visual_glyphs(visual, &chars, &char_widths, VisualWrapOptions {
            pixel_limit: line_width,
            cell_width,
            tab_width: tab_width.max(1),
            tab_spaces: metrics.tab_spaces,
            prefix_columns: [first_prefix_width, continuation_prefix_width],
            prefix_width_changes: if metrics.tab_wrap.is_some() { metrics.prefix_width_changes } else { &[] },
            word_boundaries: metrics.word_boundaries,
            tab_wrap: metrics.tab_wrap,
            wrap: metrics.wrap_visual_rows,
            word_wrap,
            word_wrap_by_category,
        })
    });
    let mut word_widths = Vec::new();
    if logical_word_wrap {
        word_widths.resize(chars.len(), None);
        let mut width = 0.0;
        for index in (0..chars.len()).rev() {
            width += char_widths[index].unwrap_or(0.0);
            if metrics.word_boundaries[index] {
                word_widths[index] = Some(width);
                width = 0.0;
            }
        }
    }
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let mut column = if start == 0 {
            first_prefix_width.min(width)
        } else {
            continuation_prefix_at(metrics.prefix_width_changes, start, continuation_prefix_width).min(width)
        } as f32
            * cell_width;
        let mut end = start;
        while end < chars.len() {
            let character_width = char_widths[end].unwrap_or_else(|| {
                (tab_stop - column.rem_euclid(tab_stop)).max(1.0)
            });
            let clipped_composition = metrics.include_clipped_composition
                && column < line_width && metrics.shaped_widths.get(end).is_some_and(Option::is_some);
            let required_width = word_widths.get(end).copied().flatten().unwrap_or(character_width);
            if end > start && column > 0.0 && required_width > 0.0
                && column + required_width > line_width && !clipped_composition
            {
                break;
            }
            column += character_width;
            end += 1;
        }
        if end == start {
            end += 1;
        }
        if word_wrap && word_widths.is_empty() && end < chars.len() {
            if word_wrap_categories_equal(chars[end - 1], chars[end]) {
                if let Some(boundary) = (start + 1..end)
                    .rev()
                    .find(|boundary| {
                        metrics.shaped_widths.get(*boundary) != Some(&Some(0))
                            && wrap_word_boundary_before(&chars, *boundary, word_wrap_by_category)
                    })
                {
                    end = boundary;
                }
            } else if chars[end].unicode().is_some_and(char::is_whitespace) {
                end += 1;
            }
        }
        ranges.push(start..end);
        start = end;
    }
    PixelWrapRows { logical: ranges, variable_width, visual }
}

fn wrap_ranges_by_word(
    text: &EmacsText,
    width: usize,
    first_column: i128,
    hinted: bool,
    continuation_prefix_width: usize,
    tab_width: usize,
    ctl_arrow: bool,
    by_category: bool,
) -> Vec<Range<usize>> {
    let chars = text.chars().collect::<Vec<_>>();
    if chars.is_empty() {
        return vec![0..0];
    }
    if width == 0 {
        return vec![0..chars.len()];
    }
    let tab_width = tab_width.max(1) as i128;
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let first_row = ranges.is_empty();
        let mut column = if first_row && hinted {
            first_column
        } else if first_row {
            first_column.min(width as i128)
        } else {
            continuation_prefix_width.min(width) as i128
        };
        let mut end = start;
        while end < chars.len() {
            let char_width = display_advance_at_column(chars[end], column, tab_width, ctl_arrow);
            let may_wrap = end > start || first_row && hinted && column != 0;
            if may_wrap && column + char_width > width as i128 {
                break;
            }
            column += char_width;
            end += 1;
        }
        if end == start {
            if first_row && hinted {
                ranges.push(start..start);
                continue;
            }
            end += 1;
        }
        if end < chars.len() {
            if first_row && hinted {
                if let Some(boundary) = (start + 1..=end).rev().find(|&boundary| {
                    !chars[boundary].unicode().is_some_and(char::is_whitespace)
                        && wrap_word_boundary_before(&chars, boundary, by_category)
                }) {
                    end = boundary;
                }
            } else if word_wrap_categories_equal(chars[end - 1], chars[end]) {
                if let Some(boundary) = (start + 1..end).rev()
                    .find(|boundary| wrap_word_boundary_before(&chars, *boundary, by_category))
                {
                    end = boundary;
                }
            } else if chars[end].unicode().is_some_and(char::is_whitespace) {
                // The separator cannot fit at the right edge; consume it
                // with this row so the next one starts at the following word.
                end += 1;
            }
        }
        ranges.push(start..end);
        start = end;
    }
    ranges
}

fn word_wrap_character_flags(character: EmacsChar, has_category: impl Fn(u8) -> bool) -> (bool, bool) {
    if matches!(character.unicode(), Some(' ' | '\t')) {
        (false, true)
    } else {
        (!has_category(b'>'), has_category(b'|') && !has_category(b'<'))
    }
}

fn native_word_boundaries(
    i: &Interp,
    line: &EmacsText,
    line_pos: usize,
    faces: &WindowFaces,
    by_category: bool,
    allow_tabs: bool,
    visual_order: Option<&[usize]>,
) -> Vec<bool> {
    if !plain_bidi_line(i, line, line_pos, faces, None, allow_tabs, false) {
        return Vec::new();
    }
    let categories = by_category.then(|| crate::editor::re_category_in_buffer(i, faces.buffer_id));
    let mut previous_can_end = false;
    let boundary = |character| {
        let (can_start, can_end) = word_wrap_character_flags(character, |category| {
            categories.as_ref().is_some_and(|lookup| lookup(character, category))
        });
        std::mem::replace(&mut previous_can_end, can_end) && can_start
    };
    if let Some(order) = visual_order {
        let characters = line.chars().collect::<Vec<_>>();
        let mut boundary = boundary;
        let mut boundaries = vec![false; characters.len()];
        for &source in order {
            boundaries[source] = boundary(characters[source]);
        }
        boundaries
    } else {
        line.chars().map(boundary).collect()
    }
}

fn wrap_word_boundary_before(chars: &[EmacsChar], boundary: usize, by_category: bool) -> bool {
    if boundary == 0 || boundary >= chars.len() {
        return false;
    }
    let previous = chars[boundary - 1].unicode().unwrap_or('\u{fffd}');
    previous.is_whitespace()
        || (by_category && !word_wrap_categories_equal(chars[boundary - 1], chars[boundary]))
}

fn word_wrap_categories_equal(left: EmacsChar, right: EmacsChar) -> bool {
    fn category(character: char) -> u8 {
        if character.is_whitespace() {
            0
        } else if character.is_alphanumeric() || character == '_' {
            1
        } else {
            2
        }
    }
    let left = left.unicode().unwrap_or('\u{fffd}');
    let right = right.unicode().unwrap_or('\u{fffd}');
    category(left) == category(right)
}

fn display_prefix_value_width(
    i: &Interp,
    value: &Value,
    tab_width: usize,
    cell_width: usize,
) -> usize {
    match value {
        Value::Str(string) => display_columns_of(string.borrow().chars(), tab_width),
        Value::Cons(spec) => {
            let (head, tail) = {
                let spec = spec.borrow();
                (spec.car.clone(), spec.cdr.clone())
            };
            match &head {
                Value::Sym(symbol) if i.symbol_name(*symbol) == "space" => {
                    display_space_spec_width(i, &tail)
                }
                Value::Sym(symbol) if i.symbol_name(*symbol) == "image" => {
                    image_prefix_value_width(i, value, cell_width)
                }
                _ => 0,
            }
        }
        Value::Vec(_) => image_prefix_value_width(i, value, cell_width),
        _ => 0,
    }
}

fn image_prefix_value_width(i: &Interp, value: &Value, cell_width: usize) -> usize {
    let width = image_property(i, value, ":width");
    let pixels = display_spec_number(i, &width, 0)
        .map(|width| width.ceil().clamp(1.0, 1_000_000.0) as usize)
        .unwrap_or(1);
    pixels.div_ceil(cell_width.max(1)).max(1)
}

pub(crate) fn visual_line_ranges_for_window(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
) -> Option<Vec<Range<usize>>> {
    visual_line_rows_for_window_with_width(
        i, buffer_id, window, line, line_pos, None, WindowLineLayout::Logical,
    )
    .map(|rows| rows.ranges)
}

fn arabic_line_clusters(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    line: &EmacsText,
    line_pos: usize,
    context: &mut FaceCtx,
    faces: &WindowFaces,
    cache: &mut ArabicClusterCache,
    reverse: bool,
) -> Vec<ShapedCluster> {
    if !line.chars().filter_map(|character| character.unicode()).any(is_arabic_shaping_character) {
        return Vec::new();
    }
    let end = line_pos.saturating_add(line.chars().count());
    if faces.display_props.iter().any(|(start, stop, _, _)| *start < end && *stop > line_pos)
        || faces.overlay_strings.keys().any(|position| (line_pos..end).contains(position))
    {
        return Vec::new();
    }
    let characters = line.chars().enumerate().map(|(index, character)| {
        let position = line_pos + index;
        let visible = visibility_at_pos(i, faces, position) == Visibility::Visible;
        let character = if visible { character.unicode().unwrap_or('\u{fffd}') } else { '\u{200b}' };
        (character, style_at_pos(i, context, faces, position))
    }).collect::<Vec<_>>();
    RenderedRow::shape_arabic_clusters(i, frame, context, &characters, cache, reverse)
}

fn plain_bidi_glyph_order(
    i: &Interp,
    line: &EmacsText,
    line_pos: usize,
    faces: &WindowFaces,
    clusters: &[ShapedCluster],
    shaped_widths: &[Option<usize>],
    direction: GridBidiDirection,
    allow_tabs: bool,
    allow_covered: bool,
) -> Option<Vec<usize>> {
    if direction == GridBidiDirection::LeftToRight && clusters.is_empty() && !contains_right_to_left(line) {
        return None;
    }
    if !plain_bidi_line(i, line, line_pos, faces, Some(shaped_widths), allow_tabs, allow_covered) {
        return None;
    }
    let line_len = line.chars().count();
    let order = bidi_visual_order(&line.to_unicode_lossy(), direction);
    let mut order = glyph_order_with_clusters(order, line_len + 1, clusters);
    order.retain(|index| *index < line_len);
    if direction == GridBidiDirection::RightToLeft {
        order.reverse();
    }
    Some(order)
}

fn plain_bidi_line(
    i: &Interp, line: &EmacsText, line_pos: usize, faces: &WindowFaces,
    native_widths: Option<&[Option<usize>]>, allow_tabs: bool, allow_covered: bool,
) -> bool {
    let line_len = line.chars().count();
    !(faces.display_props.iter().any(|(start, end, _, _)| {
            *start < line_pos + line_len && *end > line_pos
        })
        || faces.composition_props.iter().any(|(start, end, _, _)| {
            *start < line_pos + line_len && *end > line_pos
        })
        || faces.overlay_strings.keys().any(|position| (line_pos..=line_pos + line_len).contains(position))
        || !line.chars().enumerate().all(|(index, source)| {
            if allow_covered && native_widths.and_then(|widths| widths.get(index)) == Some(&Some(0)) {
                return true;
            }
            source.unicode().is_some_and(|character| {
                (!character.is_control() || allow_tabs && character == '\t')
                    && !matches!(bidi_class(character), BidiClass::B)
                    && character != '\u{a0}' && character != '\u{ad}'
                    && (!matches!(bidi_class(character), BidiClass::AL | BidiClass::NSM)
                        || native_widths.is_none_or(|widths| widths.get(index).is_some_and(Option::is_some)))
                    && visibility_at_pos(i, faces, line_pos + index) == Visibility::Visible
                    && display_table_replacement(i, faces.buffer_id, faces, source).is_none()
                    && glyphless_display_replacement(i, faces.buffer_id, source, native_widths.is_some(), CellStyle::default()).is_none()
            })
        })
    )
}

fn motion_paragraph_is_rtl(i: &Interp, buffer: &crate::buffer::Buffer, line_pos: usize) -> bool {
    if !buffer_setting(i, "bidi-display-reordering", buffer.id).truthy()
        || !buffer_setting(i, "enable-multibyte-characters", buffer.id).truthy()
    {
        return false;
    }
    if let Value::Sym(direction) = buffer_setting(i, "bidi-paragraph-direction", buffer.id) {
        match i.symbol_name(direction).as_str() {
            "right-to-left" => return true,
            "left-to-right" => return false,
            _ => {}
        }
    }
    let line_range = |line| {
        let start = buffer.text.line_start(line).max(buffer.begv);
        let end = buffer.text.line_end(start).min(buffer.zv);
        start..end
    };
    let is_blank = |line| {
        line_range(line).all(|position| buffer.text.char_at(position).unicode().is_some_and(char::is_whitespace))
    };
    let mut line = buffer.text.line_of_pos(line_pos);
    if is_blank(line) {
        return false;
    }
    let first = buffer.text.line_of_pos(buffer.begv);
    while line > first && !is_blank(line - 1) {
        line -= 1;
    }
    let last = buffer.text.line_of_pos(buffer.zv);
    let mut isolates = 0usize;
    for line in line..=last {
        if is_blank(line) {
            break;
        }
        for character in line_range(line).filter_map(|position| buffer.text.char_at(position).unicode()) {
            match bidi_class(character) {
                BidiClass::LRI | BidiClass::RLI | BidiClass::FSI => isolates += 1,
                BidiClass::PDI => isolates = isolates.saturating_sub(1),
                BidiClass::R | BidiClass::AL if isolates == 0 => return true,
                BidiClass::L if isolates == 0 => return false,
                _ => {}
            }
        }
    }
    false
}

pub(crate) fn rtl_vertical_motion_offset(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer: &crate::buffer::Buffer,
    line: &EmacsText,
    line_pos: usize,
    range: &Range<usize>,
    column: f64,
    at_logical_beginning: bool,
) -> Option<usize> {
    let frame = crate::editor::frame_of_window(i, window)?;
    if !crate::editor::ns_frame::has_native_layout(&frame)
        || !motion_paragraph_is_rtl(i, buffer, line_pos)
    {
        return None;
    }
    let buffer_ref = i.buffers.get(buffer.id)?;
    let window_value = Value::Window(window.clone());
    if ["line-prefix", "wrap-prefix"].iter()
        .any(|name| !prefix_value_at_pos(i, buffer.id, &window_value, line_pos, name).is_nil())
    {
        return None;
    }
    let mut context = FaceCtx::new(i, Some(&frame));
    context.default_style = Some(context.builtin(i, "default", 0).finish());
    let faces = window_faces(i, &mut context, &buffer_ref, &window_value, None);
    let clusters = if automatic_arabic_shaping(i, buffer.id) {
        arabic_line_clusters(i, &frame, line, line_pos, &mut context, &faces, &mut HashMap::new(), false)
    } else {
        Vec::new()
    };
    let characters = line.chars().collect::<Vec<_>>();
    let shaped_widths = shaped_character_widths(&clusters, characters.len());
    let order = plain_bidi_glyph_order(
        i, line, line_pos, &faces, &clusters, &shaped_widths, GridBidiDirection::RightToLeft,
        false, false,
    )?;
    let cell_width = crate::editor::frame_char_width(i, &frame).max(1);
    let metrics = RowWrapMetrics {
        fonts: i.frame_font_metrics.get(&frame.borrow().id), cell_width,
        pixel_limit: None, shaped_widths: &shaped_widths, visual: None,
        wrap_visual_rows: true,
        include_clipped_composition: false,
        word_boundaries: &[],
        prefix_width_changes: &[],
        tab_wrap: None,
        tab_spaces: &[],
    };
    let (widths, _) = wrap_character_widths(&characters, cell_width as f32, false, true, &metrics, |index| {
        let style = style_at_pos(i, &mut context, &faces, line_pos + index);
        font_at_style(&context, style)
    });
    let mut glyphs = order.into_iter().filter(|source| range.contains(source)).peekable();
    let begins_with_reversed_run = at_logical_beginning && range.start == 0 && line_pos > buffer.begv
        && glyphs.peek().is_some_and(|&source| source != range.start);
    let pixel = (column * cell_width as f64).round().max(0.0) as usize;
    let mut right = 0usize;
    for source in glyphs {
        right = right.saturating_add(widths[source]? as usize);
        if pixel < right {
            return Some(if begins_with_reversed_run { range.start } else { source });
        }
    }
    Some(range.end)
}

pub(crate) struct WindowLineRows {
    pub ranges: Vec<Range<usize>>,
    visual_rows: Vec<VisualWrapRow>,
    motion_compositions: Vec<MotionComposition>,
    prefix_width_changes: Vec<(usize, usize)>,
    cell_width: usize,
    line_len: usize,
    prefix_columns: [usize; 2],
    // Display pixels. On a terminal one pixel is one character cell.
    motion_origin: Option<i32>,
    pub(crate) terminal_right_edge: Option<usize>,
    terminal_bidi: bool,
    native_visual: bool,
    pub(crate) word_wrap: bool,
    pub(crate) tab_motion: Option<TabMotionRows>,
}

#[derive(Clone, Copy)]
pub(crate) struct TabMotionRows {
    pub row: usize,
    pub painted_count: usize,
    pub crossed_line: bool,
}

struct MotionComposition {
    source: Range<usize>,
    leading_position: usize,
    interior_uses_following_position: bool,
}

impl WindowLineRows {
    pub fn unwrapped(line_len: usize) -> Self {
        Self {
            ranges: vec![0..line_len],
            visual_rows: Vec::new(),
            motion_compositions: Vec::new(),
            prefix_width_changes: Vec::new(),
            cell_width: 0,
            line_len,
            prefix_columns: [0; 2],
            motion_origin: None,
            terminal_right_edge: None,
            terminal_bidi: false,
            native_visual: false,
            word_wrap: false,
            tab_motion: None,
        }
    }

    pub fn len(&self) -> usize {
        if self.visual_rows.is_empty() { self.ranges.len() } else { self.visual_rows.len() }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn starts_with_reordered_terminal_run(&self) -> bool {
        self.terminal_bidi
            && self.visual_rows.first().is_some_and(|row| row.leading_source() != 0)
    }

    pub fn uses_visual_row_start_for_backward_motion(&self) -> bool {
        self.terminal_bidi || self.native_visual
    }

    fn ends_with_terminal_truncation(&self) -> bool {
        self.terminal_bidi && self.visual_rows.last().is_some_and(|row| row.clipped_end)
    }

    pub fn native_truncates_last_row(&self) -> bool {
        self.native_visual && self.visual_rows.last().is_some_and(|row| row.clipped_end)
    }

    pub fn row_at_source(&self, offset: usize) -> Option<usize> {
        let following = self.motion_compositions.iter().find_map(|composition| {
            (composition.interior_uses_following_position
                && composition.source.start < offset && offset < composition.source.end)
                .then_some(composition.source.end)
        });
        following.and_then(|position| self.row_for_source(position))
            .or_else(|| self.row_for_source(offset))
    }

    fn row_for_source(&self, offset: usize) -> Option<usize> {
        if self.visual_rows.is_empty() {
            return self.ranges.iter().position(|range| {
                range.contains(&offset) || (offset == range.end && offset == self.line_len)
            });
        }
        if offset == self.line_len {
            return self.visual_rows.len().checked_sub(1);
        }
        self.visual_rows.iter().position(|row| row.source_indices.binary_search(&offset).is_ok())
    }

    fn motion_composition_target(&self, source: usize, fallback: usize) -> usize {
        self.motion_compositions.iter().find(|composition| composition.source.start == source)
            .map_or(fallback, |composition| composition.leading_position)
    }

    pub fn source_at_visual_column(&self, row: usize, column: f64, anchor_prefix: bool) -> Option<usize> {
        let current = self.visual_rows.get(row)?;
        let origin = if row == 0 { self.motion_origin } else { None }
            .map_or_else(
                || current.prefix_columns as f64 * self.cell_width as f64 + current.tab_prefix_pixels as f64,
                f64::from,
            );
        let relative = (column * self.cell_width as f64 - origin).round();
        if anchor_prefix && self.native_visual && relative < 0.0
            && (current.prefix_columns > 0 || current.motion_start_source.is_some())
        {
            return current.motion_start_source.or_else(|| self.row_start(row));
        }
        let pixel = relative.max(0.0) as usize;
        let motion_source = |glyph: usize| {
            self.motion_composition_target(
                current.source_indices[current.glyph_order[glyph]], current.motion_sources[glyph],
            )
        };
        let source = current.glyph_at_pixel(pixel).map(motion_source);
        let beyond_row = if self.word_wrap && current.next_source.is_some() {
            current.glyph_order.len().checked_sub(1).map(motion_source)
        } else {
            current.next_source
        };
        Some(source.or(beyond_row).unwrap_or(self.line_len))
    }

    pub fn source_at_visual_pixel(&self, row: usize, pixel: usize) -> Option<usize> {
        let current = self.visual_rows.get(row)?;
        let pixel = pixel.saturating_sub(current.prefix_columns.saturating_mul(self.cell_width));
        Some(current.position_at_pixel(pixel)
            .or(current.next_source)
            .unwrap_or(self.line_len))
    }

    pub fn row_start(&self, row: usize) -> Option<usize> {
        if let Some(visual) = self.visual_rows.get(row) {
            let source = visual.leading_source();
            Some(if row == 0 { 0 } else { self.motion_composition_target(source, source) })
        } else {
            self.ranges.get(row).map(|range| range.start)
        }
    }

    pub fn column_before_text(&self, row: usize) -> i128 {
        let origin = if row == 0 { self.motion_origin } else { None };
        origin.map_or_else(|| {
            if row == 0 {
                self.prefix_columns[0] as i128
            } else {
                let offset = self.ranges.get(row).map_or(0, |range| range.start);
                continuation_prefix_at(&self.prefix_width_changes, offset, self.prefix_columns[1]) as i128
            }
        }, i128::from)
    }

    pub fn row_at_window_start(&self, offset: usize) -> Option<usize> {
        if self.visual_rows.is_empty() {
            self.row_at_source(offset)
        } else {
            Some(visual_row_at_window_start(&self.visual_rows, offset))
        }
    }

    pub fn visual_pixel_for_source(&self, row: usize, offset: usize) -> Option<usize> {
        let visual = self.visual_rows.get(row)?;
        if offset == self.line_len && row + 1 == self.visual_rows.len() {
            return Some(visual.glyph_advances.iter().sum());
        }
        visual.pixel_for_source(offset)
    }

    pub fn first_visible_source_at_or_after(&self, first_row: usize, offset: usize) -> Option<usize> {
        self.visual_rows.get(first_row..)?.iter().filter_map(|visual| {
            let index = visual.source_indices.partition_point(|&source| source < offset);
            visual.source_indices.get(index).copied()
        }).min()
    }

    fn window_start(&self, offset: usize) -> Option<usize> {
        if self.visual_rows.is_empty() {
            return None;
        }
        self.row_start(visual_row_at_window_start(&self.visual_rows, offset))
    }
}

enum WindowLineLayout {
    Logical,
    Visual,
    Motion(usize),
    TerminalMotionFromColumn { column: i32, start_source: Option<usize> },
    NativeMotionFromColumn { offset: usize, pixel: i32, use_prefix: bool },
    NativeTabMotion { offset: usize, direction: i8 },
    PrecedingReorderedRun,
}

pub(crate) fn visual_line_rows_for_window(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
) -> Option<WindowLineRows> {
    visual_line_rows_for_window_with_width(
        i, buffer_id, window, line, line_pos, None, WindowLineLayout::Visual,
    )
}

pub(crate) fn motion_line_rows_for_window(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
    point: usize,
) -> Option<WindowLineRows> {
    visual_line_rows_for_window_with_width(
        i, buffer_id, window, line, line_pos, None, WindowLineLayout::Motion(point),
    )
}

pub(crate) fn native_tab_motion_line_rows(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
    point: usize,
    direction: i8,
) -> Option<WindowLineRows> {
    if !line.chars().any(|character| character == '\t') {
        return None;
    }
    visual_line_rows_for_window_with_width(
        i, buffer_id, window, line, line_pos, None,
        WindowLineLayout::NativeTabMotion { offset: point.saturating_sub(line_pos), direction },
    )
}

pub(crate) fn terminal_motion_rows_from_column(
    i: &Interp,
    buffer: &crate::buffer::Buffer,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
    point: usize,
    suffix: &EmacsText,
    column: i32,
) -> Option<(WindowLineRows, bool)> {
    let frame = crate::editor::frame_of_window(i, window)?;
    if crate::editor::frame_is_graphical(i, &frame) {
        return None;
    }
    let bidi = buffer_setting(i, "bidi-display-reordering", buffer.id).truthy()
        && buffer_setting(i, "enable-multibyte-characters", buffer.id).truthy()
        && (contains_right_to_left(line) || motion_paragraph_is_rtl(i, buffer, line_pos));
    let visual = bidi || (!buffer_setting(i, "word-wrap", buffer.id).truthy()
        && suffix.chars().any(|character| character.unicode() == Some('\t')));
    let start_source = visual.then(|| point.saturating_sub(line_pos));
    let motion_line = if visual { line } else { suffix };
    let column = if column == 0 {
        let window_value = Value::Window(window.clone());
        let line_prefix = prefix_value_at_pos(i, buffer.id, &window_value, line_pos, "line-prefix");
        let wrap_prefix = prefix_value_at_pos(i, buffer.id, &window_value, line_pos, "wrap-prefix");
        if line_prefix.is_nil() && wrap_prefix.is_nil() {
            0
        } else {
            let continued = visual_line_rows_for_window(i, buffer.id, window, line, line_pos)
                .and_then(|rows| rows.row_at_source(point - line_pos))
                .is_some_and(|row| row > 0);
            let prefix = if continued { &wrap_prefix } else { &line_prefix };
            let width = display_prefix_value_width(i, prefix, buffer_tab_width(i, buffer.id), 1);
            i32::try_from(width).unwrap_or(i32::MAX)
        }
    } else {
        column
    };
    let rows = visual_line_rows_for_window_with_width(
        i, buffer.id, window, motion_line, line_pos, None,
        WindowLineLayout::TerminalMotionFromColumn { column, start_source },
    )?;
    Some((rows, visual))
}

pub(crate) fn native_motion_rows_from_column(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
    point: usize,
    pixel: i32,
) -> Option<WindowLineRows> {
    let offset = point.saturating_sub(line_pos);
    let use_prefix = pixel == 0;
    let pixel = if pixel != 0 {
        pixel
    } else {
        let value = Value::Window(window.clone());
        let prefixes = ["line-prefix", "wrap-prefix"].map(|name| {
            prefix_value_at_pos(i, buffer_id, &value, line_pos, name)
        });
        if prefixes.iter().all(Value::is_nil) {
            0
        } else {
            let continuation = visual_line_rows_for_window(i, buffer_id, window, line, line_pos)
                .and_then(|rows| rows.row_at_source(offset))
                .is_some_and(|row| row != 0);
            let frame = crate::editor::frame_of_window(i, window)?;
            let cell_width = crate::editor::frame_char_width(i, &frame).max(1);
            let columns = display_prefix_value_width(i, &prefixes[usize::from(continuation)],
                buffer_tab_width(i, buffer_id), cell_width);
            i32::try_from(columns.saturating_mul(cell_width)).unwrap_or(i32::MAX)
        }
    };
    visual_line_rows_for_window_with_width(
        i, buffer_id, window, line, line_pos, None,
        WindowLineLayout::NativeMotionFromColumn { offset, pixel, use_prefix },
    )
}

pub(crate) fn truncated_terminal_line_rows_for_motion(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
) -> Option<WindowLineRows> {
    visual_line_rows_for_window_with_width(
        i, buffer_id, window, line, line_pos, None, WindowLineLayout::PrecedingReorderedRun,
    )
    .filter(WindowLineRows::ends_with_terminal_truncation)
}

pub(crate) fn normalize_visual_window_start(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer: &crate::buffer::Buffer,
    start: usize,
    width: Option<usize>,
) -> usize {
    let line_start = buffer.text.line_start(buffer.text.line_of_pos(start)).max(buffer.begv);
    if start <= line_start {
        return start;
    }
    let line_end = buffer.text.line_end(line_start).min(buffer.zv);
    let line = buffer.text.substring(line_start, line_end);
    visual_line_rows_for_window_with_width(
        i, buffer.id, window, &line, line_start, width, WindowLineLayout::Visual,
    )
    .and_then(|rows| rows.window_start(start - line_start))
    .map_or(start, |offset| line_start + offset)
}

pub(crate) fn visual_line_ranges_for_window_at_width(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
    width: usize,
) -> Option<Vec<Range<usize>>> {
    visual_line_rows_for_window_with_width(
        i, buffer_id, window, line, line_pos, Some(width), WindowLineLayout::Logical,
    )
    .map(|rows| rows.ranges)
}

fn visual_line_rows_for_window_with_width(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
    width_override: Option<usize>,
    layout: WindowLineLayout,
) -> Option<WindowLineRows> {
    // Motion can lay out the current buffer using a different window's
    // geometry. Keep all buffer settings tied to the supplied buffer.
    let hscroll = window.borrow().hscroll;
    let width = width_override.unwrap_or_else(|| window_display_text_columns(i, window, buffer_id));
    let width = line_display_width(i, window, buffer_id, line_pos, width).max(1);
    let wrap_lines = !window_truncates_lines(i, window, buffer_id);
    let preceding_reordered_run = matches!(layout, WindowLineLayout::PrecedingReorderedRun);
    if preceding_reordered_run && wrap_lines {
        return None;
    }
    let allow_visual_wrap = !matches!(
        layout, WindowLineLayout::Logical | WindowLineLayout::TerminalMotionFromColumn { start_source: None, .. },
    );
    let (origin_column, origin_source) = match layout {
        WindowLineLayout::TerminalMotionFromColumn { column, start_source } => (Some(column), start_source),
        _ => (None, None),
    };
    let motion_point = match layout {
        WindowLineLayout::Motion(point) => Some(point),
        _ => None,
    };
    let native_motion = match layout {
        WindowLineLayout::NativeMotionFromColumn { offset, pixel, .. } => Some((offset, pixel)),
        _ => None,
    };
    let hinted_prefix = matches!(layout, WindowLineLayout::NativeMotionFromColumn { use_prefix: true, .. });
    let tab_motion = match layout {
        WindowLineLayout::NativeTabMotion { offset, direction } => Some((offset, direction)),
        _ => None,
    };
    let reorder_terminal = buffer_setting(i, "bidi-display-reordering", buffer_id).truthy()
        && buffer_setting(i, "enable-multibyte-characters", buffer_id).truthy();
    if allow_visual_wrap
        && (reorder_terminal || origin_source.is_some())
        && let Some(frame) = crate::editor::frame_of_window(i, window)
        && !crate::editor::frame_is_graphical(i, &frame)
        && let Some(buffer) = i.buffers.get(buffer_id)
    {
        let direction = if motion_paragraph_is_rtl(i, &buffer.borrow(), line_pos) {
            GridBidiDirection::RightToLeft
        } else {
            GridBidiDirection::LeftToRight
        };
        if preceding_reordered_run
            || origin_source.is_some()
            || direction == GridBidiDirection::RightToLeft
            || contains_right_to_left(line)
        {
            let tab_width = buffer_tab_width(i, buffer_id);
            let window_value = Value::Window(window.clone());
            let reserved = if frame_shows_special_glyphs(i, &frame.borrow().params, false) {
                let kind = if wrap_lines { TerminalMarkerKind::Continuation } else { TerminalMarkerKind::Truncation };
                terminal_marker(i, window, buffer_id, kind).columns().min(width.saturating_sub(1))
            } else {
                0
            };
            let width = width - reserved;
            let prefix = ["line-prefix", "wrap-prefix"].map(|name| {
                let value = prefix_value_at_pos(i, buffer_id, &window_value, line_pos, name);
                display_prefix_value_width(i, &value, tab_width, 1).min(width.saturating_sub(1))
            });
            let mut context = FaceCtx::new(i, Some(&frame));
            context.default_style = Some(context.builtin(i, "default", 0).finish());
            let faces = window_faces(i, &mut context, &buffer, &window_value, None);
            let word_wrap = buffer_setting(i, "word-wrap", buffer_id).truthy();
            let word_wrap_by_category = buffer_setting(i, "word-wrap-by-category", buffer_id).truthy();
            let options = terminal_bidi::Options {
                direction,
                reorder: reorder_terminal,
                width: width.saturating_add(hscroll),
                prefix_columns: prefix,
                tab_width,
                wrap: wrap_lines,
                word_wrap,
                word_wrap_by_category,
                hscroll: 0,
                start_source: origin_source,
                initial_column: origin_column,
            };
            if let Some(layout) = terminal_bidi::layout(i, line, line_pos, &faces, options) {
                let line_len = line.chars().count();
                let ranges = if wrap_lines {
                    wrap_ranges_with_prefix(line, width, prefix[0], prefix[1], tab_width,
                        buffer_setting(i, "ctl-arrow", buffer_id).truthy(), word_wrap, word_wrap_by_category)
                } else {
                    vec![0..line_len]
                };
                return Some(WindowLineRows {
                    ranges, visual_rows: layout.rows, cell_width: 1, line_len,
                    motion_compositions: Vec::new(),
                    prefix_width_changes: Vec::new(),
                    motion_origin: origin_column,
                    terminal_right_edge: (!wrap_lines).then_some(width.saturating_add(hscroll)),
                    prefix_columns: prefix, terminal_bidi: true, native_visual: false, word_wrap: wrap_lines && word_wrap,
                    tab_motion: None,
                });
            }
        }
    }
    if origin_source.is_some() {
        return None;
    }
    if !wrap_lines && native_motion.is_none() {
        if !matches!(layout, WindowLineLayout::Motion(_) | WindowLineLayout::TerminalMotionFromColumn { .. }) {
            return None;
        }
        let frame = crate::editor::frame_of_window(i, window)?;
        if crate::editor::frame_is_graphical(i, &frame) {
            return None;
        }
        let mut rows = WindowLineRows::unwrapped(line.chars().count());
        rows.motion_origin = origin_column;
        let marker = if frame_shows_special_glyphs(i, &frame.borrow().params, false) {
            terminal_marker(i, window, buffer_id, TerminalMarkerKind::Truncation)
                .columns().min(width.saturating_sub(1))
        } else {
            0
        };
        rows.terminal_right_edge = Some((width - marker).saturating_add(hscroll));
        return Some(rows);
    }
    let width = if wrap_lines {
        width - window_continuation_columns(i, window, buffer_id).min(width.saturating_sub(1))
    } else {
        width
    };
    let tab_width = buffer_tab_width(i, buffer_id);
    let ctl_arrow = buffer_setting(i, "ctl-arrow", buffer_id).truthy();
    let window_value = Value::Window(window.clone());
    let line_prefix = prefix_value_at_pos(i, buffer_id, &window_value, line_pos, "line-prefix");
    let requested_prefix_width = display_prefix_value_width(i, &line_prefix, tab_width, 8).min(width);
    let first_character_width = line.chars().next().map_or(0, |character| {
        let code = character.code();
        let unicode = character.unicode().unwrap_or('\u{fffd}');
        if unicode == '\t' {
            tab_width - requested_prefix_width % tab_width.max(1)
        } else if character.byte8().is_some() {
            4
        } else if ctl_arrow && (code < 0x20 || code == 0x7f) {
            2
        } else {
            display_char_width(unicode)
        }
    });
    let first_prefix_width = if !line.is_empty()
        && requested_prefix_width.saturating_add(first_character_width) > width
        && tab_motion.is_none()
    {
        0
    } else {
        requested_prefix_width
    };
    let wrap_prefix = prefix_value_at_pos(i, buffer_id, &window_value, line_pos, "wrap-prefix");
    let wrap_prefix_width = display_prefix_value_width(i, &wrap_prefix, tab_width, 8)
        .min(width.saturating_sub(if tab_motion.is_some() { 1 } else { first_character_width.min(width) }));
    let prefix_columns = [first_prefix_width, wrap_prefix_width];
    let word_wrap = buffer_setting(i, "word-wrap", buffer_id).truthy();
    let word_wrap_by_category = buffer_setting(i, "word-wrap-by-category", buffer_id).truthy();
    if let Some(column) = origin_column {
        let line_len = line.chars().count();
        let mut rows = WindowLineRows::unwrapped(line_len);
        rows.ranges = wrap_ranges_from_column(
            line, width, i128::from(column), true, wrap_prefix_width,
            tab_width, ctl_arrow, word_wrap, word_wrap_by_category,
        );
        rows.motion_origin = Some(column);
        rows.prefix_columns = prefix_columns;
        rows.word_wrap = word_wrap;
        return Some(rows);
    }
    if let Some(frame) = crate::editor::frame_of_window(i, window)
        && let Some(buffer) = i.buffers.get(buffer_id)
    {
        let metrics = i.frame_font_metrics.get(&frame.borrow().id);
        let native_layout = crate::editor::ns_frame::has_native_layout(&frame);
        if tab_motion.is_some() && (!native_layout || !wrap_lines) {
            return None;
        }
        let bidi = native_layout && (
            contains_right_to_left(line) || motion_paragraph_is_rtl(i, &buffer.borrow(), line_pos)
        );
        let shape = native_layout
            && automatic_arabic_shaping(i, buffer_id)
            && line.chars().filter_map(|character| character.unicode()).any(is_arabic_shaping_character);
        let native_composition = native_layout && i.q_soft("composition").is_some_and(|prop| {
            let line_end = line_pos + line.chars().count();
            buffer.borrow().text.props.borrow().iter().any(|range| {
                range.prop == prop && range.start >= line_pos && range.end <= line_end
            })
        });
        let motion_compositions = (native_layout
            && !native_composition
            && (motion_point.is_some() || native_motion.is_some()))
            .then(|| automatic_composition::cached(i, window.borrow().id, buffer_id))
            .flatten();
        let native_words = native_layout && wrap_lines && word_wrap && !bidi && !shape && !native_composition;
        let native_prefixes = native_layout && wrap_lines && !bidi && !shape && !native_composition
            && native_motion.is_none();
        if metrics.is_some() || bidi || shape || native_composition || native_motion.is_some() || tab_motion.is_some()
            || motion_compositions.is_some() || native_words || native_prefixes
        {
            let mut face_ctx = FaceCtx::new(i, Some(&frame));
            let default_style = face_ctx.builtin(i, "default", 0).finish();
            face_ctx.default_style = Some(default_style);
            let faces = window_faces(i, &mut face_ctx, &buffer, &window_value, None);
            let mut clusters = if shape {
                let reverse = buffer_setting(i, "bidi-display-reordering", buffer_id).truthy()
                    && buffer_setting(i, "enable-multibyte-characters", buffer_id).truthy()
                    && !motion_paragraph_is_rtl(i, &buffer.borrow(), line_pos);
                arabic_line_clusters(i, &frame, line, line_pos, &mut face_ctx, &faces, &mut HashMap::new(), reverse)
            } else {
                Vec::new()
            };
            let line_len = line.chars().count();
            let mut automatic_motion = Vec::new();
            if let Some(compositions) = motion_compositions {
                let characters = line.chars().collect::<Vec<_>>();
                let shape_hebrew = buffer_setting(i, "auto-composition-mode", buffer_id).truthy();
                for (&start, cluster) in compositions.range(line_pos..line_pos + line_len) {
                    if cluster.shaped.is_none() { continue; }
                    let characters_range = start - line_pos..cluster.source.end - line_pos;
                    let Some(source) = characters.get(characters_range.clone()) else { continue };
                    if !usable_automatic_composition(i, &faces, source, cluster.source.clone(), shape, shape_hebrew) {
                        continue;
                    }
                    let direction = source.iter().filter_map(|character| character.unicode()).find_map(|character| {
                        match bidi_class(character) {
                            BidiClass::L => Some(GridBidiDirection::LeftToRight),
                            BidiClass::R | BidiClass::AL => Some(GridBidiDirection::RightToLeft),
                            _ => None,
                        }
                    });
                    automatic_motion.push((characters_range.clone(), direction));
                    replace_shaped_cluster(&mut clusters, ShapedCluster {
                        characters: characters_range,
                        advance: cluster.width,
                        vertical: LineExtents { ascent: cluster.ascent, descent: cluster.descent },
                    });
                }
                clusters.sort_by_key(|cluster| cluster.characters.start);
            }
            let automatic_shaped = !automatic_motion.is_empty();
            let mut shaped_widths = shaped_character_widths(&clusters, line_len);
            let mut motion_widths = None;
            if native_composition {
                let compositions = static_composition::for_range(
                    i, &frame, &mut face_ctx, &faces, &mut NativeCompositionFonts::default(),
                    line_pos..line_pos + line_len,
                );
                let inside = motion_point.and_then(|point| {
                    compositions.iter().find_map(|(&start, composition)| {
                        let end = start + composition.length;
                        (start < point && point < end && buffer.borrow().text.line_end(start) >= end)
                            .then_some(start - line_pos..end - line_pos)
                    })
                });
                let original = inside.as_ref().map(|span| {
                    shaped_widths.get(span.clone()).map_or_else(|| vec![None; span.len()], <[_]>::to_vec)
                });
                static_composition::override_advances(&compositions, &mut shaped_widths, line_pos, line_len);
                if let Some((span, original)) = inside.zip(original) {
                    let mut uncomposed = shaped_widths.clone();
                    uncomposed[span.clone()].copy_from_slice(&original);
                    motion_widths = Some((span, uncomposed));
                }
            }
            if tab_motion.is_some() && word_wrap && !shaped_widths.is_empty() {
                return None;
            }
            let cell_width = crate::editor::frame_char_width(i, &frame).max(1);
            let reorder = buffer_setting(i, "bidi-display-reordering", buffer_id).truthy();
            let hinted_native_tabs = native_layout && native_motion.is_some() && wrap_lines
                && (word_wrap && shaped_widths.is_empty() || !word_wrap && bidi && reorder)
                && line.chars().any(|character| character == '\t');
            let mut visual_direction = if allow_visual_wrap && native_layout
                && reorder
                && (bidi || !clusters.is_empty())
                && !matches!(buffer_setting(i, "selective-display", buffer_id), Value::Int(n) if n > 0)
            {
                match buffer_setting(i, "bidi-paragraph-direction", buffer_id) {
                    Value::Sym(symbol) if i.symbol_name(symbol) == "left-to-right" => Some(GridBidiDirection::LeftToRight),
                    Value::Sym(symbol) if i.symbol_name(symbol) == "right-to-left" => Some(GridBidiDirection::RightToLeft),
                    _ if buffer_setting(i, "enable-multibyte-characters", buffer_id).truthy() => {
                        let line = buffer.borrow().text.line_of_pos(line_pos);
                        automatic_bidi_paragraph_directions(i, buffer_id).get(&line).copied()
                    }
                    _ => None,
                }
            } else {
                None
            };
            let mut visual_order = visual_direction.and_then(|direction| {
                plain_bidi_glyph_order(i, line, line_pos, &faces, &clusters, &shaped_widths, direction,
                    tab_motion.is_some() || hinted_native_tabs, automatic_shaped)
            });
            if (native_motion.is_some() || tab_motion.is_some()) && visual_order.is_none()
                && native_layout && (!bidi || !reorder)
                && plain_bidi_line(i, line, line_pos, &faces, Some(&shaped_widths),
                    tab_motion.is_some() || hinted_native_tabs || !word_wrap, automatic_shaped)
            {
                visual_direction = Some(GridBidiDirection::LeftToRight);
                visual_order = Some(glyph_order_with_clusters((0..line_len).collect(), line_len, &clusters));
            }
            if (native_motion.is_some() || tab_motion.is_some()) && visual_order.is_none() {
                return None;
            }
            let measure_tabs = tab_motion.is_some() || hinted_native_tabs;
            let word_boundaries = if word_wrap && measure_tabs
                && let Some(order) = visual_order.as_deref()
            {
                native_word_boundaries(i, line, line_pos, &faces, word_wrap_by_category, true, Some(order))
            } else if native_words && visual_order.is_none() && shaped_widths.is_empty() {
                native_word_boundaries(i, line, line_pos, &faces, word_wrap_by_category, false, None)
            } else {
                Vec::new()
            };
            let prefix_width_changes = if native_prefixes && visual_order.is_none() && shaped_widths.is_empty()
                && plain_bidi_line(i, line, line_pos, &faces, None, false, false)
            {
                native_continuation_prefix_widths(
                    i, &window_value, &buffer, line_pos..line_pos + line_len, tab_width, cell_width,
                    width.saturating_sub(first_character_width.min(width)), None,
                )
            } else {
                Vec::new()
            };
            let measure_native = measure_tabs || !word_boundaries.is_empty() || !prefix_width_changes.is_empty();
            let native_advances = (visual_order.is_some() || measure_native).then(|| {
                native_wrap_advances(i, &frame, line, &shaped_widths, measure_native, measure_tabs, |index| {
                    let style = style_at_pos(i, &mut face_ctx, &faces, line_pos + index);
                    font_at_style(&face_ctx, style)
                })
            });
            let pixel_limit = (!shaped_widths.is_empty() || visual_order.is_some()
                || !word_boundaries.is_empty() || !prefix_width_changes.is_empty()).then(|| {
                let (left, right) = crate::editor::native_window_text_edges(i, &frame, window);
                let body = (right - left) as usize;
                let occupied = (body / cell_width).saturating_sub(width).saturating_mul(cell_width);
                body.saturating_sub(occupied).saturating_add(hscroll.saturating_mul(cell_width))
            });
            let tab_spaces = native_advances.as_ref().map_or(&[][..], |advances| advances.tab_spaces.as_slice());
            let hint_origin = native_motion.map(|(source, pixel)| VisualMotionOrigin {
                source, pixel, preceding_pixels: 0, skip_prefix: false,
            });
            let mut measure = |advances: &[Option<usize>], order: Option<&[usize]>, tab_wrap, motion_start| {
                wrap_ranges_with_pixel_metrics(
                    line, width, first_prefix_width, wrap_prefix_width, tab_width, ctl_arrow,
                    wrap_lines && word_wrap, word_wrap_by_category,
                    RowWrapMetrics {
                        fonts: metrics, cell_width, pixel_limit, shaped_widths: advances,
                        visual: order.zip(visual_direction).map(|(order, direction)| VisualWrapMetrics {
                            order, clusters: &clusters, direction, motion_start,
                        }),
                        wrap_visual_rows: wrap_lines,
                        include_clipped_composition: false,
                        word_boundaries: &word_boundaries,
                        prefix_width_changes: &prefix_width_changes,
                        tab_wrap,
                        tab_spaces,
                    },
                    |index| {
                        let style = style_at_pos(i, &mut face_ctx, &faces, line_pos + index);
                        font_at_style(&face_ctx, style)
                    },
                )
            };
            if let Some((point, (span, uncomposed))) = motion_point.zip(motion_widths) {
                let rows = measure(&uncomposed, None, None, hint_origin);
                let point = point - line_pos;
                if rows.logical.iter().any(|row| row.contains(&point) && row.start > span.start) {
                    return Some(WindowLineRows {
                        ranges: rows.logical, visual_rows: rows.visual, cell_width, line_len,
                        motion_compositions: Vec::new(),
                        prefix_width_changes: Vec::new(),
                        motion_origin: None, terminal_right_edge: None,
                        prefix_columns, terminal_bidi: false, native_visual: false, word_wrap: false,
                        tab_motion: None,
                    });
                }
            }
            let advances = native_advances.as_ref()
                .map_or(shaped_widths.as_slice(), |advances| advances.characters.as_slice());
            if let Some((offset, direction)) = tab_motion {
                let painted = measure(advances, visual_order.as_deref(), Some(TabWrap::Paint), None).visual;
                let painted_row_at = |source| painted_tab_row_at(&painted, source, line_len);
                let painted_row = painted_row_at(offset)?;
                let start = if direction > 0 {
                    let row = &painted[painted_row];
                    let pixel = i32::try_from(row.prefix_columns.saturating_mul(cell_width)).unwrap_or(i32::MAX);
                    Some(VisualMotionOrigin {
                        source: row.leading_source(), pixel,
                        preceding_pixels: row.preceding_pixels, skip_prefix: false,
                    })
                } else {
                    None
                };
                let rows = measure(advances, visual_order.as_deref(), Some(TabWrap::Move), start);
                let anchor = match direction {
                    1 => 0,
                    -1 => rows.visual.get(painted_row).and_then(|row| painted_row_at(row.leading_source()))
                        .unwrap_or(painted_row),
                    _ => painted_row,
                };
                let anchor = anchor.min(rows.visual.len());
                let crossed_line = direction <= 0 && painted_row >= rows.visual.len();
                return Some(WindowLineRows {
                    ranges: rows.logical, visual_rows: rows.visual, cell_width, line_len,
                    motion_compositions: Vec::new(), prefix_width_changes,
                    motion_origin: None, terminal_right_edge: None,
                    prefix_columns, terminal_bidi: false, native_visual: true, word_wrap,
                    tab_motion: Some(TabMotionRows {
                        row: anchor, painted_count: painted.len(), crossed_line,
                    }),
                });
            }
            let mut motion_start = hint_origin;
            if hinted_native_tabs && let Some(origin) = motion_start.as_mut() {
                let painted = measure(advances, visual_order.as_deref(), Some(TabWrap::Paint), None).visual;
                if let Some(row) = painted_tab_row_at(&painted, origin.source, line_len).and_then(|row| painted.get(row)) {
                    origin.preceding_pixels = row.preceding_pixels;
                    origin.skip_prefix = !hinted_prefix;
                    if let Some(limit) = pixel_limit
                        && let Some(pixel) = row.pixel_for_source(origin.source)
                        && let Some(glyph) = row.glyph_at_pixel(pixel)
                    {
                        let x = row.prefix_columns.saturating_mul(cell_width).saturating_add(pixel);
                        let edge = x.saturating_add(row.glyph_advances[glyph]);
                        let left = visual_direction == Some(GridBidiDirection::RightToLeft);
                        let fringe = window.borrow().fringes.and_then(|(a, b, _, _)| if left { a } else { b })
                            .unwrap_or_else(|| frame_fringe_pixels(i, &frame.borrow().params,
                                if left { "left-fringe" } else { "right-fringe" }));
                        // Reseating at the fringe carries this row's width
                        // up to the current glyph into the scan.
                        if x != 0 && (edge > limit || edge == limit && fringe != 0) {
                            origin.preceding_pixels = origin.preceding_pixels.saturating_add(x);
                        }
                    }
                    if hinted_prefix {
                        let prefix = i32::try_from(row.prefix_columns.saturating_mul(cell_width)).unwrap_or(i32::MAX);
                        origin.pixel = prefix;
                    }
                }
            }
            let rows = measure(advances, visual_order.as_deref(), hinted_native_tabs.then_some(TabWrap::Move), motion_start);
            if native_motion.is_some() && rows.visual.is_empty() {
                return None;
            }
            if rows.variable_width || !rows.visual.is_empty() || !word_boundaries.is_empty()
                || !prefix_width_changes.is_empty()
            {
                let native_visual = !rows.visual.is_empty();
                let paragraph = visual_direction.unwrap_or(GridBidiDirection::LeftToRight);
                let motion_compositions = automatic_motion.into_iter().map(|(source, direction)| {
                    let direction = direction.unwrap_or(paragraph);
                    let leading_position = if direction == paragraph { source.start } else { source.end - 1 };
                    MotionComposition {
                        source,
                        leading_position,
                        interior_uses_following_position: paragraph == GridBidiDirection::LeftToRight
                            && direction == paragraph,
                    }
                }).collect();
                return Some(WindowLineRows {
                    ranges: rows.logical, visual_rows: rows.visual, cell_width, line_len,
                    motion_compositions,
                    prefix_width_changes,
                    motion_origin: motion_start.map(|origin| origin.pixel), terminal_right_edge: None,
                    prefix_columns, terminal_bidi: false, native_visual,
                    word_wrap: wrap_lines && native_visual && word_wrap,
                    tab_motion: None,
                });
            }
        }
    }
    if native_motion.is_some() || tab_motion.is_some() {
        return None;
    }
    Some(WindowLineRows {
        ranges: wrap_ranges_with_prefix(
            line, width, first_prefix_width, wrap_prefix_width, tab_width, ctl_arrow, word_wrap,
            word_wrap_by_category,
        ),
        visual_rows: Vec::new(), motion_compositions: Vec::new(), prefix_width_changes: Vec::new(),
        cell_width: 0, line_len: line.chars().count(),
        motion_origin: None, terminal_right_edge: None,
        prefix_columns, terminal_bidi: false, native_visual: false, word_wrap,
        tab_motion: None,
    })
}

fn selective_display_hides_line(mode: &Value, text: &EmacsText, tab_width: usize) -> bool {
    let Value::Int(threshold) = mode else {
        return false;
    };
    if *threshold <= 0 {
        return false;
    }
    let tab_width = tab_width.max(1);
    let mut indentation = 0usize;
    for character in text.chars() {
        match character.unicode().unwrap_or('\u{fffd}') {
            ' ' => indentation = indentation.saturating_add(1),
            '\t' => indentation = indentation.saturating_add(tab_width - indentation % tab_width),
            _ => break,
        }
    }
    indentation >= usize::try_from(*threshold).unwrap_or(usize::MAX)
}

fn selective_display_next_line_is_hidden(
    i: &Interp,
    buffer_id: usize,
    next_line_number: usize,
    mode: &Value,
    tab_width: usize,
) -> bool {
    if !matches!(mode, Value::Int(threshold) if *threshold > 0) {
        return false;
    }
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return false;
    };
    let buffer = buffer.borrow();
    let line_start = buffer.text.line_start(next_line_number);
    if line_start >= buffer.zv {
        return false;
    }
    let line_end = buffer.text.line_end(line_start).min(buffer.zv);
    selective_display_hides_line(
        mode,
        &buffer.text.substring(line_start, line_end),
        tab_width,
    )
}

pub(crate) fn buffer_tab_width(i: &Interp, buffer: usize) -> usize {
    let id = i.q_soft("tab-width").unwrap_or(u32::MAX);
    i.buffer_local_toplevel_value(id, buffer)
        .or_else(|| i.default_toplevel_value(id))
        .and_then(|value| match value {
            Value::Int(width) if width > 0 => usize::try_from(width).ok(),
            _ => None,
        })
        .filter(|width| (1..=1000).contains(width))
        .unwrap_or(8)
}

pub(crate) fn buffer_setting(i: &Interp, name: &str, buffer: usize) -> Value {
    let Some(id) = i.q_soft(name) else {
        return Value::Nil;
    };
    i.buffer_local_toplevel_value(id, buffer)
        .or_else(|| i.default_toplevel_value(id))
        .unwrap_or(Value::Nil)
}

fn active_buffer_setting(i: &Interp, name: &str, buffer: usize) -> Value {
    i.q_soft(name)
        .map_or(Value::Nil, |symbol| i.symbol_value_in_buffer(symbol, buffer))
}

fn automatic_bidi_paragraph_directions(
    i: &Interp,
    buffer_id: usize,
) -> HashMap<usize, GridBidiDirection> {
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return HashMap::new();
    };
    let (first_line, lines) = {
        let buffer = buffer.borrow();
        let first_line = buffer.text.line_of_pos(buffer.begv);
        let last_line = buffer.text.line_of_pos(buffer.zv);
        let lines = (first_line..=last_line)
            .map(|line| {
                let start = buffer.text.line_start(line).max(buffer.begv);
                let end = buffer.text.line_end(start).min(buffer.zv);
                buffer.text.substring(start, end).to_unicode_lossy()
            })
            .collect::<Vec<_>>();
        (first_line, lines)
    };
    let line_is_blank = |line: &str| line.chars().all(char::is_whitespace);
    let mut directions = HashMap::new();
    let mut index = 0;
    while index < lines.len() {
        if line_is_blank(&lines[index]) {
            index += 1;
            continue;
        }
        let start = index;
        while index < lines.len() && !line_is_blank(&lines[index]) {
            index += 1;
        }
        let paragraph = lines[start..index].join(" ");
        let direction = if BidiInfo::new(&paragraph, None)
            .paragraphs
            .first()
            .is_some_and(|paragraph| paragraph.level.is_rtl())
        {
            GridBidiDirection::RightToLeft
        } else {
            GridBidiDirection::LeftToRight
        };
        for line in start..index {
            directions.insert(first_line + line, direction);
        }
    }

    directions
}

pub fn character_uses_rtl_metrics(character: char) -> bool {
    !character.is_ascii()
        && (matches!(bidi_class(character), BidiClass::R | BidiClass::AL | BidiClass::AN)
            || native_combining_mark(character))
}

fn contains_right_to_left(line: &EmacsText) -> bool {
    line.chars().filter_map(|character| character.unicode())
        .any(|character| matches!(bidi_class(character), BidiClass::R | BidiClass::AL | BidiClass::AN))
}

fn bidi_visual_order(text: &str, direction: GridBidiDirection) -> Vec<usize> {
    BidiInfo::reorder_visual(&bidi_visual_levels(text, direction))
}

fn bidi_visual_levels(text: &str, direction: GridBidiDirection) -> Vec<Level> {
    let level = if direction == GridBidiDirection::RightToLeft { Level::rtl() } else { Level::ltr() };
    let mut line = text.to_owned();
    line.push('\n');
    let bidi = BidiInfo::new(&line, Some(level));
    let Some(paragraph) = bidi.paragraphs.first() else {
        return Vec::new();
    };
    bidi.reordered_levels_per_char(paragraph, paragraph.range.clone())
}

#[derive(Default)]
pub(crate) struct LineNumberDisplay {
    pub(crate) digits: usize,
    pub(crate) offset: i128,
    pub(crate) gutter: usize,
}

impl LineNumberDisplay {
    fn gutter_for_absolute_line(&self, line: usize, body_width: usize) -> usize {
        let label = (line as i128).saturating_add(self.offset).unsigned_abs();
        self.digits.saturating_add(2).max(label.to_string().len() + 1)
            .min(body_width.saturating_sub(1))
    }
}

pub(crate) fn line_number_display_settings(
    i: &Interp,
    buffer: usize,
    body_width: usize,
) -> LineNumberDisplay {
    if !buffer_setting(i, "display-line-numbers", buffer).truthy() {
        return LineNumberDisplay::default();
    }
    let line_number_offset = match buffer_setting(i, "display-line-numbers-offset", buffer) {
        Value::Int(offset) => offset,
        _ => 0,
    };
    let widen = buffer_setting(i, "display-line-numbers-widen", buffer).truthy()
        || line_number_offset != 0;
    let (default_width, offset_width) = i
        .buffers
        .get(buffer)
        .map(|buffer| {
            let buffer = buffer.borrow();
            let accessible_first_line = buffer.text.line_of_pos(buffer.begv);
            let first_line = if widen {
                0
            } else {
                accessible_first_line
            };
            let last_line = buffer.text.line_of_pos(buffer.zv.min(buffer.text_len()));
            let line_count = last_line.saturating_sub(first_line).saturating_add(1);
            let offset_width = if line_number_offset == 0 {
                0
            } else {
                let first = accessible_first_line.saturating_sub(first_line).saturating_add(1);
                let magnitude = |line: usize| {
                    (line as i128).saturating_add(line_number_offset).unsigned_abs()
                };
                magnitude(first).max(magnitude(line_count)).to_string().len()
            };
            (line_count.to_string().len(), offset_width)
        })
        .unwrap_or((1, 0));
    let digits = match buffer_setting(i, "display-line-numbers-width", buffer) {
        Value::Int(width) if width > 0 => usize::try_from(width).unwrap_or(default_width),
        _ => default_width,
    };
    LineNumberDisplay {
        digits,
        offset: line_number_offset,
        // An offset can consume the leading padding cell. The trailing
        // cell still separates the number from the buffer text.
        gutter: digits.saturating_add(2).max(offset_width.saturating_add(1))
            .min(body_width.saturating_sub(1)),
    }
}

fn window_display_text_columns(i: &Interp, window: &crate::editor::WindowRef, buffer: usize) -> usize {
    let body_width = crate::editor::win_body_width(i, window).max(1);
    body_width - line_number_display_settings(i, buffer, body_width).gutter
}

pub(crate) fn line_number_gutter_at_position(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer: usize,
    position: usize,
) -> usize {
    let body_width = crate::editor::win_body_width(i, window).max(1);
    let numbering = line_number_display_settings(i, buffer, body_width);
    if !variable_terminal_number_gutter(i, window, buffer, &numbering) {
        return numbering.gutter;
    }
    i.buffers.get(buffer).map_or(numbering.gutter, |buffer| {
        let line = buffer.borrow().text.line_of_pos(position) + 1;
        numbering.gutter_for_absolute_line(line, body_width)
    })
}

fn variable_terminal_number_gutter(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer: usize,
    numbering: &LineNumberDisplay,
) -> bool {
    numbering.offset != 0
        && !matches!(buffer_setting(i, "display-line-numbers", buffer),
            Value::Sym(symbol) if matches!(i.symbol_name(symbol).as_str(), "relative" | "visual"))
        && crate::editor::frame_of_window(i, window)
            .is_some_and(|frame| !crate::editor::frame_is_graphical(i, &frame))
}

fn line_display_width(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer: usize,
    position: usize,
    width: usize,
) -> usize {
    if !matches!(buffer_setting(i, "display-line-numbers-offset", buffer), Value::Int(offset) if offset != 0) {
        return width;
    }
    let body_width = crate::editor::win_body_width(i, window).max(1);
    let numbering = line_number_display_settings(i, buffer, body_width);
    if !variable_terminal_number_gutter(i, window, buffer, &numbering) {
        return width;
    }
    let gutter = line_number_gutter_at_position(i, window, buffer, position);
    width.saturating_add(numbering.gutter.saturating_sub(gutter))
}

fn wrap_ranges_for_window(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    line: &EmacsText,
    line_pos: usize,
    width: usize,
    tab_width: usize,
    ctl_arrow: bool,
) -> Vec<Range<usize>> {
    visual_line_ranges_for_window_at_width(i, buffer_id, window, line, line_pos, width)
        .unwrap_or_else(|| {
            wrap_ranges(line, line_display_width(i, window, buffer_id, line_pos, width),
                        tab_width, ctl_arrow)
        })
}

pub(crate) fn vertical_scrollbar_metrics(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    text: &crate::buffer::SharedText,
    begv: usize,
    zv: usize,
    start: usize,
    text_width: usize,
) -> (usize, usize) {
    let first_line = text.line_of_pos(begv);
    let last_line = text.line_of_pos(zv);
    let physical_rows = last_line.saturating_sub(first_line).saturating_add(1).max(1);
    let start = start.clamp(begv, zv);
    let start_line = text.line_of_pos(start);
    if text_width == 0 {
        return (physical_rows, start_line.saturating_sub(first_line));
    }

    let mut total_rows = 0usize;
    let mut top_row = None;
    for line_number in first_line..=last_line {
        let line_start = text.line_start(line_number).max(begv);
        if line_start > zv {
            break;
        }
        let line_end = text.line_end(line_start).min(zv);
        let line = text.substring(line_start, line_end);
        let Some(ranges) = visual_line_ranges_for_window_at_width(
            i,
            buffer_id,
            window,
            &line,
            line_start,
            text_width,
        ) else {
            return (physical_rows, start_line.saturating_sub(first_line));
        };
        let line_rows = ranges.len().max(1);
        if line_number == start_line {
            let line_len = line.chars().count();
            let start_offset = start.saturating_sub(line_start).min(line_len);
            let row_in_line = ranges
                .iter()
                .position(|range| {
                    start_offset >= range.start
                        && (start_offset < range.end
                            || (start_offset == range.end && range.end == line_len))
                })
                .or_else(|| ranges.iter().rposition(|range| range.start <= start_offset))
                .unwrap_or(0);
            top_row = Some(total_rows.saturating_add(row_in_line));
        }
        total_rows = total_rows.saturating_add(line_rows);
    }

    let total_rows = total_rows.max(1);
    let top_row = top_row
        .unwrap_or_else(|| start_line.saturating_sub(first_line))
        .min(total_rows.saturating_sub(1));
    (total_rows, top_row)
}

pub(crate) fn position_at_vertical_scrollbar_row(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    text: &crate::buffer::SharedText,
    begv: usize,
    zv: usize,
    row: usize,
    text_width: usize,
) -> usize {
    let first_line = text.line_of_pos(begv);
    let last_line = text.line_of_pos(zv);
    if text_width == 0 {
        let line = first_line.saturating_add(row.min(last_line.saturating_sub(first_line)));
        return text.line_start(line).max(begv).min(zv);
    }

    let mut remaining = row;
    for line_number in first_line..=last_line {
        let line_start = text.line_start(line_number).max(begv);
        if line_start > zv {
            break;
        }
        let line_end = text.line_end(line_start).min(zv);
        let line = text.substring(line_start, line_end);
        let Some(ranges) = visual_line_ranges_for_window_at_width(
            i,
            buffer_id,
            window,
            &line,
            line_start,
            text_width,
        ) else {
            let line = first_line.saturating_add(row.min(last_line.saturating_sub(first_line)));
            return text.line_start(line).max(begv).min(zv);
        };
        let line_rows = ranges.len().max(1);
        if remaining < line_rows {
            return line_start
                .saturating_add(ranges.get(remaining).map_or(0, |range| range.start))
                .clamp(begv, zv);
        }
        remaining = remaining.saturating_sub(line_rows);
    }
    zv
}

fn display_row_index_from_window(
    i: &Interp,
    window: &crate::editor::WindowRef,
    text: &crate::buffer::SharedText,
    begv: usize,
    zv: usize,
    from: usize,
    to: usize,
    wrap_lines: bool,
    width: usize,
    tab_width: usize,
    ctl_arrow: bool,
    max_rows: usize,
) -> Option<usize> {
    if to < from {
        return None;
    }
    let buffer_id = window.borrow().buffer;
    let from_line = text.line_of_pos(from);
    let to_line = text.line_of_pos(to);
    if width == 0 {
        return Some(to_line.saturating_sub(from_line).min(max_rows));
    }

    let mut row = 0usize;
    for line_number in from_line..=to_line {
        let line_start = text.line_start(line_number).max(begv);
        if line_start > zv {
            break;
        }
        let line_end = text.line_end(line_start).min(zv);
        let visible_start = line_start.max(from);
        if hidden_text_end(i, window, buffer_id, visible_start)
            .is_some_and(|end| end > line_end)
        {
            continue;
        }
        if !wrap_lines {
            if line_number == to_line {
                return Some(row);
            }
            row += 1;
            if row >= max_rows {
                return Some(max_rows);
            }
            continue;
        }
        let line = text.substring(line_start, line_end);
        let line_len = line.chars().count();
        let from_offset = if line_number == from_line {
            from.saturating_sub(line_start)
        } else {
            0
        };
        let to_offset = to.saturating_sub(line_start);
        for range in wrap_ranges_for_window(
            i,
            buffer_id,
            window,
            &line,
            line_start,
            width,
            tab_width,
            ctl_arrow,
        ) {
            if line_number == from_line && range.end <= from_offset && range.end < line_len {
                continue;
            }
            if line_number == to_line
                && to_offset >= range.start
                && (to_offset < range.end || (to_offset == range.end && range.end == line_len))
            {
                return Some(row);
            }
            row = row.saturating_add(1);
            if row >= max_rows {
                return Some(max_rows);
            }
        }
    }
    Some(row.saturating_sub(1))
}

pub(crate) fn window_text_rows(i: &Interp, window: &crate::editor::Window) -> usize {
    window_text_rows_using(i, window, super::mode_line::window_line_format)
}

pub(crate) fn window_text_rows_for_lisp(i: &Interp, window: &crate::editor::Window) -> usize {
    window_text_rows_using(i, window, super::mode_line::window_line_format_for_lisp)
}

fn window_text_rows_using(
    i: &Interp,
    window: &crate::editor::Window,
    format: fn(&Interp, &crate::editor::Window, &str) -> Value,
) -> usize {
    let decorations = ["mode-line-format", "header-line-format", "tab-line-format"]
        .into_iter()
        .filter(|name| format(i, window, name).truthy())
        .count();
    window.height.saturating_sub(decorations).max(1)
}

enum DisplayTextPosition {
    NotApplicable,
    Position(Option<(usize, usize)>),
}

fn position_display_text_cell(
    i: &Interp,
    window: &crate::editor::WindowRef,
    position: usize,
) -> DisplayTextPosition {
    let (buffer_id, start, hscroll) = {
        let window = window.borrow();
        (window.buffer, window.start(), window.hscroll)
    };
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return DisplayTextPosition::NotApplicable;
    };
    let (begv, zv) = {
        let buffer = buffer.borrow();
        (buffer.begv, buffer.zv)
    };
    if position <= start.max(begv) || position > zv {
        return DisplayTextPosition::NotApplicable;
    }
    if !window_has_visible_display_property(i, window) {
        return DisplayTextPosition::NotApplicable;
    }

    let width = window_display_text_columns(i, window, buffer_id);
    let tab_width = buffer_tab_width(i, buffer_id);
    let ctl_arrow = buffer_setting(i, "ctl-arrow", buffer_id).truthy();
    let wrap_lines = !window_truncates_lines(i, window, buffer_id);
    let text_rows = window_text_rows(i, &window.borrow());

    let frame = crate::editor::frame_of_window(i, window);
    let cell_width = frame
        .as_ref()
        .map_or(8, |frame| crate::editor::frame_char_width(i, frame).max(1));
    let graphical = frame
        .as_ref()
        .is_some_and(|frame| crate::editor::frame_is_graphical(i, frame));
    let mut face_ctx = FaceCtx::new(i, frame.as_ref());
    let default_style = face_ctx.builtin(i, "default", 0).finish();
    face_ctx.default_style = Some(default_style);
    let window_value = Value::Window(window.clone());
    let faces = window_faces(i, &mut face_ctx, &buffer, &window_value, None);
    let has_prior_text_replacement = faces.display_props.iter().any(|(from, to, replacement, _)| {
        *from < position
            && *to > start.max(begv)
            && replacement.as_ref().is_some_and(DisplayReplacement::is_text)
    });
    if !has_prior_text_replacement {
        return DisplayTextPosition::NotApplicable;
    }
    if visibility_at_pos(i, &faces, position) == Visibility::Hidden {
        return DisplayTextPosition::Position(None);
    }

    let row_start = start.max(begv);
    let mut row = 0usize;
    let first_line = buffer.borrow().text.line_of_pos(row_start);
    let target_line = buffer.borrow().text.line_of_pos(position);
    let nobreak_char_display = buffer_setting(i, "nobreak-char-display", buffer_id);
    for line_number in first_line..=target_line {
        let (line_start, line) = {
            let buffer = buffer.borrow();
            let line_start = buffer.text.line_start(line_number).max(begv);
            let line_end = buffer.text.line_end(line_start).min(zv);
            (line_start, buffer.text.substring(line_start, line_end))
        };
        if line_start > zv {
            break;
        }
        let line_len = line.chars().count();
        let start_offset = if line_number == first_line {
            row_start.saturating_sub(line_start).min(line_len)
        } else {
            0
        };
        let target_offset = position.saturating_sub(line_start).min(line_len);
        let ranges = if wrap_lines {
            wrap_ranges_for_window(
                i, buffer_id, window, &line, line_start, width, tab_width, ctl_arrow,
            )
        } else {
            vec![0..line_len]
        };

        let line_prefix =
            prefix_value_at_pos(i, buffer_id, &window_value, line_start, "line-prefix");
        let requested_prefix_width =
            display_prefix_value_width(i, &line_prefix, tab_width, cell_width).min(width);
        let first_character_width = line.chars().next().map_or(0, |character| {
            let code = character.code();
            let unicode = character.unicode().unwrap_or('\u{fffd}');
            if unicode == '\t' {
                tab_width.max(1) - requested_prefix_width % tab_width.max(1)
            } else if character.byte8().is_some() {
                4
            } else if ctl_arrow && (code < 0x20 || code == 0x7f) {
                2
            } else {
                display_char_width(unicode)
            }
        });
        let first_prefix_width = if wrap_lines
            && line_len > 0
            && requested_prefix_width.saturating_add(first_character_width) > width
        {
            0
        } else {
            requested_prefix_width
        };
        let wrap_prefix_width = if wrap_lines {
            let wrap_prefix =
                prefix_value_at_pos(i, buffer_id, &window_value, line_start, "wrap-prefix");
            display_prefix_value_width(i, &wrap_prefix, tab_width, cell_width)
                .min(width.saturating_sub(first_character_width.min(width)))
        } else {
            0
        };

        for mut range in ranges {
            if line_number == first_line
                && (range.end < start_offset || (range.end == start_offset && range.end < line_len))
            {
                continue;
            }
            range.start = range.start.max(start_offset);
            let plans = display_row_plans(
                i,
                Some(&faces),
                &line,
                buffer_id,
                line_start,
                range,
                line_len,
                text_rows.saturating_sub(row),
                width,
                first_prefix_width,
                wrap_prefix_width,
                tab_width,
                cell_width,
                ctl_arrow,
                wrap_lines,
            );
            for plan in plans {
                if row >= text_rows {
                    return DisplayTextPosition::Position(None);
                }
                let segment_start = plan.range.start.max(start_offset);
                let segment_end = plan.range.end;
                let point_index = (target_offset >= segment_start
                    && !(plan.repeated_start && target_offset == plan.range.start)
                    && (target_offset < segment_end
                        || (target_offset == segment_end
                            && segment_end == line_len
                            && !plan.hard_break)))
                    .then(|| target_offset - segment_start);
                if let Some(point_index) = point_index {
                    let prefix_width = if segment_start > 0 || plan.continued || plan.repeated_start
                    {
                        wrap_prefix_width
                    } else if segment_start == 0 {
                        first_prefix_width
                    } else {
                        0
                    };
                    let segment_chars = line
                        .chars()
                        .skip(segment_start)
                        .take(segment_end.saturating_sub(segment_start))
                        .collect::<Vec<_>>();
                    let segment_pos = line_start + segment_start;
                    let mut column = prefix_width;
                    let mut hidden_run = false;
                    for index in 0..=point_index {
                        let char_position = segment_pos + index;
                        let strings = plan
                            .boundaries
                            .get(&(segment_start + index))
                            .cloned()
                            .unwrap_or_else(|| overlay_strings_at(&faces, char_position));
                        for string in strings {
                            column = string.columns_after(column, tab_width);
                        }
                        if index == point_index {
                            break;
                        }

                        let visibility = visibility_at_pos(i, &faces, char_position);
                        if visibility != Visibility::Visible {
                            if visibility == Visibility::Ellipsis && !hidden_run {
                                column = column.saturating_add(1);
                            }
                            hidden_run = true;
                            continue;
                        }
                        hidden_run = false;

                        let character = segment_chars[index];
                        let replacement = plan
                            .replacements
                            .get(&(segment_start + index))
                            .cloned()
                            .or_else(|| display_replacement_at(&faces, char_position))
                            .or_else(|| {
                                display_table_replacement(i, buffer_id, &faces, character)
                            })
                            .or_else(|| {
                                nobreak_char_replacement(&nobreak_char_display, character)
                            })
                            .or_else(|| {
                                (!(graphical && emoji_zwj_joiner(&segment_chars, index)))
                                    .then(|| {
                                        glyphless_display_replacement(
                                            i,
                                            buffer_id,
                                            character,
                                            graphical,
                                            default_style,
                                        )
                                    })?
                            })
                            .or_else(|| c1_control_replacement(character, default_style))
                            .or_else(|| raw_byte_replacement(i, buffer_id, character))
                            .or_else(|| ctl_arrow_replacement(character, ctl_arrow));
                        if let Some(replacement) = replacement {
                            column = replacement.columns_after(column, tab_width, cell_width);
                        } else {
                            let unicode = character.unicode().unwrap_or('\u{fffd}');
                            let columns = if unicode == '\t' {
                                tab_width.max(1) - column % tab_width.max(1)
                            } else if character.byte8().is_some() {
                                4
                            } else if ctl_arrow
                                && (character.code() < 0x20 || character.code() == 0x7f)
                            {
                                2
                            } else {
                                display_char_width(unicode)
                            };
                            column = column.saturating_add(columns);
                        }
                    }
                    let column = column.saturating_sub(hscroll);
                    if !wrap_lines && (column < hscroll || column >= hscroll.saturating_add(width))
                    {
                        return DisplayTextPosition::Position(None);
                    }
                    return DisplayTextPosition::Position(Some((row, column)));
                }
                row = row.saturating_add(1);
            }
        }
    }
    DisplayTextPosition::Position(None)
}

/// Return the display row and column for a buffer position relative to a
/// window's text area, or None when it is outside the visible rows.
pub(crate) fn position_display_cell(
    i: &Interp,
    window: &crate::editor::WindowRef,
    position: usize,
    include_horizontally_hidden: bool,
) -> Option<(usize, i128)> {
    if let DisplayTextPosition::Position(position) = position_display_text_cell(i, window, position)
        && (!include_horizontally_hidden || position.is_some())
    {
        return position.map(|(row, column)| (row, column as i128));
    }
    let (buffer_id, start, hscroll) = {
        let window = window.borrow();
        (window.buffer, window.start(), window.hscroll)
    };
    let width = window_display_text_columns(i, window, buffer_id);
    let tab_width = buffer_tab_width(i, buffer_id);
    let ctl_arrow = buffer_setting(i, "ctl-arrow", buffer_id).truthy();
    let wrap_lines = !window_truncates_lines(i, window, buffer_id);
    let text_rows = window_text_rows(i, &window.borrow());
    if let Some(buffer) = i.buffers.get(buffer_id) {
        let bb = buffer.borrow();
        if position < bb.begv || position > bb.zv || position < start {
            return None;
        }
        if visibility_at_window_position(i, window, buffer_id, position) == Visibility::Hidden {
            return None;
        }
        let row = display_row_index_from_window(
            i,
            window,
            &bb.text,
            bb.begv,
            bb.zv,
            start.max(bb.begv),
            position,
            wrap_lines,
            width,
            tab_width,
            ctl_arrow,
            text_rows,
        )?;
        if row >= text_rows {
            return None;
        }
        let line_start = bb
            .text
            .line_start(bb.text.line_of_pos(position))
            .max(bb.begv);
        let line_end = bb.text.line_end(line_start).min(bb.zv);
        let line = bb.text.substring(line_start, line_end);
        let line_chars = line.chars().collect::<Vec<_>>();
        let offset = position.saturating_sub(line_start).min(line_chars.len());
        let ranges = if wrap_lines {
            wrap_ranges_for_window(
                i, buffer_id, window, &line, line_start, width, tab_width, ctl_arrow,
            )
        } else {
            vec![0..line_chars.len()]
        };
        let range = ranges
            .iter()
            .find(|range| {
                offset >= range.start
                    && (offset < range.end
                        || (offset == range.end && range.end == line_chars.len()))
            })
            .or_else(|| ranges.iter().rev().find(|range| range.start <= offset))?;
        let mut column = 0usize;
        for character in line_chars.iter().take(offset).skip(range.start) {
            let code = character.code();
            let byte8 = character.byte8().is_some();
            let character = character.unicode().unwrap_or('\u{fffd}');
            let width = if character == '\t' {
                tab_width.max(1) - column % tab_width.max(1)
            } else if byte8 {
                4
            } else if ctl_arrow && (code < 0x20 || code == 0x7f) {
                2
            } else {
                display_char_width(character)
            };
            column = column.saturating_add(width);
        }
        if !include_horizontally_hidden
            && !wrap_lines
            && (column < hscroll || column >= hscroll.saturating_add(width))
        {
            return None;
        }
        let visible_column = column as i128 - hscroll as i128;
        Some((
            row,
            if include_horizontally_hidden {
                visible_column
            } else {
                visible_column.max(0)
            },
        ))
    } else {
        None
    }
}

/// Return the buffer position at a display cell relative to a window's
/// text area. Coordinates are zero-based and account for wrapping, tabs,
/// wide characters, and horizontal scrolling. With no column, return the
/// logical start of the display row, including any horizontally hidden text.
pub(crate) fn position_at_display_cell(
    i: &Interp,
    window: &crate::editor::WindowRef,
    row: usize,
    column: Option<usize>,
    clip_to_text_area: bool,
) -> Option<usize> {
    let (buffer_id, start, hscroll) = {
        let window = window.borrow();
        (window.buffer, window.start(), window.hscroll)
    };
    let width = window_display_text_columns(i, window, buffer_id);
    let tab_width = buffer_tab_width(i, buffer_id);
    let ctl_arrow = buffer_setting(i, "ctl-arrow", buffer_id).truthy();
    let wrap_lines = !window_truncates_lines(i, window, buffer_id);
    let text_rows = window_text_rows(i, &window.borrow());
    if clip_to_text_area && row >= text_rows {
        return None;
    }
    let buffer = i.buffers.get(buffer_id)?;
    let bb = buffer.borrow();
    let start = start.max(bb.begv).min(bb.zv);
    let first_line = bb.text.line_of_pos(start);
    let last_line = bb.text.line_of_pos(bb.zv);
    let target_column = column.map(|column| column.saturating_add(hscroll));
    let mut display_row = 0usize;
    for line_number in first_line..=last_line {
        let line_start = bb.text.line_start(line_number).max(bb.begv);
        if line_start > bb.zv {
            break;
        }
        let line_end = bb.text.line_end(line_start).min(bb.zv);
        let visible_start = if line_number == first_line { start } else { line_start };
        if line_end < bb.zv
            && hidden_text_end(i, window, buffer_id, visible_start)
                .is_some_and(|end| end > line_end)
        {
            continue;
        }
        let line = bb.text.substring(line_start, line_end);
        let characters = line.chars().collect::<Vec<_>>();
        let line_len = characters.len();
        let from_offset = if line_number == first_line {
            start.saturating_sub(line_start)
        } else {
            0
        };
        let ranges = if wrap_lines {
            wrap_ranges_for_window(i, buffer_id, window, &line, line_start, width, tab_width, ctl_arrow)
        } else {
            vec![0..line_len]
        };
        for range in ranges {
            if line_number == first_line && range.end <= from_offset && range.end < line_len {
                continue;
            }
            if display_row == row {
                let Some(target_column) = target_column else {
                    return Some(line_start.saturating_add(range.start.max(from_offset)));
                };
                let mut display_column = 0usize;
                for (index, character) in characters
                    .iter()
                    .enumerate()
                    .take(range.end)
                    .skip(range.start)
                {
                    let code = character.code();
                    let byte8 = character.byte8().is_some();
                    let character = character.unicode().unwrap_or('\u{fffd}');
                    let width = if character == '\t' {
                        tab_width.max(1) - display_column % tab_width.max(1)
                    } else if byte8 {
                        4
                    } else if ctl_arrow && (code < 0x20 || code == 0x7f) {
                        2
                    } else {
                        display_char_width(character)
                    };
                    if target_column < display_column.saturating_add(width) {
                        return Some(line_start.saturating_add(index));
                    }
                    display_column = display_column.saturating_add(width);
                }
                return Some(line_start.saturating_add(range.end));
            }
            display_row = display_row.saturating_add(1);
            if display_row > row {
                return None;
            }
        }
    }
    None
}

/// Approximate the text ranges a redisplay pass can request fontification
/// for in WINDOW.
pub(crate) fn visible_fontification_ranges(
    i: &Interp,
    window: &crate::editor::WindowRef,
) -> Vec<std::ops::Range<usize>> {
    let (buffer_id, start, hscroll) = {
        let window = window.borrow();
        (window.buffer, window.start(), window.hscroll)
    };
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return Vec::new();
    };
    let rows = window_text_rows(i, &window.borrow());
    let width = crate::editor::win_body_width(i, window).max(1);
    let wrapped = !window_truncates_lines(i, window, buffer_id);
    let buffer = buffer.borrow();
    let zv = buffer.zv;
    let start = start.clamp(buffer.begv, zv);
    if wrapped {
        // Character counts alone miss visible text after zero-width
        // characters. Stop at the first visual row below the window.
        let end = position_at_display_cell(i, window, rows, Some(0), false).unwrap_or(zv);
        return vec![start..end.clamp(start, zv)];
    }
    let columns = hscroll.saturating_add(width).saturating_add(1);
    let mut ranges = Vec::new();
    let mut line = buffer.text.line_of_pos(start);
    let mut line_start = start;
    while ranges.len() < rows && line_start < zv {
        let next_line = buffer.text.line_start(line + 1).min(zv);
        if let Some(end) = hidden_text_end(i, window, buffer_id, line_start)
            && end >= next_line
        {
            line = (line + 1).max(buffer.text.line_of_pos(end));
            line_start = buffer.text.line_start(line).min(zv);
            continue;
        }
        ranges.push(line_start..line_start.saturating_add(columns).min(next_line));
        line += 1;
        line_start = next_line;
    }
    ranges
}

fn display_row_distance_from_start(
    i: &Interp,
    window: &crate::editor::WindowRef,
    text: &crate::buffer::SharedText,
    begv: usize,
    zv: usize,
    start: usize,
    point: usize,
    wrap_lines: bool,
    width: usize,
    tab_width: usize,
    ctl_arrow: bool,
    max_rows: usize,
) -> isize {
    let (from, to, sign) = if point >= start {
        (start, point, 1isize)
    } else {
        (point, start, -1isize)
    };
    let rows = display_row_index_from_window(
        i,
        window,
        text,
        begv,
        zv,
        from,
        to,
        wrap_lines,
        width,
        tab_width,
        ctl_arrow,
        max_rows,
    )
    .unwrap_or(0)
    .min(isize::MAX as usize) as isize;
    rows.saturating_mul(sign)
}

fn display_row_start_before_point(
    i: &Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    text: &crate::buffer::SharedText,
    begv: usize,
    zv: usize,
    point: usize,
    rows_before: usize,
    wrap_lines: bool,
    width: usize,
    tab_width: usize,
    ctl_arrow: bool,
) -> usize {
    if width == 0 {
        let point_line = text.line_of_pos(point);
        return text.line_start(point_line.saturating_sub(rows_before)).max(begv);
    }

    let mut remaining = rows_before;
    for line_number in (text.line_of_pos(begv)..=text.line_of_pos(point)).rev() {
        let line_start = text.line_start(line_number).max(begv);
        let line_end = text.line_end(line_start).min(zv);
        if hidden_text_end(i, window, buffer_id, line_start).is_some_and(|end| end > line_end) {
            continue;
        }
        if !wrap_lines {
            if remaining == 0 {
                return line_start;
            }
            remaining -= 1;
            continue;
        }
        let line = text.substring(line_start, line_end);
        let line_len = line.chars().count();
        let point_offset = point.saturating_sub(line_start);
        let ranges = wrap_ranges_for_window(
            i,
            buffer_id,
            window,
            &line,
            line_start,
            width,
            tab_width,
            ctl_arrow,
        );
        let point_range = ranges
            .iter()
            .position(|range| {
                point_offset >= range.start
                    && (point_offset < range.end
                        || (point_offset == range.end && range.end == line_len))
            })
            .or_else(|| ranges.iter().rposition(|range| range.start <= point_offset))
            .unwrap_or(0);
        for range in ranges[..=point_range].iter().rev() {
            if remaining == 0 {
                return line_start.saturating_add(range.start).max(begv);
            }
            remaining -= 1;
        }
    }
    begv
}

pub(crate) fn effective_scroll_margin(i: &Interp, buffer: usize, text_rows: usize) -> usize {
    let margin = active_buffer_setting(i, "scroll-margin", buffer).int().unwrap_or(0);
    if margin <= 0 || text_rows == 0 {
        return 0;
    }
    let ratio = match active_buffer_setting(i, "maximum-scroll-margin", buffer) {
        Value::Float(ratio) if ratio.is_finite() => (*ratio).clamp(0.0, 0.5),
        _ => 0.25,
    };
    usize::try_from(margin)
        .unwrap_or(usize::MAX)
        .min((text_rows - 1) / 2)
        .min((text_rows as f64 * ratio) as usize)
}

fn automatic_scroll_target_row(
    point_row: isize,
    scrolling_down: bool,
    text_rows: usize,
    margin: usize,
    scroll_conservatively: usize,
    scroll_step: usize,
    aggressive: Option<f64>,
) -> usize {
    if text_rows == 0 {
        return 0;
    }
    let bottom = text_rows.saturating_sub(1).saturating_sub(margin);
    let center = (text_rows / 2).clamp(margin.min(bottom), bottom);
    if scrolling_down {
        if scroll_conservatively > 100 {
            return bottom;
        }
        if scroll_conservatively > 0 {
            let threshold = bottom as isize;
            let margin_extra = if margin > 0 { 1 } else { 0 };
            let amount = point_row
                .saturating_sub(threshold)
                .saturating_add(margin_extra)
                .max(1) as usize;
            return if amount <= scroll_conservatively {
                point_row.saturating_sub(amount.min(isize::MAX as usize) as isize)
                    .clamp(0, bottom as isize) as usize
            } else {
                center
            };
        }
        if scroll_step > 0 {
            let target = point_row.saturating_sub(scroll_step.min(isize::MAX as usize) as isize);
            return if (margin.min(bottom) as isize..=bottom as isize).contains(&target) {
                target as usize
            } else {
                center
            };
        }
        if let Some(fraction) = aggressive {
            let offset = (fraction.clamp(0.0, 1.0) * text_rows as f64) as usize;
            return bottom.saturating_sub(offset).max(margin.min(bottom));
        }
    } else {
        if scroll_conservatively > 100 {
            return margin.min(bottom);
        }
        if scroll_conservatively > 0 {
            let amount = (margin as isize).saturating_sub(point_row).max(1) as usize;
            return if amount <= scroll_conservatively {
                point_row.saturating_add(amount.min(isize::MAX as usize) as isize)
                    .clamp(margin.min(bottom) as isize, bottom as isize)
                    as usize
            } else {
                center
            };
        }
        if scroll_step > 0 {
            let target = point_row.saturating_add(scroll_step.min(isize::MAX as usize) as isize);
            return if (margin.min(bottom) as isize..=bottom as isize).contains(&target) {
                target as usize
            } else {
                center
            };
        }
        if let Some(fraction) = aggressive {
            let offset = (fraction.clamp(0.0, 1.0) * text_rows as f64) as usize;
            return margin.saturating_add(offset).clamp(margin.min(bottom), bottom);
        }
    }
    center
}

/// Horizontal scroll distance: absolute columns, a window-width fraction, or
/// GNU's default recentering behavior.
#[derive(Clone, Copy)]
enum HScrollStep {
    Center,
    Columns(usize),
    Fraction(f64),
}

fn hscroll_step_setting(i: &Interp, buffer: usize) -> HScrollStep {
    match buffer_setting(i, "hscroll-step", buffer) {
        Value::Int(step) if (1..=i32::MAX as i128).contains(&step) => {
            HScrollStep::Columns(step as usize)
        }
        Value::Float(step) if step.is_finite() && *step > 0.0 => {
            HScrollStep::Fraction((*step).clamp(0.0, 1.0))
        }
        _ => HScrollStep::Center,
    }
}

fn automatic_hscroll_position(
    column: usize,
    line_columns: usize,
    point_at_newline: bool,
    hscroll: usize,
    content_width: usize,
    margin: usize,
    step: HScrollStep,
    min_hscroll: usize,
) -> Option<usize> {
    // C's hscroll_window_tree scrolls only when point reaches a margin
    // while text remains in that direction, or when point is off-screen.
    if content_width == 0 {
        return None;
    }
    let before_window = column < hscroll;
    let cursor_x = column.saturating_sub(hscroll);
    let right_boundary = hscroll.saturating_add(content_width);
    let right_margin_start = content_width.saturating_sub(margin);
    let scrolling_right = !before_window
        && (column >= right_boundary
            || (column < line_columns && cursor_x >= right_margin_start));
    let scrolling_left = before_window || (hscroll > 0 && cursor_x <= margin);
    if !scrolling_right && !scrolling_left {
        return None;
    }

    let target_x = match (step, scrolling_right) {
        (HScrollStep::Center, true) if point_at_newline => content_width.saturating_sub(4),
        (HScrollStep::Center, _) => content_width / 2,
        (HScrollStep::Columns(columns), true) => {
            content_width.saturating_sub(columns.saturating_add(margin))
        }
        (HScrollStep::Columns(columns), false) => margin.saturating_add(columns),
        (HScrollStep::Fraction(fraction), true) => {
            ((content_width as f64 * (1.0 - fraction)) as usize).saturating_sub(margin)
        }
        (HScrollStep::Fraction(fraction), false) => {
            ((content_width as f64 * fraction) as usize).saturating_add(margin)
        }
    };
    Some(column.saturating_sub(target_x).max(min_hscroll))
}

fn buffer_fill_column_indicator(
    i: &Interp,
    ctx: &mut FaceCtx,
    faces: Option<&WindowFaces>,
    buffer: usize,
) -> Option<(usize, char, CellStyle)> {
    if !buffer_setting(i, "display-fill-column-indicator", buffer).truthy() {
        return None;
    }
    let Value::Int(character) = buffer_setting(i, "display-fill-column-indicator-character", buffer)
    else {
        return None;
    };
    let character = u32::try_from(character)
        .ok()
        .and_then(EmacsChar::new)
        .and_then(EmacsChar::unicode)?;
    let column = match buffer_setting(i, "display-fill-column-indicator-column", buffer) {
        Value::Sym(symbol) if i.symbol_name(symbol) == "t" => {
            buffer_setting(i, "fill-column", buffer).int()?
        }
        Value::Int(column) => column,
        _ => return None,
    };
    let column = usize::try_from(column).ok()?;
    let style = faces
        .map(|faces| remapped_named_face(i, ctx, faces, "fill-column-indicator", 0).finish())
        .unwrap_or_else(|| ctx.builtin(i, "fill-column-indicator", 0).finish());
    Some((column, character, style))
}

fn truncate_for_partial_width(i: &Interp, buffer_id: usize, width: usize, root_width: usize) -> bool {
    if width >= root_width {
        return false;
    }
    let setting = active_buffer_setting(i, "truncate-partial-width-windows", buffer_id);
    match setting.as_bigint() {
        Some(threshold) => num_bigint::BigInt::from(width) < threshold,
        None => setting.truthy(),
    }
}

fn window_truncates_lines(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer_id: usize,
) -> bool {
    let (width, hscroll) = {
        let window = window.borrow();
        (window.width, window.hscroll)
    };
    if hscroll != 0 || active_buffer_setting(i, "truncate-lines", buffer_id).truthy() {
        return true;
    }
    let root_width = crate::editor::frame_of_window(i, window).map_or(width, |frame| {
        let frame = frame.borrow();
        frame.root.as_ref().map_or(frame.width, |root| root.borrow().width)
    });
    truncate_for_partial_width(i, buffer_id, width, root_width)
}

fn wrap_prefix_changes(
    i: &Interp,
    buffer: &BufferRef,
    window: &Value,
    start: usize,
    end: usize,
) -> Vec<usize> {
    let Some(property) = i.q_soft("wrap-prefix") else { return Vec::new() };
    let buffer = buffer.borrow();
    let mut positions = Vec::new();
    if !buffer_setting(i, "wrap-prefix", buffer.id).is_nil() {
        positions.push(start);
    }
    let mut add_span = |first: usize, last: usize| {
        if first <= end && last > start && first < last {
            positions.push(first.max(start));
            if last <= end {
                positions.push(last);
            }
        }
    };
    for prop in buffer.text.props.borrow().iter().filter(|prop| prop.prop == property) {
        add_span(prop.start, prop.end);
    }
    let property = Value::Sym(property);
    for overlay in &buffer.overlays {
        if overlay.buffer == Some(buffer.id) && overlay.matches_window(i, window)
            && !overlay.property(i, &property).is_nil()
        {
            add_span(overlay.start, overlay.end);
        }
    }
    positions.sort_unstable();
    positions.dedup();
    positions
}

fn native_continuation_prefix_widths(
    i: &Interp,
    window: &Value,
    buffer: &BufferRef,
    line: Range<usize>,
    tab_width: usize,
    cell_width: usize,
    limit: usize,
    positions: Option<&[usize]>,
) -> Vec<(usize, usize)> {
    let buffer_id = buffer.borrow().id;
    let local;
    let positions = if let Some(positions) = positions {
        positions
    } else {
        local = wrap_prefix_changes(i, buffer, window, line.start, line.end);
        &local
    };
    let first = positions.partition_point(|&position| position <= line.start);
    let last = positions.partition_point(|&position| position < line.end).max(first);
    positions[first..last].iter().copied()
        .map(|position| {
            let prefix = prefix_value_at_pos(i, buffer_id, window, position, "wrap-prefix");
            (position - line.start, display_prefix_value_width(i, &prefix, tab_width, cell_width).min(limit))
        })
        .collect()
}

fn continuation_prefix_at(changes: &[(usize, usize)], offset: usize, default: usize) -> usize {
    changes.partition_point(|&(position, _)| position <= offset)
        .checked_sub(1).map_or(default, |index| changes[index].1)
}

fn prefix_value_at_pos(
    i: &Interp,
    buffer_id: usize,
    window: &Value,
    position: usize,
    variable: &str,
) -> Value {
    let property = i.q_soft(variable);
    let (overlay_value, text_value) = if let (Some(property), Some(buffer)) =
        (property, i.buffers.get(buffer_id))
    {
        let buffer = buffer.borrow();
        let overlays: Vec<_> = buffer
            .overlays
            .iter()
            .enumerate()
            .filter(|(_, overlay)| {
                overlay.buffer == Some(buffer_id)
                    && position >= overlay.start
                    && position < overlay.end
                    && overlay.matches_window(i, window)
            })
            .filter_map(|(slot, overlay)| {
                let value = overlay.property(i, &Value::Sym(property));
                (!value.is_nil()).then_some((overlay, slot, value))
            })
            .collect();
        let mut order: Vec<_> = overlays
            .iter()
            .enumerate()
            .map(|(candidate, (overlay, _, _))| (*overlay, candidate))
            .collect();
        crate::buffer::sort_overlays_by_priority(i, &mut order);
        let overlay_value = order
            .last()
            .map(|(_, candidate)| overlays[*candidate].2.clone());
        let text_value = buffer
            .text
            .props
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, prop)| {
                prop.prop == property && position >= prop.start && position < prop.end
            })
            .max_by_key(|(index, _)| *index)
            .map(|(_, prop)| prop.value.clone());
        (overlay_value, text_value)
    } else {
        (None, None)
    };
    overlay_value
        .or(text_value)
        .unwrap_or_else(|| buffer_setting(i, variable, buffer_id))
}

fn line_prefix_text(value: &Value) -> Option<EmacsText> {
    match value {
        Value::Str(string) => Some(string.borrow().chars().collect()),
        _ => None,
    }
}

fn nonempty_display_string(value: &Value) -> bool {
    matches!(value, Value::Str(string) if !string.borrow().is_empty())
}

fn symbol_is(i: &Interp, value: &Value, name: &str) -> bool {
    i.q_soft(name)
        .is_some_and(|id| matches!(value, Value::Sym(symbol) if *symbol == id))
}

fn parse_cursor_type(i: &Interp, value: &Value) -> Option<CursorStyle> {
    let (name, explicit_size) = match value {
        Value::Sym(symbol) => (i.symbol_name(*symbol), None),
        Value::Cons(cons) => {
            let cons = cons.borrow();
            let Value::Sym(symbol) = &cons.car else {
                return None;
            };
            let size = cons.cdr.int().and_then(|size| usize::try_from(size).ok());
            (i.symbol_name(*symbol), size)
        }
        _ => return None,
    };
    let (shape, default_size) = match name.as_str() {
        "t" | "box" => (GridCursorShape::Block, 0),
        "hollow" => (GridCursorShape::Hollow, 0),
        "bar" => (GridCursorShape::Bar, 2),
        "hbar" => (GridCursorShape::HBar, 2),
        _ => return None,
    };
    let thickness = explicit_size.unwrap_or(default_size);
    if explicit_size.is_some() && thickness == 0 && shape != GridCursorShape::Block {
        None
    } else {
        Some(CursorStyle {
            shape,
            // `(box . SIZE)' specifies the masked-image hollow threshold;
            // it does not change the width of a block cursor.
            thickness: if shape == GridCursorShape::Block {
                0
            } else {
                thickness
            },
            box_size: if shape == GridCursorShape::Block {
                explicit_size
            } else {
                None
            },
        })
    }
}

fn cursor_type_for_window(
    i: &Interp,
    window: &std::rc::Rc<std::cell::RefCell<crate::editor::Window>>,
    buffer: usize,
    selected: bool,
) -> Option<CursorStyle> {
    if !window.borrow().cursor_visible {
        return None;
    }
    let buffer_type = buffer_setting(i, "cursor-type", buffer);
    let window_type = window.borrow().cursor_type.clone();
    let effective_type = if symbol_is(i, &window_type, "t") {
        buffer_type
    } else {
        window_type
    };
    if selected {
        return parse_cursor_type(i, &effective_type);
    }
    let nonselected = buffer_setting(i, "cursor-in-non-selected-windows", buffer);
    if nonselected.is_nil() || effective_type.is_nil() {
        return None;
    }
    if symbol_is(i, &nonselected, "t") {
        let mut style = parse_cursor_type(i, &effective_type)?;
        match style.shape {
            GridCursorShape::Block => {
                style.shape = GridCursorShape::Hollow;
                style.box_size = None;
            }
            GridCursorShape::Bar if style.thickness > 1 => style.thickness -= 1,
            _ => {}
        }
        Some(style)
    } else {
        parse_cursor_type(i, &nonselected)
    }
}

fn frame_cursor_color(
    i: &Interp,
    face_ctx: &mut FaceCtx,
    frame: &crate::editor::Frame,
) -> Option<CellColor> {
    // A Lisp change to the cursor face is the graphical cursor's highest
    // priority color.  Keep frame-parameter updates authoritative until that
    // face has been explicitly changed.
    if let (Some(cursor), Some(override_property)) = (
        i.q_soft("cursor"),
        i.q_soft("remacs--cursor-face-background-override"),
    ) {
        if crate::lisp::eval::plist_get_v(&frame.params, &Value::Sym(override_property)).truthy()
            && let Some(color) = face_ctx.named(i, &cursor, 0).bg.flatten().and_then(|color| color.rgb)
        {
            return Some(color);
        }
    }

    let value = i
        .q_soft("cursor-color")
        .map(|id| crate::lisp::eval::plist_get_v(&frame.params, &Value::Sym(id)))
        .filter(|value| !value.is_nil())
        .unwrap_or_else(|| Value::string("white"));
    face_ctx.color(&value)
}

fn frame_mouse_color(
    i: &Interp,
    face_ctx: &mut FaceCtx,
    frame: &crate::editor::Frame,
) -> Option<CellColor> {
    let key = i.q_soft("mouse-color")?;
    let value = crate::lisp::eval::plist_get_v(&frame.params, &Value::Sym(key));
    if value.is_nil() {
        return None;
    }
    face_ctx.color(&value)
}

pub(crate) fn tty_face_attributes_supported(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    attributes: &[Value],
    capabilities: super::TerminalFaceCapabilities,
) -> bool {
    let pairs = attributes.chunks_exact(2);
    if !pairs.remainder().is_empty() {
        return false;
    }
    let mut faces = FaceCtx::new(i, Some(frame));
    let defaults = faces.builtin(i, "default", 0).finish();
    const SAME_COLOR_THRESHOLD: i128 = 10_000;
    let resolve_color = |value: &Value, default: Option<CellColor>| {
        let requested = faces.color(value)?;
        let resolved = faces.face_color(value)?.rgb?;
        let named = matches!(value, Value::Str(name)
            if faces.tty_colors.contains_key(&name.borrow().to_lowercase().replace(' ', "")));
        let requested = if named { resolved } else { requested };
        (color_distance(requested, resolved) <= SAME_COLOR_THRESHOLD
            && default.is_none_or(|color| color_distance(resolved, color) > SAME_COLOR_THRESHOLD))
            .then_some((requested, resolved))
    };
    let mut foreground = None;
    let mut background = None;
    let attributes_supported = pairs.into_iter().all(|pair| {
        let Value::Sym(attribute) = pair[0] else {
            return false;
        };
        let value = &pair[1];
        if matches!(value, Value::Sym(symbol) if i.symbol_name(*symbol) == "unspecified") {
            return true;
        }
        match i.symbol_name(attribute).as_str() {
            ":weight" => {
                let weight = font_weight_value(i, value);
                let default_weight = defaults.font_weight.unwrap_or(if defaults.bold { 700 } else { 400 });
                // The capability predicate accepts medium when the device
                // can represent heavier weights, even though drawing it
                // does not use the bold sequence.
                (weight > 400 && capabilities.bold && default_weight <= 400)
                    || (weight == 400 && default_weight != 400)
            }
            ":slant" => capabilities.italic && !defaults.italic
                && matches!(value, Value::Sym(symbol)
                    if matches!(i.symbol_name(*symbol).as_str(), "italic" | "oblique")),
            ":underline" => {
                let style = faces.underline_style(i, value);
                let styled = style != UnderlineStyle::Single;
                let colored = faces.decoration_color(value).is_some();
                let supported = if styled {
                    capabilities.styled_underlines[style as usize - 2]
                } else {
                    capabilities.underline
                        && (!colored || capabilities.styled_underlines.iter().any(|supported| *supported))
                };
                supported && (value.truthy() != defaults.underline
                    || style != defaults.underline_style || colored)
            }
            ":strike-through" => capabilities.strike && value.truthy() != defaults.strike,
            ":overline" => capabilities.overline && value.truthy() != defaults.overline,
            ":inverse-video" => capabilities.inverse && value.truthy() != defaults.inverse,
            ":foreground" => {
                foreground = resolve_color(value, defaults.fg);
                foreground.is_some()
            }
            ":background" => {
                background = resolve_color(value, defaults.bg);
                background.is_some()
            }
            _ => false,
        }
    });
    attributes_supported
        && foreground.zip(background).is_none_or(|((fg, tty_fg), (bg, tty_bg))| {
            (color_distance(fg, bg) - color_distance(tty_fg, tty_bg)).abs()
                <= SAME_COLOR_THRESHOLD
        })
}

pub(crate) fn gui_face_attributes_supported(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    attributes: &Value,
) -> bool {
    let Ok(items) = attributes.list_to_vec() else {
        return false;
    };
    if items.len() % 2 != 0 {
        return false;
    }

    let mut faces = FaceCtx::new(i, Some(frame));
    let mut any_specified = false;
    for pair in items.chunks_exact(2) {
        let Value::Sym(attribute) = &pair[0] else {
            return false;
        };
        let name = i.symbol_name(*attribute);
        let Some(name) = name.strip_prefix(':') else {
            return false;
        };
        let value = &pair[1];
        if matches!(value, Value::Sym(symbol) if i.symbol_name(*symbol) == "unspecified") {
            continue;
        }
        any_specified = true;
        if matches!(value, Value::Sym(symbol) if i.symbol_name(*symbol) == "reset") {
            continue;
        }
        let supported = match name {
            "foreground" | "background" | "distant-foreground" => faces.color(value).is_some(),
            "family" => matches!(value, Value::Str(_)),
            "width" => font_width_percent(i, value).is_some(),
            "height" => {
                matches!(value, Value::Float(scale) if scale.is_finite() && **scale > 0.0)
                    || font_height_tenths(value).is_some()
            }
            "weight" => match value {
                Value::Int(_) => true,
                Value::Sym(symbol) => matches!(
                    i.symbol_name(*symbol).as_str(),
                    "thin"
                        | "ultra-light"
                        | "extra-light"
                        | "light"
                        | "semi-light"
                        | "book"
                        | "normal"
                        | "regular"
                        | "medium"
                        | "semi-bold"
                        | "demi-bold"
                        | "demibold"
                        | "bold"
                        | "extra-bold"
                        | "ultra-bold"
                        | "extrabold"
                        | "ultrabold"
                        | "black"
                        | "heavy"
                        | "ultra-heavy"
                ),
                _ => false,
            },
            "slant" => matches!(
                value,
                Value::Sym(symbol)
                    if matches!(i.symbol_name(*symbol).as_str(), "normal" | "roman" | "italic" | "oblique")
            ),
            "underline" => match value {
                Value::Nil | Value::Sym(_) => true,
                Value::Str(_) => faces.color(value).is_some(),
                Value::Cons(_) => {
                    let style = crate::lisp::eval::plist_get(value, faces.box_style);
                    let color = crate::lisp::eval::plist_get(value, faces.box_color);
                    (style.is_nil()
                        || matches!(
                            style,
                            Value::Sym(symbol)
                                if matches!(i.symbol_name(symbol).as_str(), "line" | "wave")
                        ))
                        && (color.is_nil() || faces.color(&color).is_some())
                }
                _ => false,
            },
            "overline" | "inverse-video" | "extend" => {
                matches!(value, Value::Nil | Value::Sym(_))
            }
            "strike-through" => match value {
                Value::Nil | Value::Sym(_) => true,
                Value::Str(_) => faces.color(value).is_some(),
                Value::Cons(_) => {
                    let color = crate::lisp::eval::plist_get(value, faces.box_color);
                    color.is_nil() || faces.color(&color).is_some()
                }
                _ => false,
            },
            "box" => {
                if let Value::Str(_) = value {
                    faces.color(value).is_some()
                } else if let Value::Cons(_) = value {
                    let color = crate::lisp::eval::plist_get(value, faces.box_color);
                    color.is_nil() || faces.color(&color).is_some()
                } else {
                    true
                }
            }
            "stipple" => faces.stipple_id(i, value).is_some(),
            "inherit" => matches!(value, Value::Nil | Value::Sym(_) | Value::Cons(_)),
            _ => false,
        };
        if !supported {
            return false;
        }
    }

    let mut base = faces.builtin(i, "default", 0);
    let default_style = base.finish();
    faces.default_style = Some(default_style);
    let overrides = faces.face_plist(i, attributes, 0);
    base.merge(&overrides);
    !any_specified || base.finish() != default_style
}

fn frame_scroll_bar_style(
    i: &Interp,
    face_ctx: &mut FaceCtx,
    frame: &crate::editor::Frame,
) -> CellStyle {
    let mut style = face_ctx.builtin(i, "scroll-bar", 0).finish();
    let parameter_color = |name: &str| {
        i.q_soft(name).and_then(|key| {
            face_ctx.color(&crate::lisp::eval::plist_get_v(
                &frame.params,
                &Value::Sym(key),
            ))
        })
    };
    if let Some(color) = parameter_color("scroll-bar-foreground") {
        style.fg = Some(color);
    }
    if let Some(color) = parameter_color("scroll-bar-background") {
        style.bg = Some(color);
    }
    style.fg.get_or_insert(CellColor(0x74, 0x7a, 0x80));
    style.bg.get_or_insert(CellColor(0x30, 0x34, 0x38));
    style
}

fn blink_cursor_settings(i: &Interp) -> (bool, f64, f64, i128) {
    let enabled = i
        .q_soft("blink-cursor-mode")
        .is_some_and(|id| i.symbol_value(id).truthy());
    let interval = i
        .q_soft("blink-cursor-interval")
        .and_then(|id| match i.symbol_value(id) {
            Value::Int(value) => Some(value as f64),
            Value::Float(value) => Some(*value),
            _ => None,
        });
    let delay = i
        .q_soft("blink-cursor-delay")
        .and_then(|id| match i.symbol_value(id) {
            Value::Int(value) => Some(value as f64),
            Value::Float(value) => Some(*value),
            _ => None,
        })
        .filter(|value| *value >= 0.0)
        .unwrap_or(0.5)
        .max(0.2);
    let blinks = i
        .q_soft("blink-cursor-blinks")
        .and_then(|id| match i.symbol_value(id) {
            Value::Int(value) => Some(value),
            _ => None,
        })
        .unwrap_or(10);
    (
        enabled,
        interval.filter(|value| *value > 0.0).unwrap_or(0.5),
        delay,
        blinks,
    )
}

const MEMORY_FULL_WARNING: &str = "!MEM FULL! ";

fn buffer_state_marker(read_only: bool, modified: bool, specifier: char) -> char {
    if read_only && specifier == '*' {
        '%'
    } else if modified {
        '*'
    } else if read_only && specifier == '+' {
        '%'
    } else {
        '-'
    }
}

fn narrowing_indicator(narrowed: bool) -> &'static str {
    if narrowed { " Narrow" } else { "" }
}

fn buffer_read_only(i: &Interp, buffer: usize) -> bool {
    i.q_soft("buffer-read-only")
        .is_some_and(|symbol| i.symbol_value_in_buffer(symbol, buffer).truthy())
}

mod frame_title;
use frame_title::{FrameTitleDependencies, frame_title};

#[derive(Clone, Default)]
struct ModeLineCharacterProperties {
    help: Option<String>,
    inhibit_substitution: bool,
    /// Uses the stock `mode-line-buffer-identification-keymap`.
    identification: bool,
    /// Renders inside the `mode-line-buffer-identification` variable.
    buffer_identification: bool,
    local_map: bool,
    pointer: Option<GridPointerShape>,
    mouse_face: Option<Value>,
    display: Option<Value>,
    source: Option<(crate::lisp::value::StrRef, usize)>,
    lisp_properties: Vec<Value>,
    propertized: bool,
}

#[derive(Default)]
struct ModeLineProperties {
    characters: Vec<ModeLineCharacterProperties>,
    fill: Option<ModeLineCharacterProperties>,
}

#[derive(Default)]
pub(super) struct ModeLineContext {
    buffer_name: String,
    file_name: String,
    frame_name: String,
    mode_name: String,
    modified: bool,
    read_only: bool,
    memory_full: bool,
    remote: bool,
    remote_used: std::cell::Cell<bool>,
    properties: std::cell::RefCell<Option<ModeLineProperties>>,
    line: usize,
    column: usize,
    line_count: usize,
    buffer_size: usize,
    window_start_offset: usize,
    window_end_offset: usize,
    narrowed: bool,
    lisp_output: bool,
    window_columns: usize,
    cell_width: usize,
    tab_width: usize,
    graphical: bool,
    attached_terminal: Option<usize>,
    coding_fields: std::cell::OnceCell<(String, String)>,
}

pub(super) fn mode_line_variable(i: &Interp, buffer_id: usize, name: &str) -> Option<Value> {
    let id = i.q_soft(name)?;
    i.buffer_local_toplevel_value(id, buffer_id)
        .or_else(|| i.default_toplevel_value(id))
}

pub(super) fn lisp_mode_line_variable(i: &Interp, buffer_id: usize, name: &str) -> Option<Value> {
    let variable = i.q_soft(name)?;
    let value = i.symbol_value_in_buffer(variable, buffer_id);
    (!matches!(value, Value::Sym(crate::lisp::sym::UNBOUND))).then_some(value)
}

pub(super) fn prepare_mode_line_remote(
    i: &mut Interp,
    windows: Vec<crate::editor::WindowRef>,
) -> Result<(), crate::lisp::Flow> {
    let caller = i.current_buffer;
    let match_data = i.match_data.clone();
    let result = (|| {
        let mut seen = HashSet::new();
        let mut buffers = Vec::new();
        let window_ids: HashSet<_> = windows
            .iter()
            .filter_map(|window| {
                let window = window.borrow();
                (!window.dead).then_some(window.id)
            })
            .collect();
        // Native titles use the frame-selected window, even when mode-line
        // formats contain no remote construct. Probe the actual formatter so
        // escaped percents, field limits and inactive branches stay inert.
        for frame in &i.frames {
            let dependencies = FrameTitleDependencies::default();
            let graphical = crate::editor::frame_is_graphical(i, frame);
            let (buffer, width, height) = {
                let frame_state = frame.borrow();
                if frame_state.dead || !window_ids.contains(&frame_state.selected.borrow().id) {
                    continue;
                }
                let _ = frame_title(i, frame, graphical, Some(&dependencies));
                (
                    frame_state.selected.borrow().buffer,
                    frame_state.width,
                    frame_state.height,
                )
            };
            if dependencies.position.get() {
                // Position text can change whether a following %@ fits. Settle
                // the viewport before collecting the title's remote dependency.
                let _ = render_frame_grid_with_input_cached(i, frame, width, height, None);
                dependencies.remote.set(false);
                let _ = frame_title(i, frame, graphical, Some(&dependencies));
            }
            if dependencies.remote.get() && i.buffer_live(buffer) && seen.insert(buffer) {
                buffers.push(buffer);
            }
        }
        for window in &windows {
            let (buffer, skip) = {
                let window = window.borrow();
                (window.buffer, window.dead || window.minibuffer)
            };
            if skip || !i.buffer_live(buffer) {
                continue;
            }
            // Use the actual formatter to collect this dependency, including
            // active conditionals, symbols, field widths and escaped percents.
            let probe = ModeLineContext::default();
            for name in ["mode-line-format", "header-line-format", "tab-line-format"] {
                let format = super::mode_line::format(i, &window.borrow(), name);
                let _ = format_mode_line_value(i, buffer, &format, &probe, 0, &mut false);
            }
            if !probe.remote_used.get() || !seen.insert(buffer) {
                continue;
            }
            buffers.push(buffer);
        }
        for buffer in buffers {
            prepare_mode_line_remote_buffer(i, buffer)?;
        }
        frame_title::prepare(i, &windows, &mut seen)?;
        Ok(())
    })();
    if i.buffer_live(caller) {
        i.set_current_buffer(caller);
    }
    i.match_data = match_data;
    result
}

fn prepare_mode_line_remote_buffer(i: &mut Interp, buffer: usize) -> Result<(), crate::lisp::Flow> {
    let caller = i.current_buffer;
    let matches = i.match_data.clone();
    i.set_current_buffer(buffer);
    let result = (|| {
        let directory_symbol = i.q("default-directory");
        let directory = i.symbol_value(directory_symbol);
        let snapshot = match &directory {
            Value::Str(text) => Value::string(text.borrow().clone()),
            _ => Value::Nil,
        };
        let remote = if matches!(directory, Value::Str(_)) {
            let function = Value::Sym(i.q("file-remote-p"));
            super::mode_line::call_for_redisplay(i, function, vec![directory])
        } else {
            Ok(Value::Nil)
        };
    let cache = i.q("remacs--mode-line-remote-cache");
        if i.buffer_live(buffer) {
            let value = Value::cons(
                snapshot,
                Value::from_bool(remote.as_ref().is_ok_and(Value::truthy)),
            );
            i.buffers
                .get(buffer)
                .unwrap()
                .borrow_mut()
                .locals
                .insert(cache, value);
        }
        remote?;
        Ok(())
    })();
    if i.buffer_live(caller) {
        i.set_current_buffer(caller);
    }
    i.match_data = matches;
    result
}

fn mode_line_remote(i: &Interp, buffer: usize) -> bool {
    let directory = mode_line_variable(i, buffer, "default-directory").unwrap_or(Value::Nil);
    buffer_directory_remote(i, buffer, &directory)
}

fn buffer_directory_remote(i: &Interp, buffer: usize, current: &Value) -> bool {
    buffer_directory_remote_cached(i, buffer, current).unwrap_or(false)
}

fn buffer_directory_remote_cached(i: &Interp, buffer: usize, current: &Value) -> Option<bool> {
    let Some(Value::Cons(cache)) = mode_line_variable(i, buffer, "remacs--mode-line-remote-cache")
    else {
        return None;
    };
    let (directory, remote) = {
        let cache = cache.borrow();
        (cache.car.clone(), cache.cdr.truthy())
    };
    let (Value::Str(current), Value::Str(saved)) = (current, directory) else {
        return None;
    };
    let same_directory = *current.borrow() == *saved.borrow();
    same_directory.then_some(remote)
}

fn mode_line_context(
    i: &Interp,
    buffer_id: usize,
    point: usize,
    window_start: usize,
    window_end: usize,
    tab_width: usize,
    window: &crate::editor::WindowRef,
) -> ModeLineContext {
    let frame = crate::editor::frame_of_window(i, window);
    let frame_name = frame.as_ref().map_or_else(
        || "Emacs".to_owned(),
        |frame| frame_title::frame_label(i, frame),
    );
    let graphical = frame
        .as_ref()
        .is_some_and(|frame| crate::editor::frame_is_graphical(i, frame));
    let attached_terminal = frame
        .as_ref()
        .and_then(|frame| crate::editor::attached_tty::frame_index(i, frame));
    let window_columns = window.borrow().width;
    let cell_width = frame.as_ref().filter(|_| graphical)
        .map_or(1, |frame| crate::editor::frame_char_width(i, frame).max(1));
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return ModeLineContext {
            buffer_name: "???".to_owned(),
            file_name: String::new(),
            frame_name,
            mode_name: String::new(),
            modified: false,
            read_only: false,
            memory_full: false,
            remote: false,
            remote_used: Default::default(),
            properties: Default::default(),
            line: 0,
            column: 0,
            line_count: 0,
            buffer_size: 0,
            window_start_offset: 0,
            window_end_offset: 0,
            narrowed: false,
            lisp_output: false,
            window_columns,
            cell_width,
            tab_width,
            graphical,
            attached_terminal,
            coding_fields: Default::default(),
        };
    };
    let buffer = buffer.borrow();
    let point = point.clamp(buffer.begv, buffer.zv);
    let first_line = buffer.text.line_of_pos(buffer.begv);
    let point_line = buffer.text.line_of_pos(point);
    let last_line = buffer.text.line_of_pos(buffer.zv);
    let point_line_start = buffer.text.line_start(point_line);
    let mode_name = match buffer_setting(i, "mode-name", buffer_id) {
        Value::Str(name) => name.borrow().to_unicode_lossy(),
        _ => String::new(),
    };
    ModeLineContext {
        buffer_name: buffer.name.to_unicode_lossy(),
        frame_name,
        file_name: buffer
            .file_name
            .as_ref()
            .map(|name| name.to_unicode_lossy())
            .unwrap_or_default(),
        mode_name,
        modified: buffer.is_modified(),
        read_only: buffer_read_only(i, buffer_id),
        memory_full: mode_line_variable(i, buffer_id, "memory-full")
            .is_some_and(|value| value.truthy()),
        remote: mode_line_remote(i, buffer_id),
        remote_used: Default::default(),
        properties: Default::default(),
        line: point_line.saturating_sub(first_line).saturating_add(1),
        column: display_columns(
            &buffer.text.substring(point_line_start, point),
            tab_width,
        ),
        line_count: last_line.saturating_sub(first_line).saturating_add(1),
        buffer_size: buffer.zv.saturating_sub(buffer.begv),
        window_start_offset: window_start.clamp(buffer.begv, buffer.zv) - buffer.begv,
        window_end_offset: window_end.clamp(buffer.begv, buffer.zv) - buffer.begv,
        narrowed: buffer.begv > 0 || buffer.zv < buffer.size(),
        lisp_output: false,
        window_columns,
        cell_width,
        tab_width,
        graphical,
        attached_terminal,
        coding_fields: Default::default(),
    }
}

pub(super) fn format_lisp_mode_line(
    i: &mut Interp,
    buffer_id: usize,
    window: &crate::editor::WindowRef,
    format: &Value,
    face: Value,
    no_properties: bool,
) -> crate::lisp::EvalResult {
    let buffer = i
        .buffers
        .get(buffer_id)
        .ok_or_else(|| i.error("Attempt to format a mode line for a dead buffer"))?;
    let (point, limit, tick) = {
        let buffer = buffer.borrow();
        (buffer.point(), buffer.zv, buffer.text.mod_tick.get())
    };
    let (start, end) = {
        let window = window.borrow();
        let end = window
            .redisplay_end
            .filter(|(buffer, stamp, start, _)| {
                *buffer == buffer_id && *stamp == tick && *start == window.start()
            })
            .map_or(limit, |(_, _, _, end)| end);
        (window.start(), end)
    };
    let tab_width = buffer_setting(i, "tab-width", buffer_id)
        .int()
        .and_then(|width| usize::try_from(width).ok())
        .filter(|width| *width > 0)
        .unwrap_or(8);
    let mut context = mode_line_context(i, buffer_id, point, start, end, tab_width, window);
    context.lisp_output = true;
    context.mode_name = match lisp_mode_line_variable(i, buffer_id, "mode-name") {
        Some(Value::Str(name)) => name.borrow().to_unicode_lossy(),
        _ => String::new(),
    };
    if !no_properties {
        context.properties.replace(Some(ModeLineProperties::default()));
    }
    let text = format_mode_line_value(i, buffer_id, format, &context, 0, &mut false);
    if text.is_empty() {
        return Ok(i.empty_string(false));
    }
    let length = text.chars().count();
    let result = Value::string(text);
    if let (Value::Str(string), Some(properties)) = (&result, context.properties.into_inner()) {
        let mut intervals: Vec<(usize, usize, Vec<Value>)> = Vec::new();
        for (position, character) in properties.characters.into_iter().enumerate() {
            let plist = character.lisp_properties;
            if plist.is_empty() {
                continue;
            }
            if let Some((_, end, previous)) = intervals.last_mut()
                && *end == position
                && previous.len() == plist.len()
                && previous.iter().zip(&plist).all(|(a, b)| crate::lisp::eq_values(a, b))
            {
                *end += 1;
            } else {
                intervals.push((position, position + 1, plist));
            }
        }
        if !intervals.is_empty() {
            i.set_str_props(string, intervals);
        }
        if face.truthy() {
            crate::lisp::builtins::call_canonical_builtin(
                i,
                "add-face-text-property",
                vec![Value::Int(0), Value::Int(length as i128), face, Value::t(), result.clone()],
            )?;
        }
    }
    Ok(result)
}

fn mode_line_position(context: &ModeLineContext, specifier: char) -> String {
    buffer_position_indicator(
        context.buffer_size,
        context.window_start_offset,
        context.window_end_offset,
        specifier,
    )
}

fn mode_line_coding_fields(
    i: &Interp,
    buffer: usize,
    graphical: bool,
    attached_terminal: Option<usize>,
) -> (String, String) {
    let multibyte = i
        .q_soft("enable-multibyte-characters")
        .is_none_or(|symbol| i.symbol_value_in_buffer(symbol, buffer).truthy());
    let coding = lisp_mode_line_variable(i, buffer, "buffer-file-coding-system")
        .unwrap_or(Value::Nil);
    let describe = |coding: &Value, include_eol| {
        crate::lisp::builtins::misc::coding_mode_line(i, coding, buffer, multibyte, include_eol)
    };
    let prefix = if graphical {
        String::new()
    } else {
        let modes = attached_terminal
            .and_then(|index| i.attached_terminals.get(index))
            .map_or([&i.keyboard_coding, &i.terminal_coding], |terminal| {
                [&terminal.keyboard_coding, &terminal.terminal_coding]
            });
        modes
            .into_iter()
            .map(|coding| describe(coding, false))
            .collect::<String>()
    };
    (prefix.clone() + &describe(&coding, false), prefix + &describe(&coding, true))
}

fn recursive_edit_indicator(depth: usize, bracket: char) -> String {
    if depth > 5 {
        if bracket == '[' { "[[[... " } else { " ...]]]" }.to_owned()
    } else {
        std::iter::repeat_n(bracket, depth).collect()
    }
}

fn buffer_position_indicator(size: usize, start: usize, end: usize, specifier: char) -> String {
    // GNU percent99 rounds upward; 100 is reserved for the ending bound of %q.
    let percent99 = |position: usize, total: usize| {
        ((position as u128 * 100 + total.max(1) as u128 - 1) / total.max(1) as u128).min(99)
    };
    if specifier == 'q' {
        if start == 0 && end >= size {
            return "All   ".to_owned();
        }
        let top = if start == 0 {
            0
        } else {
            percent99(start, size)
        };
        let bottom = if end >= size {
            100
        } else {
            percent99(end, size)
        };
        return if top == bottom {
            format!("{top}%")
        } else {
            format!("{top}-{bottom}%")
        };
    }
    if end >= size {
        return if start == 0 { "All" } else { "Bottom" }.to_owned();
    }
    if matches!(specifier, 'p' | 'o') && start == 0 {
        return "Top".to_owned();
    }
    let percentage = if specifier == 'o' {
        percent99(start, start.saturating_add(size.saturating_sub(end)))
    } else if specifier == 'P' {
        percent99(end, size)
    } else {
        percent99(start, size)
    };
    let prefix = if specifier == 'P' && start == 0 {
        "Top"
    } else {
        ""
    };
    format!("{prefix}{percentage:2}%")
}

pub(crate) fn frame_fringe_pixels(i: &Interp, parameters: &Value, name: &str) -> usize {
    i.q_soft(name)
        .map(|parameter| crate::lisp::eval::plist_get(parameters, parameter))
        .and_then(|value| match value {
            Value::Int(width) => usize::try_from(width.max(0)).ok(),
            _ => None,
        })
        .unwrap_or(8)
}

fn fringe_pixels_to_cells(pixels: usize, cell_width: usize) -> usize {
    let cell_width = cell_width.max(1);
    if pixels == 0 {
        0
    } else {
        pixels.saturating_add(cell_width - 1) / cell_width
    }
}

fn window_continuation_columns(i: &Interp, window: &crate::editor::WindowRef, buffer_id: usize) -> usize {
    let Some(frame) = crate::editor::frame_of_window(i, window) else {
        return 0;
    };
    let graphical = crate::editor::frame_is_graphical(i, &frame);
    if !frame_shows_special_glyphs(i, &frame.borrow().params, graphical) {
        return 0;
    }
    if !graphical {
        return terminal_marker(i, window, buffer_id, TerminalMarkerKind::Continuation).columns();
    }
    if !crate::editor::ns_frame::has_native_layout(&frame) {
        return 0;
    }
    let override_width = window.borrow().fringes.and_then(|(_, right, _, _)| right);
    usize::from(override_width.unwrap_or_else(|| frame_fringe_pixels(i, &frame.borrow().params, "right-fringe")) == 0)
}

fn frame_shows_special_glyphs(i: &Interp, params: &Value, graphical: bool) -> bool {
    let tty_child = !graphical && i.q_soft("parent-frame").is_some_and(|parameter| {
        matches!(crate::lisp::eval::plist_get(params, parameter), Value::Frame(_))
    });
    (!graphical && !tty_child) || i.q_soft("no-special-glyphs")
        .is_none_or(|parameter| crate::lisp::eval::plist_get(params, parameter).is_nil())
}

enum TerminalMarkerKind {
    Continuation,
    Truncation,
    VerticalBorder,
}

struct TerminalMarker {
    character: char,
    face: Option<u32>,
}

impl TerminalMarker {
    fn columns(&self) -> usize {
        display_char_width(self.character).max(1)
    }
}

fn terminal_marker(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer_id: usize,
    kind: TerminalMarkerKind,
) -> TerminalMarker {
    let (slot, character) = match kind {
        TerminalMarkerKind::Continuation => (1, '\\'),
        TerminalMarkerKind::Truncation => (0, '$'),
        TerminalMarkerKind::VerticalBorder => (5, '|'),
    };
    let default = TerminalMarker { character, face: None };
    let table = window_display_table(i, buffer_id, &Value::Window(window.clone()));
    let Some(glyph) = crate::lisp::builtins::misc::char_table_extra_slot_value(&table, slot) else {
        return default;
    };
    // Lisp represents glyph codes as packed integers or (CHAR . FACE-ID) pairs.
    let (code, face_id) = match &glyph {
        Value::Cons(glyph) => {
            let glyph = glyph.borrow();
            (glyph.car.int(), glyph.cdr.int())
        }
        Value::Int(packed) if *packed >= 0 => (Some(packed & 0x3fffff), Some(packed >> 22)),
        _ => return default,
    };
    let Some(character) = code.and_then(|code| u32::try_from(code).ok())
        .and_then(char::from_u32)
        .filter(|character| !character.is_control())
    else {
        return default;
    };
    let face = face_id.filter(|id| *id > 0).and_then(|id| usize::try_from(id).ok())
        .and_then(|id| i.face_table.get(id)).map(|(name, _)| *name);
    TerminalMarker { character, face }
}

fn overlay_arrow_positions(i: &Interp, buffer_id: usize) -> Vec<(usize, String)> {
    fn arrow_marker(value: &Value, buffer_id: usize) -> Option<usize> {
        let Value::Marker(marker) = value else {
            return None;
        };
        let marker = marker.borrow();
        (marker.buffer == Some(buffer_id)).then_some(marker.position)
    }
    fn arrow_string(_i: &Interp, value: Value, fallback: &str) -> String {
        match value {
            Value::Str(string) => string.borrow().to_unicode_lossy(),
            _ => fallback.to_owned(),
        }
    }

    let default_string = match mode_line_variable(i, buffer_id, "overlay-arrow-string") {
        Some(Value::Nil) => String::new(),
        Some(value) => arrow_string(i, value, ">"),
        None => ">".to_owned(),
    };
    let mut arrows = Vec::new();
    if let Some(position) = mode_line_variable(i, buffer_id, "overlay-arrow-position")
        .as_ref()
        .and_then(|marker| arrow_marker(marker, buffer_id))
    {
        arrows.push((position, default_string.clone()));
    }

    if let Some(mut variables) = i.q_soft("overlay-arrow-variable-list").map(|id| i.symbol_value(id))
    {
        let arrow_string_property = i.q_soft("overlay-arrow-string");
        while let Value::Cons(cell) = variables {
            let (variable, next) = {
                let cell = cell.borrow();
                (cell.car.clone(), cell.cdr.clone())
            };
            variables = next;
            let Value::Sym(variable_id) = variable else {
                continue;
            };
            let value = mode_line_variable(i, buffer_id, &i.symbol_name(variable_id))
                .unwrap_or(Value::Nil);
            let Some(position) = arrow_marker(&value, buffer_id) else {
                continue;
            };
            let specific = arrow_string_property
                .map(|property| i.get_prop(variable_id, property))
                .unwrap_or(Value::Nil);
            arrows.push((position, arrow_string(i, specific, &default_string)));
        }
    }
    arrows
}

fn fit_mode_line_field(field: &str, width: usize, left_align: bool) -> String {
    if width == 0 {
        return String::new();
    }
    let characters: Vec<_> = field.chars().collect();
    if characters.len() > width {
        if width >= 3 {
            return format!("{}…", characters[..width - 1].iter().collect::<String>());
        }
        return characters[..width].iter().collect();
    }
    let padding = " ".repeat(width - characters.len());
    if left_align {
        format!("{field}{padding}")
    } else {
        format!("{padding}{field}")
    }
}

fn readable_mode_line_size(size: usize) -> String {
    if size < 1000 {
        return size.to_string();
    }
    let mut whole = size;
    let mut remainder;
    let mut exponent = 0;
    loop {
        remainder = whole % 1000;
        whole /= 1000;
        exponent += 1;
        if whole < 1000 {
            break;
        }
    }
    // Match GNU pint2hrstr: one decimal below ten, then whole units,
    // with half-up rounding and promotion at the end of a unit range.
    let mut tenths = None;
    if whole < 10 {
        let rounded = (remainder + 50) / 100;
        if rounded == 10 {
            whole += 1;
            tenths = (whole < 10).then_some(0);
        } else {
            tenths = Some(rounded);
        }
    } else if remainder >= 500 {
        whole += 1;
        if whole == 1000 {
            whole = 1;
            exponent += 1;
            tenths = Some(0);
        }
    }
    let mut output = match tenths {
        Some(tenths) => format!("{whole}.{tenths}"),
        None => whole.to_string(),
    };
    output.push(b" kMGTPEZYRQ"[exponent] as char);
    output
}

fn format_mode_line_string(
    i: &Interp,
    buffer_id: usize,
    value: &crate::lisp::value::StrRef,
    context: &ModeLineContext,
    fill_remaining: &mut bool,
) -> String {
    let characters: Vec<_> = value.borrow().to_unicode_lossy().chars().collect();
    let mut output = String::new();
    let collect = context.properties.borrow().is_some();
    let mut sources = Vec::new();
    let mut fill_source = None;
    let mut index = 0usize;
    while index < characters.len() {
        let source = index;
        if characters[index] != '%' {
            output.push(characters[index]);
            if collect {
                sources.push(source);
            }
            index += 1;
            continue;
        }
        index += 1;
        if index >= characters.len() {
            if !context.lisp_output {
                output.push('%');
                if collect {
                    sources.push(source);
                }
            }
            break;
        }
        if characters[index] == '%' {
            output.push('%');
            if collect {
                sources.push(source);
            }
            index += 1;
            continue;
        }
        if context.lisp_output && characters[index] == '-' {
            output.push_str("--");
            if collect {
                sources.extend([source, source]);
            }
            index += 1;
            continue;
        }
        if characters[index] == '-' && index + 1 == characters.len() {
            *fill_remaining = true;
            fill_source = Some(source);
            break;
        }
        let left_align = characters[index] == '-';
        if left_align {
            index += 1;
        }
        let mut width = 0usize;
        let mut has_width = false;
        while index < characters.len() && characters[index].is_ascii_digit() {
            has_width = true;
            width = width
                .saturating_mul(10)
                .saturating_add(characters[index].to_digit(10).unwrap_or(0) as usize);
            index += 1;
        }
        let mut precision = None;
        if !context.lisp_output && index < characters.len() && characters[index] == '.' {
            index += 1;
            let mut value = 0usize;
            while index < characters.len() && characters[index].is_ascii_digit() {
                value = value
                    .saturating_mul(10)
                    .saturating_add(characters[index].to_digit(10).unwrap_or(0) as usize);
                index += 1;
            }
            precision = Some(value);
        }
        if index >= characters.len() {
            if !context.lisp_output {
                output.push('%');
                if collect {
                    sources.push(source);
                }
            }
            break;
        }
        let specifier = characters[index];
        index += 1;
        let mut field = match specifier {
            '%' => "%".to_owned(),
            '-' if context.lisp_output => "--".to_owned(),
            'b' => context.buffer_name.clone(),
            'f' => context.file_name.clone(),
            'F' => context.frame_name.clone(),
            'm' => context.mode_name.clone(),
            'M' => String::new(),
            'l' => context.line.to_string(),
            'c' => context.column.to_string(),
            'C' => context.column.saturating_add(1).to_string(),
            'L' => context.line_count.to_string(),
            'i' => context.buffer_size.to_string(),
            'I' => readable_mode_line_size(context.buffer_size),
            'p' | 'P' | 'o' | 'q' => mode_line_position(context, specifier),
            '@' => {
                context.remote_used.set(true);
                if context.remote { "@" } else { "-" }.to_owned()
            }
            'n' => narrowing_indicator(context.narrowed).to_owned(),
            '*' | '+' | '&' => {
                buffer_state_marker(context.read_only, context.modified, specifier).to_string()
            }
            'e' => {
                if context.memory_full {
                    MEMORY_FULL_WARNING.to_owned()
                } else {
                    String::new()
                }
            }
            '[' | ']' => recursive_edit_indicator(i.recursion_depth, specifier),
            's' => crate::lisp::process::buffer_process(i, buffer_id)
                .map_or("no process", |process| process.borrow().status)
                .to_owned(),
            'z' | 'Z' => {
                let (coding, with_eol) = context.coding_fields.get_or_init(|| {
                    mode_line_coding_fields(i, buffer_id, context.graphical, context.attached_terminal)
                });
                if specifier == 'Z' { with_eol.clone() } else { coding.clone() }
            }
            _ if context.lisp_output => String::new(),
            other => other.to_string(),
        };
        if let Some(maximum) = precision {
            field = field.chars().take(maximum).collect();
        }
        if has_width {
            // GNU counts the numeric part separately from %I's suffix.
            let width =
                width.saturating_add(usize::from(specifier == 'I' && context.buffer_size >= 1000));
            if context.lisp_output {
                let columns = field.chars().map(|character| {
                    crate::lisp::builtins::strfn::gnu_char_width_in_buffer(
                        i, character.into(), buffer_id,
                    )
                }).sum::<usize>();
                let padding = width.saturating_sub(columns);
                if field.try_reserve(padding).is_ok() {
                    if matches!(specifier, 'l' | 'L' | 'c' | 'C' | 'i' | 'I') {
                        field.insert_str(0, &" ".repeat(padding));
                    } else {
                        field.extend(std::iter::repeat_n(' ', padding));
                    }
                }
            } else {
                field = fit_mode_line_field(&field, width, left_align);
            }
        }
        if collect {
            sources.extend(std::iter::repeat_n(source, field.chars().count()));
        }
        output.push_str(&field);
    }
    if let Some(properties) = context.properties.borrow_mut().as_mut() {
        let display_property = if context.lisp_output { None } else { i.q_soft("display") };
        let properties_at = |position| {
            let source_properties = crate::buffer::primitives::str_plist_at(
                i.str_props(value),
                position,
            );
            let lisp_properties = if context.lisp_output {
                source_properties.clone()
            } else {
                Vec::new()
            };
            let plist = Value::list(source_properties);
            let help = i.q_soft("help-echo").and_then(|property| {
                help_echo_text(i, crate::lisp::eval::plist_get(&plist, property))
            });
            let (help, inhibit_substitution) = match help {
                Some((help, inhibit_substitution)) => (Some(help), inhibit_substitution),
                None => (None, false),
            };
            let local_map = i
                .q_soft("local-map")
                .map(|property| crate::lisp::eval::plist_get(&plist, property));
            let identification = local_map
                .as_ref()
                .is_some_and(|map| mode_line_identification_map(i, buffer_id, map));
            let pointer = i.q_soft("pointer").and_then(|property| {
                mode_line_pointer_shape(i, &crate::lisp::eval::plist_get(&plist, property))
            });
            let mouse_face = i
                .q_soft("mouse-face")
                .map(|property| crate::lisp::eval::plist_get(&plist, property))
                .filter(|value| value.truthy());
            let display = display_property
                .map(|property| crate::lisp::eval::plist_get(&plist, property))
                .filter(|value| value.truthy());
            ModeLineCharacterProperties {
                help,
                inhibit_substitution,
                identification,
                buffer_identification: false,
                local_map: local_map.is_some_and(|map| map.truthy()),
                pointer,
                mouse_face,
                display,
                source: (!context.lisp_output).then(|| (value.clone(), position)),
                lisp_properties,
                propertized: false,
            }
        };
        properties
            .characters
            .extend(sources.into_iter().map(properties_at));
        if let Some(source) = fill_source {
            properties.fill = Some(properties_at(source));
        }
    }
    output
}

fn mode_line_pointer_shape(i: &Interp, value: &Value) -> Option<GridPointerShape> {
    value.truthy().then(|| grid_pointer_shape(i, Some(value)))
}

fn mode_line_identification_map(i: &Interp, buffer_id: usize, map: &Value) -> bool {
    map.truthy()
        && mode_line_variable(i, buffer_id, "mode-line-buffer-identification-keymap")
            .is_some_and(|identification| crate::lisp::eq_values(map, &identification))
}

fn help_echo_text(i: &Interp, value: Value) -> Option<(String, bool)> {
    match value {
        Value::Str(text) => {
            let inhibit_substitution = help_echo_inhibit_substitution(i, &Value::Str(text.clone()));
            let text = text.borrow().to_unicode_lossy();
            Some((text, inhibit_substitution))
        }
        _ => None,
    }
}

pub(super) fn mode_line_minor_values(
    i: &Interp,
    buffer_id: usize,
    variable: fn(&Interp, usize, &str) -> Option<Value>,
) -> Vec<Value> {
    let Some(alist) = variable(i, buffer_id, "minor-mode-alist") else {
        return Vec::new();
    };
    let Ok(entries) = alist.list_to_vec() else {
        return Vec::new();
    };
    let mut output = Vec::new();
    for entry in entries {
        let Ok(parts) = entry.list_to_vec() else {
            continue;
        };
        let Some(Value::Sym(mode)) = parts.first() else {
            continue;
        };
        let active = variable(i, buffer_id, &i.symbol_name(*mode))
            .unwrap_or(Value::Nil)
            .truthy();
        if active {
            output.extend(parts.into_iter().skip(1));
        }
    }
    output
}

fn format_mode_line_minor_modes(
    i: &Interp,
    buffer_id: usize,
    context: &ModeLineContext,
    depth: usize,
    fill_remaining: &mut bool,
) -> String {
    let mut output = String::new();
    for value in mode_line_minor_values(i, buffer_id, mode_line_variable) {
        if *fill_remaining {
            break;
        }
        output.push_str(&format_mode_line_value(
            i,
            buffer_id,
            &value,
            context,
            depth + 1,
            fill_remaining,
        ));
    }
    output
}

pub(super) fn format_mode_line_value(
    i: &Interp,
    buffer_id: usize,
    value: &Value,
    context: &ModeLineContext,
    depth: usize,
    fill_remaining: &mut bool,
) -> String {
    if depth > 32 || *fill_remaining {
        return String::new();
    }
    match value {
        Value::Nil => String::new(),
        Value::Str(string) => {
            format_mode_line_string(i, buffer_id, string, context, fill_remaining)
        }
        Value::Int(_) | Value::Float(_) => {
            let output = match value {
                Value::Int(number) => number.to_string(),
                Value::Float(number) => number.to_string(),
                _ => unreachable!(),
            };
            if let Some(properties) = context.properties.borrow_mut().as_mut() {
                properties.characters.extend(std::iter::repeat_n(
                    ModeLineCharacterProperties::default(),
                    output.chars().count(),
                ));
            }
            output
        }
        Value::Sym(symbol) => {
            if i.symbol_name(*symbol) == "mode-line-minor-modes" {
                return format_mode_line_minor_modes(
                    i,
                    buffer_id,
                    context,
                    depth + 1,
                    fill_remaining,
                );
            }
            let Some(value) = mode_line_variable(i, buffer_id, &i.symbol_name(*symbol)) else {
                return String::new();
            };
            if matches!(value, Value::Sym(id) if id == *symbol) {
                return String::new();
            }
            let start = (i.symbol_name(*symbol) == "mode-line-buffer-identification")
                .then(|| {
                    context
                        .properties
                        .borrow()
                        .as_ref()
                        .map(|properties| properties.characters.len())
                })
                .flatten();
            let output =
                format_mode_line_value(i, buffer_id, &value, context, depth + 1, fill_remaining);
            if let Some(start) = start
                && let Some(properties) = context.properties.borrow_mut().as_mut()
            {
                for character in properties.characters.iter_mut().skip(start) {
                    character.buffer_identification = true;
                }
            }
            output
        }
        Value::Cons(_) => {
            let Ok(elements) = value.list_to_vec() else {
                return String::new();
            };
            if elements.is_empty() {
                return String::new();
            }
            if let Value::Sym(head) = &elements[0] {
                match i.symbol_name(*head).as_str() {
                    ":eval" => return String::new(),
                    ":propertize" => {
                        let start = context
                            .properties
                            .borrow()
                            .as_ref()
                            .map(|p| p.characters.len());
                        let output = elements.get(1).map_or_else(String::new, |body| {
                            format_mode_line_value(
                                i,
                                buffer_id,
                                body,
                                context,
                                depth + 1,
                                fill_remaining,
                            )
                        });
                        if let Some(start) = start
                            && let Some(properties) = context.properties.borrow_mut().as_mut()
                        {
                            let property = |name| {
                                let property = i.q_soft(name)?;
                                elements
                                    .get(2..)
                                    .unwrap_or_default()
                                    .chunks_exact(2)
                                    .find(
                                        |pair| matches!(pair[0], Value::Sym(id) if id == property),
                                    )
                                    .map(|pair| &pair[1])
                            };
                            let help = property("help-echo")
                                .and_then(|value| help_echo_text(i, value.clone()));
                            let local_map = property("local-map");
                            let identification = local_map
                                .map(|value| mode_line_identification_map(i, buffer_id, value));
                            let disable_buffer_identification =
                                local_map.is_some_and(Value::is_nil);
                            let pointer =
                                property("pointer").map(|value| mode_line_pointer_shape(i, value));
                            let mouse_face = property("mouse-face")
                                .filter(|value| value.truthy())
                                .cloned();
                            let display = property("display");
                            for character in properties.characters[start..]
                                .iter_mut()
                                .chain(properties.fill.iter_mut())
                            {
                                // The innermost :propertize supplies the whole property list.
                                if character.propertized {
                                    continue;
                                }
                                character.propertized = true;
                                if let Some((help, inhibit_substitution)) = &help {
                                    character.help = Some(help.clone());
                                    character.inhibit_substitution = *inhibit_substitution;
                                }
                                if let Some(identification) = identification {
                                    character.identification = identification;
                                }
                                if let Some(local_map) = local_map {
                                    character.local_map = local_map.truthy();
                                }
                                if disable_buffer_identification {
                                    character.buffer_identification = false;
                                }
                                if let Some(pointer) = pointer {
                                    character.pointer = pointer;
                                }
                                if let Some(mouse_face) = &mouse_face {
                                    character.mouse_face = Some(mouse_face.clone());
                                }
                                if !context.lisp_output && let Some(display) = display {
                                    character.display = display.truthy().then(|| display.clone());
                                }
                                if context.lisp_output {
                                    for pair in elements[2..].chunks_exact(2) {
                                        if let Some(existing) = character
                                            .lisp_properties
                                            .chunks_exact_mut(2)
                                            .find(|entry| crate::lisp::eq_values(&entry[0], &pair[0]))
                                        {
                                            existing[1] = pair[1].clone();
                                        } else {
                                            character.lisp_properties.extend_from_slice(pair);
                                        }
                                    }
                                }
                            }
                        }
                        return output;
                    }
                    _ => {}
                }
                if elements.len() > 1 {
                    let condition = mode_line_variable(i, buffer_id, &i.symbol_name(*head))
                        .unwrap_or(Value::Nil)
                        .truthy();
                    let branch = elements.get(if condition { 1 } else { 2 });
                    return branch.map_or_else(String::new, |body| {
                        format_mode_line_value(
                            i,
                            buffer_id,
                            body,
                            context,
                            depth + 1,
                            fill_remaining,
                        )
                    });
                }
            }
            let start = if matches!(elements[0], Value::Int(_)) {
                1
            } else {
                0
            };
            let width = elements[0].int();
            let property_start = width
                .and_then(|_| context.properties.borrow().as_ref().map(|props| props.characters.len()))
                .unwrap_or(0);
            let mut output = String::new();
            for element in &elements[start..] {
                if *fill_remaining {
                    break;
                }
                output.push_str(&format_mode_line_value(
                    i,
                    buffer_id,
                    element,
                    context,
                    depth + 1,
                    fill_remaining,
                ));
            }
            if let Some(width) = width {
                let limit = width.unsigned_abs().min(i32::MAX as u128) as usize;
                if width < 0 {
                    let mut columns = 0usize;
                    let tab_width = context.tab_width.max(1);
                    if let Some(end) = output.char_indices().find_map(|(offset, character)| {
                        let advance = if character == '\t' {
                            tab_width - columns % tab_width
                        } else {
                            display_char_width(character)
                        };
                        columns += advance;
                        (columns > limit).then_some(offset)
                    }) {
                        output.truncate(end);
                    }
                } else {
                    let limit = if context.lisp_output { limit } else { limit.min(context.window_columns) };
                    let columns = display_columns(&output.as_str().into(), context.tab_width.max(1));
                    let padding = limit.saturating_sub(columns);
                    if output.try_reserve(padding).is_ok() {
                        output.extend(std::iter::repeat_n(' ', padding));
                    }
                }
                if let Some(props) = context.properties.borrow_mut().as_mut() {
                    props.characters.resize_with(
                        property_start + output.chars().count(),
                        ModeLineCharacterProperties::default,
                    );
                }
            }
            output
        }
        Value::Vec(vector) => {
            let mut output = String::new();
            for element in vector.borrow().iter() {
                if *fill_remaining {
                    break;
                }
                output.push_str(&format_mode_line_value(
                    i,
                    buffer_id,
                    element,
                    context,
                    depth + 1,
                    fill_remaining,
                ));
            }
            output
        }
        _ => String::new(),
    }
}

fn menu_key_name(i: &Interp, key: &Value) -> String {
    match key {
        Value::Sym(symbol) => i.symbol_name(*symbol),
        Value::Int(code) => char::from_u32(*code as u32)
            .map(|character| character.to_string())
            .unwrap_or_else(|| code.to_string()),
        _ => i.princ_to_string(key).to_unicode_lossy(),
    }
}

/// GNU keyboard.c's separator names, including empty/single-dash compatibility.
pub(super) fn menu_separator_name_p(label: &str) -> bool {
    // GNU passes a C string to the native menu constructor.
    let label = label.split('\0').next().unwrap_or_default();
    label.bytes().all(|byte| byte == b'-')
        || matches!(
            label.strip_prefix("--"),
            Some(
                "space"
                    | "no-line"
                    | "single-line"
                    | "double-line"
                    | "single-dashed-line"
                    | "double-dashed-line"
                    | "shadow-etched-in"
                    | "shadow-etched-out"
                    | "shadow-etched-in-dash"
                    | "shadow-etched-out-dash"
                    | "shadow-double-etched-in"
                    | "shadow-double-etched-out"
                    | "shadow-double-etched-in-dash"
                    | "shadow-double-etched-out-dash"
            )
        )
}

pub(super) fn menu_label_and_definition(
    i: &Interp,
    key: &Value,
    definition: &Value,
) -> (String, Value, bool) {
    let fallback = menu_key_name(i, key);
    if let Value::Cons(cell) = definition {
        let head = cell.borrow().car.clone();
        if let Value::Str(label) = &head {
            let label = label.borrow().to_unicode_lossy();
            let separator = menu_separator_name_p(&label);
            return (label, cell.borrow().cdr.clone(), separator);
        }
        if matches!(head, Value::Sym(symbol) if i.symbol_name(symbol) == "menu-item") {
            if let Ok(items) = definition.list_to_vec() {
                let label = items
                    .get(1)
                    .and_then(|value| match value {
                        Value::Str(label) => Some(label.borrow().to_unicode_lossy()),
                        _ => None,
                    })
                    .unwrap_or_else(|| fallback.clone());
                let definition = items.get(2).cloned().unwrap_or(Value::Nil);
                let separator = menu_separator_name_p(&label);
                return (label, definition, separator);
            }
        }
    }
    if let Value::Str(label) = definition {
        let label = label.borrow().to_unicode_lossy();
        if menu_separator_name_p(&label) {
            return (label, Value::Nil, true);
        }
    }
    (fallback, definition.clone(), false)
}

pub(super) fn menu_keymap_from_definition(
    i: &Interp,
    definition: &Value,
    depth: usize,
) -> Option<Value> {
    if depth > 16 {
        return None;
    }
    if crate::editor::is_keymap(i, definition) {
        return Some(definition.clone());
    }
    match definition {
        Value::Sym(symbol) => {
            let value = i.symbol_value(*symbol);
            if crate::editor::is_keymap(i, &value) {
                return Some(value);
            }
            let function = i.symbol_function(*symbol);
            crate::editor::is_keymap(i, &function).then_some(function)
        }
        Value::Cons(cell) => {
            let (head, tail) = {
                let cell = cell.borrow();
                (cell.car.clone(), cell.cdr.clone())
            };
            if matches!(head, Value::Str(_)) {
                return menu_keymap_from_definition(i, &tail, depth + 1);
            }
            if matches!(head, Value::Sym(symbol) if i.symbol_name(symbol) == "menu-item")
                && let Ok(items) = definition.list_to_vec()
            {
                return items
                    .get(2)
                    .and_then(|definition| menu_keymap_from_definition(i, definition, depth + 1));
            }
            None
        }
        _ => None,
    }
}

fn render_menu_bar(i: &Interp) -> Vec<GridMenu> {
    i.native_menus.clone()
}

fn tool_bar_wrap_marker_p(i: &Interp, definition: &Value) -> bool {
    let Some(menu_item) = i.q_soft("menu-item") else {
        return false;
    };
    let Some(wrap) = i.q_soft(":wrap") else {
        return false;
    };
    let Ok(parts) = definition.list_to_vec() else {
        return false;
    };
    if !matches!(parts.first(), Some(Value::Sym(symbol)) if *symbol == menu_item) {
        return false;
    }
    let properties = Value::list(parts.into_iter().skip(3).collect());
    crate::lisp::eval::plist_get(&properties, wrap).truthy()
}

fn fallback_tool_bar_items(
    i: &Interp,
    map: &Value,
) -> Vec<super::menu_commands::PreparedToolBarItem> {
    let mut items = Vec::new();
    let mut wrap_pending = false;
    for (key, definition) in crate::editor::keymap_own_bindings(i, map) {
        if tool_bar_wrap_marker_p(i, &definition) {
            wrap_pending = true;
            continue;
        }
        let (mut label, command, separator) = menu_label_and_definition(i, &key, &definition);
        let name = match command {
            Value::Sym(symbol) if i.fbound_p(symbol) => Some(i.symbol_name(symbol)),
            _ if separator => None,
            _ => continue,
        };
        if let Ok(parts) = definition.list_to_vec() {
            let properties = Value::list(parts.into_iter().skip(3).collect());
            if let Some(property) = i.q_soft(":label")
                && let Value::Str(value) = crate::lisp::eval::plist_get(&properties, property)
            {
                label = value.borrow().to_unicode_lossy();
            }
        }
        if wrap_pending {
            if items
                .iter()
                .any(|item: &super::menu_commands::PreparedToolBarItem| !item.item.separator)
            {
                items.push(super::menu_commands::PreparedToolBarItem::row_break());
            }
            wrap_pending = false;
        }
        items.push(super::menu_commands::PreparedToolBarItem {
            item: GridMenuItem {
                label,
                help: None,
                command: name,
                command_id: None,
                items: Vec::new(),
                separator,
                checked: false,
                key_hint: None,
            },
            image: None,
        });
    }
    items
}

pub(crate) fn tool_bar_rows_for_frame(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    frame_height: usize,
) -> usize {
    if !crate::editor::frame_is_graphical(i, frame)
        || frame.borrow().minibuffer_only()
        || crate::editor::ns_frame::has_native_layout(frame)
    {
        return 0;
    }
    let configured = crate::editor::frame_parameter_positive_size(i, frame, "tool-bar-lines", 0);
    let frame_id = frame.borrow().id;
    // An empty separator in a prepared toolbar snapshot marks a secondary row.
    let wrapped_rows = if let Some(items) = i.native_menu_commands.tool_bar(frame_id) {
        items
            .iter()
            .filter(|item| item.item.separator && item.item.label.is_empty())
            .count()
    } else if let Some(map_id) = i.q_soft("tool-bar-map") {
        let buffer_id = frame.borrow().selected.borrow().buffer;
        let map = i
            .buffer_local_toplevel_value(map_id, buffer_id)
            .or_else(|| i.default_toplevel_value(map_id))
            .unwrap_or(Value::Nil);
        fallback_tool_bar_items(i, &map)
            .iter()
            .filter(|item| item.item.separator && item.item.label.is_empty())
            .count()
    } else {
        0
    };
    configured
        .saturating_add(wrapped_rows)
        .min(frame_height.saturating_sub(1))
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameChromeRows {
    pub tool_bar_rows: usize,
    pub tab_bar_rows: usize,
    pub top_rows: usize,
    pub bottom_rows: usize,
    pub tool_bar_at_bottom: bool,
    pub tab_bar_at_bottom: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameChromeLayout {
    pub tool_bar_rows: usize,
    pub tab_bar_rows: usize,
    pub tab_bar_pixels: usize,
    pub top_rows: usize,
    pub bottom_rows: usize,
    pub top_pixels: usize,
    pub bottom_pixels: usize,
    pub tool_bar_at_bottom: bool,
    pub tab_bar_at_bottom: bool,
}

/// Geometry reserved for frame bars around the shared window tree.
pub(crate) fn frame_chrome_rows(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    frame_height: usize,
) -> FrameChromeRows {
    let graphical = crate::editor::frame_is_graphical(i, frame);
    let tool_bar_rows = tool_bar_rows_for_frame(i, frame, frame_height);
    let tab_bar_rows = if graphical {
        let lines = if crate::editor::ns_frame::has_native_layout(frame) {
            crate::editor::ns_frame::tab_bar_size(i, frame).rows
        } else {
            crate::editor::frame_parameter_positive_size(i, frame, "tab-bar-lines", 0)
        };
        lines.min(frame_height.saturating_sub(1 + tool_bar_rows))
    } else {
        0
    };
    let parameters = frame.borrow().params.clone();
    let tab_bar_at_bottom = i.q_soft("tab-bar-position").is_some_and(|property| {
        matches!(
            crate::lisp::eval::plist_get(&parameters, property),
            Value::Sym(position) if i.symbol_name(position) == "bottom"
        )
    });
    let tool_bar_at_bottom = i.q_soft("tool-bar-position").is_some_and(|property| {
        matches!(
            crate::lisp::eval::plist_get(&parameters, property),
            Value::Sym(position) if i.symbol_name(position) == "bottom"
        )
    });
    let (top_rows, bottom_rows) = if tool_bar_at_bottom {
        if tab_bar_at_bottom {
            (0, tool_bar_rows.saturating_add(tab_bar_rows))
        } else {
            (tab_bar_rows, tool_bar_rows)
        }
    } else {
        (tool_bar_rows.saturating_add(tab_bar_rows), 0)
    };
    FrameChromeRows {
        tool_bar_rows,
        tab_bar_rows,
        top_rows,
        bottom_rows,
        tool_bar_at_bottom,
        tab_bar_at_bottom,
    }
}

pub(crate) fn frame_chrome_layout(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    frame_height: usize,
) -> FrameChromeLayout {
    let rows = frame_chrome_rows(i, frame, frame_height);
    let char_height = crate::editor::frame_char_height(i, frame).max(1);
    let tab_bar_pixels = if crate::editor::ns_frame::has_native_layout(frame) {
        let size = crate::editor::ns_frame::tab_bar_size(i, frame);
        size.pixels.saturating_mul(rows.tab_bar_rows) / size.rows.max(1)
    } else {
        rows.tab_bar_rows.saturating_mul(char_height)
    };
    let tool_bar_pixels = tool_bar_pixel_height_for_frame(i, frame, rows.tool_bar_rows);
    let (top_pixels, bottom_pixels) = if rows.tool_bar_at_bottom {
        if rows.tab_bar_at_bottom {
            (
                0,
                tool_bar_pixels.saturating_add(tab_bar_pixels),
            )
        } else {
            (tab_bar_pixels, tool_bar_pixels)
        }
    } else {
        (tool_bar_pixels.saturating_add(tab_bar_pixels), 0)
    };
    FrameChromeLayout {
        tool_bar_rows: rows.tool_bar_rows,
        tab_bar_rows: rows.tab_bar_rows,
        tab_bar_pixels,
        top_rows: rows.top_rows,
        bottom_rows: rows.bottom_rows,
        top_pixels,
        bottom_pixels,
        tool_bar_at_bottom: rows.tool_bar_at_bottom,
        tab_bar_at_bottom: rows.tab_bar_at_bottom,
    }
}

pub(crate) fn tool_bar_pixel_height_for_frame(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    rows: usize,
) -> usize {
    let (frame_id, width) = {
        let frame = frame.borrow();
        (frame.id, frame.width)
    };
    let cell_width = crate::editor::frame_char_width(i, frame).max(1);
    let mut row_heights = vec![crate::editor::frame_char_height(i, frame).max(1); rows];
    let Some(items) = i.native_menu_commands.tool_bar(frame_id) else {
        return row_heights.into_iter().fold(0, usize::saturating_add);
    };

    let mut row = 0usize;
    let mut column = 0usize;
    for prepared in items {
        let binding = &prepared.item;
        if binding.separator {
            if binding.label.is_empty() {
                row = row.saturating_add(1);
                column = 0;
            } else {
                column = column.saturating_add(1);
            }
            continue;
        }

        let label_width = binding
            .label
            .chars()
            .map(display_char_width)
            .sum::<usize>()
            .max(1);
        let image_width = prepared.image.as_ref().map(|image| image.width.unwrap_or(24));
        let image_height = prepared.image.as_ref().map(|image| image.height.unwrap_or(24));
        let image_columns = image_width.map(|pixels| pixels.div_ceil(cell_width));
        let button_width = image_columns
            .map(|columns| columns.saturating_add(2))
            .unwrap_or_else(|| label_width.saturating_add(2))
            .min(width.max(1));
        if column.saturating_add(button_width) > width {
            row = row.saturating_add(1);
            column = 0;
        }
        if row >= rows || width == 0 {
            break;
        }
        if let Some(image_height) = image_height {
            row_heights[row] = row_heights[row].max(image_height);
        }
        column = column.saturating_add(button_width).saturating_add(1);
    }

    row_heights.into_iter().fold(0, usize::saturating_add)
}

fn render_tool_bar(
    i: &Interp,
    frame: &crate::editor::Frame,
    width: usize,
    rows: usize,
    row_offset: usize,
    cell_width: usize,
    default_style: CellStyle,
    faces: &mut FaceCtx,
    screen: &mut [Vec<ScreenCell>],
    row_heights: &mut [usize],
    help_echoes: &mut Vec<GridHelpEcho>,
    images: &mut Vec<GridImage>,
) -> Vec<GridToolBarItem> {
    let mut background = faces.builtin(i, "tool-bar", 0).finish();
    if background.fg.is_none() {
        background.fg = default_style.fg;
    }
    if background.bg.is_none() {
        background.bg = default_style.bg.or(Some(CellColor(0x33, 0x36, 0x3a)));
    }
    for row in screen.iter_mut().skip(row_offset).take(rows) {
        for cell in row {
            *cell = ScreenCell {
                chars: Vec::new(),
                style: background,
                occupied: true,
                continuation: false,
            };
        }
    }
    let Some(map_id) = i.q_soft("tool-bar-map") else {
        return Vec::new();
    };
    let map = i
        .buffer_local_toplevel_value(map_id, frame.selected.borrow().buffer)
        .or_else(|| i.default_toplevel_value(map_id))
        .unwrap_or(Value::Nil);
    let mut items = Vec::new();
    let mut row = 0usize;
    let mut column = 0usize;
    // Unprepared symbol maps retain the legacy read-only rendering path.
    let fallback;
    let bindings = if let Some(items) = i.native_menu_commands.tool_bar(frame.id) {
        items
    } else {
        fallback = fallback_tool_bar_items(i, &map);
        &fallback
    };
    for prepared in bindings {
        let binding = &prepared.item;
        let label = &binding.label;
        let separator = binding.separator;
        if separator {
            if label.is_empty() {
                row = row.saturating_add(1);
                column = 0;
            } else {
                column = column.saturating_add(1);
            }
            continue;
        }
        let label_width = label.chars().map(display_char_width).sum::<usize>().max(1);
        let image_width = prepared
            .image
            .as_ref()
            .map(|image| image.width.unwrap_or(24));
        let image_height = prepared
            .image
            .as_ref()
            .map(|image| image.height.unwrap_or(24));
        let image_columns = image_width.map(|pixels| pixels.div_ceil(cell_width.max(1)));
        let button_width = image_columns
            .map(|columns| columns.saturating_add(2))
            .unwrap_or_else(|| label_width.saturating_add(2))
            .min(width.max(1));
        if column.saturating_add(button_width) > width {
            row = row.saturating_add(1);
            column = 0;
        }
        if row >= rows || width == 0 {
            break;
        }
        let button_text = if prepared.image.is_some() {
            " ".repeat(button_width)
        } else {
            format!(" {label} ")
        };
        let text = fit_text_to_cells_with_tab_width(&button_text, button_width, 8).0;
        let enabled = binding.command.is_some() || binding.command_id.is_some();
        let mut button_style = background;
        if !enabled {
            let disabled_foreground = faces.builtin(i, "shadow", 0).finish().fg;
            let foreground = button_style.fg;
            button_style.fg = disabled_foreground
                .filter(|disabled| Some(*disabled) != foreground)
                .or_else(|| {
                    foreground.zip(button_style.bg).map(|(foreground, background)| {
                        CellColor(
                            ((foreground.0 as u16 + background.0 as u16) / 2) as u8,
                            ((foreground.1 as u16 + background.1 as u16) / 2) as u8,
                            ((foreground.2 as u16 + background.2 as u16) / 2) as u8,
                        )
                    })
                })
                .or(foreground);
        }
        button_style.box_style = Some(BoxStyle {
            vertical_width: 1,
            horizontal_width: 1,
            color: background.fg,
            kind: BoxStyleKind::Released,
        });
        let cell_styles = vec![button_style; button_width];
        let character_styles = text.chars().map(|_| button_style).collect::<Vec<_>>();
        let screen_row_index = row_offset.saturating_add(row);
        if let Some(screen_row) = screen.get_mut(screen_row_index) {
            place_text_row(screen_row, column, &text, &cell_styles, &character_styles, false);
        }
        if let (Some(image), Some(image_width), Some(image_height)) =
            (&prepared.image, image_width, image_height)
        {
            if let Some(row_height) = row_heights.get_mut(screen_row_index) {
                *row_height = (*row_height).max(image_height);
            }
            let image_columns = image_width.div_ceil(cell_width.max(1));
            let mut image = image.clone();
            image.row = screen_row_index;
            image.column = column.saturating_add(button_width.saturating_sub(image_columns) / 2);
            images.push(image);
        }
        if let Some(help) = &binding.help {
            push_help_echo(
                help_echoes,
                GridHelpEcho {
                    row: screen_row_index,
                    left: column,
                    width: button_width,
                    text: help.clone(),
                    inhibit_substitution: false,
                    source: None,
                },
            );
        }
        items.push(GridToolBarItem {
            row: screen_row_index,
            byte_range: None,
            left: column,
            width: button_width,
            enabled,
            command: binding.command.clone().unwrap_or_default(),
            command_id: binding.command_id.clone(),
        });
        column = column.saturating_add(button_width).saturating_add(1);
    }
    items
}

fn tab_entry_parameter(i: &Interp, entry: &Value, name: &str) -> Value {
    let Some(property) = i.q_soft(name) else {
        return Value::Nil;
    };
    let Ok(items) = entry.list_to_vec() else {
        return Value::Nil;
    };
    items
        .into_iter()
        .find_map(|item| {
            let Value::Cons(cell) = item else {
                return None;
            };
            let cell = cell.borrow();
            matches!(cell.car, Value::Sym(symbol) if symbol == property)
                .then(|| cell.cdr.clone())
        })
        .unwrap_or(Value::Nil)
}

fn tab_bar_button_face(current: bool) -> &'static str {
    if current { "tab-bar-tab" } else { "tab-bar-tab-inactive" }
}

fn render_prepared_tab_bar(
    i: &Interp,
    prepared: &[super::menu_commands::PreparedTabBarItem],
    width: usize,
    rows: usize,
    row_offset: usize,
    tty: bool,
    native_ns: bool,
    default_style: CellStyle,
    faces: &mut FaceCtx,
    screen: &mut [Vec<ScreenCell>],
) -> Vec<GridTabBarItem> {
    let mut background = faces.builtin(i, "tab-bar", 0).finish();
    if background.fg.is_none() {
        background.fg = default_style.fg;
    }
    if background.bg.is_none() {
        background.bg = default_style.bg.or(Some(CellColor(0x2d, 0x30, 0x33)));
    }
    let close_button = mode_line_variable(i, i.current_buffer, "tab-bar-close-button")
        .and_then(|value| match value {
            Value::Str(text) => Some(text.borrow().to_unicode_lossy()),
            _ => None,
        })
        .unwrap_or_else(|| " ×".to_owned());
    let close_width = close_button.chars().map(display_char_width).sum::<usize>();
    let close_entries = prepared
        .iter()
        .filter_map(|item| item.close.then_some(item.tab_index).flatten())
        .collect::<HashSet<_>>();
    let mut items = Vec::new();
    let mut row = 0usize;
    let mut column = 0usize;
    let mut previous_tab: Option<(usize, usize, usize, usize, i128)> = None;

    for prepared in prepared {
        let item = &prepared.item;
        if prepared.close {
            if let Some((tab_row, tab_left, tab_width, tab_close_width, tab_index)) = previous_tab
                && prepared.tab_index == Some(tab_index)
                && tab_close_width > 0
            {
                items.push(GridTabBarItem {
                    row: tab_row,
                    byte_range: None,
                    left: tab_left.saturating_add(tab_width.saturating_sub(tab_close_width)),
                    width: tab_close_width,
                    command: item
                        .command
                        .clone()
                        .unwrap_or_else(|| "tab-bar-close-tab".to_owned()),
                    command_id: item.command_id.clone(),
                    argument: prepared.argument.or(Some(tab_index)),
                });
            }
            continue;
        }
        let label = &item.label;
        let label_width = label.chars().map(display_char_width).sum::<usize>();
        let tab_close_width = if prepared.tab_index.is_some() && label.ends_with(&close_button) {
            close_width
        } else {
            0
        };
        let button_width = if tty {
            label_width.min(width.saturating_sub(column))
        } else {
            label_width.saturating_add(2).min(width.max(1))
        };
        if !tty && column.saturating_add(button_width) > width {
            row = row.saturating_add(1);
            column = 0;
        }
        if row >= rows || column >= width {
            break;
        }
        let mut style = if prepared.button {
            faces
                .builtin(i, tab_bar_button_face(prepared.current), 0)
                .finish()
        } else {
            background
        };
        if style.fg.is_none() {
            style.fg = background.fg;
        }
        if style.bg.is_none() {
            style.bg = background.bg;
        }
        if prepared.button && !native_ns {
            style.box_style = Some(BoxStyle {
                vertical_width: 1,
                horizontal_width: 1,
                color: style.fg,
                kind: BoxStyleKind::Released,
            });
        }
        let text = if prepared.button && !tty {
            format!(" {label} ")
        } else {
            label.clone()
        };
        let text = fit_text_to_cells_with_tab_width(&text, button_width, 8).0;
        let cell_styles = vec![style; button_width];
        let character_styles = text.chars().map(|_| style).collect::<Vec<_>>();
        let screen_row = row_offset.saturating_add(row);
        if let Some(screen_row) = screen.get_mut(screen_row) {
            place_text_row(screen_row, column, &text, &cell_styles, &character_styles, false);
        }
        let selectable_tab = !prepared.close && prepared.tab_index.is_some();
        if item.command.is_some() || item.command_id.is_some() || selectable_tab {
            let selection_width = if tab_close_width > 0 {
                button_width.saturating_sub(tab_close_width)
            } else {
                button_width
            };
            if selection_width > 0 {
                items.push(GridTabBarItem {
                    row: screen_row,
                    byte_range: None,
                    left: column,
                    width: selection_width,
                    command: item.command.clone().unwrap_or_else(|| {
                        if selectable_tab {
                            "tab-bar-select-tab".to_owned()
                        } else {
                            String::new()
                        }
                    }),
                    command_id: item.command_id.clone(),
                    argument: prepared.argument.or_else(|| {
                        selectable_tab.then_some(prepared.tab_index).flatten()
                    }),
                });
            }
        }
        if tab_close_width > 0
            && let Some(tab_index) = prepared.tab_index
            && !close_entries.contains(&tab_index)
        {
            items.push(GridTabBarItem {
                row: screen_row,
                byte_range: None,
                left: column.saturating_add(button_width.saturating_sub(tab_close_width)),
                width: tab_close_width,
                command: "tab-bar-close-tab".to_owned(),
                command_id: None,
                argument: Some(tab_index),
            });
        }
        if let Some(tab_index) = prepared.tab_index
            && !prepared.close
        {
            previous_tab = Some((screen_row, column, button_width, tab_close_width, tab_index));
        }
        column = column.saturating_add(button_width).saturating_add(usize::from(!tty));
    }
    items
}

fn render_tab_bar(
    i: &Interp,
    frame_id: usize,
    frame_params: &Value,
    frame_buffer_id: usize,
    width: usize,
    rows: usize,
    row_offset: usize,
    tty: bool,
    native_ns: bool,
    default_style: CellStyle,
    faces: &mut FaceCtx,
    screen: &mut [Vec<ScreenCell>],
) -> Vec<GridTabBarItem> {
    let mut background = faces.builtin(i, "tab-bar", 0).finish();
    if background.fg.is_none() {
        background.fg = default_style.fg;
    }
    if background.bg.is_none() {
        background.bg = default_style.bg.or(Some(CellColor(0x2d, 0x30, 0x33)));
    }
    for row in screen.iter_mut().skip(row_offset).take(rows) {
        for cell in row {
            *cell = ScreenCell {
                chars: Vec::new(),
                style: background,
                occupied: true,
                continuation: false,
            };
        }
    }

    if let Some(prepared) = i.native_menu_commands.tab_bar(frame_id) {
        return render_prepared_tab_bar(
            i,
            prepared,
            width,
            rows,
            row_offset,
            tty,
            native_ns,
            default_style,
            faces,
            screen,
        );
    }

    let tabs = i
        .q_soft("tabs")
        .map(|property| crate::lisp::eval::plist_get(frame_params, property))
        .and_then(|value| value.list_to_vec().ok())
        .unwrap_or_default();
    let tab_count = tabs.len().max(1);
    let close_setting = mode_line_variable(i, frame_buffer_id, "tab-bar-close-button-show")
        .unwrap_or(Value::Nil);
    let close_button = mode_line_variable(i, frame_buffer_id, "tab-bar-close-button")
        .and_then(|value| match value {
            Value::Str(text) => Some(text.borrow().to_unicode_lossy()),
            _ => None,
        })
        .unwrap_or_else(|| " ×".to_owned());
    let mut items = Vec::new();
    let mut row = 0usize;
    let mut column = 0usize;

    for index in 0..tab_count {
        let tab = tabs.get(index);
        let current = tab.is_none_or(|tab| {
            matches!(tab, Value::Cons(cell)
                if matches!(cell.borrow().car, Value::Sym(symbol) if i.symbol_name(symbol) == "current-tab"))
        });
        let name = tab
            .map(|tab| tab_entry_parameter(i, tab, "name"))
            .unwrap_or_else(|| {
                i.buffers
                    .get(frame_buffer_id)
                    .map(|buffer| Value::string(buffer.borrow().name.clone()))
                    .unwrap_or(Value::Nil)
            });
        let name = match name {
            Value::Str(name) => name.borrow().to_unicode_lossy(),
            _ => format!("Tab {}", index.saturating_add(1)),
        };
        let close_visible = match &close_setting {
            Value::Nil => false,
            Value::Sym(symbol) if i.symbol_name(*symbol) == "selected" => current,
            Value::Sym(symbol) if i.symbol_name(*symbol) == "non-selected" => !current,
            _ => close_setting.truthy(),
        };
        let label_width = name
            .chars()
            .map(display_char_width)
            .sum::<usize>()
            .saturating_add(2)
            .max(3);
        let close_width = if close_visible {
            close_button.chars().map(display_char_width).sum::<usize>()
        } else {
            0
        };
        let button_width = label_width
            .saturating_add(close_width)
            .min(width.max(1));
        if column.saturating_add(button_width) > width {
            row = row.saturating_add(1);
            column = 0;
        }
        if row >= rows || width == 0 {
            break;
        }
        let mut style = faces
            .builtin(i, if current { "tab-bar-tab" } else { "tab-bar-tab-inactive" }, 0)
            .finish();
        if style.fg.is_none() {
            style.fg = background.fg;
        }
        if style.bg.is_none() {
            style.bg = background.bg;
        }
        style.box_style = Some(BoxStyle {
            vertical_width: 1,
            horizontal_width: 1,
            color: style.fg,
            kind: BoxStyleKind::Released,
        });
        let label = if close_visible {
            format!(" {name}{close_button} ")
        } else {
            format!(" {name} ")
        };
        let label = fit_text_to_cells_with_tab_width(&label, button_width, 8).0;
        let cell_styles = vec![style; button_width];
        let character_styles = label.chars().map(|_| style).collect::<Vec<_>>();
        let screen_row = row_offset.saturating_add(row);
        if let Some(screen_row) = screen.get_mut(screen_row) {
            place_text_row(screen_row, column, &label, &cell_styles, &character_styles, false);
        }
        items.push(GridTabBarItem {
            row: screen_row,
            byte_range: None,
            left: column,
            width: label_width.min(button_width),
            command: "tab-bar-select-tab".to_owned(),
            command_id: None,
            argument: Some(index.saturating_add(1) as i128),
        });
        if close_visible && close_width > 0 {
            items.push(GridTabBarItem {
                row: screen_row,
                byte_range: None,
                left: column.saturating_add(label_width.min(button_width)),
                width: close_width.min(button_width.saturating_sub(label_width.min(button_width))),
                command: "tab-bar-close-tab".to_owned(),
                command_id: None,
                argument: Some(index.saturating_add(1) as i128),
            });
        }
        column = column.saturating_add(button_width).saturating_add(1);
    }

    let new_button_show = mode_line_variable(i, frame_buffer_id, "tab-bar-new-button-show")
        .unwrap_or(Value::t())
        .truthy();
    if new_button_show && width > 0 {
        let label = mode_line_variable(i, frame_buffer_id, "tab-bar-new-button")
            .and_then(|value| match value {
                Value::Str(text) => Some(text.borrow().to_unicode_lossy()),
                _ => None,
            })
            .unwrap_or_else(|| " + ".to_owned());
        let button_width = label
            .chars()
            .map(display_char_width)
            .sum::<usize>()
            .max(1)
            .min(width);
        if column.saturating_add(button_width) > width {
            row = row.saturating_add(1);
            column = 0;
        }
        if row < rows {
            let mut style = faces.builtin(i, "tab-bar-tab-inactive", 0).finish();
            if style.fg.is_none() {
                style.fg = background.fg;
            }
            if style.bg.is_none() {
                style.bg = background.bg;
            }
            style.box_style = Some(BoxStyle {
                vertical_width: 1,
                horizontal_width: 1,
                color: style.fg,
                kind: BoxStyleKind::Released,
            });
            let label = fit_text_to_cells_with_tab_width(&label, button_width, 8).0;
            let cell_styles = vec![style; button_width];
            let character_styles = label.chars().map(|_| style).collect::<Vec<_>>();
            let screen_row = row_offset.saturating_add(row);
            if let Some(screen_row) = screen.get_mut(screen_row) {
                place_text_row(screen_row, column, &label, &cell_styles, &character_styles, false);
            }
            items.push(GridTabBarItem {
                row: screen_row,
                byte_range: None,
                left: column,
                width: button_width,
                command: "tab-bar-new-tab".to_owned(),
                command_id: None,
                argument: None,
            });
        }
    }
    items
}

fn render_popup_menu(
    i: &Interp,
    menu: &super::PopupMenu,
    pixel_position: (i128, i128),
    width: usize,
    height: usize,
    cell_width: usize,
    cell_height: usize,
    tty: bool,
    default_style: CellStyle,
    faces: &mut FaceCtx,
    screen: &mut [Vec<ScreenCell>],
    help_echoes: &mut Vec<GridHelpEcho>,
) -> Vec<GridPopupMenuItem> {
    if menu.entries.is_empty() || width < 3 || height < 3 {
        return Vec::new();
    }
    let parents = std::iter::once(None)
        .chain(menu.opened_submenus().into_iter().map(Some))
        .collect::<Vec<_>>();
    let panels = parents
        .iter()
        .map(|&parent| {
            let rows = menu.level_entries(parent);
            let base = parent.map_or(0, |parent| menu.entries[parent].depth + 1);
            let label_width = rows
                .iter()
                .map(|&index| {
                    let entry = &menu.entries[index];
                    entry.label.chars().map(display_char_width).sum::<usize>()
                        + entry.depth.saturating_sub(base) * 2
                        + usize::from(entry.submenu) * 2
                        + usize::from(entry.checked) * 2
                        + entry
                            .key_hint
                            .as_ref()
                            .map(|hint| {
                                1 + hint.chars().map(display_char_width).sum::<usize>()
                            })
                            .unwrap_or(0)
                })
                .max()
                .unwrap_or(1);
            let back_width = parent.map_or(0, |parent| {
                menu.entries[parent]
                    .label
                    .chars()
                    .map(display_char_width)
                    .sum::<usize>()
                    + 2
            });
            (
                parent,
                rows,
                label_width
                    .max(back_width)
                    .saturating_add(2)
                    .max(3)
                    .min(width),
            )
        })
        .collect::<Vec<_>>();
    // Keep as many ancestor columns as fit. On a narrow frame, a child panel
    // replaces them and provides a back action in its top border.
    let mut first = 0;
    let mut total_width = panels.iter().map(|panel| panel.2).sum::<usize>();
    while total_width > width && first + 1 < panels.len() {
        total_width -= panels[first].2;
        first += 1;
    }
    menu.focus_visible_levels(&parents[first..]);
    let mut left = usize::try_from(pixel_position.0.max(0))
        .unwrap_or(usize::MAX)
        .checked_div(cell_width.max(1))
        .unwrap_or(0)
        .min(width.saturating_sub(total_width));
    let origin_top = usize::try_from(pixel_position.1.max(0))
        .unwrap_or(usize::MAX)
        .checked_div(cell_height.max(1))
        .unwrap_or(0);
    let mut style = faces.builtin(i, "menu", 0).finish();
    if style.fg.is_none() {
        style.fg = default_style.fg;
    }
    if style.bg.is_none() {
        style.bg = default_style.bg.or(Some(CellColor(0x2e, 0x30, 0x33)));
    }
    style.box_style = Some(BoxStyle {
        vertical_width: 1,
        horizontal_width: 1,
        color: style.fg,
        kind: BoxStyleKind::Flat,
    });
    let mut selected_style = style;
    selected_style.fg = style.bg.or(Some(CellColor(0, 0, 0)));
    selected_style.bg = style.fg.or(Some(CellColor(0xee, 0xee, 0xee)));
    let disabled_style = if tty {
        style = faces.builtin(i, "tty-menu-enabled-face", 0).overlay_on(default_style);
        selected_style = faces.builtin(i, "tty-menu-selected-face", 0).overlay_on(style);
        faces.builtin(i, "tty-menu-disabled-face", 0).overlay_on(default_style)
    } else {
        style
    };
    let mut hit_items: Vec<GridPopupMenuItem> = Vec::new();
    for (level, (parent, rows, panel_width)) in panels.iter().enumerate().skip(first) {
        if rows.is_empty() {
            continue;
        }
        let panel_height = rows.len().saturating_add(2).min(height);
        let capacity = panel_height - 2;
        let offset = menu.viewport(*parent).0;
        menu.set_viewport(*parent, offset, capacity);
        if let Some(&Some(next)) = parents.get(level + 1) {
            menu.ensure_visible(*parent, next);
        } else if let Some(selected) = menu.highlighted().filter(|index| rows.contains(index)) {
            menu.ensure_visible(*parent, selected);
        }
        let offset = menu.viewport(*parent).0;
        let anchor = if level > first {
            let Some(parent_row) = hit_items.iter().rfind(|item| item.selection == *parent) else {
                break;
            };
            parent_row.row.saturating_sub(1)
        } else {
            origin_top
        };
        let top = anchor.min(height.saturating_sub(panel_height));
        for row_index in top..top + panel_height {
            if let Some(row) = screen.get_mut(row_index) {
                for cell in row.iter_mut().skip(left).take(*panel_width) {
                    *cell = ScreenCell {
                        chars: Vec::new(),
                        style,
                        occupied: true,
                        continuation: false,
                    };
                }
            }
        }
        let mut painted_rows = Vec::new();
        if level == first && first != 0 {
            painted_rows.push((top, parent.unwrap(), true));
        }
        painted_rows.extend(
            rows.iter()
                .copied()
                .skip(offset)
                .take(capacity)
                .enumerate()
                .map(|(line, index)| (top + line + 1, index, false)),
        );
        let base = parent.map_or(0, |parent| menu.entries[parent].depth + 1);
        for (row_index, index, back) in painted_rows {
            let item = &menu.entries[index];
            let label = if back {
                format!("‹ {}", item.label)
            } else if item.separator {
                "─".repeat(panel_width.saturating_sub(2))
            } else {
                format!(
                    "{}{}{}{}",
                    " ".repeat(item.depth.saturating_sub(base) * 2),
                    if item.checked { "✓ " } else { "" },
                    item.label,
                    if item.submenu { " ▸" } else { "" }
                )
            };
            let available_width = panel_width.saturating_sub(2);
            let text = if !back
                && !item.separator
                && let Some(hint) = &item.key_hint
            {
                let hint = format!(" {hint}");
                let hint_width = hint.chars().map(display_char_width).sum::<usize>();
                let label = fit_text_to_cells_with_tab_width(
                    &label,
                    available_width.saturating_sub(hint_width),
                    8,
                )
                .0;
                let label_width = label.chars().map(display_char_width).sum::<usize>();
                let padding = available_width.saturating_sub(label_width + hint_width);
                format!("{label}{}{hint}", " ".repeat(padding))
            } else {
                label
            };
            let text = fit_text_to_cells_with_tab_width(&text, available_width, 8).0;
            let row_style = if !back && menu.highlighted() == Some(index) {
                selected_style
            } else if !back && item.value.is_none() && !item.submenu {
                disabled_style
            } else {
                style
            };
            let cell_styles = vec![row_style; panel_width.saturating_sub(2)];
            let char_styles = text.chars().map(|_| row_style).collect::<Vec<_>>();
            if let Some(row) = screen.get_mut(row_index) {
                place_text_row(row, left + 1, &text, &cell_styles, &char_styles, false);
            }
            if !back
                && !item.separator
                && let Some(help) = &item.help
            {
                push_help_echo(
                    help_echoes,
                    GridHelpEcho {
                        row: row_index,
                        left: left + 1,
                        width: available_width,
                        text: help.clone(),
                        inhibit_substitution: true,
                        source: None,
                    },
                );
            }
            hit_items.push(GridPopupMenuItem {
                menu_id: menu.id,
                parent: *parent,
                selection: (back || item.submenu || item.value.is_some()).then_some(index),
                row: row_index,
                left: left + 1,
                width: panel_width.saturating_sub(2),
                byte_range: None,
                command: if back || item.separator || item.submenu {
                    None
                } else {
                    item.command.clone()
                },
            });
        }
        left += panel_width;
    }
    hit_items
}

fn row_top_from_heights(row_heights: &[usize], default_height: usize, row: usize) -> usize {
    (0..row).fold(0usize, |top, index| {
        top.saturating_add(row_heights.get(index).copied().unwrap_or(default_height))
    })
}

fn scroll_thumb(
    track_length: usize,
    total: usize,
    visible: usize,
    offset: usize,
    minimum_size: usize,
) -> Option<(usize, usize)> {
    if track_length == 0 || visible == 0 || total == 0 {
        return None;
    }
    let max_offset = total.saturating_sub(visible);
    let thumb_size = if max_offset == 0 {
        track_length
    } else {
        track_length
            .saturating_mul(visible)
            .checked_div(total)
            .unwrap_or(0)
            .max(minimum_size)
            .min(track_length)
    };
    let travel = track_length.saturating_sub(thumb_size);
    let thumb_start = if max_offset == 0 {
        0
    } else {
        travel
            .saturating_mul(offset.min(max_offset))
            .checked_div(max_offset)
            .unwrap_or(0)
    };
    Some((thumb_start, thumb_size))
}

struct RenderedRow {
    text: String,
    cell_attrs: Vec<CellStyle>,
    char_attrs: Vec<CellStyle>,
    source_offsets: Vec<usize>,
    source_columns: Vec<usize>,
    cell_offsets: Vec<usize>,
    visible_columns: usize,
    leading_tab_columns: usize,
    padding_char_start: usize,
    stretches: Vec<RenderedStretch>,
    images: Vec<RenderedImage>,
    object_hits: Vec<GridInputObjectHit>,
    display_cursors: Vec<(usize, usize, usize)>,
    compositions: Vec<RenderedComposition>,
    fringes: Vec<RenderedFringe>,
    pixel_width: bool,
    display_text: bool,
    prefix_characters: usize,
    clipped_right: bool,
}

struct RenderedStretch {
    columns: Range<usize>,
    characters: Range<usize>,
    source_index: usize,
    spec: Value,
    tab_width: Option<usize>,
    character: char,
    style: CellStyle,
}

struct MeasuredStretch {
    columns: Range<usize>,
    width: usize,
}

struct RowWidths {
    extents: (usize, usize),
    advances: Vec<usize>,
    stretches: Vec<MeasuredStretch>,
    trailing_glyph: bool,
}

#[derive(Clone)]
struct ShapedCluster {
    characters: Range<usize>,
    advance: usize,
    vertical: LineExtents,
}

type ArabicClusterCache = HashMap<(FontAtStyle, Vec<u32>, bool), Vec<ShapedCluster>>;
type HebrewClusterCache = HashMap<(FontAtStyle, Vec<u32>), Option<(usize, LineExtents)>>;

fn is_arabic_shaping_character(character: char) -> bool {
    matches!(character as u32, 0x0600..=0x074f | 0x200c | 0x200d)
}

fn arabic_combining_mark(character: char) -> bool {
    is_arabic_shaping_character(character) && bidi_class(character) == BidiClass::NSM
}

fn hebrew_combining_mark(character: char) -> bool {
    matches!(character as u32,
        0x034f | 0x0591..=0x05bd | 0x05bf | 0x05c1..=0x05c2 | 0x05c4..=0x05c5 | 0x05c7 | 0xfb1e)
}

fn hebrew_base_character(character: char) -> bool {
    matches!(character as u32, 0x05d0..=0x05f2 | 0xfb1d | 0xfb1f..=0xfb28 | 0xfb2a..=0xfb4f)
}

fn native_combining_mark(character: char) -> bool {
    arabic_combining_mark(character)
        || (matches!(character as u32, 0x0591..=0x05c7) && hebrew_combining_mark(character))
}

fn automatic_arabic_shaping(i: &Interp, buffer: usize) -> bool {
    buffer_setting(i, "auto-composition-mode", buffer).truthy()
        && buffer_setting(i, "arabic-shaper-ZWNJ-handling", buffer).is_nil()
}

fn usable_automatic_composition(
    i: &Interp,
    faces: &WindowFaces,
    characters: &[EmacsChar],
    source: Range<usize>,
    shape_arabic: bool,
    shape_hebrew: bool,
) -> bool {
    let start = source.start;
    !characters.iter().filter_map(|character| character.unicode()).any(|character| {
        shape_arabic && matches!(character as u32, 0x0600..=0x074f)
            || shape_hebrew && hebrew_combining_mark(character)
    }) && source.into_iter().all(|position| {
        visibility_at_pos(i, faces, position) == Visibility::Visible
            && display_replacement_span(faces, position).is_none()
            && (position == start || !faces.overlay_strings.contains_key(&position))
    })
}

fn replace_shaped_cluster(clusters: &mut Vec<ShapedCluster>, replacement: ShapedCluster) {
    clusters.retain(|cluster| cluster.characters.end <= replacement.characters.start
        || cluster.characters.start >= replacement.characters.end);
    clusters.push(replacement);
}

fn shaped_character_widths(clusters: &[ShapedCluster], count: usize) -> Vec<Option<usize>> {
    if clusters.is_empty() {
        return Vec::new();
    }
    let mut widths = vec![None; count];
    for cluster in clusters {
        widths[cluster.characters.clone()].fill(Some(0));
        widths[cluster.characters.start] = Some(cluster.advance);
    }
    widths
}

fn glyph_order_with_clusters(
    order: Vec<usize>,
    count: usize,
    clusters: &[ShapedCluster],
) -> Vec<usize> {
    if clusters.is_empty() {
        return order;
    }
    let mut heads = (0..count).collect::<Vec<_>>();
    for cluster in clusters {
        heads[cluster.characters.clone()].fill(cluster.characters.start);
    }
    let mut seen = vec![false; count];
    order.into_iter().filter_map(|index| {
        let head = *heads.get(index)?;
        (!std::mem::replace(&mut seen[head], true)).then_some(head)
    }).collect()
}

#[derive(Clone, Copy)]
pub(crate) struct WindowTextGlyph {
    pub x: i128,
    pub y_offset: i128,
    pub width: usize,
    pub height: usize,
    zero_stretch: bool,
}

pub(crate) struct WindowTextRowPositions {
    pub row: usize,
    first_position: usize,
    glyphs: Vec<WindowTextGlyph>,
    bidi: Option<BidiTextRow>,
    source_positions: Option<Vec<usize>>,
    source_aliases: Vec<(usize, usize)>,
    word_wrap_overflow_glyph: Option<(usize, WindowTextGlyph)>,
    interior_of_display_string: Option<(Range<usize>, WindowTextGlyph)>,
    composition_boundary: Option<(i128, usize, usize)>,
    continuing_tab: Option<usize>,
    position_height: Option<usize>,
}

pub(crate) struct WindowTextHit {
    pub position: usize,
    pub x_offset: i128,
    pub width: usize,
    pub height: usize,
}

struct BidiTextRow {
    right_to_left: bool,
    width: usize,
    scan: Vec<(usize, usize)>,
    visual_sizes: Vec<(usize, usize)>,
    height: usize,
}

struct VisualRowPositions<'a> {
    row: &'a VisualWrapRow,
    glyph_order: &'a [usize],
    buffer_positions: Vec<usize>,
    line_start: usize,
    prefix_position: usize,
    rtl_padding_height: Option<usize>,
    word_wrap_y_offset: usize,
    left_fringe: bool,
}

impl BidiTextRow {
    fn position_at_pixel(&self, x: usize) -> Option<WindowTextHit> {
        let x = if self.right_to_left { self.width.checked_sub(x.saturating_add(1))? } else { x };
        let index = self.scan.partition_point(|(start, _)| *start <= x).checked_sub(1)?;
        let (start, position) = self.scan[index];
        let (width, height) = self.visual_sizes.get(index).copied().unwrap_or((0, self.height));
        Some(WindowTextHit { position, x_offset: (x - start) as i128, width, height })
    }
}

impl WindowTextRowPositions {
    pub fn has_visual_source_positions(&self) -> bool {
        self.source_positions.is_some()
    }

    pub fn x_offset_at_glyph(&self, x: i128, glyph: WindowTextGlyph) -> i128 {
        if self.bidi.as_ref().is_some_and(|row| row.right_to_left) {
            glyph.x - x
        } else {
            x - glyph.x
        }
    }

    pub fn glyph_at_position(&self, position: usize) -> Option<WindowTextGlyph> {
        if self.continuing_tab == Some(position) {
            return None;
        }
        if let Some((_, glyph)) = self.interior_of_display_string.as_ref().filter(|(range, _)| range.contains(&position)) {
            return Some(*glyph);
        }
        if let Some((_, glyph)) = self.word_wrap_overflow_glyph.filter(|(source, _)| *source == position) {
            return Some(glyph);
        }
        let index = if let Some(source) = &self.source_positions {
            row_source_index(source, &self.source_aliases, position)?
        } else {
            position.checked_sub(self.first_position)?
        };
        self.glyphs.get(index).copied()
    }

    pub fn visual_glyph_at_position(&self, position: usize) -> Option<WindowTextGlyph> {
        self.source_positions.as_ref()?;
        self.glyph_at_position(position)
    }

    pub fn position_at_pixel(&self, x: usize) -> Option<WindowTextHit> {
        let x = x as i128;
        if let Some((origin, position, height)) = self.composition_boundary
            && x >= origin
        {
            return Some(WindowTextHit { position, x_offset: x - origin, width: 0, height });
        }
        if let Some(bidi) = &self.bidi {
            return bidi.position_at_pixel(x as usize);
        }
        let first = self.glyphs.partition_point(|glyph| glyph.x < x);
        let end = self.glyphs.partition_point(|glyph| glyph.x <= x);
        let zero = (first..end).find(|index| self.glyphs[*index].zero_stretch);
        let index = zero.or_else(|| end.checked_sub(1))?;
        let glyph = self.glyphs[index];
        Some(WindowTextHit {
            position: self.first_position + index,
            x_offset: x - glyph.x,
            width: glyph.width,
            height: glyph.height,
        })
    }
}

impl RenderedStretch {
    fn offset(&mut self, columns: usize, characters: usize) {
        self.columns.start += columns;
        self.columns.end += columns;
        self.characters.start += characters;
        self.characters.end += characters;
    }
}

fn native_glyph_extents(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    metrics: Option<&FrameFontMetrics>,
    cached: &mut HashMap<FontGlyphKey, Option<LineExtents>>,
    key: FontGlyphKey,
) -> Option<LineExtents> {
    if let Some(&(ascent, descent)) = metrics.and_then(|metrics| metrics.glyph_line_metrics.get(&key)) {
        return Some(LineExtents { ascent, descent });
    }
    *cached.entry(key).or_insert_with_key(|key| {
        let backend = i.font_family_list_backend.as_ref()?;
        let frame_id = frame.borrow().id;
        let fallbacks = crate::editor::fontsets::fallbacks_for_characters(
            i, frame, std::iter::once(key.character),
        );
        let fallbacks = fallbacks.get(&key.character).map_or(&[][..], Vec::as_slice);
        let font = backend.native_font_at(frame_id, &key.style, Some(key.character), fallbacks)
            .ok().flatten()?;
        Some(LineExtents {
            ascent: usize::try_from(font.info.ascent).ok()?,
            descent: usize::try_from(font.info.descent).ok()?,
        })
    })
}

impl RenderedRow {
    fn hebrew_clusters(
        &self,
        i: &Interp,
        frame: &crate::editor::FrameRef,
        faces: &FaceCtx,
        cache: &mut HebrewClusterCache,
    ) -> Vec<ShapedCluster> {
        let Some(backend) = i.font_family_list_backend.as_ref() else { return Vec::new() };
        if !self.text.chars().any(hebrew_combining_mark) {
            return Vec::new();
        }
        let characters: Vec<_> = self.text.chars().take(self.padding_char_start).collect();
        let mut clusters = Vec::new();
        let frame_id = frame.borrow().id;
        let mut start = 0;
        while start < characters.len() {
            let character = characters[start];
            let standalone = matches!(character as u32, 0x0591..=0x05c7) && hebrew_combining_mark(character);
            let mut end = start + 1;
            if hebrew_base_character(character) {
                let join = usize::from(characters.get(end) == Some(&'\u{200d}'));
                let marks = characters.get(end + join..).unwrap_or_default().iter()
                    .take_while(|&&character| hebrew_combining_mark(character)).count();
                if marks > 0 {
                    end += join + marks;
                }
            }
            if standalone || end > start + 1 {
                let style = font_at_style(faces, self.char_attrs[start]);
                let codes = characters[start..end].iter().map(|&character| character as u32).collect::<Vec<_>>();
                let metrics = cache.entry((style, codes)).or_insert_with_key(|(style, codes)| {
                    let fallbacks = crate::editor::fontsets::fallbacks_for_characters(
                        i, frame, std::iter::once(character),
                    );
                    let fallbacks = fallbacks.get(&character).map_or(&[][..], Vec::as_slice);
                    let font = backend.native_font_at(frame_id, style, Some(character), fallbacks).ok().flatten()?;
                    let glyphs = backend.font_glyphs(&font.face.postscript_name, font.info.size as f64, codes)
                        .ok().flatten()?;
                    let first = glyphs.first()?.as_ref()?;
                    let mut vertical = LineExtents {
                        ascent: font.info.ascent.max(0) as usize,
                        descent: font.info.descent.max(0) as usize,
                    };
                    for glyph in glyphs.iter().flatten() {
                        vertical.include(LineExtents {
                            ascent: glyph.ascent.max(0) as usize,
                            descent: glyph.descent.max(0) as usize,
                        });
                    }
                    let advance = if standalone {
                        // The Hebrew singleton rule pads an independent mark
                        // so its bearings don't obscure the adjacent glyph.
                        if first.right_bearing > first.width { first.right_bearing }
                        else { first.width - first.left_bearing.min(0) }
                    } else {
                        first.width
                    };
                    Some((advance.max(1) as usize, vertical))
                });
                if let Some((advance, vertical)) = *metrics {
                    clusters.push(ShapedCluster { characters: start..end, advance, vertical });
                }
            }
            start = end;
        }
        clusters
    }

    fn arabic_clusters(
        &self,
        i: &Interp,
        frame: &crate::editor::FrameRef,
        faces: &FaceCtx,
        cache: &mut ArabicClusterCache,
        reverse: bool,
    ) -> Vec<ShapedCluster> {
        if !self.text.chars().any(is_arabic_shaping_character) {
            return Vec::new();
        }
        let characters = self.text.chars().zip(self.char_attrs.iter().copied()).take(self.padding_char_start)
            .collect::<Vec<_>>();
        Self::shape_arabic_clusters(i, frame, faces, &characters, cache, reverse)
    }

    fn shape_arabic_clusters(
        i: &Interp,
        frame: &crate::editor::FrameRef,
        faces: &FaceCtx,
        characters: &[(char, CellStyle)],
        cache: &mut ArabicClusterCache,
        reverse: bool,
    ) -> Vec<ShapedCluster> {
        let Some(backend) = i.font_family_list_backend.as_ref() else {
            return Vec::new();
        };
        let frame_id = frame.borrow().id;
        let mut shaped = Vec::new();
        let mut start = 0;
        while start < characters.len() {
            let (first, style) = characters[start];
            if !is_arabic_shaping_character(first) {
                start += 1;
                continue;
            }
            let font_style = font_at_style(faces, style);
            let run = characters[start..].iter().take_while(|(character, style)| {
                is_arabic_shaping_character(*character) && font_at_style(faces, *style) == font_style
            }).map(|(character, _)| *character as u32).collect::<Vec<_>>();
            let length = run.len();
            let clusters = cache.entry((font_style, run, reverse)).or_insert_with_key(|(style, run, reverse)| {
                let shape = |run: &[u32]| {
                    let mut run_characters = run.iter().filter_map(|code| char::from_u32(*code));
                    let first = run_characters.clone().find(|character| bidi_class(*character) == BidiClass::AL)
                        .or_else(|| run_characters.next())?;
                    let fallbacks = crate::editor::fontsets::fallbacks_for_characters(i, frame, std::iter::once(first));
                    let fallbacks = fallbacks.get(&first).map_or(&[][..], Vec::as_slice);
                    let opened = backend.native_font_at(frame_id, style, Some(first), fallbacks).ok().flatten()?;
                    let mut glyphs = backend.shape_font_glyphs(&opened.face.postscript_name, opened.info.size as f64, run)
                        .ok().flatten()?;
                    if !crate::lisp::builtins::misc::adjust_clusters(&mut glyphs)
                        || glyphs.last()?.to.saturating_add(1) != run.len()
                    {
                        return None;
                    }
                    let default_vertical = LineExtents {
                        ascent: usize::try_from(opened.info.ascent).ok()?,
                        descent: usize::try_from(opened.info.descent).ok()?,
                    };
                    let mut clusters: Vec<ShapedCluster> = Vec::new();
                    for glyph in glyphs {
                        let [_, y, width] = glyph.adjustment.unwrap_or([0, 0, glyph.metrics.width]);
                        let extent = LineExtents {
                            ascent: glyph.metrics.ascent.saturating_sub(y).max(0) as usize,
                            descent: glyph.metrics.descent.saturating_add(y).max(0) as usize,
                        };
                        if clusters.last().is_none_or(|cluster| cluster.characters.start != glyph.from) {
                            clusters.push(ShapedCluster {
                                characters: glyph.from..glyph.to.saturating_add(1),
                                advance: 0,
                                vertical: default_vertical,
                            });
                        }
                        let cluster = clusters.last_mut()?;
                        cluster.advance = cluster.advance.saturating_add(width.max(0) as usize);
                        cluster.vertical.include(extent);
                    }
                    Some(clusters)
                };
                // If composition fails, redisplay emits one ordinary glyph
                // and retries at the next position in the visual scan.
                (0..run.len()).find_map(|discarded| {
                    let range = if *reverse { 0..run.len() - discarded } else { discarded..run.len() };
                    let mut clusters = shape(&run[range.clone()])?;
                    for cluster in &mut clusters {
                        cluster.characters.start += range.start;
                        cluster.characters.end += range.start;
                    }
                    Some(clusters)
                }).unwrap_or_default()
            });
            shaped.extend(clusters.iter().cloned().map(|mut cluster| {
                cluster.characters = (start + cluster.characters.start)..(start + cluster.characters.end);
                cluster
            }));
            start += length;
        }
        shaped
    }

    fn styled_line_metrics(
        &self,
        i: &Interp,
        frame: &crate::editor::FrameRef,
        faces: &FaceCtx,
        default_style: CellStyle,
        default_height: usize,
        font_heights: &mut HashMap<FontAtStyle, usize>,
        font_metrics: Option<&FrameFontMetrics>,
        rtl_metrics: &mut HashMap<FontGlyphKey, Option<LineExtents>>,
        clusters: &[ShapedCluster],
        baseline: &mut Option<Baseline>,
    ) -> (usize, usize) {
        let frame_id = frame.borrow().id;
        let mut style_height = |style: CellStyle| {
            let height = if style.font_height == default_style.font_height {
                default_height
            } else {
                let font = font_at_style(faces, style);
                let measure = |font: &FontAtStyle| {
                    i.font_family_list_backend
                        .as_ref()
                        .and_then(|backend| backend.native_font_at(frame_id, font, None, &[]).ok())
                        .flatten()
                        .and_then(|opened| usize::try_from(opened.info.height).ok())
                        .unwrap_or_else(|| {
                            let size = usize::from(font.height.unwrap_or(140));
                            let default_size =
                                usize::from(default_style.font_height.unwrap_or(140)).max(1);
                            default_height
                                .saturating_mul(size)
                                .saturating_add(default_size / 2)
                                / default_size
                        })
                };
                *font_heights.entry(font).or_insert_with_key(measure)
            };
            height.saturating_add(style.box_style.map_or(0, BoxStyle::line_height_padding))
        };
        let ordinary_height = self.char_attrs[..self.padding_char_start]
            .iter()
            .copied()
            .map(&mut style_height)
            .fold(default_height, usize::max);
        let mut native = LineExtents::default();
        for cluster in clusters {
            native.include(cluster.vertical);
        }
        let compositions = self.compositions.iter().filter_map(|composition| composition.native.as_ref());
        let mut static_extents = LineExtents::default();
        for composition in compositions {
            static_extents.include(composition.layout.vertical());
        }
        let native_layout = crate::editor::ns_frame::has_native_layout(frame);
        let display_text = self.display_text && native_layout;
        if (display_text || !self.text.is_ascii()) && i.font_family_list_backend.is_some() {
            for (character, style) in self.text.chars().zip(&self.char_attrs).take(self.padding_char_start) {
                if native_layout && !character.is_ascii()
                    || character_uses_rtl_metrics(character) || display_text
                    && (!character.is_ascii() || style.font_height != default_style.font_height)
                {
                    let key = FontGlyphKey { character, style: font_at_style(faces, *style) };
                    if let Some(vertical) = native_glyph_extents(i, frame, font_metrics, rtl_metrics, key) {
                        native.include(vertical);
                    }
                }
            }
        }
        let mut stretch_heights = self.stretches.iter().filter_map(|stretch| {
            let height = display_space_height(i, &stretch.spec, style_height(stretch.style), default_height);
            matches!(height, GlyphHeight::Stretch { .. }).then_some(height)
        });
        let first = stretch_heights.next();
        if first.is_none() && native.height() == 0 && static_extents.height() == 0 {
            return (ordinary_height, 0);
        }
        let baseline = *baseline.get_or_insert_with(|| {
            Baseline::native(i, frame_id, &font_at_style(faces, default_style), default_height)
        });
        let mut vertical = GlyphHeight::Ordinary(ordinary_height).vertical(baseline);
        vertical.include(native);
        let ordinary_ascent = vertical.ascent;
        vertical.include(static_extents);
        for height in first.into_iter().chain(stretch_heights) {
            vertical.include(height.vertical(baseline));
        }
        (vertical.height(), vertical.ascent - ordinary_ascent)
    }

    fn pixel_widths(
        &self,
        i: &Interp,
        frame: &crate::editor::FrameRef,
        faces: &FaceCtx,
        cell_width: usize,
        text_width: usize,
        gutter_width: usize,
        trailing_glyph: bool,
        bidi_direction: Option<GridBidiDirection>,
        clusters: &[ShapedCluster],
        glyph_order: Option<&[usize]>,
    ) -> RowWidths {
        // The frontend can still have advances from the previous frame font.
        let frame_id = frame.borrow().id;
        let native = crate::editor::ns_frame::has_native_layout(frame);
        let display_text = native && self.display_text;
        let metrics = i.frame_font_metrics.get(&frame_id).filter(|metrics| {
            (metrics.default_cell_width_64.saturating_add(32) / 64) as usize == cell_width
        });
        let default_font = font_at_style(faces, faces.default_style.unwrap_or_default());
        let glyphs = self
            .text
            .chars()
            .zip(&self.char_attrs)
            .take(self.padding_char_start)
            .map(|(character, style)| FontGlyphKey {
                character,
                style: font_at_style(faces, *style),
            })
            .collect::<Vec<_>>();
        let stretches = self.stretches.iter().map(|stretch| {
            let space = DisplaySpace::new(i, &stretch.spec, text_width, cell_width);
            let tab = native && stretch.tab_width.is_some();
            let reference = (tab || space.relative()).then(|| FontGlyphKey {
                character: if tab { ' ' } else { stretch.character },
                style: font_at_style(faces, stretch.style),
            });
            (stretch, space, reference)
        }).collect::<Vec<_>>();
        let cached = |glyph: &FontGlyphKey| {
            metrics.and_then(|metrics| metrics.glyph_widths_64.get(glyph).copied())
        };
        let mut measured = HashMap::new();
        if i.font_family_list_backend.is_some() {
            let missing = glyphs
                .iter()
                .filter(|glyph| glyph.style != default_font || character_uses_rtl_metrics(glyph.character)
                    || native && !glyph.character.is_ascii()
                    || display_text && !glyph.character.is_ascii())
                .chain(stretches.iter().filter_map(|(_, _, reference)| reference.as_ref()))
                .filter(|glyph| cached(glyph).is_none())
                .cloned()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            if !missing.is_empty()
                && let Some(advances) = measure_glyph_advances(i, frame, &missing)
            {
                measured.extend(
                    missing.into_iter().zip(advances)
                        .filter_map(|(glyph, width)| width.map(|width| (glyph, width))),
                );
            }
        }
        let glyph_advance = |glyph: &FontGlyphKey, variable| {
            let width = if variable || glyph.style != default_font || character_uses_rtl_metrics(glyph.character)
                || native && !glyph.character.is_ascii()
            {
                cached(glyph).or_else(|| measured.get(glyph).copied())
            } else {
                None
            };
            width.map_or_else(
                || display_char_width(glyph.character).saturating_mul(cell_width),
                |width| (width.saturating_add(32) / 64) as usize,
            )
        };
        let mut advances = glyphs.iter().map(|glyph| {
            let advance = glyph_advance(glyph, self.pixel_width || display_text);
            if native && native_combining_mark(glyph.character) { advance.max(1) } else { advance }
        }).collect::<Vec<_>>();
        for cluster in clusters {
            if let Some((first, rest)) = advances[cluster.characters.clone()].split_first_mut() {
                *first = cluster.advance;
                rest.fill(0);
            }
        }
        let compositions = self.compositions.iter().filter_map(|composition| {
            Some((composition.column, composition.native.as_ref()?))
        }).collect::<Vec<_>>();
        for &(_, composition) in &compositions {
            advances[composition.character_index] = composition.layout.width;
        }
        let styles = &self.char_attrs[..self.padding_char_start];
        for (index, (style, advance)) in styles.iter().zip(&mut advances).enumerate() {
            if let Some(border) = style.box_style {
                let before = index.checked_sub(1).and_then(|index| styles[index].box_style);
                let after = styles.get(index + 1).and_then(|style| style.box_style);
                *advance = advance.saturating_add(border.glyph_width_padding(before, after));
            }
        }
        let mut first = advances.first().copied().unwrap_or(0);
        let has_rtl = glyphs.iter().any(|glyph| character_uses_rtl_metrics(glyph.character));
        let has_variable_width = self.pixel_width
            || display_text
            || has_rtl
            || native && glyphs.iter().any(|glyph| !glyph.character.is_ascii())
            || !compositions.is_empty()
            || glyphs.iter().any(|glyph| glyph.style != default_font)
            || styles.iter().any(|style| style.box_style.is_some());
        let mut measured_stretches = Vec::with_capacity(stretches.len());
        let sum = |advances: &[usize]| advances.iter().copied().fold(0, usize::saturating_add);
        let mut width = if stretches.is_empty() {
            if has_variable_width {
                sum(&advances)
            } else {
                self.visible_columns.saturating_mul(cell_width)
            }
        } else {
            let mut x = 0usize;
            let mut prior_end = 0;
            for (stretch, space, reference) in &stretches {
                x = x.saturating_add(sum(&advances[prior_end..stretch.characters.start]));
                let reference = reference.as_ref().map_or(0, |glyph| glyph_advance(glyph, true));
                let width = if let Some(columns) = stretch.tab_width {
                    let space = if native { reference } else { cell_width };
                    if space == 0 {
                        0
                    } else {
                        let stop = columns.saturating_mul(space).max(1);
                        let advance = stop - x % stop;
                        if native && advance < space { advance.saturating_add(stop) } else { advance }
                    }
                } else {
                    space.advance(x, text_width, reference)
                };
                if stretch.characters.start == 0 && !stretch.characters.is_empty() {
                    first = width;
                }
                measured_stretches.push(MeasuredStretch { columns: stretch.columns.clone(), width });
                if let Some((first, rest)) = advances[stretch.characters.clone()].split_first_mut() {
                    *first = width;
                    rest.fill(0);
                }
                x = x.saturating_add(width);
                prior_end = stretch.characters.end;
            }
            x.saturating_add(sum(&advances[prior_end..]))
        };
        for image in &self.images {
            if let Some(pixels) = image.visible_dimensions().0 {
                let cells = pixels
                    .div_ceil(cell_width)
                    .min(self.visible_columns.saturating_sub(image.column));
                let reserved = cells.saturating_mul(cell_width);
                width = width.saturating_sub(reserved.saturating_sub(pixels));
                if image.column == 0 {
                    first = pixels;
                }
            }
        }
        measured_stretches.extend(compositions.into_iter().map(|(column, composition)| MeasuredStretch {
            columns: column..column + 1,
            width: advances[composition.character_index],
        }));
        if self.leading_tab_columns > 0 {
            first = self.leading_tab_columns.saturating_mul(cell_width);
        }
        if let Some(order) = glyph_order {
            let leading = if bidi_direction == Some(GridBidiDirection::RightToLeft) {
                order.last()
            } else {
                order.first()
            };
            first = leading.and_then(|&index| advances.get(index)).copied().unwrap_or(first);
        } else if (has_rtl || self.compositions.iter().any(|comp| comp.native.is_some()))
            && let Some(direction) = bidi_direction
        {
            if let Some(index) = self.bidi_order(advances.len(), direction).into_iter()
                .find(|index| advances.get(*index).is_some_and(|advance| *advance > 0))
                && index != 0
            {
                first = advances[index];
            }
        }
        let trailing_glyph = trailing_glyph && if native {
            width < text_width
        } else {
            clusters.is_empty() || width.saturating_add(cell_width) <= text_width
        };
        width = width.saturating_add(
            (gutter_width + usize::from(trailing_glyph)).saturating_mul(cell_width),
        );
        if gutter_width > 0 || (first == 0 && trailing_glyph) {
            first = cell_width;
        }
        if bidi_direction == Some(GridBidiDirection::RightToLeft) {
            let available = text_width.saturating_add(gutter_width.saturating_mul(cell_width));
            if available > width {
                first = available - width;
                width = available;
            }
        }
        RowWidths { extents: (width, first), advances, stretches: measured_stretches, trailing_glyph }
    }

    fn rtl_glyph_positions(
        &self,
        advances: &[usize],
        right: i128,
        clusters: &[ShapedCluster],
        visual_order: Option<&[usize]>,
    ) -> Vec<(usize, i128)> {
        let width = advances.iter().copied().fold(0, usize::saturating_add);
        let order = match visual_order {
            Some(order) => order.iter().rev().copied().collect(),
            None => {
                let order = self.bidi_order(advances.len(), GridBidiDirection::RightToLeft);
                glyph_order_with_clusters(order, advances.len().saturating_add(1), clusters)
            }
        };
        self.grid_glyph_positions(advances, right.saturating_sub(width as i128), &order)
    }

    fn visual_order_with_prefix(
        &self,
        row: &VisualWrapRow,
        direction: GridBidiDirection,
        map_source_offsets: bool,
    ) -> Vec<usize> {
        let prefix_len = self.prefix_characters;
        let end = self.text.char_indices().nth(prefix_len).map_or(self.text.len(), |(byte, _)| byte);
        let mut order = bidi_visual_order(&self.text[..end], direction);
        order.retain(|&index| index < prefix_len);
        if direction == GridBidiDirection::RightToLeft {
            order.reverse();
        }
        if map_source_offsets {
            let bytes = self.text.char_indices().take(self.padding_char_start)
                .map(|(byte, _)| byte).collect::<Vec<_>>();
            order.extend(row.glyph_order.iter().filter_map(|&index| {
                let byte = self.source_offsets.get(index)?;
                bytes.binary_search(byte).ok()
            }));
        } else {
            order.extend(row.glyph_order.iter().map(|index| index + prefix_len));
        }
        order
    }

    fn bidi_order(&self, count: usize, direction: GridBidiDirection) -> Vec<usize> {
        let mut compositions = self.compositions.iter().filter_map(|composition| composition.native.as_ref()).peekable();
        if compositions.peek().is_none() {
            let end = self.text.char_indices().nth(count).map_or(self.text.len(), |(byte, _)| byte);
            return bidi_visual_order(&self.text[..end], direction);
        }
        let source = self.text.chars().take(count).enumerate().map(|(index, character)| {
            compositions.next_if(|composition| composition.character_index == index)
                .map_or(character, |composition| composition.bidi_character)
        }).collect::<String>();
        bidi_visual_order(&source, direction)
    }

    fn grid_glyph_positions(&self, advances: &[usize], mut x: i128, order: &[usize]) -> Vec<(usize, i128)> {
        let bytes = self.text.char_indices().take(advances.len()).map(|(byte, _)| byte)
            .collect::<Vec<_>>();
        let mut positions = Vec::with_capacity(bytes.len());
        for &index in order {
            if let Some(&byte) = bytes.get(index) {
                positions.push((byte, x));
                x += advances[index] as i128;
            }
        }
        positions
    }

    fn glyph_positions(
        &self,
        i: &Interp,
        row: usize,
        source: Range<usize>,
        advances: &[usize],
        gutter_px: usize,
        cell_width: usize,
        baseline: Baseline,
        row_height: usize,
        track_source_positions: bool,
        word_wrapped: bool,
        vertical_metrics: impl Fn(char, CellStyle) -> LineExtents,
    ) -> WindowTextRowPositions {
        let mut x = gutter_px;
        let mut max_ascent = 0usize;
        let mut last_ascent = baseline.ascent;
        let mut spans = self.stretches.iter().filter(|span| !span.characters.is_empty()).peekable();
        let mut compositions = self.compositions.iter().filter_map(|composition| composition.native.as_ref()).peekable();
        let mut offsets = Vec::with_capacity(advances.len() + 1);
        let mut composition_interiors = Vec::new();
        let boxed_word = word_wrapped && self.char_attrs.iter().any(|style| style.box_style.is_some());
        for (index, ((byte, character), width)) in self.text.char_indices().zip(advances).enumerate() {
            if index == self.prefix_characters && self.prefix_characters != 0 {
                last_ascent = baseline.ascent;
            }
            let stretch = spans.next_if(|span| span.characters.start == index);
            let composition = compositions.next_if(|composition| composition.character_index == index);
            let measured_character = !character.is_ascii();
            let style = self.char_attrs[index];
            let mut vertical = if let Some(stretch) = stretch {
                display_space_height(i, &stretch.spec, baseline.line, baseline.line).vertical(baseline)
            } else if let Some(composition) = composition {
                composition.layout.vertical()
            } else if self.display_text || measured_character || boxed_word {
                vertical_metrics(character, style)
            } else {
                GlyphHeight::Ordinary(baseline.line).vertical(baseline)
            };
            if boxed_word && let Some(border) = style.box_style {
                let padding = border.line_height_padding() / 2;
                vertical.ascent = vertical.ascent.saturating_add(padding);
                vertical.descent = vertical.descent.saturating_add(padding);
            }
            let special = stretch.is_some() || composition.is_some() || measured_character || boxed_word;
            let glyph_ascent = if special && *width > 0 { max_ascent.max(vertical.ascent) } else { max_ascent };
            let ascent = if special { vertical.ascent } else { last_ascent };
            let y_offset = glyph_ascent.saturating_sub(ascent) as i128;
            offsets.push((byte, WindowTextGlyph {
                x: x as i128,
                y_offset,
                width: *width,
                height: vertical.height(),
                zero_stretch: false,
            }));
            if *width > 0 {
                max_ascent = max_ascent.max(vertical.ascent);
                if (!measured_character || self.display_text)
                    && composition.is_none_or(|composition| composition.source_index.is_none() && !composition.prefix)
                {
                    last_ascent = vertical.ascent;
                }
            }
            x = x.saturating_add(*width);
            if let Some(composition) = composition && let Some(start) = composition.source_index {
                composition_interiors.push((start + 1..start + composition.layout.length, x, y_offset));
            }
        }
        let line_end = self.text.char_indices().nth(advances.len()).map_or(self.text.len(), |(byte, _)| byte);
        let end = WindowTextGlyph {
            x: x as i128,
            y_offset: max_ascent.saturating_sub(last_ascent) as i128,
            width: cell_width,
            height: row_height,
            zero_stretch: false,
        };
        offsets.push((line_end, end));
        let source_count = if composition_interiors.is_empty() {
            source.len().min(self.source_offsets.len())
        } else {
            source.len()
        };
        let glyphs = self.source_offsets.iter().copied().chain(std::iter::repeat(line_end))
            .take(source_count).enumerate().map(|(index, byte)| {
            let mut glyph = offsets.binary_search_by_key(&byte, |(byte, _)| *byte)
                .ok().map_or(end, |index| offsets[index].1);
            glyph.zero_stretch = self.stretches.iter().any(|stretch| {
                stretch.source_index == index && stretch.characters.is_empty()
            });
            if let Some((_, x, y)) = composition_interiors.iter().find(|(range, _, _)| range.contains(&index)) {
                glyph.x = *x as i128;
                glyph.y_offset = *y;
            }
            glyph
        }).collect();
        let source_positions = track_source_positions.then(|| source.clone().collect());
        WindowTextRowPositions {
            row, first_position: source.start, glyphs, bidi: None, source_positions, source_aliases: Vec::new(),
            word_wrap_overflow_glyph: None,
            interior_of_display_string: None,
            composition_boundary: None,
            continuing_tab: None,
            position_height: None,
        }
    }

    fn bidi_glyph_positions(
        &self,
        row: usize,
        source: Range<usize>,
        advances: &[usize],
        text_width: usize,
        gutter_px: usize,
        cell_width: usize,
        direction: Option<GridBidiDirection>,
        trailing_glyph: bool,
        row_height: usize,
        baseline: Baseline,
        clusters: &[ShapedCluster],
        visual_row: Option<VisualRowPositions<'_>>,
        vertical_metrics: impl Fn(char, CellStyle) -> LineExtents,
    ) -> (WindowTextRowPositions, LineExtents) {
        let right_to_left = direction == Some(GridBidiDirection::RightToLeft);
        let tab_row = visual_row.as_ref().is_some_and(|visual| visual.row.paint_tabs);
        let mut elements = self.text.char_indices().zip(&self.char_attrs).zip(advances)
            .map(|(((byte, character), style), width)| (byte, *width, vertical_metrics(character, *style), false))
            .collect::<Vec<_>>();
        for cluster in clusters {
            let element = &mut elements[cluster.characters.start];
            element.2 = cluster.vertical;
            element.3 = true;
        }
        let native_compositions = self.compositions.iter().filter_map(|composition| composition.native.as_ref())
            .map(|composition| (composition.character_index, composition)).collect::<Vec<_>>();
        for &(index, composition) in &native_compositions {
            elements[index].2 = composition.layout.vertical();
            elements[index].3 = true;
        }
        if tab_row {
            for stretch in self.stretches.iter().filter(|stretch| stretch.character == '\t') {
                if let Some(element) = elements.get_mut(stretch.characters.start) {
                    element.2 = vertical_metrics('\t', stretch.style);
                }
            }
        }
        let end_byte = self.text.char_indices().nth(elements.len()).map_or(self.text.len(), |(byte, _)| byte);
        let end_index = elements.len();
        let end_width = usize::from(trailing_glyph).saturating_mul(cell_width);
        let end_height = if right_to_left { baseline.line } else { row_height };
        let end_vertical = GlyphHeight::Ordinary(end_height).vertical(baseline);
        elements.push((end_byte, end_width, end_vertical, false));

        let visual_source = visual_row.is_some();
        let visual_padding_height = visual_row.as_ref().and_then(|visual| visual.rtl_padding_height);
        let newline_can_overflow = visual_row.as_ref().is_some_and(|visual| visual.left_fringe);
        let wraps_at_word = visual_row.as_ref().is_some_and(|visual| visual.row.word_break);
        let prefix_buffer_position = visual_row.as_ref().map(|visual| visual.prefix_position);
        let continuing_tab = visual_row.as_ref().and_then(|visual| {
            visual.row.continuing_tab.map(|source| visual.line_start + source)
        });
        let word_wrap_overflow = visual_row.as_ref().and_then(|visual| {
            let source = visual.line_start + visual.row.word_wrap_overflow.as_ref()?.source;
            let &leading = visual.glyph_order.get(self.prefix_characters)?;
            Some((source, leading, visual.word_wrap_y_offset))
        });
        let (mut order, source_positions, source_aliases) = if let Some(visual) = visual_row {
            let mut order = visual.glyph_order.to_vec();
            order.push(end_index);
            if right_to_left {
                order.reverse();
            }
            let aliases = visual.row.buffer_aliases(visual.line_start);
            (order, Some(visual.buffer_positions), aliases)
        } else {
            let order = direction.map_or_else(
                || (0..elements.len()).collect(),
                |direction| self.bidi_order(end_index, direction),
            );
            let positions = (!native_compositions.is_empty()).then(|| source.clone().collect());
            (glyph_order_with_clusters(order, elements.len(), clusters), positions, Vec::new())
        };
        let content_width = elements.iter().map(|(_, width, _, _)| *width).fold(0, usize::saturating_add);
        let padding = if right_to_left { text_width.saturating_sub(content_width) } else { 0 };
        let mut visual_sizes = Vec::with_capacity(elements.len() + 1);
        if padding > 0 {
            visual_sizes.push((padding, visual_padding_height.unwrap_or(baseline.line)));
        }
        for index in order.iter().copied() {
            let (_, width, vertical, _) = elements[index];
            if !(visual_source && right_to_left && index == end_index && width == 0) {
                visual_sizes.push((width, vertical.height()));
            }
        }
        if right_to_left {
            order.reverse();
        }
        let width = text_width.saturating_add(gutter_px);
        let mut scan = Vec::with_capacity(elements.len());
        let mut points = vec![WindowTextGlyph { x: 0, y_offset: 0, width: 0, height: 0, zero_stretch: false }; elements.len()];
        let source_count = if visual_source { self.source_offsets.len() }
            else { source.len().min(self.source_offsets.len()) };
        let source_offsets = &self.source_offsets[..source_count];
        let mut from_edge = gutter_px;
        let mut max_ascent = 0usize;
        let mut last_ascent = baseline.ascent;
        let mut row_extents = GlyphHeight::Ordinary(baseline.line).vertical(baseline);
        let mut position_extents = row_extents;
        for index in order {
            let (byte, glyph_width, vertical, composed) = elements[index];
            let source_index = source_offsets.partition_point(|offset| *offset <= byte).saturating_sub(1);
            let end_of_line = index == end_index;
            let position = source_positions.as_ref().map_or_else(
                || source.start.saturating_add(source_index),
                |positions| positions.get(source_index).copied().unwrap_or(source.end.saturating_sub(1)),
            );
            let position = if index < self.prefix_characters {
                prefix_buffer_position.unwrap_or(position)
            } else {
                position
            };
            if !end_of_line || trailing_glyph {
                row_extents.include(vertical);
                if index < self.prefix_characters || continuing_tab != Some(position) {
                    position_extents.include(vertical);
                }
            }
            let automatic = native_compositions.iter().find_map(|(start, composition)| {
                (*start == index && composition.layout.layout.shaped.is_some())
                    .then_some(*composition)
            });
            let composed_rtl = composed && right_to_left && automatic.is_none();
            let inherit_ascent = end_of_line && !(visual_source && right_to_left)
                || !visual_source && self.text[byte..].starts_with(' ');
            let ascent = if tab_row && end_of_line && trailing_glyph {
                baseline.ascent
            } else if composed_rtl || inherit_ascent {
                last_ascent
            } else {
                vertical.ascent
            };
            let prior_ascent = max_ascent;
            max_ascent = max_ascent.max(ascent);
            let reordered_hebrew = !right_to_left && composed
                && self.text.get(byte..).and_then(|text| text.chars().next()).is_some_and(|ch| {
                    matches!(ch as u32, 0x0590..=0x05ff | 0xfb1d..=0xfb4f)
                });
            let reordered_automatic = right_to_left && automatic.is_some_and(|composition| {
                bidi_class(composition.bidi_character) == BidiClass::L
            });
            let y_offset = if reordered_hebrew || reordered_automatic {
                prior_ascent as i128 - ascent as i128
            } else {
                max_ascent.saturating_sub(ascent) as i128
            };
            if !(wraps_at_word && self.prefix_characters == 0 && end_of_line && !trailing_glyph) {
                scan.push((from_edge, position));
            }
            let x = if right_to_left {
                let mirrored = width as i128 - from_edge as i128 - 1;
                if newline_can_overflow && end_of_line && !trailing_glyph {
                    mirrored.max(-1)
                } else {
                    mirrored.max(0)
                }
            } else {
                from_edge as i128
            };
            points[index] = WindowTextGlyph {
                x,
                y_offset,
                width: glyph_width,
                height: vertical.height(),
                zero_stretch: false,
            };
            from_edge = from_edge.saturating_add(glyph_width);
            if composed_rtl {
                max_ascent = max_ascent.max(vertical.ascent);
            }
            if !native_compositions.iter().any(|(start, _)| *start == index) {
                last_ascent = vertical.ascent;
            }
        }
        let glyphs = source_offsets.iter().enumerate().map(|(source_index, byte)| {
            let source_glyph = elements.binary_search_by_key(byte, |(byte, _, _, _)| *byte).unwrap_or(end_index);
            let index = source_glyph;
            let index = clusters.iter().find(|cluster| {
                index != cluster.characters.start && cluster.characters.contains(&index)
            }).map_or(index, |cluster| {
                if direction == Some(GridBidiDirection::LeftToRight) {
                    cluster.characters.start
                } else {
                    cluster.characters.end.min(end_index)
                }
            });
            let mut point = points[index];
            if index != source_glyph {
                point.y_offset = point.y_offset.max(0);
            }
            if let Some(&(start, composition)) = native_compositions.iter().find(|(_, composition)| {
                composition.source_index.is_some_and(|first| {
                    (first + 1..first + composition.layout.length).contains(&source_index)
                })
            }) {
                let first = points[start];
                let reversed_automatic = right_to_left && composition.layout.layout.shaped.is_some()
                    && bidi_class(composition.bidi_character) == BidiClass::L;
                point.x = if reversed_automatic { first.x }
                    else if right_to_left { (first.x - first.width as i128).max(0) }
                    else { first.x + first.width as i128 };
                point.y_offset = if reversed_automatic { first.y_offset.max(0) } else { first.y_offset };
            }
            point
        }).collect();
        let word_wrap_overflow_glyph = word_wrap_overflow.map(|(source, leading, y_offset)| {
            let mut glyph = points[leading];
            glyph.y_offset = y_offset as i128;
            (source, glyph)
        });
        // A clipped tab contributes to redisplay but not to the iterator's
        // height when it steps to the next screen row.
        let partial_tab_height = row_extents.height().saturating_sub(position_extents.height());
        let position_height = (partial_tab_height > 0).then(|| row_height.saturating_sub(partial_tab_height).max(1));
        (WindowTextRowPositions {
            row,
            first_position: source.start,
            glyphs,
            bidi: Some(BidiTextRow { right_to_left, width, scan, visual_sizes, height: row_height }),
            source_positions,
            source_aliases,
            word_wrap_overflow_glyph,
            interior_of_display_string: None,
            composition_boundary: None,
            continuing_tab,
            position_height,
        }, row_extents)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct RenderedFringe {
    left: bool,
    bitmap: usize,
    style: CellStyle,
}

#[derive(Clone, PartialEq, Eq)]
struct RenderedImage {
    column: usize,
    object_source: Option<MouseObjectSource>,
    pointer: Option<GridPointerShape>,
    source: GridImageSource,
    index: Option<usize>,
    conversion: Option<GridImageConversion>,
    transform_smoothing: Option<bool>,
    width: Option<usize>,
    height: Option<usize>,
    masked: bool,
    intrinsic_width: Option<usize>,
    intrinsic_height: Option<usize>,
    map: Vec<GridImageMapArea>,
    slice: Option<GridImageSlice>,
}

impl RenderedImage {
    fn visible_dimensions(&self) -> (Option<usize>, Option<usize>) {
        image_visible_dimensions(
            self.width,
            self.height,
            self.intrinsic_width,
            self.intrinsic_height,
            self.slice,
        )
    }

    fn resolved_slice(&self) -> Option<GridImageSlicePixels> {
        self.slice?.resolve(
            self.display_dimensions().0,
            self.display_dimensions().1,
        )
    }

    fn display_dimensions(&self) -> (Option<usize>, Option<usize>) {
        image_display_dimensions(
            self.width,
            self.height,
            self.intrinsic_width,
            self.intrinsic_height,
        )
    }

    fn cursor_dimensions(&self) -> (Option<f64>, Option<f64>) {
        let dimensions = match (
            self.width,
            self.height,
            self.intrinsic_width,
            self.intrinsic_height,
        ) {
            (Some(width), Some(height), _, _) => (Some(width as f64), Some(height as f64)),
            (Some(width), None, Some(intrinsic_width), Some(intrinsic_height)) => (
                Some(width as f64),
                scale_image_dimension(intrinsic_height, width, intrinsic_width),
            ),
            (None, Some(height), Some(intrinsic_width), Some(intrinsic_height)) => (
                scale_image_dimension(intrinsic_width, height, intrinsic_height),
                Some(height as f64),
            ),
            (width, height, intrinsic_width, intrinsic_height) => (
                width
                    .map(|width| width as f64)
                    .or_else(|| intrinsic_width.map(|width| width as f64)),
                height
                    .map(|height| height as f64)
                    .or_else(|| intrinsic_height.map(|height| height as f64)),
            ),
        };
        self.resolved_slice().map_or(dimensions, |slice| {
            (Some(slice.width as f64), Some(slice.height as f64))
        })
    }
}

fn scale_image_dimension(value: usize, scale: usize, basis: usize) -> Option<f64> {
    if basis == 0 {
        return None;
    }
    Some(value as f64 * scale as f64 / basis as f64)
}

fn image_display_dimensions(
    width: Option<usize>,
    height: Option<usize>,
    intrinsic_width: Option<usize>,
    intrinsic_height: Option<usize>,
) -> (Option<usize>, Option<usize>) {
    match (width, height, intrinsic_width, intrinsic_height) {
        (Some(width), Some(height), _, _) => (Some(width), Some(height)),
        (Some(width), None, Some(intrinsic_width), Some(intrinsic_height)) => (
            Some(width),
            scale_image_dimension(intrinsic_height, width, intrinsic_width)
                .map(|height| height.round() as usize),
        ),
        (None, Some(height), Some(intrinsic_width), Some(intrinsic_height)) => (
            scale_image_dimension(intrinsic_width, height, intrinsic_height)
                .map(|width| width.round() as usize),
            Some(height),
        ),
        (width, height, intrinsic_width, intrinsic_height) => (
            width.or(intrinsic_width),
            height.or(intrinsic_height),
        ),
    }
}

fn image_visible_dimensions(
    width: Option<usize>,
    height: Option<usize>,
    intrinsic_width: Option<usize>,
    intrinsic_height: Option<usize>,
    slice: Option<GridImageSlice>,
) -> (Option<usize>, Option<usize>) {
    let dimensions = image_display_dimensions(width, height, intrinsic_width, intrinsic_height);
    slice
        .and_then(|slice| slice.resolve(dimensions.0, dimensions.1))
        .map_or(dimensions, |slice| (Some(slice.width), Some(slice.height)))
}

#[derive(Clone, PartialEq, Eq)]
struct RenderedComposition {
    column: usize,
    components: Vec<char>,
    style: CellStyle,
    native: Option<RenderedNativeComposition>,
}

#[derive(Clone, PartialEq, Eq)]
struct RenderedNativeComposition {
    character_index: usize,
    source_index: Option<usize>,
    prefix: bool,
    bidi_character: char,
    layout: Rc<NativeComposition>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Visibility {
    Visible,
    Hidden,
    Ellipsis,
}

#[derive(Clone)]
enum DisplayReplacement {
    Text(String),
    StyledText(DisplayText),
    Space { columns: usize, spec: Value },
    Fringe(RenderedFringe),
    GlyphlessText(String, CellStyle),
    CompositionDefault(usize),
    NativeComposition(Rc<NativeComposition>),
    Image {
        source: GridImageSource,
        object_source: Option<MouseObjectSource>,
        pointer: Option<GridPointerShape>,
        index: Option<usize>,
        conversion: Option<GridImageConversion>,
        transform_smoothing: Option<bool>,
        width: Option<usize>,
        height: Option<usize>,
        margins: (usize, usize),
        masked: bool,
        intrinsic_width: Option<usize>,
        intrinsic_height: Option<usize>,
        map: Vec<GridImageMapArea>,
        slice: Option<GridImageSlice>,
    },
    /// Another character in a run already replaced by its first character.
    Hidden,
}

#[derive(Clone)]
struct DisplayText {
    text: String,
    face_styles: Vec<StyleMix>,
    mouse_face_styles: Vec<StyleMix>,
    mouse_face_active: Vec<bool>,
    mouse_objects: Vec<Option<MouseObject>>,
    cursor_chars: Vec<bool>,
    cursor_at_end: bool,
    compositions: BTreeMap<usize, DisplayStringComposition>,
}

struct DisplayTextAtom<'a> {
    range: Range<usize>,
    text: &'a str,
    character: char,
    composition: Option<&'a DisplayStringComposition>,
}

impl DisplayTextAtom<'_> {
    fn is_line_break(&self) -> bool {
        self.character == '\n' && self.composition.is_none()
    }

    fn columns(&self, column: usize, tab_width: usize) -> usize {
        if let Some(composition) = self.composition {
            return composition.columns;
        }
        match self.character {
            '\n' | '\r' => 1,
            '\t' => tab_width - column % tab_width,
            character => display_char_width(character),
        }
    }
}

impl DisplayText {
    fn plain(text: String) -> DisplayText {
        let char_count = text.chars().count();
        DisplayText {
            text,
            face_styles: vec![StyleMix::default(); char_count],
            mouse_face_styles: vec![StyleMix::default(); char_count],
            mouse_face_active: vec![false; char_count],
            mouse_objects: vec![None; char_count],
            cursor_chars: vec![false; char_count],
            cursor_at_end: false,
            compositions: BTreeMap::new(),
        }
    }

    fn set_mouse_source(&mut self, source: MouseObjectSource) {
        for (position, object) in self.mouse_objects.iter_mut().enumerate() {
            *object = Some(MouseObject::String { source, position });
        }
    }

    fn columns_after(&self, mut column: usize, tab_width: usize) -> usize {
        for atom in self.atoms() {
            column = column.saturating_add(atom.columns(column, tab_width.max(1)));
        }
        column
    }

    fn atoms(&self) -> impl Iterator<Item = DisplayTextAtom<'_>> {
        let mut chars = self.text.char_indices().enumerate().peekable();
        std::iter::from_fn(move || {
            let (start, (byte, character)) = chars.next()?;
            let composition = self.compositions.get(&start);
            let length = composition.map_or(1, |composition| composition.layout.length);
            if length > 1 {
                chars.nth(length - 2)?;
            }
            let end_byte = chars.peek().map_or(self.text.len(), |(_, (byte, _))| *byte);
            Some(DisplayTextAtom {
                range: start..start + length,
                text: &self.text[byte..end_byte],
                character,
                composition,
            })
        })
    }

    fn push_atom(&mut self, source: &DisplayText, atom: DisplayTextAtom<'_>) {
        if let Some(composition) = atom.composition {
            self.compositions.insert(self.face_styles.len(), composition.clone());
        }
        self.text.push_str(atom.text);
        self.face_styles.extend_from_slice(&source.face_styles[atom.range.clone()]);
        self.mouse_face_styles.extend_from_slice(&source.mouse_face_styles[atom.range.clone()]);
        self.mouse_face_active.extend_from_slice(&source.mouse_face_active[atom.range.clone()]);
        self.cursor_chars.extend_from_slice(&source.cursor_chars[atom.range.clone()]);
        self.mouse_objects.extend_from_slice(&source.mouse_objects[atom.range]);
    }

    fn split_to_columns(
        &self,
        start_column: usize,
        width: usize,
        tab_width: usize,
    ) -> (bool, Vec<(DisplayText, usize)>) {
        if width == 0 || self.text.is_empty() {
            return (false, vec![(self.clone(), self.columns_after(start_column, tab_width))]);
        }
        let mut parts = Vec::new();
        let mut part = DisplayText::plain(String::new());
        let mut column = start_column;
        let mut first_row = true;
        let mut leading_break = false;
        let tab_width = tab_width.max(1);
        for atom in self.atoms() {
            let mut columns = atom.columns(column, tab_width);
            if column.saturating_add(columns) > width && column > 0 {
                if part.text.is_empty() {
                    if first_row && start_column > 0 {
                        leading_break = true;
                        column = 0;
                        columns = atom.columns(0, tab_width);
                    }
                } else {
                    parts.push((
                        std::mem::replace(&mut part, DisplayText::plain(String::new())),
                        column,
                    ));
                    column = 0;
                    columns = atom.columns(0, tab_width);
                }
            }
            part.push_atom(self, atom);
            column = column.saturating_add(columns);
            first_row = false;
        }
        part.cursor_at_end = self.cursor_at_end;
        parts.push((part, column));
        (leading_break, parts)
    }

    fn contains_newline(&self) -> bool {
        self.text.contains('\n') && self.atoms().any(|atom| atom.is_line_break())
    }

    fn has_cursor(&self) -> bool {
        self.cursor_at_end || self.cursor_chars.iter().any(|&marked| marked)
    }

    fn split_newlines(&self) -> Vec<DisplayText> {
        let mut parts = Vec::new();
        let mut part = DisplayText::plain(String::new());
        for atom in self.atoms() {
            if atom.is_line_break() {
                part.cursor_at_end = self.cursor_chars[atom.range.start];
                parts.push(std::mem::replace(&mut part, DisplayText::plain(String::new())));
            } else {
                part.push_atom(self, atom);
            }
        }
        part.cursor_at_end = self.cursor_at_end;
        parts.push(part);
        parts
    }
}

impl DisplayReplacement {
    fn is_text(&self) -> bool {
        matches!(self, DisplayReplacement::Text(_) | DisplayReplacement::StyledText(_))
    }

    fn text_end_pixel(&self, i: &Interp, ctx: &FaceCtx, style: CellStyle, start: usize, cell: usize, tab_width: usize) -> usize {
        let advance = |x: usize, character, style| {
            if character == '\t' {
                let stop = cell.saturating_mul(tab_width.max(1)).max(1);
                stop - x % stop
            } else {
                static_composition::display_font_advance(i, ctx, character, style)
                    .unwrap_or_else(|| display_char_width(character).saturating_mul(cell))
            }
        };
        match self {
            DisplayReplacement::Text(text) => text.chars().fold(start, |x, ch| x.saturating_add(advance(x, ch, style))),
            DisplayReplacement::StyledText(text) => text.atoms().fold(start, |x, atom| {
                let style = text.face_styles[atom.range.start].overlay_on(style);
                x.saturating_add(atom.composition.map_or_else(
                    || advance(x, atom.character, style), |composition| composition.layout.width,
                ))
            }),
            _ => start,
        }
    }

    fn contains_newline(&self) -> bool {
        match self {
            DisplayReplacement::Text(text) => text.contains('\n'),
            DisplayReplacement::StyledText(text) => text.contains_newline(),
            _ => false,
        }
    }

    fn split_text_newlines(&self) -> Option<Vec<DisplayReplacement>> {
        match self {
            DisplayReplacement::Text(text) => Some(
                text.split('\n')
                    .map(|part| DisplayReplacement::Text(part.to_owned()))
                    .collect(),
            ),
            DisplayReplacement::StyledText(text) => Some(
                text.split_newlines()
                    .into_iter()
                    .map(DisplayReplacement::StyledText)
                    .collect(),
            ),
            _ => None,
        }
    }

    fn columns_after(&self, column: usize, tab_width: usize, cell_width: usize) -> usize {
        match self {
            DisplayReplacement::Text(text) | DisplayReplacement::GlyphlessText(text, _) => {
                DisplayText::plain(text.clone()).columns_after(column, tab_width)
            }
            DisplayReplacement::StyledText(text) => text.columns_after(column, tab_width),
            DisplayReplacement::CompositionDefault(source_width) => {
                column.saturating_add(*source_width)
            }
            DisplayReplacement::NativeComposition(composition) => column.saturating_add(
                composition.width.div_ceil(cell_width.max(1)),
            ),
            DisplayReplacement::Space { columns, .. } => column.saturating_add(*columns),
            DisplayReplacement::Image {
                width,
                height,
                intrinsic_width,
                intrinsic_height,
                slice,
                ..
            } => column.saturating_add(
                image_visible_dimensions(
                    *width,
                    *height,
                    *intrinsic_width,
                    *intrinsic_height,
                    *slice,
                )
                    .0
                    .map(|pixels| pixels.div_ceil(cell_width.max(1)))
                    .unwrap_or(1)
                    .max(1),
            ),
            DisplayReplacement::Fringe(_) | DisplayReplacement::Hidden => column,
        }
    }

    fn split_to_columns(
        &self,
        start_column: usize,
        width: usize,
        tab_width: usize,
    ) -> Option<(bool, Vec<(DisplayReplacement, usize)>)> {
        match self {
            DisplayReplacement::Text(text) => {
                let (leading_break, parts) = DisplayText::plain(text.clone()).split_to_columns(
                    start_column,
                    width,
                    tab_width,
                );
                Some((
                    leading_break,
                    parts
                        .into_iter()
                        .map(|(part, column)| (DisplayReplacement::Text(part.text), column))
                        .collect(),
                ))
            }
            DisplayReplacement::StyledText(text) => {
                let (leading_break, parts) =
                    text.split_to_columns(start_column, width, tab_width);
                Some((
                    leading_break,
                    parts
                        .into_iter()
                        .map(|(part, column)| (DisplayReplacement::StyledText(part), column))
                        .collect(),
                ))
            }
            _ => None,
        }
    }
}

/// A display row can reuse a source character while continuing the string
/// which replaces it. Overrides contain only the fragments for this row.
struct DisplayRowPlan {
    range: Range<usize>,
    replacements: HashMap<usize, DisplayReplacement>,
    boundaries: HashMap<usize, Vec<DisplayText>>,
    include_end_boundary: bool,
    hard_break: bool,
    newline_in_display: bool,
    continuing_replacement: Option<usize>,
    continuing_boundary: Option<usize>,
    repeated_start: bool,
    continued: bool,
    visual: Option<VisualWrapRow>,
}

impl DisplayRowPlan {
    fn new(range: Range<usize>, line_len: usize) -> Self {
        Self {
            include_end_boundary: range.end == line_len,
            range,
            replacements: HashMap::new(),
            boundaries: HashMap::new(),
            hard_break: false,
            newline_in_display: false,
            continuing_replacement: None,
            continuing_boundary: None,
            repeated_start: false,
            continued: false,
            visual: None,
        }
    }

    fn visually_wrapped(row: VisualWrapRow, line_len: usize, first: bool, last: bool) -> Self {
        let start = row.source_indices.first().copied().unwrap_or(line_len);
        let end = if last { line_len } else { row.source_indices.last().copied().unwrap_or(start) + 1 };
        let mut plan = Self::new(start..end, line_len);
        plan.visual = Some(row);
        plan.include_end_boundary = last;
        plan.continued = !first;
        plan
    }
}

fn display_row_plans(
    i: &Interp,
    faces: Option<&WindowFaces>,
    line: &EmacsText,
    buffer_id: usize,
    line_pos: usize,
    range: Range<usize>,
    line_len: usize,
    max_rows: usize,
    width: usize,
    first_prefix_width: usize,
    continuation_prefix_width: usize,
    tab_width: usize,
    cell_width: usize,
    ctl_arrow: bool,
    wrap_lines: bool,
) -> Vec<DisplayRowPlan> {
    if max_rows == 0 {
        return Vec::new();
    }
    let Some(faces) = faces else {
        return vec![DisplayRowPlan::new(range, line_len)];
    };
    let first = line_pos + range.start;
    let end = line_pos + range.end;
    let has_overlay_text = faces.overlay_strings.iter().any(|(position, strings)| {
        *position >= first && (*position < end || (*position == end && range.end == line_len))
            && strings.iter().any(|text| !text.text.is_empty())
    });
    let has_display_text = faces.display_props.iter().any(|(start, stop, replacement, _)| {
        *start < end
            && *stop > first
            && replacement.as_ref().is_some_and(DisplayReplacement::is_text)
    });
    if !has_overlay_text && !has_display_text {
        return vec![DisplayRowPlan::new(range, line_len)];
    }
    let source_end = range.end;
    let mut current = DisplayRowPlan::new(range.clone(), line_len);
    let mut rows = Vec::new();
    let mut column = if range.start == 0 {
        first_prefix_width
    } else {
        continuation_prefix_width
    };
    let characters = line.chars().collect::<Vec<_>>();

    macro_rules! finish_before_source {
        ($index:expr) => {
            finish_before_source!($index, false, false)
        };
        ($index:expr, $boundary:expr, $newline:expr) => {{
            current.range.end = $index;
            current.include_end_boundary = $boundary;
            current.hard_break = true;
            current.newline_in_display = $newline;
            rows.push(current);
            if rows.len() == max_rows {
                return rows;
            }
            current = DisplayRowPlan::new($index..source_end, line_len);
            current.continued = true;
            column = continuation_prefix_width;
        }};
    }

    macro_rules! finish_after_replacement {
        ($index:expr, $newline:expr) => {{
            current.range.end = $index + 1;
            current.include_end_boundary = false;
            current.hard_break = true;
            current.newline_in_display = $newline;
            current.continuing_replacement = Some($index);
            rows.push(current);
            if rows.len() == max_rows {
                return rows;
            }
            current = DisplayRowPlan::new($index..source_end, line_len);
            current.boundaries.insert($index, Vec::new());
            current.repeated_start = true;
            current.continued = true;
            column = continuation_prefix_width;
        }};
    }

    for index in range.start..=source_end {
        let at_end = index == source_end;
        if at_end && source_end != line_len {
            break;
        }
        let position = line_pos + index;
        for string in overlay_strings_at(faces, position) {
            let parts = if string.contains_newline() { string.split_newlines() } else { vec![string] };
            let part_count = parts.len();
            for (part_index, part) in parts.into_iter().enumerate() {
                let (leading_break, fragments) = if wrap_lines {
                    part.split_to_columns(column, width, tab_width)
                } else {
                    let end_column = part.columns_after(column, tab_width);
                    (false, vec![(part, end_column)])
                };
                if leading_break {
                    let boundary = current.boundaries.contains_key(&index);
                    finish_before_source!(index, boundary, false);
                }
                let fragment_count = fragments.len();
                for (fragment_index, (fragment, end_column)) in fragments.into_iter().enumerate() {
                    current.boundaries.entry(index).or_default().push(fragment);
                    column = end_column;
                    let continues = fragment_index + 1 < fragment_count;
                    let newline = !continues && part_index + 1 < part_count;
                    if continues || newline {
                        finish_before_source!(index, true, newline);
                        current.continuing_boundary = Some(index);
                    }
                }
            }
        }
        if at_end {
            break;
        }
        let visibility = visibility_at_pos(i, faces, position);
        if visibility != Visibility::Visible {
            if visibility == Visibility::Ellipsis {
                column = column.saturating_add(1);
            }
            continue;
        }
        let character = characters.get(index).copied();
        let replacement = display_replacement_at(faces, position).or_else(|| {
            character.and_then(|character| {
                display_table_replacement(i, buffer_id, faces, character)
            })
        });
        if let Some(replacement) = replacement {
            let parts = replacement
                .split_text_newlines()
                .unwrap_or_else(|| vec![replacement]);
            let part_count = parts.len();
            for (part_index, part) in parts.into_iter().enumerate() {
                let break_after_part = part_index + 1 < part_count;
                if wrap_lines
                    && let Some((leading_break, fragments)) =
                        part.split_to_columns(column, width, tab_width)
                {
                    if leading_break {
                        finish_before_source!(index);
                    }
                    let fragment_count = fragments.len();
                    for (fragment_index, (fragment, end_column)) in
                        fragments.into_iter().enumerate()
                    {
                        current.replacements.insert(index, fragment);
                        column = end_column;
                        let continues = fragment_index + 1 < fragment_count;
                        if continues || break_after_part {
                            finish_after_replacement!(index, !continues && break_after_part);
                        }
                    }
                } else {
                    let mut end_column = part.columns_after(column, tab_width, cell_width);
                    if wrap_lines && column > 0 && end_column > width {
                        finish_before_source!(index);
                        end_column = part.columns_after(column, tab_width, cell_width);
                    }
                    current.replacements.insert(index, part);
                    column = end_column;
                    if break_after_part {
                        finish_after_replacement!(index, true);
                    }
                }
            }
        } else if let Some(character) = character {
            let mut columns = if character.unicode() == Some('\t') {
                tab_width.max(1) - column % tab_width.max(1)
            } else if character.byte8().is_some() {
                4
            } else if ctl_arrow && (character.code() < 0x20 || character.code() == 0x7f) {
                2
            } else {
                display_char_width(character.unicode().unwrap_or('\u{fffd}'))
            };
            if wrap_lines && column > 0 && column.saturating_add(columns) > width {
                finish_before_source!(index);
                columns = if character.unicode() == Some('\t') {
                    tab_width.max(1)
                } else if character.byte8().is_some() {
                    4
                } else if ctl_arrow && (character.code() < 0x20 || character.code() == 0x7f) {
                    2
                } else {
                    display_char_width(character.unicode().unwrap_or('\u{fffd}'))
                };
            }
            column = column.saturating_add(columns);
        }
    }
    rows.push(current);
    rows
}

#[derive(Clone)]
struct ScreenCell {
    chars: Vec<(char, CellStyle)>,
    style: CellStyle,
    occupied: bool,
    continuation: bool,
}

impl ScreenCell {
    fn new(style: CellStyle) -> ScreenCell {
        ScreenCell {
            chars: Vec::new(),
            style,
            occupied: false,
            continuation: false,
        }
    }
}

fn place_rendered_row(screen: &mut [ScreenCell], left: usize, row: &RenderedRow) {
    place_text_row(
        screen,
        left,
        &row.text,
        &row.cell_attrs,
        &row.char_attrs,
        row.pixel_width,
    );
    if row.pixel_width {
        let right = left.saturating_add(row.cell_attrs.len()).min(screen.len());
        let blank_start = left.saturating_add(row.visible_columns).min(right);
        for cell in screen.iter_mut().take(right).skip(blank_start) {
            if cell.chars.is_empty() && !cell.occupied {
                cell.continuation = true;
            }
        }
    }
}

fn place_text_row(
    screen: &mut [ScreenCell],
    left: usize,
    text: &str,
    cell_attrs: &[CellStyle],
    char_attrs: &[CellStyle],
    allow_pixel_overflow: bool,
) {
    let mut column = 0usize;
    let mut last_lead = None;
    let row_right = left.saturating_add(cell_attrs.len()).min(screen.len());
    for (index, ch) in text.chars().enumerate() {
        let char_width = display_char_width(ch);
        let style = char_attrs.get(index).copied().unwrap_or_default();
        if char_width == 0 {
            let target = last_lead
                .unwrap_or_else(|| left + column.min(row_right.saturating_sub(left + 1)));
            if let Some(cell) = screen.get_mut(target) {
                cell.chars.push((ch, style));
                cell.occupied = true;
                cell.continuation = false;
            }
            continue;
        }
        let requested = left.saturating_add(column);
        let starts_overflow = requested >= row_right;
        let crosses_edge = allow_pixel_overflow
            && !starts_overflow
            && column.saturating_add(char_width) > cell_attrs.len();
        let target_column = if starts_overflow && allow_pixel_overflow {
            row_right.saturating_sub(1)
        } else {
            requested
        };
        let Some(target) = screen.get_mut(target_column) else {
            break;
        };
        if !starts_overflow {
            target.chars.clear();
        }
        target.chars.push((ch, style));
        target.style = cell_attrs
            .get(column)
            .copied()
            .or_else(|| cell_attrs.last().copied())
            .unwrap_or_default();
        target.occupied = true;
        target.continuation = false;
        last_lead = Some(target_column);
        if starts_overflow || crosses_edge {
            column = column.saturating_add(char_width);
            continue;
        }
        for offset in 1..char_width {
            let Some(continuation) = screen.get_mut(left.saturating_add(column + offset)) else {
                break;
            };
            continuation.chars.clear();
            continuation.style = cell_attrs.get(column + offset).copied().unwrap_or(style);
            continuation.occupied = true;
            continuation.continuation = true;
        }
        column = column.saturating_add(char_width);
    }
}

fn place_fringe_glyph(
    screen: &mut [Vec<ScreenCell>],
    row: usize,
    column: usize,
    fringe_width: usize,
    glyph: &str,
    style: CellStyle,
) {
    if fringe_width == 0 || glyph.is_empty() {
        return;
    }
    let glyph = if glyph.chars().count() > fringe_width {
        glyph
            .chars()
            .last()
            .map(|character| character.to_string())
            .unwrap_or_default()
    } else {
        glyph.to_owned()
    };
    let cells = vec![style; fringe_width];
    let characters = glyph.chars().map(|_| style).collect::<Vec<_>>();
    if let Some(screen_row) = screen.get_mut(row) {
        place_text_row(screen_row, column, &glyph, &cells, &characters, false);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FringeIndicatorPosition {
    Hidden,
    Left,
    Right,
}

#[derive(Clone, Copy, Default)]
struct FringeIndicatorBitmaps {
    left: Option<usize>,
    right: Option<usize>,
    left1: Option<Option<usize>>,
    right1: Option<Option<usize>>,
}

fn fringe_bitmap_index(i: &Interp, value: &Value) -> Option<usize> {
    let Value::Sym(symbol) = value else {
        return None;
    };
    let fringe_property = i.q_soft("fringe")?;
    i.get_prop(*symbol, fringe_property)
        .int()
        .and_then(|index| usize::try_from(index).ok())
        .filter(|index| super::fringe::defined(*index))
}

fn fringe_indicator_alist_value(i: &Interp, alist: &Value, name: &str) -> Option<Value> {
    for entry in alist.list_to_vec().ok()? {
        let Value::Cons(pair) = entry else {
            continue;
        };
        let (key, value) = {
            let pair = pair.borrow();
            (pair.car.clone(), pair.cdr.clone())
        };
        let Value::Sym(key) = key else {
            continue;
        };
        if i.symbol_name(key) == name {
            return Some(value);
        }
    }
    None
}

fn fringe_indicator_bitmaps(
    i: &Interp,
    buffer_id: usize,
    indicator: &str,
) -> Option<FringeIndicatorBitmaps> {
    fn inherits_default(i: &Interp, value: &Value) -> bool {
        matches!(value, Value::Sym(symbol) if i.symbol_name(*symbol) == "t")
    }

    fn parse_bitmaps(i: &Interp, value: &Value) -> Option<FringeIndicatorBitmaps> {
        match value {
            Value::Nil => Some(FringeIndicatorBitmaps::default()),
            Value::Sym(symbol) if i.symbol_name(*symbol) == "t" => None,
            Value::Sym(_) => {
                let bitmap = fringe_bitmap_index(i, value);
                Some(FringeIndicatorBitmaps {
                    left: bitmap,
                    right: bitmap,
                    left1: None,
                    right1: None,
                })
            }
            Value::Cons(_) => {
                let bitmaps = value.list_to_vec().ok()?;
                Some(FringeIndicatorBitmaps {
                    left: bitmaps.first().and_then(|bitmap| fringe_bitmap_index(i, bitmap)),
                    right: bitmaps.get(1).and_then(|bitmap| fringe_bitmap_index(i, bitmap)),
                    left1: bitmaps.get(2).map(|bitmap| fringe_bitmap_index(i, bitmap)),
                    right1: bitmaps.get(3).map(|bitmap| fringe_bitmap_index(i, bitmap)),
                })
            }
            _ => Some(FringeIndicatorBitmaps::default()),
        }
    }

    let variable = i.q_soft("fringe-indicator-alist")?;
    let local_alist = i.buffer_local_toplevel_value(variable, buffer_id);
    let default_alist = i.default_toplevel_value(variable).unwrap_or(Value::Nil);
    let local_value = local_alist
        .as_ref()
        .and_then(|alist| fringe_indicator_alist_value(i, alist, indicator));
    if let Some(value) = local_value.as_ref()
        && !inherits_default(i, value)
    {
        return parse_bitmaps(i, value);
    }
    fringe_indicator_alist_value(i, &default_alist, indicator)
        .and_then(|value| parse_bitmaps(i, &value))
}

fn indicate_buffer_boundary_position(
    i: &Interp,
    setting: &Value,
    indicator: &str,
) -> FringeIndicatorPosition {
    fn alist_position(i: &Interp, value: &Value) -> FringeIndicatorPosition {
        match value {
            Value::Nil => FringeIndicatorPosition::Hidden,
            Value::Sym(symbol) => match i.symbol_name(*symbol).as_str() {
                "left" => FringeIndicatorPosition::Left,
                "right" => FringeIndicatorPosition::Right,
                _ => FringeIndicatorPosition::Hidden,
            },
            _ => FringeIndicatorPosition::Hidden,
        }
    }

    match setting {
        Value::Nil => FringeIndicatorPosition::Hidden,
        Value::Sym(symbol) => match i.symbol_name(*symbol).as_str() {
            "left" => FringeIndicatorPosition::Left,
            "right" => FringeIndicatorPosition::Right,
            _ if matches!(indicator, "top" | "bottom") => FringeIndicatorPosition::Left,
            _ => FringeIndicatorPosition::Hidden,
        },
        Value::Cons(_) => {
            let Ok(entries) = setting.list_to_vec() else {
                return FringeIndicatorPosition::Hidden;
            };
            let mut explicit_position = None;
            let mut default_position = None;
            for entry in entries {
                let Value::Cons(pair) = entry else {
                    continue;
                };
                let (key, value) = {
                    let pair = pair.borrow();
                    (pair.car.clone(), pair.cdr.clone())
                };
                let Value::Sym(key) = key else {
                    continue;
                };
                let key = i.symbol_name(key);
                if key == indicator && explicit_position.is_none() {
                    explicit_position = Some(value);
                } else if key == "t" && default_position.is_none() {
                    default_position = Some(value);
                }
            }
            explicit_position
                .or(default_position)
                .as_ref()
                .map_or(FringeIndicatorPosition::Hidden, |position| {
                    alist_position(i, position)
                })
        }
        value if value.truthy() && matches!(indicator, "top" | "bottom") => {
            FringeIndicatorPosition::Left
        }
        _ => FringeIndicatorPosition::Hidden,
    }
}

fn set_fringe_indicator(
    left: &mut String,
    right: &mut String,
    position: FringeIndicatorPosition,
    glyph: &str,
) {
    match position {
        FringeIndicatorPosition::Hidden => {}
        FringeIndicatorPosition::Left => *left = glyph.to_owned(),
        FringeIndicatorPosition::Right => *right = glyph.to_owned(),
    }
}

fn remove_fringe_bitmap_at(bitmaps: &mut Vec<GridFringeBitmap>, row: usize, column: usize) {
    bitmaps.retain(|bitmap| bitmap.row != row || bitmap.column != column);
}

fn place_fringe_bitmap(
    screen_rows: &mut [Vec<ScreenCell>],
    bitmaps: &mut Vec<GridFringeBitmap>,
    row: usize,
    column: usize,
    fringe_cells: usize,
    fringe_pixels: usize,
    frame_char_width: usize,
    bitmap_index: usize,
    style: CellStyle,
) -> bool {
    if fringe_cells == 0 {
        return false;
    }
    let Some(bitmap) = super::fringe::get(bitmap_index) else {
        return false;
    };
    if let Some(screen_row) = screen_rows.get_mut(row) {
        for cell in screen_row.iter_mut().skip(column).take(fringe_cells) {
            *cell = ScreenCell::new(style);
        }
    }
    let bitmap = GridFringeBitmap {
        row,
        column,
        pixel_width: fringe_pixels.min(fringe_cells.saturating_mul(frame_char_width)),
        bits: Arc::from(bitmap.rows),
        align: bitmap.align,
        repeat: bitmap.repeat,
        style,
    };
    if let Some(existing) = bitmaps
        .iter_mut()
        .find(|existing| existing.row == row && existing.column == column)
    {
        *existing = bitmap;
    } else {
        bitmaps.push(bitmap);
    }
    true
}

fn formatted_row_mouse_column(
    mouse_position: Option<MousePosition>,
    window_id: usize,
    buffer_id: usize,
    row: usize,
    area: MouseArea,
) -> Option<usize> {
    mouse_position
        .filter(|position| {
            position.window_id == Some(window_id)
                && position.buffer_id == buffer_id
                && position.row == row
                && position.area == Some(area)
        })
        .map(|position| position.column)
}

fn place_formatted_window_row(
    i: &Interp,
    faces: &mut FaceCtx,
    window_faces: Option<&WindowFaces>,
    screen: &mut [Vec<ScreenCell>],
    row: usize,
    left: usize,
    width: usize,
    tab_width: usize,
    buffer_id: usize,
    format: &Value,
    context: &ModeLineContext,
    geometry: FormattedRowGeometry,
    face_name: &str,
    mouse_face_column: Option<usize>,
    help_echoes: &mut Vec<GridHelpEcho>,
    pointer_regions: &mut Vec<GridPointerRegion>,
    stretch_cells: &mut Vec<(usize, usize, usize, usize, usize)>,
    mut displayed: Option<&mut super::FormattedLine>,
) -> Option<(usize, usize)> {
    let mouse_highlight = i
        .q_soft("mouse-highlight")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy());
    let screen_row = screen.get_mut(row)?;
    if let Some(line) = &mut displayed
        && context.graphical
        && let Value::Str(source) = format
        && i.str_props(source).is_empty()
        && !source.borrow().chars().any(|ch| ch.unicode() == Some('%'))
    {
        line.plain = Some(source.clone());
    }
    *context.properties.borrow_mut() = Some(ModeLineProperties::default());
    let mut fill_remaining = false;
    let mut text = format_mode_line_value(i, buffer_id, format, context, 0, &mut fill_remaining);
    let mut properties = context.properties.borrow_mut().take().unwrap_or_default();
    if fill_remaining {
        let occupied = fit_text_to_cells_with_tab_width(&text, width, tab_width).1;
        let count = width.saturating_sub(occupied);
        text.push_str(&"-".repeat(count));
        properties.characters.extend(std::iter::repeat_n(
            properties.fill.unwrap_or_default(),
            count,
        ));
    }
    // Use the same column conversion and clipping as the visible row. In
    // particular, tabs cover several cells and a clipped wide glyph covers none.
    let mut column = 0usize;
    let mut pixel = 0usize;
    let cell_width = context.cell_width.max(1);
    let pixel_width = geometry.area.bounds.2 as usize;
    let left_scroll_bar = geometry.scroll_bar.filter(|(on_left, _)| *on_left)
        .map_or(0, |(_, width)| width);
    let space_symbol = i.q_soft("space");
    let mut row_text = String::new();
    let mut buffer_name_range = None;
    let mut mouse_face_ranges = Vec::<(usize, usize, Value)>::new();
    let mut properties = properties.characters.into_iter();
    let mut characters = text.chars()
        .map(|character| (character, properties.next().unwrap_or_default()))
        .peekable();
    while let Some((character, properties)) = characters.next() {
        let character = match character {
            '\n' | '\r' => ' ',
            other => other,
        };
        let natural_cells = if character == '\t' {
            let tab_width = tab_width.max(1);
            tab_width - column % tab_width
        } else {
            display_char_width(character)
        };
        let space = properties.display.as_ref().and_then(|display| {
            let Value::Cons(spec) = display else { return None; };
            let spec = spec.borrow();
            space_symbol.filter(|symbol| i.sym_is(&spec.car, *symbol))?;
            Some(DisplaySpace::with_geometry(i, &spec.cdr, pixel_width, cell_width, Some(geometry)))
        });
        let natural_pixels = natural_cells.saturating_mul(cell_width);
        let pixels = space.map_or(natural_pixels, |space| {
            space.advance(pixel, pixel_width, natural_pixels).min(pixel_width.saturating_sub(pixel))
        });
        let cells = if space.is_some() {
            pixels.div_ceil(cell_width).min(width.saturating_sub(column))
        } else {
            natural_cells
        };
        if column.saturating_add(cells) > width {
            break;
        }
        let pixel_end = pixel.saturating_add(pixels);
        if pixel < pixel_end.min(pixel_width)
            && let Some(line) = &mut displayed
            && line.plain.is_none()
        {
            let start = left_scroll_bar.saturating_add(pixel);
            let end = left_scroll_bar.saturating_add(pixel_end.min(pixel_width));
            line.glyphs.push(super::FormattedLineGlyph {
                pixels: start..end,
                source: properties.source,
            });
        }
        if space.is_some() {
            let display = properties.display.as_ref().expect("stretch display property");
            while characters.peek().is_some_and(|(_, next)| {
                next.display.as_ref().is_some_and(|other| crate::lisp::eq_values(display, other))
            }) {
                characters.next();
            }
            if context.graphical && cells > 0 {
                stretch_cells.push((row, left + column, left + column + cells, left + width, pixels));
            }
            row_text.extend(std::iter::repeat_n(' ', cells));
        } else if character == '\t' {
            row_text.extend(std::iter::repeat_n(' ', cells));
        } else {
            row_text.push(character);
        }
        if mouse_highlight
            && cells > 0
            && mouse_face_column
                .is_some_and(|hover| hover >= column && hover < column.saturating_add(cells))
            && let Some(mouse_face) = properties.mouse_face.as_ref()
            && mouse_face.truthy()
        {
            mouse_face_ranges.push((column, cells, mouse_face.clone()));
        }
        push_pointer_region(
            pointer_regions,
            GridPointerRegion {
                row,
                left: left.saturating_add(column),
                width: cells,
                shape: properties.pointer.unwrap_or(GridPointerShape::Arrow),
            },
        );
        if cells > 0
            && (properties.identification
                || (properties.buffer_identification && properties.local_map))
        {
            let start = left.saturating_add(column);
            let end = start.saturating_add(cells);
            match &mut buffer_name_range {
                None => buffer_name_range = Some((start, end)),
                Some((_, right)) if *right == start => *right = end,
                _ => {}
            }
        }
        if cells > 0
            && let Some(text) = properties.help
        {
            let help = GridHelpEcho {
                row,
                left: left.saturating_add(column),
                width: cells,
                text,
                inhibit_substitution: properties.inhibit_substitution,
                source: None,
            };
            if !context.graphical && let Some(line) = &mut displayed {
                push_help_echo(&mut line.help_echoes, help.clone());
            }
            push_help_echo(help_echoes, help);
        }
        column += cells;
        pixel = pixel_end;
    }
    push_pointer_region(
        pointer_regions,
        GridPointerRegion {
            row,
            left: left.saturating_add(column),
            width: width.saturating_sub(column),
            shape: GridPointerShape::Arrow,
        },
    );
    row_text.extend(std::iter::repeat_n(' ', width.saturating_sub(column)));
    let mut style = if let Some(window_faces) = window_faces {
        remapped_named_face(i, faces, window_faces, face_name, 0).finish()
    } else {
        faces.builtin(i, face_name, 0).finish()
    };
    if style == CellStyle::default()
        && matches!(
            face_name,
            "mode-line-active" | "mode-line-inactive" | "header-line"
        )
    {
        style.inverse = true;
    }
    let mut cell_styles = vec![style; width];
    for (column, cells, mouse_face) in mouse_face_ranges {
        let mouse_style = faces.face_value(i, &mouse_face, 0).overlay_on(style);
        let end = column.saturating_add(cells).min(width);
        for cell in cell_styles.iter_mut().take(end).skip(column) {
            *cell = mouse_style;
        }
    }
    let mut character_styles = Vec::with_capacity(row_text.chars().count());
    let mut cell_column = 0usize;
    for character in row_text.chars() {
        let cells = display_char_width(character);
        character_styles.push(if cells == 0 {
            character_styles.last().copied().unwrap_or(style)
        } else {
            cell_styles.get(cell_column).copied().unwrap_or(style)
        });
        cell_column = cell_column.saturating_add(cells);
    }
    place_text_row(screen_row, left, &row_text, &cell_styles, &character_styles, false);
    buffer_name_range
}

fn compose_screen_rows(
    screen: &[Vec<ScreenCell>],
    width: usize,
    default_style: CellStyle,
) -> (
    Vec<String>,
    Vec<Vec<CellStyle>>,
    Vec<Vec<CellStyle>>,
    Vec<Vec<usize>>,
) {
    let mut rows = Vec::with_capacity(screen.len());
    let mut attrs = Vec::with_capacity(screen.len());
    let mut char_attrs = Vec::with_capacity(screen.len());
    let mut cell_offsets = Vec::with_capacity(screen.len());
    for screen_row in screen {
        let mut text = String::new();
        let mut cell_styles = Vec::with_capacity(width);
        let mut char_styles = Vec::new();
        let mut offsets = vec![0; width + 1];
        for column in 0..width {
            offsets[column] = text.len();
            let cell = &screen_row[column];
            cell_styles.push(cell.style);
            if !cell.continuation {
                if cell.chars.is_empty() {
                    text.push(' ');
                    char_styles.push(if cell.occupied {
                        cell.style
                    } else {
                        default_style
                    });
                } else {
                    for (ch, style) in &cell.chars {
                        text.push(*ch);
                        char_styles.push(*style);
                    }
                }
            }
            offsets[column + 1] = text.len();
        }
        rows.push(text);
        attrs.push(cell_styles);
        char_attrs.push(char_styles);
        cell_offsets.push(offsets);
    }
    (rows, attrs, char_attrs, cell_offsets)
}

/// Render a Lisp line into a fixed number of display cells. The source
/// and cell offset maps let the GUI position its caret in GPUI's shaped
/// line while the terminal keeps using cell coordinates.
fn append_rendered_character(
    display: char,
    style: CellStyle,
    hscroll: usize,
    width: usize,
    end_column: usize,
    tab_width: usize,
    column: &mut usize,
    visible_columns: &mut usize,
    rendered: &mut String,
    cell_attrs: &mut [CellStyle],
    char_attrs: &mut Vec<CellStyle>,
    cell_offsets: &mut [usize],
) -> bool {
    let columns = if display == '\t' {
        tab_width - *column % tab_width
    } else {
        display_char_width(display)
    };
    let start_column = *column;
    let next_column = column.saturating_add(columns);
    let before = rendered.len();

    if columns == 0 {
        if start_column >= hscroll && start_column < end_column {
            rendered.push(display);
            char_attrs.push(style);
        }
        return true;
    }

    if next_column <= hscroll {
        *column = next_column;
        return true;
    }
    if start_column >= end_column {
        return false;
    }

    let cell_start = start_column
        .saturating_sub(hscroll)
        .min(width);
    let cell_end = next_column
        .min(end_column)
        .saturating_sub(hscroll)
        .min(width);
    if start_column < hscroll || next_column > end_column {
        // A horizontal boundary can bisect a wide glyph. Preserve its
        // remaining cell geometry with blanks instead of shifting the
        // following text or drawing half a glyph outside the viewport.
        for cell in cell_start..cell_end {
            if let Some(offset) = cell_offsets.get_mut(cell) {
                *offset = rendered.len();
            }
            if let Some(attribute) = cell_attrs.get_mut(cell) {
                *attribute = style;
            }
            rendered.push(' ');
            char_attrs.push(style);
            if let Some(offset) = cell_offsets.get_mut(cell + 1) {
                *offset = rendered.len();
            }
        }
    } else {
        for cell in cell_start..cell_end {
            if let Some(offset) = cell_offsets.get_mut(cell) {
                *offset = before;
            }
            if let Some(attribute) = cell_attrs.get_mut(cell) {
                *attribute = style;
            }
        }
        if display == '\t' {
            for cell in cell_start..cell_end {
                rendered.push(' ');
                char_attrs.push(style);
                if let Some(offset) = cell_offsets.get_mut(cell + 1) {
                    *offset = rendered.len();
                }
            }
        } else {
            rendered.push(display);
            char_attrs.push(style);
        }
        if let Some(offset) = cell_offsets.get_mut(cell_end) {
            *offset = rendered.len();
        }
    }
    *visible_columns = (*visible_columns).max(cell_end.min(width));
    *column = next_column;
    true
}

#[allow(clippy::too_many_arguments)]
fn append_rendered_text(
    text: &str,
    style: CellStyle,
    hscroll: usize,
    width: usize,
    end_column: usize,
    tab_width: usize,
    column: &mut usize,
    visible_columns: &mut usize,
    rendered: &mut String,
    cell_attrs: &mut [CellStyle],
    char_attrs: &mut Vec<CellStyle>,
    cell_offsets: &mut [usize],
) -> bool {
    for raw_display in text.chars() {
        let display = match raw_display {
            '\n' | '\r' => ' ',
            other => other,
        };
        if !append_rendered_character(
            display,
            style,
            hscroll,
            width,
            end_column,
            tab_width,
            column,
            visible_columns,
            rendered,
            cell_attrs,
            char_attrs,
            cell_offsets,
        ) {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn append_rendered_styled_text(
    text: &DisplayText,
    buffer_offset: usize,
    base_style: CellStyle,
    hscroll: usize,
    width: usize,
    end_column: usize,
    tab_width: usize,
    column: &mut usize,
    visible_columns: &mut usize,
    rendered: &mut String,
    cell_attrs: &mut [CellStyle],
    char_attrs: &mut Vec<CellStyle>,
    cell_offsets: &mut [usize],
    object_hits: &mut Vec<GridInputObjectHit>,
    display_cursors: &mut Vec<(usize, usize, usize)>,
    compositions: &mut Vec<RenderedComposition>,
) -> bool {
    for atom in text.atoms() {
        let index = atom.range.start;
        let mut style = text
            .face_styles
            .get(index)
            .copied()
            .unwrap_or_default()
            .overlay_on(base_style);
        if text
            .mouse_face_active
            .get(index)
            .copied()
            .unwrap_or(false)
        {
            style = text
                .mouse_face_styles
                .get(index)
                .copied()
                .unwrap_or_default()
                .overlay_on(style);
        }
        let display = match atom.character {
            _ if atom.composition.is_some() => ' ',
            '\n' | '\r' => ' ',
            other => other,
        };
        let column_before = *column;
        let character_index = char_attrs.len();
        if text.cursor_chars[atom.range.clone()].iter().any(|&marked| marked) {
            display_cursors.push((buffer_offset, column_before.saturating_sub(hscroll), rendered.len()));
        }
        let object = text.mouse_objects.get(index).copied().flatten();
        let fits = append_rendered_character(
            display,
            style,
            hscroll,
            width,
            end_column,
            tab_width,
            column,
            visible_columns,
            rendered,
            cell_attrs,
            char_attrs,
            cell_offsets,
        );
        if (!fits || *column > end_column)
            && let Some(object) = object
            && object_hits.last().is_none_or(|hit| !hit.clipped)
        {
            object_hits.push(GridInputObjectHit {
                left: width,
                right: width,
                object,
                buffer_offset,
                clipped: true,
            });
        }
        if !fits {
            return false;
        }
        if let Some(composition) = atom.composition
            && column_before >= hscroll && character_index < char_attrs.len()
        {
            compositions.push(RenderedComposition {
                column: column_before - hscroll,
                components: Vec::new(),
                style,
                native: Some(RenderedNativeComposition {
                    character_index,
                    source_index: None,
                    prefix: false,
                    bidi_character: atom.character,
                    layout: composition.layout.clone(),
                }),
            });
        }
        if let Some(object) = object {
            let start = column_before.max(hscroll);
            let end = (*column).min(end_column);
            let (left, right) = if start < end {
                (start - hscroll, end - hscroll)
            } else if column_before == *column && column_before > hscroll {
                // A combining character occupies the preceding base cell.
                (column_before - hscroll - 1, column_before - hscroll)
            } else {
                continue;
            };
            if left < width && right > left {
                object_hits.push(GridInputObjectHit {
                    left,
                    right: right.min(width),
                    object,
                    buffer_offset,
                    clipped: false,
                });
            }
        }
    }
    if text.cursor_at_end {
        display_cursors.push((buffer_offset, column.saturating_sub(hscroll), rendered.len()));
    }
    true
}

fn render_text_row<F, V, D, B>(
    text: &EmacsText,
    hscroll: usize,
    width: usize,
    cell_width: usize,
    column_offset: usize,
    tab_width: usize,
    default_style: CellStyle,
    mut style_at: F,
    mut visibility_at: V,
    mut display_at: D,
    mut boundary_strings_at: B,
    include_end_boundary: bool,
    graphical: bool,
    pixel_width: bool,
) -> RenderedRow
where
    F: FnMut(usize) -> CellStyle,
    V: FnMut(usize) -> Visibility,
    D: FnMut(usize) -> Option<DisplayReplacement>,
    B: FnMut(usize) -> Vec<DisplayText>,
{
    let chars: Vec<_> = text.chars().collect();
    let mut rendered = String::new();
    let mut char_attrs = Vec::new();
    let mut cell_attrs = vec![default_style; width];
    let mut source_offsets = vec![0; chars.len() + 1];
    let mut source_columns = vec![0; chars.len() + 1];
    let mut cell_offsets = vec![0; width + 1];
    let hscroll = hscroll.saturating_add(column_offset);
    let mut column = column_offset;
    let mut visible_columns = 0usize;
    let mut leading_tab_columns = 0usize;
    let end_column = if pixel_width {
        usize::MAX
    } else {
        hscroll.saturating_add(width)
    };
    let tab_width = tab_width.max(1);
    let mut hidden_run = false;
    let mut stretches = Vec::new();
    let mut images = Vec::new();
    let mut object_hits = Vec::new();
    let mut display_cursors = Vec::new();
    let mut compositions = Vec::new();
    let mut fringes = Vec::new();
    let mut display_text = false;
    let mut clipped_right = false;

    for (index, ch) in chars.iter().enumerate() {
        let mut keep_rendering = true;
        for string in boundary_strings_at(index) {
            display_text |= !string.text.is_empty();
            if !append_rendered_styled_text(
                &string,
                index,
                default_style,
                hscroll,
                width,
                end_column,
                tab_width,
                &mut column,
                &mut visible_columns,
                &mut rendered,
                &mut cell_attrs,
                &mut char_attrs,
                &mut cell_offsets,
                &mut object_hits,
                &mut display_cursors,
                &mut compositions,
            ) {
                keep_rendering = false;
                clipped_right = true;
                break;
            }
            if graphical && !string.text.is_empty() && column >= hscroll {
                source_offsets[index] = rendered.len();
                source_columns[index] = column;
            }
        }
        let offset = if column < hscroll { 0 } else { rendered.len() };
        source_offsets[index] = offset;
        source_columns[index] = column;
        if !keep_rendering {
            source_offsets[index..].fill(offset);
            source_columns[index..].fill(column);
            break;
        }
        let visibility = visibility_at(index);
        let draw_ellipsis = visibility == Visibility::Ellipsis && !hidden_run;
        if visibility != Visibility::Visible && !draw_ellipsis {
            source_offsets[index + 1] = rendered.len();
            source_columns[index + 1] = column;
            hidden_run = true;
            continue;
        }
        hidden_run = visibility != Visibility::Visible;
        let style = style_at(index);
        let replacement = if draw_ellipsis {
            None
        } else {
            display_at(index)
        };
        display_text |= replacement.as_ref().is_some_and(DisplayReplacement::is_text);
        let keep_rendering = match replacement {
            Some(DisplayReplacement::Hidden) => true,
            Some(DisplayReplacement::Fringe(fringe)) => {
                if graphical {
                    fringes.push(fringe);
                }
                true
            }
            Some(DisplayReplacement::Text(replacement)) => {
                append_rendered_text(
                    &replacement,
                    style,
                    hscroll,
                    width,
                    end_column,
                    tab_width,
                    &mut column,
                    &mut visible_columns,
                    &mut rendered,
                    &mut cell_attrs,
                    &mut char_attrs,
                    &mut cell_offsets,
                )
            }
            Some(DisplayReplacement::StyledText(replacement)) => {
                append_rendered_styled_text(
                    &replacement,
                    index,
                    style,
                    hscroll,
                    width,
                    end_column,
                    tab_width,
                    &mut column,
                    &mut visible_columns,
                    &mut rendered,
                    &mut cell_attrs,
                    &mut char_attrs,
                    &mut cell_offsets,
                    &mut object_hits,
                    &mut display_cursors,
                    &mut compositions,
                )
            }
            Some(DisplayReplacement::Space { columns, spec }) => {
                let first_column = visible_columns;
                let first_character = char_attrs.len();
                let mut keep_rendering = true;
                for _ in 0..columns {
                    if !append_rendered_character(
                        ' ',
                        style,
                        hscroll,
                        width,
                        end_column,
                        tab_width,
                        &mut column,
                        &mut visible_columns,
                        &mut rendered,
                        &mut cell_attrs,
                        &mut char_attrs,
                        &mut cell_offsets,
                    ) {
                        keep_rendering = false;
                        break;
                    }
                }
                if graphical && (first_character < char_attrs.len() || columns == 0) {
                    stretches.push(RenderedStretch {
                        columns: first_column..visible_columns,
                        characters: first_character..char_attrs.len(),
                        source_index: index,
                        spec,
                        tab_width: None,
                        character: ch.unicode().unwrap_or('\u{fffd}'),
                        style,
                    });
                }
                keep_rendering
            }
            Some(DisplayReplacement::GlyphlessText(replacement, glyphless_style)) => {
                append_rendered_text(
                    &replacement,
                    glyphless_style,
                    hscroll,
                    width,
                    end_column,
                    tab_width,
                    &mut column,
                    &mut visible_columns,
                    &mut rendered,
                    &mut cell_attrs,
                    &mut char_attrs,
                    &mut cell_offsets,
                )
            }
            Some(DisplayReplacement::CompositionDefault(source_width)) => {
                let mut components: Vec<char> = chars
                    .iter()
                    .skip(index)
                    .take(source_width)
                    .filter_map(|character| character.unicode())
                    .collect();
                if components.is_empty() {
                    components.push(ch.unicode().unwrap_or('\u{fffd}'));
                }
                if graphical {
                    if let Some(base) = components.first().copied() {
                        let base_column = column;
                        let keep_rendering = append_rendered_character(
                            base,
                            style,
                            hscroll,
                            width,
                            end_column,
                            tab_width,
                            &mut column,
                            &mut visible_columns,
                            &mut rendered,
                            &mut cell_attrs,
                            &mut char_attrs,
                            &mut cell_offsets,
                        );
                        if keep_rendering
                            && components.len() > 1
                            && base_column >= hscroll
                            && base_column < end_column
                        {
                            compositions.push(RenderedComposition {
                                column: base_column.saturating_sub(hscroll),
                                components,
                                style,
                                native: None,
                            });
                        }
                        keep_rendering
                    } else {
                        true
                    }
                } else {
                    let text = components.into_iter().collect::<String>();
                    append_rendered_text(
                        &text,
                        style,
                        hscroll,
                        width,
                        end_column,
                        tab_width,
                        &mut column,
                        &mut visible_columns,
                        &mut rendered,
                        &mut cell_attrs,
                        &mut char_attrs,
                        &mut cell_offsets,
                    )
                }
            }
            Some(DisplayReplacement::NativeComposition(layout)) => {
                let base_column = column;
                let character_index = char_attrs.len();
                let keep_rendering = append_rendered_character(
                    ' ', style, hscroll, width, end_column, tab_width, &mut column,
                    &mut visible_columns, &mut rendered, &mut cell_attrs, &mut char_attrs, &mut cell_offsets,
                );
                if base_column >= hscroll && character_index < char_attrs.len() {
                    compositions.push(RenderedComposition {
                        column: base_column - hscroll,
                        components: Vec::new(),
                        style,
                        native: Some(RenderedNativeComposition {
                            character_index,
                            source_index: Some(index),
                            prefix: false,
                            bidi_character: ch.unicode().unwrap_or('\u{fffd}'),
                            layout,
                        }),
                    });
                }
                keep_rendering
            }
            Some(DisplayReplacement::Image {
                source,
                object_source,
                pointer,
                index,
                conversion,
                transform_smoothing,
                width: image_width,
                height: image_height,
                masked,
                intrinsic_width,
                intrinsic_height,
                map,
                slice,
                ..
            }) => {
                let image_column = column;
                // Reserve full grid cells for the image before placing later text.
                let image_columns = image_visible_dimensions(
                    image_width,
                    image_height,
                    intrinsic_width,
                    intrinsic_height,
                    slice,
                )
                    .0
                    .map(|pixels| pixels.div_ceil(cell_width.max(1)))
                    .unwrap_or(1)
                    .max(1);
                let visible = image_column >= hscroll && image_column < end_column;
                if visible {
                    images.push(RenderedImage {
                        column: image_column - hscroll,
                        object_source,
                        pointer,
                        source,
                        index,
                        conversion,
                        transform_smoothing,
                        width: image_width,
                        height: image_height,
                        masked,
                        intrinsic_width,
                        intrinsic_height,
                        map,
                        slice,
                    });
                }
                let mut keep_rendering = true;
                for _ in 0..image_columns {
                    if !append_rendered_character(
                        ' ',
                        style,
                        hscroll,
                        width,
                        end_column,
                        tab_width,
                        &mut column,
                        &mut visible_columns,
                        &mut rendered,
                        &mut cell_attrs,
                        &mut char_attrs,
                        &mut cell_offsets,
                    ) {
                        keep_rendering = false;
                        break;
                    }
                }
                keep_rendering
            }
            None => {
                let display = if draw_ellipsis {
                    '…'
                } else {
                    match ch.unicode().unwrap_or('\u{fffd}') {
                        '\n' | '\r' => ' ',
                        other => other,
                    }
                };
                if display == '\t' && rendered.is_empty() {
                    let columns = tab_width - column % tab_width;
                    if column.saturating_add(columns).min(end_column) > hscroll.max(column) {
                        leading_tab_columns = columns;
                    }
                }
                let first_column = visible_columns;
                let first_character = char_attrs.len();
                let keep_rendering = append_rendered_character(
                    display,
                    style,
                    hscroll,
                    width,
                    end_column,
                    tab_width,
                    &mut column,
                    &mut visible_columns,
                    &mut rendered,
                    &mut cell_attrs,
                    &mut char_attrs,
                    &mut cell_offsets,
                );
                if display == '\t' && first_character < char_attrs.len()
                    && compositions.iter().any(|composition| composition.native.is_some())
                {
                    stretches.push(RenderedStretch {
                        columns: first_column..visible_columns,
                        characters: first_character..char_attrs.len(),
                        source_index: index,
                        spec: Value::Nil,
                        tab_width: Some(tab_width),
                        character: display,
                        style,
                    });
                }
                keep_rendering
            }
        };
        let offset = if column < hscroll { 0 } else { rendered.len() };
        source_offsets[index + 1] = offset;
        source_columns[index + 1] = column;
        if !keep_rendering {
            clipped_right = true;
            source_offsets[index + 2..].fill(offset);
            source_columns[index + 2..].fill(column);
            break;
        }
    }

    if include_end_boundary {
        for string in boundary_strings_at(chars.len()) {
            display_text |= !string.text.is_empty();
            if !append_rendered_styled_text(
                &string,
                chars.len(),
                default_style,
                hscroll,
                width,
                end_column,
                tab_width,
                &mut column,
                &mut visible_columns,
                &mut rendered,
                &mut cell_attrs,
                &mut char_attrs,
                &mut cell_offsets,
                &mut object_hits,
                &mut display_cursors,
                &mut compositions,
            ) {
                clipped_right = true;
                break;
            }
            if graphical && !string.text.is_empty() && column >= hscroll {
                source_offsets[chars.len()] = rendered.len();
                source_columns[chars.len()] = column;
            }
        }
    }
    let offset = if column < hscroll { 0 } else { rendered.len() };
    source_offsets[chars.len()] = offset;
    source_columns[chars.len()] = column;

    // The line end maps to the end of its visible text, before padding.
    let padding_char_start = char_attrs.len();
    for cell in visible_columns..width {
        cell_offsets[cell] = rendered.len();
        if !pixel_width {
            rendered.push(' ');
            cell_attrs[cell].box_style = None;
            let mut padding_style = default_style;
            padding_style.box_style = None;
            char_attrs.push(padding_style);
        }
        cell_offsets[cell + 1] = rendered.len();
    }
    cell_offsets[width] = rendered.len();
    RenderedRow {
        text: rendered,
        cell_attrs,
        char_attrs,
        source_offsets,
        source_columns,
        cell_offsets,
        visible_columns,
        leading_tab_columns,
        padding_char_start,
        stretches,
        images,
        object_hits,
        display_cursors,
        compositions,
        fringes,
        pixel_width,
        display_text,
        prefix_characters: 0,
        clipped_right: clipped_right || column > end_column,
    }
}

fn render_display_prefix(
    replacement: &DisplayReplacement,
    width: usize,
    cell_width: usize,
    tab_width: usize,
    default_style: CellStyle,
    graphical: bool,
    native: bool,
) -> RenderedRow {
    let pixel_width = native && replacement.is_text();
    let mut row = render_text_row(
        &EmacsText::from(" "),
        0,
        width,
        cell_width,
        0,
        tab_width,
        default_style,
        |_| default_style,
        |_| Visibility::Visible,
        |_| Some(replacement.clone()),
        |_| Vec::new(),
        false,
        graphical,
        pixel_width,
    );
    let text = match replacement {
        DisplayReplacement::Text(text) => Some(text.as_str()),
        DisplayReplacement::StyledText(text) if text.compositions.is_empty() => Some(text.text.as_str()),
        _ => None,
    };
    if native && let Some(text) = text.filter(|text| text.contains('\t')) {
        let mut column = 0usize;
        let mut character_index = 0usize;
        let tab_width = tab_width.max(1);
        for character in text.chars() {
            let tab = character == '\t';
            let columns = if tab { tab_width - column % tab_width } else { display_char_width(character) };
            let next_column = column.saturating_add(columns);
            let next_character = character_index.saturating_add(if tab { columns } else { 1 });
            if tab && character_index < row.padding_char_start && column < row.visible_columns
                && column < row.cell_attrs.len()
            {
                let characters = character_index..next_character.min(row.padding_char_start);
                let columns = column..next_column.min(row.visible_columns).min(row.cell_attrs.len());
                for style in &mut row.char_attrs[characters.clone()] {
                    style.box_style = None;
                    style.font_height = style.font_height.map(appkit_tab_font_height);
                }
                for style in &mut row.cell_attrs[columns.clone()] {
                    style.box_style = None;
                    style.font_height = style.font_height.map(appkit_tab_font_height);
                }
                row.stretches.push(RenderedStretch {
                    columns, characters, source_index: 0, spec: Value::Nil, tab_width: Some(tab_width),
                    character, style: row.char_attrs[character_index],
                });
            }
            column = next_column;
            character_index = next_character;
        }
        row.stretches.sort_by_key(|stretch| stretch.characters.start);
    }
    row
}

fn prepend_rendered_prefix_row(
    mut prefix: RenderedRow,
    prefix_width: usize,
    mut row: RenderedRow,
) -> RenderedRow {
    if prefix_width == 0 {
        return row;
    }
    let prefix_bytes = prefix.text.len();
    let prefix_char_count = prefix.char_attrs.len();
    let mut text = String::with_capacity(prefix_bytes.saturating_add(row.text.len()));
    text.push_str(&prefix.text);
    text.push_str(&row.text);
    row.text = text;
    row.leading_tab_columns = prefix.leading_tab_columns;
    row.display_text |= prefix.display_text;
    row.prefix_characters = prefix_char_count;
    row.clipped_right |= prefix.clipped_right;

    prefix.cell_attrs.truncate(prefix_width);
    prefix.cell_attrs.extend(row.cell_attrs);
    row.cell_attrs = prefix.cell_attrs;
    prefix.char_attrs.extend(row.char_attrs);
    row.char_attrs = prefix.char_attrs;
    row.source_offsets
        .iter_mut()
        .for_each(|offset| *offset = offset.saturating_add(prefix_bytes));

    prefix.cell_offsets.truncate(prefix_width);
    prefix.cell_offsets.extend(
        row.cell_offsets
            .iter()
            .map(|offset| offset.saturating_add(prefix_bytes)),
    );
    row.cell_offsets = prefix.cell_offsets;
    row.visible_columns = row.visible_columns.saturating_add(prefix_width);
    row.padding_char_start = prefix_char_count.saturating_add(row.padding_char_start);

    for stretch in &mut row.stretches {
        stretch.offset(prefix_width, prefix_char_count);
    }
    prefix.stretches.append(&mut row.stretches);
    row.stretches = prefix.stretches;
    for image in &mut row.images {
        image.column = image.column.saturating_add(prefix_width);
    }
    prefix.images.append(&mut row.images);
    row.images = prefix.images;
    for composition in &mut row.compositions {
        composition.column = composition.column.saturating_add(prefix_width);
        if let Some(native) = &mut composition.native {
            native.character_index = native.character_index.saturating_add(prefix_char_count);
        }
    }
    for composition in &mut prefix.compositions {
        if let Some(native) = &mut composition.native {
            native.prefix = true;
        }
    }
    prefix.compositions.append(&mut row.compositions);
    row.compositions = prefix.compositions;
    prefix.fringes.append(&mut row.fringes);
    row.fringes = prefix.fringes;
    row
}

fn prepend_rendered_prefix(
    prefix: &EmacsText,
    prefix_width: usize,
    tab_width: usize,
    default_style: CellStyle,
    mut row: RenderedRow,
) -> RenderedRow {
    if prefix_width == 0 {
        return row;
    }
    let prefix: String = prefix
        .chars()
        .map(|character| character.unicode().unwrap_or('\u{fffd}'))
        .collect();
    let prefix = fit_text_to_cells_with_tab_width(&prefix, prefix_width, tab_width).0;
    let prefix_bytes = prefix.len();
    let prefix_char_count = prefix.chars().count();
    let mut prefix_cell_offsets = vec![0; prefix_width + 1];
    let mut column = 0usize;
    for (byte, character) in prefix.char_indices() {
        let width = display_char_width(character);
        for cell in column..column.saturating_add(width).min(prefix_width) {
            prefix_cell_offsets[cell] = byte;
        }
        column = column.saturating_add(width);
    }
    for offset in prefix_cell_offsets.iter_mut().skip(column).take(prefix_width - column) {
        *offset = prefix_bytes;
    }
    prefix_cell_offsets[prefix_width] = prefix_bytes;

    let mut text = String::with_capacity(prefix_bytes.saturating_add(row.text.len()));
    text.push_str(&prefix);
    text.push_str(&row.text);
    row.text = text;
    row.prefix_characters = prefix_char_count;
    let mut cell_attrs = vec![default_style; prefix_width];
    cell_attrs.extend(row.cell_attrs);
    row.cell_attrs = cell_attrs;
    let mut char_attrs = vec![default_style; prefix_char_count];
    char_attrs.extend(row.char_attrs);
    row.char_attrs = char_attrs;
    row.source_offsets
        .iter_mut()
        .for_each(|offset| *offset = offset.saturating_add(prefix_bytes));
    let mut cell_offsets = prefix_cell_offsets[..prefix_width].to_vec();
    cell_offsets.extend(
        row.cell_offsets
            .iter()
            .map(|offset| offset.saturating_add(prefix_bytes)),
    );
    row.cell_offsets = cell_offsets;
    row.visible_columns = row.visible_columns.saturating_add(prefix_width);
    row.padding_char_start = row.padding_char_start.saturating_add(prefix_char_count);
    for stretch in &mut row.stretches {
        stretch.offset(prefix_width, prefix_char_count);
    }
    for image in &mut row.images {
        image.column = image.column.saturating_add(prefix_width);
    }
    for composition in &mut row.compositions {
        composition.column = composition.column.saturating_add(prefix_width);
        if let Some(native) = &mut composition.native {
            native.character_index = native.character_index.saturating_add(prefix_char_count);
        }
    }
    row
}

/// Truncate and pad text to WIDTH display columns. The tuple contains the
/// padded text, occupied columns before padding, and visible text's byte end.
pub fn fit_text_to_cells(text: &str, width: usize) -> (String, usize, usize) {
    fit_text_to_cells_with_tab_width(text, width, 8)
}

pub fn fit_text_to_cells_with_tab_width(
    text: &str,
    width: usize,
    tab_width: usize,
) -> (String, usize, usize) {
    let (mut rendered, columns) = clip_text_to_cells(text, width, tab_width);
    let visible_bytes = rendered.len();
    rendered.push_str(&" ".repeat(width.saturating_sub(columns)));
    (rendered, columns, visible_bytes)
}

pub(super) fn clip_text_to_cells(text: &str, width: usize, tab_width: usize) -> (String, usize) {
    let mut rendered = String::new();
    let mut columns = 0usize;
    let tab_width = tab_width.max(1);
    for raw_ch in text.chars() {
        let ch = match raw_ch {
            '\n' | '\r' => ' ',
            _ => raw_ch,
        };
        let char_width = if ch == '\t' {
            tab_width - columns % tab_width
        } else {
            display_char_width(ch)
        };
        let next = columns.saturating_add(char_width);
        if next > width {
            break;
        }
        if ch == '\t' {
            rendered.push_str(&" ".repeat(char_width));
        } else {
            rendered.push(ch);
        }
        columns = next;
    }
    (rendered, columns)
}
// ---------- face resolution ----------
//
// GNU realizes faces in xfaces.c (`realize_face' +
// `compute_char_face'): the `default' face seeds every cell, the
// active region and `face'/`font-lock-face' text properties overlay
// it, and overlays stack on top by ascending `priority'.  The face
// attribute layers here are the same: defface specs land in
// `Interp::face_table' via `internal-set-lisp-face-attribute'/the
// prelude's `face-spec-set', `(set-face-attribute FACE t ...)' goes to
// `face_t_table', and `face-alias' links resolve like GNU's
// `lface_from_face_name'.

/// Per-render face computation: symbol/keyword ids looked up once,
/// the color name table from `color-name-rgb-alist', and a cache of
/// already-resolved named faces.
struct FaceCtx {
    // Symbol ids for property names (SymId::MAX = missing).
    face: u32,
    font_lock_face: u32,
    mouse_face: u32,
    pointer: u32,
    line_spacing: u32,
    line_height: u32,
    mark_active: u32,
    face_remapping_alist: u32,
    inherit: u32,
    invisible: u32,
    buffer_invisibility_spec: u32,
    box_color: u32,
    box_line_width: u32,
    box_style: u32,
    /// `color-name-rgb-alist' folded into (canonical name -> rgb).
    colors: HashMap<EmacsText, (u8, u8, u8)>,
    tty_colors: HashMap<EmacsText, FaceColor>,
    tty_palette: Option<Vec<FaceColor>>,
    native_colors: std::cell::RefCell<HashMap<EmacsText, Option<CellColor>>>,
    native_color_appearance: Option<&'static str>,
    /// Face family names interned for compact, copyable cell styles.
    font_families: Vec<String>,
    font_family_ids: HashMap<String, u16>,
    /// Bitmap face backgrounds interned for compact cell styles.
    stipples: Vec<GridStipple>,
    stipple_ids: HashMap<GridStipple, u16>,
    stipple_files: HashMap<EmacsText, Option<u16>>,
    bitmap_directory: EmacsText,
    /// Resolved face name -> merged StyleMix.
    cache: HashMap<crate::lisp::value::SymId, StyleMix>,
    /// Resolved `default' face values used by :reset in other face specs.
    default_style: Option<CellStyle>,
    /// Foreground from this frame's `foreground-color' parameter. It is a
    /// fallback for the default face, so an explicit default-face foreground
    /// still takes precedence.
    frame_default_foreground: Option<FaceColor>,
    /// Background from this frame's `background-color' parameter. It is a
    /// fallback for the default face, so an explicit default-face background
    /// still takes precedence.
    frame_default_background: Option<FaceColor>,
    /// Face attribute overrides stored on the rendered frame.
    frame_face_attributes: Vec<(crate::lisp::value::SymId, Value)>,
    native_frame: Option<crate::editor::FrameRef>,
    native_string_composition_fonts: std::cell::RefCell<NativeCompositionFonts>,
    terminal_encoder: Option<Rc<super::TerminalEncoder>>,
}

impl FaceCtx {
    fn new(i: &Interp, frame: Option<&crate::editor::FrameRef>) -> FaceCtx {
        let sym = |n: &str| i.intern_soft(n).unwrap_or(u32::MAX);
        let mut colors: HashMap<EmacsText, (u8, u8, u8)> = HashMap::new();
        // The eight standard colors come from tty-standard-colors so
        // they resolve even if color-name-rgb-alist never loads.
        for (n, r, g, b) in [
            ("black", 0u32, 0u32, 0u32),
            ("red", 65535, 0, 0),
            ("green", 0, 65535, 0),
            ("yellow", 65535, 65535, 0),
            ("blue", 0, 0, 65535),
            ("magenta", 65535, 0, 65535),
            ("cyan", 0, 65535, 65535),
            ("white", 65535, 65535, 65535),
        ] {
            colors.insert(
                EmacsText::from(n),
                ((r / 256) as u8, (g / 256) as u8, (b / 256) as u8),
            );
        }
        if let Value::Cons(_) = i.symbol_value(sym("color-name-rgb-alist")) {
            let alist = i.symbol_value(sym("color-name-rgb-alist"));
            if let Ok(entries) = alist.list_to_vec() {
                for e in entries {
                    if let Value::Cons(c) = &e {
                        let (k, v) = {
                            let cb = c.borrow();
                            (cb.car.clone(), cb.cdr.clone())
                        };
                        if let Value::Str(name) = &k {
                            if let Ok(rgb) = v.list_to_vec() {
                                let mut c8 = [0u8; 3];
                                let mut ok = rgb.len() >= 3;
                                for (n, x) in rgb.iter().take(3).enumerate() {
                                    match x {
                                        Value::Int(v) => {
                                            c8[n] = ((*v).clamp(0, 65535) / 256) as u8;
                                        }
                                        _ => ok = false,
                                    }
                                }
                                if ok {
                                    colors.insert(
                                        name.borrow().to_lowercase().replace(' ', ""),
                                        (c8[0], c8[1], c8[2]),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        let bitmap_directory = frame
            .map(|frame| frame.borrow().selected.borrow().buffer)
            .and_then(|buffer| {
                let symbol = i.q_soft("default-directory")?;
                i.buffer_local_toplevel_value(symbol, buffer)
                    .or_else(|| i.default_toplevel_value(symbol))
            })
            .and_then(|value| match value {
                Value::Str(directory) => Some(directory.borrow().clone()),
                _ => None,
            })
            .unwrap_or_else(|| crate::editor::default_directory(i));
        let frame_face_attributes = frame
            .map(|frame| frame.borrow().face_attributes.clone())
            .unwrap_or_default();
        let terminal_encoder = frame.and_then(|frame| {
            let value = Value::Frame(frame.clone());
            if let Some(index) = crate::editor::attached_tty::index(i, &value) {
                return i.attached_terminals[index].terminal_encoder.clone();
            }
            crate::editor::winxtra::local_terminal(i, &value)?;
            i.terminal_encoder.clone()
        });
        let mut tty_colors = HashMap::new();
        let color_cells = frame.map_or(0, |frame| {
            crate::editor::winxtra::tty_color_cells(i, &Value::Frame(frame.clone()))
        });
        let mut tty_palette = None;
        if color_cells > 0
            && let Some(symbol) = i.q_soft("tty-defined-color-alist")
            && let Ok(entries) = i.symbol_value(symbol).list_to_vec()
        {
            // A direct-color terminal registers packed RGB values as indices.
            // When a frame selects an indexed mode, let the terminal writer
            // quantize those RGB values against its indexed palette.
            let packed_palette = color_cells <= 256 && entries.iter().any(|entry| {
                entry.list_to_vec().ok().is_some_and(|parts| {
                    parts.get(1).and_then(Value::int).is_some_and(|index| index >= 256)
                })
            });
            if color_cells <= 256 && !packed_palette {
                tty_palette = Some(Vec::with_capacity(entries.len()));
            }
            for entry in entries {
                let Ok(parts) = entry.list_to_vec() else {
                    continue;
                };
                let [Value::Str(name), Value::Int(index), components @ ..] = parts.as_slice() else {
                    continue;
                };
                let Ok(index) = u32::try_from(*index) else {
                    continue;
                };
                if !packed_palette && index as usize >= color_cells {
                    continue;
                }
                let rgb = match components {
                    [Value::Int(r), Value::Int(g), Value::Int(b)] => {
                        let component = |value: i128| (value.clamp(0, 65535) >> 8) as u8;
                        Some(CellColor(component(*r), component(*g), component(*b)))
                    }
                    _ => None,
                };
                let color = FaceColor { rgb, tty_index: (!packed_palette).then_some(index) };
                tty_colors
                    .entry(name.borrow().to_lowercase().replace(' ', ""))
                    .or_insert(color);
                if rgb.is_some() && let Some(palette) = &mut tty_palette {
                    palette.push(color);
                }
            }
        }
        let mut ctx = FaceCtx {
            face: sym("face"),
            font_lock_face: sym("font-lock-face"),
            mouse_face: sym("mouse-face"),
            pointer: sym("pointer"),
            line_spacing: sym("line-spacing"),
            line_height: sym("line-height"),
            mark_active: sym("mark-active"),
            face_remapping_alist: sym("face-remapping-alist"),
            inherit: sym(":inherit"),
            invisible: sym("invisible"),
            buffer_invisibility_spec: sym("buffer-invisibility-spec"),
            box_color: sym(":color"),
            box_line_width: sym(":line-width"),
            box_style: sym(":style"),
            colors,
            tty_colors,
            tty_palette,
            font_families: Vec::new(),
            font_family_ids: HashMap::new(),
            stipples: Vec::new(),
            stipple_ids: HashMap::new(),
            stipple_files: HashMap::new(),
            bitmap_directory,
            cache: HashMap::new(),
            frame_default_foreground: None,
            frame_default_background: None,
            frame_face_attributes,
            native_colors: std::cell::RefCell::new(HashMap::new()),
            native_color_appearance: frame.and_then(|frame| {
                crate::lisp::builtins::nsgui::ns_color_appearance_for_frame(i, frame)
            }),
            native_frame: frame.filter(|frame| crate::editor::ns_frame::has_native_layout(frame)).cloned(),
            native_string_composition_fonts: std::cell::RefCell::default(),
            terminal_encoder,
            default_style: None,
        };
        if let Some(frame) = frame {
            ctx.frame_default_foreground = i
                .q_soft("foreground-color")
                .and_then(|parameter| {
                    let value = crate::lisp::eval::plist_get_v(
                        &frame.borrow().params,
                        &Value::Sym(parameter),
                    );
                    ctx.face_color(&value)
                });
            ctx.frame_default_background = i
                .q_soft("background-color")
                .and_then(|parameter| {
                    let value = crate::lisp::eval::plist_get_v(
                        &frame.borrow().params,
                        &Value::Sym(parameter),
                    );
                    ctx.face_color(&value)
                });
        }
        ctx
    }

    fn face_color(&self, value: &Value) -> Option<FaceColor> {
        if let Value::Str(name) = value
            && !self.tty_colors.is_empty()
            && let Some(color) = self.tty_colors.get(&name.borrow().to_lowercase().replace(' ', ""))
        {
            return Some(*color);
        }
        let rgb = self.color(value)?;
        if let Some(palette) = &self.tty_palette {
            return nearest_tty_color(palette, rgb);
        }
        FaceColor::from_cell(Some(rgb), None)
    }

    /// Resolve NS palette colors and explicit RGB values before named fallbacks.
    fn color(&self, v: &Value) -> Option<CellColor> {
        let standard = match v {
            Value::Str(name) if self.native_frame.is_some() => {
                crate::lisp::builtins::nsgui::ns_standard_color_rgb(&name.borrow())
            }
            _ => None,
        };
        if let Some((red, green, blue)) = standard
            .or_else(|| crate::lisp::builtins::misc::parse_color_16(v))
        {
            return Some(CellColor(
                (red / 256) as u8,
                (green / 256) as u8,
                (blue / 256) as u8,
            ));
        }
        let Value::Str(s) = v else {
            return None;
        };
        let t = s.borrow();
        let canon = t.to_lowercase().replace(' ', "");
        if let Some(&(r, g, b)) = self.colors.get(&canon) {
            return Some(CellColor(r, g, b));
        }
        self.native_frame.as_ref()?;
        *self.native_colors.borrow_mut().entry(t.clone()).or_insert_with(|| {
            crate::lisp::builtins::nsgui::ns_catalog_color_rgb(&t.to_unicode_lossy(), self.native_color_appearance)
                .map(|(r, g, b)| CellColor((r / 256) as u8, (g / 256) as u8, (b / 256) as u8))
        })
    }

    fn font_family_id(&mut self, value: &Value) -> Option<u16> {
        let Value::Str(name) = value else {
            return None;
        };
        let family = name.borrow().to_unicode_lossy();
        if let Some(id) = self.font_family_ids.get(&family) {
            return Some(*id);
        }
        let id = u16::try_from(self.font_families.len()).ok()?;
        self.font_families.push(family.clone());
        self.font_family_ids.insert(family, id);
        Some(id)
    }

    fn stipple_id(&mut self, i: &Interp, value: &Value) -> Option<Option<u16>> {
        if value.is_nil() {
            return Some(None);
        }
        if let Value::Str(file) = value {
            let file = file.borrow().clone();
            if let Some(id) = self.stipple_files.get(&file) {
                return id.map(Some);
            }
            let id = read_stipple_file(i, &file, &self.bitmap_directory)
                .and_then(|stipple| self.intern_stipple(stipple));
            self.stipple_files.insert(file, id);
            return id.map(Some);
        }
        let values = match value {
            Value::Vec(vector) => vector.borrow().clone(),
            Value::Cons(_) => value.list_to_vec().ok()?,
            _ => return None,
        };
        if values.len() != 3 {
            return None;
        }
        let width = usize::try_from(values[0].int()?.max(1)).ok()?;
        let height = usize::try_from(values[1].int()?.max(1)).ok()?;
        let width = u16::try_from(width).ok()?;
        let height = u16::try_from(height).ok()?;
        let Value::Str(data) = &values[2] else {
            return None;
        };
        let bytes: Vec<u8> = data
            .borrow()
            .chars()
            .map(|character| {
                character
                    .byte8()
                    .or_else(|| u8::try_from(character.code()).ok())
            })
            .collect::<Option<_>>()?;
        let row_bytes = usize::from(width).div_ceil(8);
        let data_len = row_bytes.checked_mul(usize::from(height))?;
        if bytes.len() < data_len {
            return None;
        }
        let stipple = GridStipple {
            width,
            height,
            data: Arc::<[u8]>::from(bytes[..data_len].to_vec()),
        };
        self.intern_stipple(stipple).map(Some)
    }

    fn intern_stipple(&mut self, stipple: GridStipple) -> Option<u16> {
        if let Some(id) = self.stipple_ids.get(&stipple) {
            return Some(*id);
        }
        let id = u16::try_from(self.stipples.len()).ok()?;
        self.stipples.push(stipple.clone());
        self.stipple_ids.insert(stipple, id);
        Some(id)
    }

    fn parse_box_style(&self, i: &Interp, value: &Value) -> Option<BoxStyle> {
        if value.is_nil() {
            return None;
        }
        let mut style = BoxStyle::default();
        match value {
            Value::Str(_) => style.color = self.color(value),
            Value::Cons(_) => {
                let line_width = crate::lisp::eval::plist_get(value, self.box_line_width);
                if let Value::Int(width) = line_width {
                    let width = width.clamp(i16::MIN as i128, i16::MAX as i128) as i16;
                    style.vertical_width = width.saturating_abs();
                    style.horizontal_width = width;
                } else if let Value::Cons(widths) = line_width {
                    let (vertical, horizontal) = {
                        let widths = widths.borrow();
                        (widths.car.int(), widths.cdr.int())
                    };
                    if let Some(width) = vertical {
                        style.vertical_width =
                            width.clamp(i16::MIN as i128, i16::MAX as i128) as i16;
                    }
                    if let Some(width) = horizontal {
                        style.horizontal_width =
                            width.clamp(i16::MIN as i128, i16::MAX as i128) as i16;
                    }
                }
                style.color = self.color(&crate::lisp::eval::plist_get(value, self.box_color));
                if let Value::Sym(box_style) = crate::lisp::eval::plist_get(value, self.box_style) {
                    style.kind = match i.symbol_name(box_style).as_str() {
                        "released-button" => BoxStyleKind::Released,
                        "pressed-button" => BoxStyleKind::Pressed,
                        _ => BoxStyleKind::Flat,
                    };
                }
            }
            _ => {}
        }
        Some(style)
    }

    fn decoration_color(&self, value: &Value) -> Option<CellColor> {
        match value {
            Value::Cons(_) => self.color(&crate::lisp::eval::plist_get(value, self.box_color)),
            _ => self.color(value),
        }
    }

    fn underline_style(&self, i: &Interp, value: &Value) -> UnderlineStyle {
        if matches!(value, Value::Cons(_))
            && let Value::Sym(style) = crate::lisp::eval::plist_get(value, self.box_style)
        {
            return match i.symbol_name(style).as_str() {
                "double-line" => UnderlineStyle::Double,
                "wave" => UnderlineStyle::Wave,
                "dots" => UnderlineStyle::Dots,
                "dashes" => UnderlineStyle::Dashes,
                _ => UnderlineStyle::Single,
            };
        }
        UnderlineStyle::Single
    }

    /// Merge one named face's attributes (spec layer first, then the
    /// new-frame defaults layer like GNU's realize_default_face, then
    /// the compiled-in basic-face fallbacks).
    fn builtin(&mut self, i: &Interp, name: &str, depth: u32) -> StyleMix {
        let mut mix = match i.q_soft(name) {
            Some(face) => self.named(i, &face, depth),
            None => builtin_face_defaults(i, name),
        };
        if mix.font_height_scale.is_some() {
            let default = self.default_style.and_then(|style| style.font_height).unwrap_or(140);
            mix.font_height = Some(mix.resolved_font_height(default));
            mix.font_height_scale = None;
        }
        mix
    }

    fn named(&mut self, i: &Interp, name: &crate::lisp::value::SymId, depth: u32) -> StyleMix {
        if let Some(s) = self.cache.get(name) {
            return *s;
        }
        // The realized value: face_table plist (defface/theme layer)
        // over the new-frame defaults layer over built-in defaults.
        let mut mix = builtin_face_defaults(i, crate::editor::builtin_face_name(i, *name).unwrap_or(""));
        let frame_face = self
            .frame_face_attributes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, plist)| plist.clone());
        if depth < 16 {
            let mut inherit = Value::Nil;
            let mut attributes = StyleMix::default();
            let defaults = i.face_t_table.iter().find(|(face, _)| face == name).map(|(_, plist)| plist);
            let global = i.face_table.iter().find(|(face, _)| face == name).map(|(_, plist)| plist);
            let unspecified = i.q_soft("unspecified");
            for plist in [defaults, global, frame_face.as_ref()].into_iter().flatten() {
                if let Some(value) = crate::lisp::eval::plist_lookup(plist, self.inherit)
                    && !matches!(value, Value::Sym(symbol) if Some(symbol) == unspecified)
                {
                    inherit = value;
                }
                let layer = self.attrs(i, plist);
                if layer.font_height_scale.is_some() {
                    // A later definition of the same face replaces its
                    // height. The factor composes with inherited faces,
                    // not with the previous definition of this attribute.
                    attributes.font_height = None;
                    attributes.font_height_scale = None;
                }
                attributes.merge(&layer);
            }
            // Resolve the effective inheritance before applying explicit attributes.
            mix.merge(&self.face_value(i, &inherit, depth + 1));
            mix.merge(&attributes);
        }
        if i.symbol_name(*name) == "default" {
            // Cache the realized default size, so inheriting it cannot apply
            // its own relative factor for a second time.
            if mix.font_height_scale.is_some() {
                mix.font_height = Some(mix.resolved_font_height(140));
                mix.font_height_scale = None;
            }
            if mix.fg.is_none()
                && let Some(color) = self.frame_default_foreground
            {
                mix.fg = Some(Some(color));
            }
            if mix.bg.is_none()
                && let Some(color) = self.frame_default_background
            {
                mix.bg = Some(Some(color));
            }
        }
        self.cache.insert(*name, mix);
        mix
    }

    /// One face's attribute plist: :inherit expands first (GNU merge
    /// order), then the face's own attributes override it.
    fn face_plist(&mut self, i: &Interp, plist: &Value, depth: u32) -> StyleMix {
        let mut mix = StyleMix::default();
        if depth >= 16 {
            return mix;
        }
        let inherit = crate::lisp::eval::plist_get(plist, self.inherit);
        if inherit.truthy() {
            mix.merge(&self.face_value(i, &inherit, depth + 1));
        }
        mix.merge(&self.attrs(i, plist));
        mix
    }

    /// The attribute keywords of a plist, without :inherit.
    /// The attribute keywords of a plist, without :inherit.
    fn attrs(&mut self, i: &Interp, plist: &Value) -> StyleMix {
        let mut mix = StyleMix::default();
        let default_style = self.default_style.unwrap_or_else(|| CellStyle {
            fg: self.frame_default_foreground.and_then(|color| color.rgb),
            bg: self.frame_default_background.and_then(|color| color.rgb),
            tty_fg: self.frame_default_foreground.and_then(|color| color.tty_index),
            tty_bg: self.frame_default_background.and_then(|color| color.tty_index),
            ..CellStyle::default()
        });
        let Ok(items) = plist.list_to_vec() else {
            return mix;
        };
        for kv in items.chunks(2) {
            let (Some(k), Some(v)) = (i.sym_id(&kv[0]), kv.get(1)) else {
                continue;
            };
            let is_unspecified = matches!(v, Value::Sym(symbol) if i.symbol_name(*symbol) == "unspecified");
            let is_reset = matches!(v, Value::Sym(symbol) if i.symbol_name(*symbol) == "reset");
            match i.symbol_name(k).as_str() {
                ":foreground" => {
                    if is_reset {
                        mix.fg = Some(FaceColor::from_cell(default_style.fg, default_style.tty_fg));
                    } else if !is_unspecified
                        && let Some(c) = self.face_color(v)
                    {
                        mix.fg = Some(Some(c));
                    }
                }
                ":distant-foreground" => {
                    if is_reset {
                        mix.distant_foreground = Some(default_style.distant_foreground);
                    } else if !is_unspecified {
                        mix.distant_foreground = Some(self.color(v));
                    }
                }
                ":background" => {
                    if is_reset {
                        mix.bg = Some(FaceColor::from_cell(default_style.bg, default_style.tty_bg));
                    } else if !is_unspecified
                        && let Some(c) = self.face_color(v)
                    {
                        mix.bg = Some(Some(c));
                    }
                }
                ":family" => {
                    if is_reset {
                        mix.font_family = Some(default_style.font_family);
                    } else if !is_unspecified
                        && let Some(family) = self.font_family_id(v)
                    {
                        mix.font_family = Some(Some(family));
                    }
                }
                ":font" => {
                    if is_reset {
                        mix.font_family = Some(default_style.font_family);
                        mix.font_weight = Some(default_style.font_weight);
                        mix.font_width = Some(default_style.font_width);
                        mix.font_height = Some(default_style.font_height);
                        mix.font_height_scale = None;
                        mix.bold = Some(default_style.bold);
                        mix.italic = Some(default_style.italic);
                    } else if !is_unspecified && let Value::Str(_) = v {
                        if let Some(family) = self.font_family_id(v) {
                            mix.font_family = Some(Some(family));
                        }
                    }
                }
                ":weight" => {
                    if is_reset {
                        mix.font_weight = Some(default_style.font_weight);
                        mix.bold = Some(default_style.bold);
                    } else if !is_unspecified {
                        let weight = font_weight_value(i, v);
                        mix.font_weight = Some(Some(weight));
                        mix.bold = Some(weight >= 600);
                    }
                }
                ":width" => {
                    if is_reset {
                        mix.font_width = Some(default_style.font_width);
                    } else if !is_unspecified
                        && let Some(width) = font_width_percent(i, v)
                    {
                        mix.font_width = Some(Some(width));
                    }
                }
                ":height" => {
                    if is_reset {
                        mix.font_height = Some(default_style.font_height);
                        mix.font_height_scale = None;
                    } else if !is_unspecified {
                        if let Value::Float(scale) = v
                            && scale.is_finite() && **scale > 0.0
                        {
                            mix.font_height = None;
                            mix.font_height_scale = Some(**scale);
                        } else if let Some(height) = font_height_tenths(v) {
                            mix.font_height = Some(Some(height));
                            mix.font_height_scale = None;
                        }
                    }
                }
                ":stipple" => {
                    if is_reset {
                        mix.stipple = Some(default_style.stipple);
                    } else if !is_unspecified {
                        mix.stipple = self.stipple_id(i, v);
                    }
                }
                ":box" => {
                    if is_reset {
                        mix.box_style = Some(default_style.box_style);
                    } else if !is_unspecified {
                        mix.box_style = Some(self.parse_box_style(i, v));
                    }
                }
                ":slant" => {
                    if is_reset {
                        mix.italic = Some(default_style.italic);
                    } else if !is_unspecified {
                        mix.italic = Some(slant_italic(i, v));
                    }
                }
                ":underline" => {
                    if is_reset {
                        mix.underline = Some(default_style.underline);
                        mix.underline_color = Some(FaceColor::from_cell(
                            default_style.underline_color,
                            default_style.tty_underline_color,
                        ));
                        mix.underline_style = Some(default_style.underline_style);
                    } else if !is_unspecified {
                        mix.underline = Some(v.truthy());
                        let color = if matches!(v, Value::Cons(_)) {
                            crate::lisp::eval::plist_get(v, self.box_color)
                        } else {
                            v.clone()
                        };
                        mix.underline_color = Some(self.face_color(&color));
                        mix.underline_style = Some(self.underline_style(i, v));
                    }
                }
                ":overline" => {
                    if is_reset {
                        mix.overline = Some(default_style.overline);
                        mix.overline_color = Some(default_style.overline_color);
                    } else if !is_unspecified {
                        mix.overline = Some(v.truthy());
                        mix.overline_color = Some(self.decoration_color(v));
                    }
                }
                ":strike-through" => {
                    if is_reset {
                        mix.strike = Some(default_style.strike);
                        mix.strike_color = Some(default_style.strike_color);
                    } else if !is_unspecified {
                        mix.strike = Some(v.truthy());
                        mix.strike_color = Some(self.decoration_color(v));
                    }
                }
                ":inverse-video" => {
                    if is_reset {
                        mix.inverse = Some(default_style.inverse);
                    } else if !is_unspecified {
                        mix.inverse = Some(v.truthy());
                    }
                }
                ":extend" => {
                    if is_reset {
                        mix.extend = Some(default_style.extend);
                    } else if !is_unspecified {
                        mix.extend = Some(v.truthy());
                    }
                }
                _ => {}
            }
        }
        mix
    }

    /// A `face' property value: a symbol/string names a face, a list
    /// whose car is a keyword is an anonymous face plist, any other
    /// list merges elements with the first element having highest priority, and
    /// (foreground-color . C)/(background-color . C) pairs set colors.
    fn face_value(&mut self, i: &Interp, v: &Value, depth: u32) -> StyleMix {
        if depth >= 16 {
            return StyleMix::default();
        }
        match v {
            Value::Sym(s) => {
                match crate::editor::face_resolve(i, s) {
                    Some(t) => self.named(i, &t, depth + 1),
                    None => StyleMix::default(),
                }
            }
            Value::Str(_) => {
                match crate::editor::face_symbol(i, v).and_then(|face| crate::editor::face_resolve(i, &face)) {
                    Some(t) => self.named(i, &t, depth + 1),
                    None => StyleMix::default(),
                }
            }
            Value::Cons(_) => {
                let Ok(items) = v.list_to_vec() else {
                    // Dotted pair: (foreground-color . COLOR) /
                    // (background-color . COLOR).
                    let (car, cdr) = {
                        let Value::Cons(c) = v else {
                            return StyleMix::default();
                        };
                        let cb = c.borrow();
                        (cb.car.clone(), cb.cdr.clone())
                    };
                    let mut mix = StyleMix::default();
                    if let Some(cs) = i.sym_id(&car).map(|s| i.symbol_name(s)) {
                        if let Some(c) = self.face_color(&cdr) {
                            match cs.as_str() {
                                "foreground-color" => mix.fg = Some(Some(c)),
                                "background-color" => mix.bg = Some(Some(c)),
                                _ => {}
                            }
                        }
                    }
                    return mix;
                };
                let is_plist = i
                    .sym_id(&items[0])
                    .map(|s| i.symbol_name(s).starts_with(':'))
                    .unwrap_or(false);
                if is_plist {
                    // Anonymous face: a plist of attributes.
                    self.face_plist(i, v, depth + 1)
                } else {
                    let mut mix = StyleMix::default();
                    for it in items.into_iter().rev() {
                        mix.merge(&self.face_value(i, &it, depth + 1));
                    }
                    mix
                }
            }
            _ => StyleMix::default(),
        }
    }
}

/// GNU weight mapping (xfaces.c `face_numeric_weight').
fn font_weight_value(i: &Interp, v: &Value) -> u16 {
    let n: i128 = match v {
        Value::Int(n) => *n,
        Value::Sym(s) => match i.symbol_name(*s).as_str() {
            "thin" => 200,
            "ultra-light" | "extra-light" => 275,
            "light" => 300,
            "semi-light" | "book" => 380,
            "normal" | "regular" => 400,
            "medium" => 500,
            "semi-bold" | "demi-bold" | "demibold" => 600,
            "bold" => 700,
            "extra-bold" | "ultra-bold" | "extrabold" | "ultrabold" => 800,
            "black" | "heavy" | "ultra-heavy" => 900,
            _ => 400,
        },
        _ => 400,
    };
    n.clamp(100, 900) as u16
}

fn font_width_percent(i: &Interp, value: &Value) -> Option<u8> {
    match value {
        Value::Int(width) => Some((*width).clamp(50, 200) as u8),
        Value::Sym(symbol) => match i.symbol_name(*symbol).as_str() {
            "ultra-condensed" => Some(50),
            "extra-condensed" => Some(62),
            "condensed" | "compressed" | "narrow" => Some(75),
            "semi-condensed" | "demi-condensed" => Some(87),
            "normal" | "medium" | "regular" => Some(100),
            "semi-expanded" | "demi-expanded" => Some(112),
            "expanded" => Some(125),
            "extra-expanded" => Some(150),
            "ultra-expanded" | "wide" => Some(200),
            _ => None,
        },
        _ => None,
    }
}

fn font_height_tenths(value: &Value) -> Option<u16> {
    match value {
        Value::Int(height) if *height > 0 => u16::try_from(*height).ok(),
        _ => None,
    }
}

fn scale_font_height(base: u16, scale: f64) -> Option<u16> {
    let height = (f64::from(base) * scale).round();
    (height >= 1.0 && height <= f64::from(u16::MAX)).then_some(height as u16)
}

/// GNU slant mapping: italic/oblique slant the text.
fn slant_italic(i: &Interp, v: &Value) -> bool {
    match v {
        Value::Sym(s) => !matches!(
            i.symbol_name(*s).as_str(),
            "normal"
                | "roman"
                | "unspecified"
                | "reverse-oblique"
                | "reverse-italic"
                | "reversed-oblique"
                | "reversed-italic"
        ),
        _ => false,
    }
}

/// The attributes a face has even with no face_table row.  These
/// mirror the `(t ...)'/`((type tty) (class mono) ...)' fallbacks in
/// GNU's defface specs — what `face-spec-set' would leave on a
/// monochrome tty — for the faces `lisp/faces.el'/`lisp/isearch.el'
/// define but that aren't booted into `face_table'.
fn builtin_face_defaults(i: &Interp, name: &str) -> StyleMix {
    let mut mix = StyleMix::default();
    match name {
        "default" => {
            mix.bold = Some(false);
            mix.italic = Some(false);
            mix.underline = Some(false);
            mix.overline = Some(false);
            mix.strike = Some(false);
            mix.inverse = Some(false);
            mix.extend = Some(false);
        }
        "bold" => {
            mix.bold = Some(true);
            mix.font_weight = Some(Some(700));
        }
        "italic" => mix.italic = Some(true),
        "bold-italic" => {
            mix.bold = Some(true);
            mix.font_weight = Some(Some(700));
            mix.italic = Some(true);
        }
        "underline" => mix.underline = Some(true),
        // faces.el/isearch.el `(t :inverse-video t)' and
        // `((type tty) (class mono)) :inverse-video t' entries.
        "isearch"
        | "isearch-fail"
        | "highlight"
        | "secondary-selection"
        | "trailing-whitespace"
        | "match"
        | "query-replace"
        | "menu"
        | "mode-line"
        | "mode-line-active"
        | "mode-line-inactive" => mix.inverse = Some(true),
        "region" => {
            // GNU's last-resort `(t :background "gray" :extend t)'.
            mix.bg = Some(FaceColor::from_cell(Some(CellColor(190, 190, 190)), None));
            mix.extend = Some(true);
        }
        "lazy-highlight" => mix.underline = Some(true),
        "isearch-group-1" | "isearch-group-2" => mix.merge(&builtin_face_defaults(i, "isearch")),
        // `(t (:weight bold))' entries.
        "mode-line-emphasis" | "mode-line-buffer-id" => mix.bold = Some(true),
        _ => {}
    }
    mix
}

/// One window's face context for render_grid: the buffer's overlay
/// faces and `face'/`font-lock-face' text-property runs collected
/// once per render, and the active-region range.
struct WindowFaces {
    /// The window whose redisplay is using these face values.
    window: Value,
    /// Buffer represented by this face context.
    buffer_id: usize,
    /// Buffer-local face replacements. Keep each cdr intact so direct
    /// composite specs remain distinct from face-remap helper entries.
    face_remappings: Vec<(crate::lisp::value::SymId, Value)>,
    /// Overlay snapshots and face values. Precedence is computed for the
    /// overlays covering each position, including interval containment.
    overlays: Vec<(crate::buffer::Overlay, Value)>,
    /// 'face/'font-lock-face' text-property runs: (start, end, value,
    /// insertion index).  Later-inserted props merge on top (GNU's
    /// interval "last write wins").
    prop_faces: Vec<(usize, usize, Value, usize)>,
    /// The active mouse-face run from the hovered text or overlay.
    mouse_face: Option<(usize, usize, Value)>,
    /// The pointer property supplied by the hovered text or overlay.
    pointer: Option<Value>,
    /// Newline line-spacing text-property runs.
    line_spacing_props: Vec<(usize, usize, Value, usize)>,
    /// Newline line-spacing overlay properties, with window restrictions applied.
    line_spacing_overlays: Vec<(crate::buffer::Overlay, Value)>,
    /// Newline line-height text-property runs.
    line_height_props: Vec<(usize, usize, Value, usize)>,
    /// Newline line-height overlay properties, with window restrictions applied.
    line_height_overlays: Vec<(crate::buffer::Overlay, Value)>,
    /// `help-echo` text-property runs and overlay values for hover tooltips.
    help_echo_props: Vec<(usize, usize, Value, usize)>,
    help_echo_overlays: Vec<(crate::buffer::Overlay, Value)>,
    /// `display` text-property runs; the run is replaced once, at its start.
    display_props: Vec<(usize, usize, Option<DisplayReplacement>, usize)>,
    composition_props: Vec<(usize, usize, Option<DisplayReplacement>, usize)>,
    /// Per-window, per-buffer, and standard display tables in precedence order.
    display_table: Value,
    terminal_encoder: Option<Rc<super::TerminalEncoder>>,
    /// Overlay strings positioned at the overlay's start/end boundaries.
    overlay_strings: HashMap<usize, Vec<DisplayText>>,
    /// Invisible text ranges and visible overlays carrying `invisible`.
    invisible_overlays: Vec<(crate::buffer::Overlay, Value)>,
    invisible_props: Vec<(usize, usize, Value)>,
    invisibility_spec: Value,
    /// Active region as a half-open range when the mark is active.
    region: Option<(usize, usize)>,
    /// Whether this buffer requests trailing whitespace highlighting.
    show_trailing_whitespace: bool,
    /// Trailing spaces/tabs on the currently rendered line.
    trailing_whitespace: Option<Range<usize>>,
}

#[derive(Clone)]
struct OverlayStrings {
    start: usize,
    end: usize,
    before: Option<DisplayText>,
    after: Option<DisplayText>,
}

fn window_faces(
    i: &Interp,
    ctx: &mut FaceCtx,
    b: &std::rc::Rc<std::cell::RefCell<Buffer>>,
    win: &Value,
    mouse_position: Option<MousePosition>,
) -> WindowFaces {
    let bb = b.borrow();
    let default_font_height = ctx
        .default_style
        .and_then(|style| style.font_height)
        .unwrap_or(140);
    let mouse_face_window_id = mouse_position.and_then(|position| {
        position
            .window_id
            .or_else(|| crate::editor::sel_window(i).map(|window| window.borrow().id))
    });
    let mouse_highlight = i
        .q_soft("mouse-highlight")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy());
    let mouse_face_position = mouse_position
        .filter(|position| {
            mouse_highlight
                && position.buffer_id == bb.id
                && position.area.is_none()
                && mouse_face_window_id.is_some_and(|window_id| {
                    matches!(win, Value::Window(window) if window.borrow().id == window_id)
                })
        })
        .map(|position| position.buffer_position);
    let mouse_position = mouse_position
        .filter(|position| {
            position.buffer_id == bb.id
                && position.area.is_none()
                && match win {
                    Value::Window(window) => {
                        mouse_face_window_id == Some(window.borrow().id)
                    }
                    _ => true,
                }
        })
        .map(|position| position.buffer_position);
    // GNU's `redisplay--update-region-highlight' only displays the
    // region while Transient Mark mode and `mark-active' are both set.
    // Nonselected windows use their own window point, and are eligible
    // only when `highlight-nonselected-windows' is non-nil.
    let region = {
        let active = i
            .buffer_local_toplevel_value(ctx.mark_active, bb.id)
            .or_else(|| i.default_toplevel_value(ctx.mark_active))
            .or_else(|| bb.locals.get(&ctx.mark_active).cloned())
            .map(|v| v.truthy())
            .unwrap_or(false);
        let transient_mark_mode = buffer_setting(i, "transient-mark-mode", bb.id).truthy();
        let highlight_nonselected =
            buffer_setting(i, "highlight-nonselected-windows", bb.id).truthy();
        let window_present = matches!(win, Value::Window(_));
        let selected_window = match win {
            Value::Window(window) => crate::editor::sel_window(i)
                .is_some_and(|selected| std::rc::Rc::ptr_eq(&selected, window)),
            _ => false,
        };
        let point = match win {
            Value::Window(_window) if selected_window => bb.point(),
            Value::Window(window) => window.borrow().point(),
            _ => bb.point(),
        }
        .clamp(bb.begv, bb.zv);
        let mark = bb.mark.as_ref().and_then(|m| {
            let mm = m.borrow();
            (mm.buffer == Some(bb.id)).then_some(mm.position)
        });
        match (
            active
                && transient_mark_mode
                && window_present
                && (selected_window || highlight_nonselected),
            mark,
        ) {
            (true, Some(mk)) if mk != point => Some((mk.min(point), mk.max(point))),
            _ => None,
        }
    };
    let face_remappings = if ctx.face_remapping_alist == u32::MAX {
        Vec::new()
    } else {
        i.buffer_local_toplevel_value(ctx.face_remapping_alist, bb.id)
            .or_else(|| i.default_toplevel_value(ctx.face_remapping_alist))
            .or_else(|| bb.locals.get(&ctx.face_remapping_alist).cloned())
            .and_then(|alist| alist.list_to_vec().ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| {
                let Value::Cons(entry) = entry else {
                    return None;
                };
                let (face, remapping) = {
                    let entry = entry.borrow();
                    (entry.car.clone(), entry.cdr.clone())
                };
                Some((i.sym_id(&face)?, remapping))
            })
            .collect()
    };
    // Overlays covering this buffer, for this window (a `window'
    // property restricts an overlay to one window — lazy-highlight
    // uses it). Face candidates retain their slot order until point-specific
    // priority/containment ordering is computed below.
    let font_lock_enabled = buffer_setting(i, "font-lock-mode", bb.id).truthy();
    let overlays: Vec<(crate::buffer::Overlay, Value)> = bb
        .overlays
        .iter()
        .enumerate()
        .filter(|(_, ov)| {
            if ov.buffer != Some(bb.id) || ov.start >= ov.end {
                return false;
            }
            ov.matches_window(i, win)
        })
        .filter_map(|(_, ov)| {
            let face = ov.property(i, &Value::Sym(ctx.face));
            let font_lock_face = if font_lock_enabled {
                ov.property(i, &Value::Sym(ctx.font_lock_face))
            } else {
                Value::Nil
            };
            let fv = if font_lock_face.is_nil() {
                face
            } else {
                font_lock_face
            };
            if fv.is_nil() {
                return None;
            }
            Some((ov.clone(), fv))
        })
        .collect();
    let invisible_overlays: Vec<(crate::buffer::Overlay, Value)> = bb
        .overlays
        .iter()
        .filter(|ov| ov.buffer == Some(bb.id) && ov.start < ov.end && ov.matches_window(i, win))
        .filter_map(|overlay| {
            let value = overlay.property(i, &Value::Sym(ctx.invisible));
            (!value.is_nil()).then(|| (overlay.clone(), value))
        })
        .collect();
    let help_echo = i.q_soft("help-echo");
    let help_echo_overlays: Vec<(crate::buffer::Overlay, Value)> = bb
        .overlays
        .iter()
        .filter(|overlay| overlay.buffer == Some(bb.id) && overlay.matches_window(i, win))
        .filter_map(|overlay| {
            let value = help_echo
                .map(|property| overlay.property(i, &Value::Sym(property)))
                .unwrap_or(Value::Nil);
            (!value.is_nil()).then(|| (overlay.clone(), value))
        })
        .collect();
    let before_string = i.q_soft("before-string");
    let after_string = i.q_soft("after-string");
    let overlay_strings: Vec<(usize, crate::buffer::Overlay, OverlayStrings)> = bb
        .overlays
        .iter()
        .enumerate()
        .filter(|(_, overlay)| {
            overlay.buffer == Some(bb.id) && overlay.matches_window(i, win)
        })
        .filter_map(|(overlay_index, overlay)| {
            let mouse_face_active = mouse_face_position.is_some_and(|position| {
                position >= overlay.start && position < overlay.end
            });
            let mut string_value = |property: Option<crate::lisp::value::SymId>| {
                property.and_then(|property| match overlay.property(i, &Value::Sym(property)) {
                    Value::Str(value) => {
                        let mut text =
                            display_text_from_string(i, ctx, &value, mouse_face_active).0;
                        text.set_mouse_source(MouseObjectSource::OverlayProperty {
                            index: overlay_index,
                            property,
                        });
                        Some(text)
                    }
                    _ => None,
                })
            };
            let strings = OverlayStrings {
                start: overlay.start,
                end: overlay.end,
                before: string_value(before_string),
                after: string_value(after_string),
            };
            (strings.before.is_some() || strings.after.is_some())
                .then(|| (overlay_index, overlay.clone(), strings))
        })
        .collect();
    let mut overlay_order: Vec<_> = overlay_strings
        .iter()
        .enumerate()
        .map(|(index, (_, overlay, _))| (overlay, index))
        .collect();
    crate::buffer::sort_overlays_by_priority(i, &mut overlay_order);
    let overlay_strings: Vec<OverlayStrings> = overlay_order
        .into_iter()
        .map(|(_, index)| overlay_strings[index].2.clone())
        .collect();
    let mut ending_strings: HashMap<usize, Vec<DisplayText>> = HashMap::new();
    let mut starting_strings: HashMap<usize, Vec<(Option<DisplayText>, Option<DisplayText>)>> =
        HashMap::new();
    for overlay in overlay_strings {
        if overlay.start < overlay.end
            && let Some(after) = &overlay.after
        {
            ending_strings
                .entry(overlay.end)
                .or_default()
                .push(after.clone());
        }
        let empty_after = (overlay.start == overlay.end)
            .then(|| overlay.after.clone())
            .flatten();
        if overlay.before.is_some() || empty_after.is_some() {
            starting_strings
                .entry(overlay.start)
                .or_default()
                .push((overlay.before, empty_after));
        }
    }
    let mut overlay_strings = ending_strings;
    for (position, starts) in starting_strings {
        let strings = overlay_strings.entry(position).or_default();
        for (before, after) in starts {
            if let Some(before) = before {
                strings.push(before);
            }
            if let Some(after) = after {
                strings.push(after);
            }
        }
    }
    let properties = bb.text.props.borrow();
    let prop_faces: Vec<(usize, usize, Value, usize)> = properties
        .iter()
        .enumerate()
        .filter(|(_, tp)| {
            tp.prop == ctx.face || (font_lock_enabled && tp.prop == ctx.font_lock_face)
        })
        .map(|(idx, tp)| (tp.start, tp.end, tp.value.clone(), idx))
        .collect();
    let help_echo_props: Vec<(usize, usize, Value, usize)> = help_echo.map_or_else(
        Vec::new,
        |property| {
            properties
                .iter()
                .enumerate()
                .filter(|(_, tp)| tp.prop == property)
                .map(|(idx, tp)| (tp.start, tp.end, tp.value.clone(), idx))
                .collect()
        },
    );
    let display_property = i.q_soft("display");
    let mut display_props: Vec<(usize, usize, Option<DisplayReplacement>, usize)> =
        display_property.map_or_else(Vec::new, |display| {
            let mut runs: Vec<(usize, usize, Option<DisplayReplacement>, usize)> = Vec::new();
            let mut previous_value: Option<&Value> = None;
            for (idx, property) in properties
                .iter()
                .enumerate()
                .filter(|(_, tp)| tp.prop == display)
            {
                let start = property.start.max(bb.begv);
                let end = property.end.min(bb.zv);
                if start >= end {
                    continue;
                }
                if let Some(last) = runs.last_mut()
                    && last.1 == start
                    && previous_value
                        .is_some_and(|value| crate::lisp::eq_values(value, &property.value))
                {
                    last.1 = end;
                    continue;
                }
                runs.push((
                    start,
                    end,
                    display_value_replacement(
                        i,
                        ctx,
                        &property.value,
                        bb.id,
                        start,
                        default_font_height,
                        mouse_face_position.is_some_and(|position| {
                            position >= start && position < end
                        }),
                        Some(MouseObjectSource::TextProperty {
                            position: start,
                            property: display,
                        }),
                    ),
                    idx,
                ));
                previous_value = Some(&property.value);
            }
            runs
        });
    if let Some(display_property) = display_property {
        let overlay_display: Vec<_> = bb
            .overlays
            .iter()
            .enumerate()
            .filter(|(_, overlay)| {
                overlay.buffer == Some(bb.id)
                    && overlay.start < overlay.end
                    && overlay.matches_window(i, win)
            })
            .filter_map(|(overlay_index, overlay)| {
                let value = overlay.property(i, &Value::Sym(display_property));
                let mouse_face_active = mouse_face_position.is_some_and(|position| {
                    position >= overlay.start && position < overlay.end
                });
                let replacement = display_value_replacement(
                    i,
                    ctx,
                    &value,
                    bb.id,
                    overlay.start,
                    default_font_height,
                    mouse_face_active,
                    Some(MouseObjectSource::OverlayProperty {
                        index: overlay_index,
                        property: display_property,
                    }),
                )?;
                Some((overlay.clone(), replacement, overlay_index))
            })
            .collect();
        let mut order: Vec<_> = overlay_display
            .iter()
            .enumerate()
            .map(|(index, (overlay, _, _))| (overlay, index))
            .collect();
        crate::buffer::sort_overlays_by_priority(i, &mut order);
        let property_count = properties.len();
        for (priority, (_, index)) in order.into_iter().enumerate() {
            let (overlay, replacement, _) = &overlay_display[index];
            display_props.push((
                overlay.start,
                overlay.end,
                Some(replacement.clone()),
                property_count + priority,
            ));
        }
    }
    let composition_props: Vec<(usize, usize, Option<DisplayReplacement>, usize)> =
        i.q_soft("composition").map_or_else(Vec::new, |composition| {
            properties
                .iter()
                .enumerate()
                .filter(|(_, tp)| tp.prop == composition)
                .map(|(idx, tp)| {
                    (
                        tp.start,
                        tp.end,
                        composition_display_replacement(i, &tp.value),
                        idx,
                    )
                })
                .collect()
        });
    let invisible_props: Vec<(usize, usize, Value)> = properties
        .iter()
        .filter(|tp| tp.prop == ctx.invisible)
        .map(|tp| (tp.start, tp.end, tp.value.clone()))
        .collect();
    let mouse_face_prop = mouse_face_position.and_then(|position| {
        properties
            .iter()
            .enumerate()
            .filter(|(_, tp)| {
                tp.prop == ctx.mouse_face
                    && !tp.value.is_nil()
                    && position >= tp.start
                    && position < tp.end
            })
            .max_by_key(|(index, _)| *index)
            .map(|(_, tp)| (tp.start, tp.end, tp.value.clone()))
    });
    let mouse_face_overlay = mouse_face_position.and_then(|position| {
        let candidates: Vec<_> = bb
            .overlays
            .iter()
            .enumerate()
            .filter(|(_, overlay)| {
                overlay.buffer == Some(bb.id)
                    && overlay.start <= position
                    && position < overlay.end
                    && overlay.matches_window(i, win)
            })
            .filter_map(|(slot, overlay)| {
                let face = overlay.property(i, &Value::Sym(ctx.mouse_face));
                (!face.is_nil()).then_some((overlay, slot, face))
            })
            .collect();
        let mut order: Vec<_> = candidates
            .iter()
            .enumerate()
            .map(|(candidate, (overlay, _, _))| (*overlay, candidate))
            .collect();
        crate::buffer::sort_overlays_by_priority(i, &mut order);
        order.last().map(|(_, candidate)| {
            let (overlay, _, face) = &candidates[*candidate];
            (overlay.start, overlay.end, face.clone())
        })
    });
    let mouse_face = mouse_face_overlay.or(mouse_face_prop);
    let pointer_prop = mouse_position.and_then(|position| {
        properties
            .iter()
            .enumerate()
            .filter(|(_, tp)| {
                tp.prop == ctx.pointer
                    && !tp.value.is_nil()
                    && position >= tp.start
                    && position < tp.end
            })
            .max_by_key(|(index, _)| *index)
            .map(|(_, tp)| tp.value.clone())
    });
    let pointer_overlay = mouse_position.and_then(|position| {
        let candidates: Vec<_> = bb
            .overlays
            .iter()
            .enumerate()
            .filter(|(_, overlay)| {
                overlay.buffer == Some(bb.id)
                    && overlay.start <= position
                    && position < overlay.end
                    && overlay.matches_window(i, win)
            })
            .filter_map(|(slot, overlay)| {
                let shape = overlay.property(i, &Value::Sym(ctx.pointer));
                (!shape.is_nil()).then_some((overlay, slot, shape))
            })
            .collect();
        let mut order: Vec<_> = candidates
            .iter()
            .enumerate()
            .map(|(candidate, (overlay, _, _))| (*overlay, candidate))
            .collect();
        crate::buffer::sort_overlays_by_priority(i, &mut order);
        order.last().map(|(_, candidate)| candidates[*candidate].2.clone())
    });
    let pointer = pointer_overlay.or(pointer_prop);
    let line_spacing_props = properties
        .iter()
        .enumerate()
        .filter(|(_, tp)| tp.prop == ctx.line_spacing)
        .map(|(index, tp)| (tp.start, tp.end, tp.value.clone(), index))
        .collect();
    let line_spacing_overlays: Vec<(crate::buffer::Overlay, Value)> = bb
        .overlays
        .iter()
        .filter(|overlay| {
            overlay.buffer == Some(bb.id)
                && overlay.start < overlay.end
                && overlay.matches_window(i, win)
        })
        .filter_map(|overlay| {
            let spacing = overlay.property(i, &Value::Sym(ctx.line_spacing));
            (!spacing.is_nil()).then(|| (overlay.clone(), spacing))
        })
        .collect();
    let line_height_props = properties
        .iter()
        .enumerate()
        .filter(|(_, tp)| tp.prop == ctx.line_height)
        .map(|(index, tp)| (tp.start, tp.end, tp.value.clone(), index))
        .collect();
    let line_height_overlays: Vec<(crate::buffer::Overlay, Value)> = bb
        .overlays
        .iter()
        .filter(|overlay| {
            overlay.buffer == Some(bb.id)
                && overlay.start < overlay.end
                && overlay.matches_window(i, win)
        })
        .filter_map(|overlay| {
            let height = overlay.property(i, &Value::Sym(ctx.line_height));
            (!height.is_nil()).then(|| (overlay.clone(), height))
        })
        .collect();
    let invisibility_spec = i
        .buffer_local_toplevel_value(ctx.buffer_invisibility_spec, bb.id)
        .or_else(|| i.default_toplevel_value(ctx.buffer_invisibility_spec))
        .or_else(|| bb.locals.get(&ctx.buffer_invisibility_spec).cloned())
        .unwrap_or(Value::Nil);
    let display_table = window_display_table(i, bb.id, win);
    WindowFaces {
        window: win.clone(),
        buffer_id: bb.id,
        face_remappings,
        overlays,
        prop_faces,
        mouse_face,
        pointer,
        line_spacing_props,
        line_spacing_overlays,
        line_height_props,
        line_height_overlays,
        help_echo_props,
        help_echo_overlays,
        display_props,
        composition_props,
        display_table,
        terminal_encoder: ctx.terminal_encoder.clone(),
        overlay_strings,
        invisible_overlays,
        invisible_props,
        invisibility_spec,
        region,
        show_trailing_whitespace: buffer_setting(i, "show-trailing-whitespace", bb.id).truthy(),
        trailing_whitespace: None,
    }
}

pub(crate) fn window_display_table(i: &Interp, buffer: usize, window: &Value) -> Value {
    let window_table = match window {
        Value::Window(window) => window.borrow().display_table.clone(),
        _ => Value::Nil,
    };
    let buffer_table = if buffer == i.current_buffer {
        i.q_soft("buffer-display-table")
            .map_or(Value::Nil, |id| i.symbol_value(id))
    } else {
        buffer_setting(i, "buffer-display-table", buffer)
    };
    let standard_table = i
        .q_soft("standard-display-table")
        .map_or(Value::Nil, |id| i.symbol_value(id));
    let purpose = i.q_soft("display-table");
    [window_table, buffer_table, standard_table]
        .into_iter()
        .find(|table| {
            let Value::Record(data) = table else {
                return false;
            };
            let data = data.borrow();
            // GNU's DISP_TABLE_P requires all 18 display slots and the display-table purpose.
            crate::lisp::builtins::misc::is_char_table(i, table)
                && data.len() == 3 + 18
                && matches!(data.get(1), Some(Value::Sym(symbol)) if Some(*symbol) == purpose)
        })
        .unwrap_or(Value::Nil)
}

fn overlay_strings_at(faces: &WindowFaces, position: usize) -> Vec<DisplayText> {
    faces
        .overlay_strings
        .get(&position)
        .cloned()
        .unwrap_or_default()
}

fn help_echo_property_at(
    i: &Interp,
    faces: &WindowFaces,
    position: usize,
) -> Option<(Value, Value)> {
    let mut overlays: Vec<_> = faces
        .help_echo_overlays
        .iter()
        .enumerate()
        .filter(|(_, (overlay, _))| position >= overlay.start && position < overlay.end)
        .map(|(index, (overlay, _))| (overlay, index))
        .collect();
    crate::buffer::sort_overlays_by_priority(i, &mut overlays);
    for (_, index) in overlays.into_iter().rev() {
        let (overlay, value) = &faces.help_echo_overlays[index];
        return Some((value.clone(), overlay.handle.clone()));
    }
    faces
        .help_echo_props
        .iter()
        .filter(|(start, end, _, _)| position >= *start && position < *end)
        .max_by_key(|(_, _, _, insertion)| insertion)
        .and_then(|(_, _, value, _)| {
            Some((
                value.clone(),
                Value::Buffer(i.buffers.get(faces.buffer_id)?),
            ))
        })
}

fn help_echo_inhibit_substitution(i: &Interp, value: &Value) -> bool {
    let Value::Str(text) = value else {
        return false;
    };
    if text.borrow().is_empty() {
        return false;
    }
    let Some(property) = i.q_soft("help-echo-inhibit-substitution") else {
        return false;
    };
    let plist = Value::list(crate::buffer::primitives::str_plist_at(i.str_props(text), 0));
    crate::lisp::eval::plist_get(&plist, property).truthy()
}

fn help_echo_property_in_buffer(
    i: &Interp,
    buffer: &std::rc::Rc<std::cell::RefCell<Buffer>>,
    window: &Value,
    position: usize,
) -> Option<(Value, Value)> {
    let property = i.q_soft("help-echo")?;
    let (buffer_id, overlays, properties) = {
        let buffer = buffer.borrow();
        (
            buffer.id,
            buffer.overlays.clone(),
            buffer
                .text
                .props
                .borrow()
                .iter()
                .enumerate()
                .filter(|(_, item)| item.prop == property)
                .map(|(insertion, item)| {
                    (item.start, item.end, item.value.clone(), insertion)
                })
                .collect::<Vec<_>>(),
        )
    };
    let mut covering_overlays: Vec<_> = overlays
        .iter()
        .enumerate()
        .filter(|(_, overlay)| {
            overlay.buffer == Some(buffer_id)
                && position >= overlay.start
                && position < overlay.end
                && overlay.matches_window(i, window)
        })
        .map(|(index, overlay)| (overlay, index))
        .collect();
    crate::buffer::sort_overlays_by_priority(i, &mut covering_overlays);
    for (_, index) in covering_overlays.into_iter().rev() {
        let overlay = &overlays[index];
        let value = overlay.property(i, &Value::Sym(property));
        if !value.is_nil() {
            return Some((value, overlay.handle.clone()));
        }
    }
    properties
        .into_iter()
        .filter(|(start, end, _, _)| position >= *start && position < *end)
        .max_by_key(|(_, _, _, insertion)| *insertion)
        .map(|(_, _, value, _)| (value, Value::Buffer(buffer.clone())))
}

#[derive(Clone)]
struct DynamicHelpEcho {
    buffer_id: usize,
    window_id: usize,
    position: usize,
    text: Option<(String, bool)>,
}

fn help_echo_at(
    i: &Interp,
    faces: &WindowFaces,
    position: usize,
    dynamic: Option<&DynamicHelpEcho>,
) -> Option<(String, bool)> {
    let (value, _) = help_echo_property_at(i, faces, position)?;
    if let Value::Str(text) = value {
        let inhibit_substitution = help_echo_inhibit_substitution(i, &Value::Str(text.clone()));
        return Some((text.borrow().to_unicode_lossy(), inhibit_substitution));
    }
    let Value::Window(window) = &faces.window else {
        return None;
    };
    let matches_hover = |dynamic: &DynamicHelpEcho| {
        dynamic.buffer_id == faces.buffer_id
            && dynamic.window_id == window.borrow().id
            && dynamic.position == position
    };
    if let Some(dynamic) = dynamic.filter(|dynamic| matches_hover(dynamic)) {
        return dynamic.text.clone();
    }
    let interpreter_key = display_condition_cache_key(i);
    DYNAMIC_HELP_ECHO_CACHE.with(|cache| {
        cache
            .borrow()
            .get(&interpreter_key)?
            .iter()
            .find(|dynamic| matches_hover(dynamic))
            .and_then(|dynamic| dynamic.text.clone())
    })
}

/// Dispatch a hovered help string through `show-help-function`, applying
/// command-key substitution unless the string requests that it be inhibited.
pub fn dispatch_hover_help(
    i: &mut Interp,
    show_help_function: &Value,
    help: Option<&GridHelpEcho>,
) -> Result<(), crate::lisp::error::Flow> {
    if show_help_function.is_nil() {
        return Ok(());
    }
    let (help, inhibit_substitution) = help.map_or((Value::Nil, false), |region| {
        (Value::string(region.text.clone()), region.inhibit_substitution)
    });
    dispatch_hover_help_value(i, show_help_function, help, inhibit_substitution)
}

pub(crate) fn dispatch_hover_help_value(
    i: &mut Interp,
    show_help_function: &Value,
    mut help: Value,
    inhibit_substitution: bool,
) -> Result<(), crate::lisp::Flow> {
    if matches!(help, Value::Str(_)) && !inhibit_substitution {
        let substitute = Value::Sym(i.q("substitute-command-keys"));
        help = i.apply(&substitute, vec![help])?;
    }
    i.apply(show_help_function, vec![help])?;
    Ok(())
}

pub(crate) fn tty_hover_help(i: &mut Interp, posn: &Value, x: usize) -> (Value, bool) {
    let Ok(fields) = posn.list_to_vec() else {
        return (Value::Nil, false);
    };
    let [window @ Value::Window(window_ref), area, ..] = fields.as_slice() else {
        return (Value::Nil, false);
    };
    if let Some(Value::Cons(source)) = fields.get(4) {
        let (object, index) = {
            let source = source.borrow();
            (source.car.clone(), source.cdr.clone())
        };
        if matches!(object, Value::Str(_)) && let Some(index) = index.int() {
            let property = Value::Sym(i.q("help-echo"));
            let help = crate::buffer::primitives::f_get_text_property(
                i, vec![Value::Int(index), property, object.clone()].into(),
            ).unwrap_or(Value::Nil);
            if help.truthy() {
                let help = resolve_help_echo(i, None, window.clone(), object, index, help);
                let inhibit_substitution = help_echo_inhibit_substitution(i, &help);
                return (help, inhibit_substitution);
            }
        }
    }
    if let Value::Sym(area) = area {
        let window = window_ref.borrow();
        let lines = &window.formatted_lines;
        let line = match i.symbol_name(*area).as_str() {
            "header-line" => &lines.header,
            "mode-line" => &lines.mode,
            "tab-line" => &lines.tab,
            _ => return (Value::Nil, false),
        };
        return line.help_echoes.iter()
            .find(|region| (region.left..region.left.saturating_add(region.width)).contains(&x))
            .map_or((Value::Nil, false), |region| {
                (Value::string(region.text.clone()), region.inhibit_substitution)
            });
    }
    let Some(point) = area.int() else {
        return (Value::Nil, false);
    };
    let Some(position) = point.checked_sub(1).and_then(|point| usize::try_from(point).ok()) else {
        return (Value::Nil, false);
    };
    let buffer_id = window_ref.borrow().buffer;
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return (Value::Nil, false);
    };
    let Some((help, object)) = help_echo_property_in_buffer(i, &buffer, window, position) else {
        return (Value::Nil, false);
    };
    let help = resolve_help_echo(i, None, window.clone(), object, point, help);
    let inhibit_substitution = help_echo_inhibit_substitution(i, &help);
    (help, inhibit_substitution)
}

fn resolve_help_echo(
    i: &mut Interp,
    buffer_id: Option<usize>,
    window: Value,
    object: Value,
    index: i128,
    value: Value,
) -> Value {
    if matches!(value, Value::Str(_)) {
        return value;
    }
    let current_buffer = i.current_buffer;
    if let Some(buffer_id) = buffer_id {
        i.set_current_buffer(buffer_id);
    }
    let result = if crate::lisp::builtins::data::functionp_val(i, &value) {
        i.apply(&value, vec![window, object, Value::Int(index)])
    } else {
        i.eval(&value)
    };
    if i.current_buffer != current_buffer {
        i.set_current_buffer(current_buffer);
    }
    match result {
        Ok(text @ Value::Str(_)) => text,
        _ => Value::Nil,
    }
}

fn resolve_dynamic_help_echo(
    i: &mut Interp,
    frame: &crate::editor::FrameRef,
    mouse_position: Option<MousePosition>,
) -> Option<DynamicHelpEcho> {
    let mouse_position = mouse_position?;
    if mouse_position.area.is_some() || mouse_position.object.is_some() {
        return None;
    }
    let windows = {
        let frame = frame.borrow();
        frame
            .windows
            .iter()
            .chain(frame.minibuffer.iter())
            .cloned()
            .collect::<Vec<_>>()
    };
    let window = if let Some(window_id) = mouse_position.window_id {
        windows
            .into_iter()
            .find(|window| window.borrow().id == window_id)
    } else {
        let selected = crate::editor::sel_window(i)?;
        windows
            .into_iter()
            .find(|window| std::rc::Rc::ptr_eq(window, &selected))
    }?;
    if window.borrow().buffer != mouse_position.buffer_id {
        return None;
    }
    let buffer = i.buffers.get(mouse_position.buffer_id)?;
    let window_value = Value::Window(window.clone());
    let (value, object) = help_echo_property_in_buffer(
        i,
        &buffer,
        &window_value,
        mouse_position.buffer_position,
    )?;
    if matches!(value, Value::Str(_)) {
        return None;
    }

    let result = resolve_help_echo(
        i, Some(mouse_position.buffer_id), window_value, object,
        mouse_position.buffer_position as i128 + 1, value,
    );
    let text = match result {
        Value::Str(text) => {
            let inhibit_substitution =
                help_echo_inhibit_substitution(i, &Value::Str(text.clone()));
            Some((text.borrow().to_unicode_lossy(), inhibit_substitution))
        }
        _ => None,
    };
    Some(DynamicHelpEcho {
        buffer_id: mouse_position.buffer_id,
        window_id: window.borrow().id,
        position: mouse_position.buffer_position,
        text,
    })
}

fn line_spacing_pixels(value: &Value, default_line_height: usize) -> Option<usize> {
    match value {
        Value::Int(pixels) => Some(usize::try_from((*pixels).max(0)).unwrap_or(usize::MAX)),
        Value::Float(ratio) if ratio.is_finite() => {
            let pixels = (ratio.max(0.0) * default_line_height as f64).round();
            Some(pixels.min(usize::MAX as f64) as usize)
        }
        _ => None,
    }
}

fn line_spacing_at_pos(
    i: &Interp,
    faces: &WindowFaces,
    position: usize,
    default_spacing: usize,
    default_line_height: usize,
) -> usize {
    let mut overlays: Vec<_> = faces
        .line_spacing_overlays
        .iter()
        .enumerate()
        .filter(|(_, (overlay, _))| position >= overlay.start && position < overlay.end)
        .map(|(index, (overlay, _))| (overlay, index))
        .collect();
    crate::buffer::sort_overlays_by_priority(i, &mut overlays);
    let overlay_spacing = overlays
        .last()
        .and_then(|(_, index)| {
            line_spacing_pixels(
                &faces.line_spacing_overlays[*index].1,
                default_line_height,
            )
        });
    let property_spacing = faces
        .line_spacing_props
        .iter()
        .filter(|(start, end, _, _)| position >= *start && position < *end)
        .max_by_key(|(_, _, _, insertion)| *insertion)
        .and_then(|(_, _, value, _)| line_spacing_pixels(value, default_line_height));
    default_spacing.max(overlay_spacing.or(property_spacing).unwrap_or(default_spacing))
}

#[derive(Clone, Copy)]
enum LineHeightProperty {
    ContentsOnly,
    Minimum(usize),
    Total { height: usize, total: usize },
}

fn height_spec_pixels(
    i: &Interp,
    faces: &mut FaceCtx,
    value: &Value,
    default_line_height: usize,
) -> Option<usize> {
    match value {
        Value::Int(height) if *height > 0 => usize::try_from(*height).ok(),
        Value::Float(ratio) if (**ratio).is_finite() && **ratio > 0.0 => {
            Some((**ratio * default_line_height as f64).round().min(usize::MAX as f64) as usize)
        }
        Value::Cons(_) => {
            let Value::Cons(cons) = value else {
                unreachable!()
            };
            let (face, ratio) = {
                let cons = cons.borrow();
                (cons.car.clone(), cons.cdr.clone())
            };
            let ratio = match ratio {
                Value::Nil => 1.0,
                Value::Int(ratio) => ratio as f64,
                Value::Float(ratio) => *ratio,
                _ => return None,
            };
            let default_font_height = faces
                .default_style
                .and_then(|style| style.font_height)
                .unwrap_or(140)
                .max(1);
            let face_font_height = match face {
                Value::Sym(symbol) => {
                    let symbol = crate::editor::face_resolve(i, &symbol).unwrap_or(symbol);
                    faces
                        .named(i, &symbol, 0)
                        .finish()
                        .font_height
                        .unwrap_or(default_font_height)
                        .max(1)
                }
                _ => default_font_height,
            };
            let face_height = ((default_line_height as f64 * face_font_height as f64
                / default_font_height as f64)
                .round()
                .max(1.0)
                .min(usize::MAX as f64)) as usize;
            (ratio.is_finite() && ratio > 0.0).then(|| {
                (ratio * face_height as f64)
                    .round()
                    .min(usize::MAX as f64) as usize
            })
        }
        _ => None,
    }
}

fn line_height_property(
    i: &Interp,
    faces: &mut FaceCtx,
    value: &Value,
    default_line_height: usize,
) -> Option<LineHeightProperty> {
    if matches!(value, Value::Sym(symbol) if *symbol == crate::lisp::obarray::sym::T) {
        return Some(LineHeightProperty::ContentsOnly);
    }
    if let Value::Cons(_) = value
        && let Ok(items) = value.list_to_vec()
        && items.len() == 2
        && let Some(height) = height_spec_pixels(i, faces, &items[0], default_line_height)
        && let Some(total) = height_spec_pixels(i, faces, &items[1], default_line_height)
    {
        return Some(LineHeightProperty::Total { height, total });
    }
    height_spec_pixels(i, faces, value, default_line_height).map(LineHeightProperty::Minimum)
}

fn line_height_at_pos(
    i: &Interp,
    faces: &WindowFaces,
    face_ctx: &mut FaceCtx,
    position: usize,
    default_line_height: usize,
) -> Option<LineHeightProperty> {
    let mut overlays: Vec<_> = faces
        .line_height_overlays
        .iter()
        .enumerate()
        .filter(|(_, (overlay, _))| position >= overlay.start && position < overlay.end)
        .map(|(index, (overlay, _))| (overlay, index))
        .collect();
    crate::buffer::sort_overlays_by_priority(i, &mut overlays);
    let overlay_value = overlays
        .last()
        .map(|(_, index)| &faces.line_height_overlays[*index].1);
    let property_value = faces
        .line_height_props
        .iter()
        .filter(|(start, end, _, _)| position >= *start && position < *end)
        .max_by_key(|(_, _, _, insertion)| *insertion)
        .map(|(_, _, value, _)| value);
    overlay_value
        .or(property_value)
        .and_then(|value| line_height_property(i, face_ctx, value, default_line_height))
}

fn image_property(i: &Interp, plist: &Value, name: &str) -> Value {
    i.q_soft(name)
        .map(|property| crate::lisp::eval::plist_get(plist, property))
        .unwrap_or(Value::Nil)
}

enum ImageSpecSource {
    File(StrRef),
    Data(StrRef),
}

pub(crate) struct ParsedImageSpec {
    format: &'static str,
    source: ImageSpecSource,
    index: Option<usize>,
    plist: Value,
}

pub(crate) fn parse_image_spec(i: &Interp, value: &Value) -> Option<ParsedImageSpec> {
    let Value::Cons(spec) = value else {
        return None;
    };
    let plist = {
        let spec = spec.borrow();
        if !matches!(spec.car, Value::Sym(symbol) if Some(symbol) == i.q_soft("image")) {
            return None;
        }
        spec.cdr.clone()
    };

    let type_key = i.q_soft(":type");
    let file_key = i.q_soft(":file");
    let data_key = i.q_soft(":data");
    let index_key = i.q_soft(":index");
    let properties = plist.list_to_vec().ok()?;
    let pairs = properties.chunks_exact(2);
    if !pairs.remainder().is_empty() {
        return None;
    }
    let mut format = None;
    let mut source = None;
    let mut indices = Vec::new();
    for pair in pairs {
        let key = match pair[0] {
            Value::Sym(symbol) => Some(symbol),
            Value::Nil => continue,
            _ => return None,
        };
        let value = &pair[1];
        if key == type_key {
            let Value::Sym(symbol) = value else {
                return None;
            };
            if format.replace(*symbol).is_some() {
                return None;
            }
        } else if key == file_key || key == data_key {
            let Value::Str(text) = value else {
                return None;
            };
            if source.is_some() {
                return None;
            }
            source = Some(if key == file_key {
                ImageSpecSource::File(text.clone())
            } else {
                ImageSpecSource::Data(text.clone())
            });
        } else if key == index_key {
            indices.push(value);
        }
    }
    let symbol = format?;
    // Descriptor recognition is independent of decoder availability.
    let format = [
        "png", "gif", "jpeg", "webp", "bmp", "xpm", "pbm", "xbm", "postscript", "tiff", "svg", "heic",
    ]
    .into_iter()
    .find(|name| i.q_soft(name) == Some(symbol))?;
    let index = if matches!(format, "png" | "jpeg" | "gif" | "webp" | "tiff") {
        match indices.as_slice() {
            [] => None,
            [Value::Int(index)] => Some(usize::try_from(*index).ok()?),
            _ => return None,
        }
    } else {
        indices
            .first()
            .and_then(|value| value.int())
            .and_then(|index| usize::try_from(index).ok())
    };
    Some(ParsedImageSpec {
        format,
        source: source?,
        index,
        plist,
    })
}

fn image_transform_smoothing(i: &Interp, plist: &Value) -> Option<bool> {
    let property = i.q_soft(":transform-smoothing")?;
    crate::lisp::eval::plist_lookup(plist, property).map(|value| value.truthy())
}

fn image_size_limit(i: &Interp) -> Option<GridImageSizeLimit> {
    let variable = i.q_soft("max-image-size")?;
    match i.symbol_value(variable) {
        Value::Int(limit) => Some(GridImageSizeLimit::Pixels(limit.max(0) as u64)),
        Value::BigInt(limit) => Some(GridImageSizeLimit::Pixels(if limit.is_negative() {
            0
        } else {
            limit.to_u64().unwrap_or(u64::MAX)
        })),
        Value::Float(limit) if limit.is_finite() => Some(
            GridImageSizeLimit::FrameRatioBits(limit.max(0.0).to_bits()),
        ),
        _ => None,
    }
}

fn image_dimension(i: &Interp, value: Value, default_font_height: u16) -> Option<usize> {
    match value {
        Value::Int(n) if n > 0 => usize::try_from(n).ok(),
        Value::Cons(pair) => {
            let (value, unit) = {
                let pair = pair.borrow();
                (pair.car.clone(), pair.cdr.clone())
            };
            let Value::Sym(unit) = unit else {
                return None;
            };
            let amount = match value {
                Value::Int(value) if value > 0 => value as f64,
                Value::Float(value) if value.is_finite() && *value > 0.0 => *value,
                _ => return None,
            };
            let points_to_logical_pixels = if cfg!(any(target_os = "linux", target_os = "windows")) {
                96.0 / 72.0
            } else {
                1.0
            };
            let unit_pixels = match i.symbol_name(unit).as_str() {
                "em" => f64::from(default_font_height) / 10.0 * points_to_logical_pixels,
                "cw" => i
                    .selected_frame
                    .as_ref()
                    .map(|frame| {
                        i.frame_font_metrics
                            .get(&frame.borrow().id)
                            .map(|metrics| f64::from(metrics.default_cell_width_64) / 64.0)
                            .unwrap_or_else(|| {
                                crate::editor::frame_char_width(i, frame) as f64
                            })
                    })
                    .unwrap_or(8.0),
                "ch" => i
                    .selected_frame
                    .as_ref()
                    .map(|frame| crate::editor::frame_char_height(i, frame) as f64)
                    .unwrap_or(19.0),
                _ => return None,
            };
            let pixels = amount * unit_pixels;
            (pixels.is_finite() && pixels > 0.0 && pixels <= usize::MAX as f64)
                .then_some(pixels.ceil() as usize)
        }
        _ => None,
    }
}

fn svg_pixel_dimension(value: &[u8]) -> Option<usize> {
    let value = std::str::from_utf8(value).ok()?.trim();
    let numeric_end = value
        .char_indices()
        .find(|(_, character)| {
            !character.is_ascii_digit() && !matches!(character, '.' | '+' | '-' | 'e' | 'E')
        })
        .map(|(index, _)| index)
        .unwrap_or(value.len());
    let number = value[..numeric_end].parse::<f64>().ok()?;
    if !number.is_finite() || number <= 0.0 {
        return None;
    }
    let pixels = match value[numeric_end..].trim() {
        "" | "px" => number,
        "pt" => number * (96.0 / 72.0),
        "pc" => number * 16.0,
        "in" => number * 96.0,
        "cm" => number * (96.0 / 2.54),
        "mm" => number * (96.0 / 25.4),
        _ => return None,
    };
    (pixels < usize::MAX as f64).then_some(pixels.round() as usize)
}

fn svg_intrinsic_dimensions(bytes: &[u8]) -> (Option<usize>, Option<usize>) {
    use quick_xml::events::Event;

    let mut reader = quick_xml::Reader::from_reader(bytes);
    loop {
        match reader.read_event() {
            Ok(Event::Start(element) | Event::Empty(element))
                if element
                    .name()
                    .as_ref()
                    .rsplit(|byte| *byte == b':')
                    .next()
                    == Some(b"svg".as_slice()) =>
            {
                let mut width = None;
                let mut height = None;
                for attribute in element.attributes().flatten() {
                    match attribute.key.as_ref() {
                        b"width" => width = svg_pixel_dimension(attribute.value.as_ref()),
                        b"height" => height = svg_pixel_dimension(attribute.value.as_ref()),
                        _ => {}
                    }
                }
                return (width, height);
            }
            Ok(Event::Eof) | Err(_) => return (None, None),
            _ => {}
        }
    }
}

fn svg_file_intrinsic_dimensions(path: &str) -> (Option<usize>, Option<usize>) {
    use std::io::Read;

    let path = std::path::Path::new(path);
    let mut header = Vec::new();
    if path.is_file() && std::fs::File::open(path)
        .and_then(|file| file.take(64 * 1024).read_to_end(&mut header)).is_ok()
    {
        svg_intrinsic_dimensions(&header)
    } else {
        (None, None)
    }
}

fn read_stipple_file(i: &Interp, file: &EmacsStr, default_directory: &EmacsStr) -> Option<GridStipple> {
    let path = i.q_soft("x-bitmap-file-path")
        .map(|symbol| i.symbol_value(symbol))
        .unwrap_or(Value::Nil);
    let mut directories = Vec::new();
    if path.is_nil() {
        directories.push(default_directory.to_string());
    } else {
        let mut cursor = path;
        let mut visited = HashSet::new();
        while let Value::Cons(cell) = cursor {
            if !visited.insert(std::rc::Rc::as_ptr(&cell) as usize) {
                break;
            }
            let (directory, next) = {
                let cell = cell.borrow();
                (cell.car.clone(), cell.cdr.clone())
            };
            let directory = match directory {
                Value::Str(directory) => {
                    crate::editor::expand_against_dir(i, &directory.borrow(), default_directory)
                }
                Value::Nil => default_directory.to_string(),
                _ => EmacsText::from("/"),
            };
            directories.push(directory);
            cursor = next;
        }
    }
    let mut searched = HashSet::new();
    for directory in directories {
        let filename = crate::editor::expand_against_dir(i, file, &directory);
        // GNU openp strips the local-file quoting prefix at the OS boundary.
        let filename = filename.strip_prefix("/:").unwrap_or(&filename);
        let Ok(native) = filename.to_os_string() else {
            continue;
        };
        let path = std::path::PathBuf::from(native);
        if !searched.insert(path.clone()) || !path.is_file() {
            continue;
        }
        let Ok(contents) = std::fs::read(path) else {
            continue;
        };
        // A readable file earlier in the search path shadows later entries,
        // even if its contents are not a valid bitmap.
        let bitmap = super::bitmap::parse_xbm(&contents)?;
        return Some(GridStipple {
            width: bitmap.width,
            height: bitmap.height,
            data: Arc::from(bitmap.data),
        });
    }
    None
}

fn expand_home_relative_image_path(i: &Interp, file: &str) -> Option<String> {
    let rest = file.strip_prefix('~')?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    let home = crate::editor::lisp_getenv(i, "HOME")
        .or_else(|| std::env::var_os("HOME").map(|value| EmacsText::from_os_str(&value)))
        .unwrap_or_else(|| EmacsText::from("/"));
    Some(
        std::path::PathBuf::from(home.to_unicode_lossy())
            .join(rest.trim_start_matches('/'))
            .to_string_lossy()
            .into_owned(),
    )
}

fn image_file_for_buffer(i: &Interp, buffer_id: usize, file: &EmacsStr) -> String {
    let file = file.to_unicode_lossy();
    let file = expand_home_relative_image_path(i, &file).unwrap_or(file);
    let path = std::path::Path::new(&file);
    if path.is_absolute() {
        return file;
    }
    let default_directory = i
        .q_soft("default-directory")
        .and_then(|id| {
            i.buffer_local_toplevel_value(id, buffer_id)
                .or_else(|| i.default_toplevel_value(id))
        })
        .and_then(|value| match value {
            Value::Str(directory) => Some(directory.borrow().to_unicode_lossy()),
            _ => None,
        });
    match default_directory {
        Some(directory) => std::path::Path::new(&directory)
            .join(path)
            .to_string_lossy()
            .into_owned(),
        None => file,
    }
}

fn append_image_load_path_directories(
    i: &Interp,
    buffer_id: usize,
    value: Value,
    directories: &mut Vec<String>,
    visited: &mut HashSet<usize>,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    match value {
        Value::Str(directory) => {
            directories.push(image_file_for_buffer(i, buffer_id, &directory.borrow()));
        }
        Value::Sym(symbol) => append_image_load_path_directories(
            i,
            buffer_id,
            i.symbol_value(symbol),
            directories,
            visited,
            depth + 1,
        ),
        Value::Cons(cell) => {
            let mut cursor = Value::Cons(cell);
            let mut entered = Vec::new();
            while let Value::Cons(cell) = cursor {
                let identity = std::rc::Rc::as_ptr(&cell) as usize;
                if !visited.insert(identity) {
                    break;
                }
                entered.push(identity);
                let (car, cdr) = {
                    let cell = cell.borrow();
                    (cell.car.clone(), cell.cdr.clone())
                };
                append_image_load_path_directories(
                    i,
                    buffer_id,
                    car,
                    directories,
                    visited,
                    depth + 1,
                );
                cursor = cdr;
            }
            for identity in entered {
                visited.remove(&identity);
            }
        }
        _ => {}
    }
}

fn image_file_from_load_path(i: &Interp, buffer_id: usize, file: &EmacsStr) -> Option<String> {
    let file_name = file.to_unicode_lossy();
    let file_name = expand_home_relative_image_path(i, &file_name).unwrap_or(file_name);
    if std::path::Path::new(&file_name).is_absolute() {
        return Some(file_name);
    }
    let image_load_path = i.q_soft("image-load-path")?;
    let mut directories = Vec::new();
    append_image_load_path_directories(
        i,
        buffer_id,
        i.symbol_value(image_load_path),
        &mut directories,
        &mut HashSet::new(),
        0,
    );
    directories.into_iter().find_map(|directory| {
        let candidate = std::path::Path::new(&directory).join(&file_name);
        (candidate.is_file() && std::fs::File::open(&candidate).is_ok())
            .then(|| candidate.to_string_lossy().into_owned())
    })
}

fn image_file_for_buffer_or_load_path(i: &Interp, buffer_id: usize, file: &EmacsStr) -> String {
    image_file_from_load_path(i, buffer_id, file)
        .unwrap_or_else(|| image_file_for_buffer(i, buffer_id, file))
}

fn svg_image_stylesheet(i: &Interp, plist: &Value) -> Option<String> {
    let css = match image_property(i, plist, ":css") {
        Value::Str(css) => Some(css.borrow().to_unicode_lossy()),
        _ => None,
    };
    let foreground = match image_property(i, plist, ":foreground") {
        Value::Str(foreground) => Some(foreground.borrow().to_unicode_lossy()),
        _ => None,
    };

    match (css, foreground) {
        (Some(mut css), Some(foreground)) => {
            css.push_str("\nsvg { color: ");
            css.push_str(&foreground);
            css.push_str("; }\n");
            Some(css)
        }
        (Some(css), None) => Some(css),
        (None, Some(foreground)) => Some(format!("svg {{ color: {foreground}; }}")),
        (None, None) => None,
    }
}

fn image_map_pair(value: &Value) -> Option<(Value, Value)> {
    let Value::Cons(cell) = value else {
        return None;
    };
    let cell = cell.borrow();
    Some((cell.car.clone(), cell.cdr.clone()))
}

fn image_map_point(value: &Value) -> Option<(i128, i128)> {
    let (x, y) = image_map_pair(value)?;
    Some((x.int()?, y.int()?))
}

fn image_map_shape(i: &Interp, area: &Value) -> Option<GridImageMapShape> {
    let (tag, body) = image_map_pair(area)?;
    let Value::Sym(tag) = tag else {
        return None;
    };
    match i.symbol_name(tag).as_str() {
        "rect" => {
            let (top_left, bottom_right) = image_map_pair(&body)?;
            let (left, top) = image_map_point(&top_left)?;
            let (right, bottom) = image_map_point(&bottom_right)?;
            Some(GridImageMapShape::Rectangle {
                left,
                top,
                right,
                bottom,
            })
        }
        "circle" => {
            let (center, radius) = image_map_pair(&body)?;
            let (x, y) = image_map_point(&center)?;
            let radius = match radius {
                Value::Int(radius) => radius as f64,
                Value::Float(radius) => *radius,
                _ => return None,
            };
            Some(GridImageMapShape::Circle {
                x,
                y,
                radius_bits: radius.to_bits(),
            })
        }
        "poly" => {
            let Value::Vec(vertices) = body else {
                return None;
            };
            let vertices = vertices.borrow();
            if vertices.len() < 6 || vertices.len() % 2 != 0 {
                return None;
            }
            let points = vertices
                .chunks_exact(2)
                .map(|pair| Some((pair[0].int()?, pair[1].int()?)))
                .collect::<Option<Vec<_>>>()?;
            Some(GridImageMapShape::Polygon(points))
        }
        _ => None,
    }
}

fn image_map_areas(i: &Interp, value: &Value) -> Vec<GridImageMapArea> {
    let mut result = Vec::new();
    let mut seen = HashSet::<usize>::default();
    let mut entries = value.clone();
    while let Value::Cons(cell) = entries.clone() {
        if !seen.insert(std::rc::Rc::as_ptr(&cell) as usize) {
            break;
        }
        let (entry, rest) = {
            let cell = cell.borrow();
            (cell.car.clone(), cell.cdr.clone())
        };
        entries = rest;
        let Some((area, tail)) = image_map_pair(&entry) else {
            continue;
        };
        let Some((id, _properties)) = image_map_pair(&tail) else {
            continue;
        };
        let Value::Sym(id) = id else {
            continue;
        };
        if let Some(shape) = image_map_shape(i, &area) {
            result.push(GridImageMapArea { id, shape });
        }
    }
    result
}

fn image_conversion_number(value: &Value) -> Option<i32> {
    match value {
        Value::Int(number) => i32::try_from(*number).ok(),
        Value::Float(number) if number.is_finite() => Some((**number) as i32),
        _ => None,
    }
}

fn image_conversion_matrix(value: &Value) -> Option<[i32; 9]> {
    let mut values = Vec::with_capacity(9);
    match value {
        Value::Vec(vector) => values.extend(vector.borrow().iter().take(9).cloned()),
        Value::Cons(_) => {
            let mut tail = value.clone();
            let mut seen = HashSet::<usize>::default();
            while values.len() < 9 {
                let Value::Cons(cell) = tail.clone() else {
                    break;
                };
                if !seen.insert(std::rc::Rc::as_ptr(&cell) as usize) {
                    return None;
                }
                let (car, cdr) = {
                    let cell = cell.borrow();
                    (cell.car.clone(), cell.cdr.clone())
                };
                values.push(car);
                tail = cdr;
            }
        }
        _ => return None,
    }
    if values.len() < 9 {
        return None;
    }
    let mut matrix = [0; 9];
    for (index, value) in values.iter().take(9).enumerate() {
        matrix[index] = image_conversion_number(value)?;
    }
    Some(matrix)
}

fn image_conversion(i: &Interp, value: Value) -> Option<GridImageConversion> {
    match value {
        Value::Sym(symbol) => match i.symbol_name(symbol).as_str() {
            "disabled" => Some(GridImageConversion::Disabled),
            "laplace" => Some(GridImageConversion::EdgeDetection {
                matrix: [1, 0, 0, 0, 0, 0, 0, 0, -1],
                color_adjust: 45_000,
            }),
            "emboss" => Some(GridImageConversion::EdgeDetection {
                matrix: [2, -1, 0, -1, 0, 1, 0, 1, -2],
                color_adjust: 32_767,
            }),
            _ => None,
        },
        Value::Cons(cell) => {
            let (kind, properties) = {
                let cell = cell.borrow();
                (cell.car.clone(), cell.cdr.clone())
            };
            if !matches!(kind, Value::Sym(symbol) if i.symbol_name(symbol) == "edge-detection") {
                return None;
            }
            let matrix = image_conversion_matrix(&image_property(i, &properties, ":matrix"))?;
            let adjustment = image_property(i, &properties, ":color-adjust");
            let color_adjust = if adjustment.is_nil() {
                32_767
            } else {
                image_conversion_number(&adjustment)?
            };
            Some(GridImageConversion::EdgeDetection {
                matrix,
                color_adjust,
            })
        }
        _ => None,
    }
}

fn image_display_replacement(
    i: &Interp,
    value: &Value,
    buffer_id: usize,
    default_font_height: u16,
    object_source: Option<MouseObjectSource>,
    slice: Option<GridImageSlice>,
) -> Option<DisplayReplacement> {
    let ParsedImageSpec {
        format,
        source,
        index,
        plist,
    } = parse_image_spec(i, value)?;
    let width = image_dimension(
        i,
        image_property(i, &plist, ":width"),
        default_font_height,
    );
    let height = image_dimension(
        i,
        image_property(i, &plist, ":height"),
        default_font_height,
    );
    let conversion = image_conversion(i, image_property(i, &plist, ":conversion"));
    let transform_smoothing = image_transform_smoothing(i, &plist);
    let masked = !image_property(i, &plist, ":mask").is_nil();
    let pointer_value = image_property(i, &plist, ":pointer");
    let pointer = (!pointer_value.is_nil()).then(|| grid_pointer_shape(i, Some(&pointer_value)));
    let map = image_map_areas(i, &image_property(i, &plist, ":map"));
    if let ImageSpecSource::File(file) = source {
        let path = image_file_for_buffer_or_load_path(i, buffer_id, &file.borrow());
        let is_svg = format == "svg";
        let (intrinsic_width, intrinsic_height) = if is_svg && (width.is_none() || height.is_none()) {
            svg_file_intrinsic_dimensions(&path)
        } else {
            (None, None)
        };
        let base_uri = if is_svg {
            match image_property(i, &plist, ":base-uri") {
                Value::Str(base_uri) => Some(image_file_for_buffer(
                    i,
                    buffer_id,
                    &base_uri.borrow(),
                )),
                _ => None,
            }
        } else {
            None
        };
        let css = if is_svg {
            svg_image_stylesheet(i, &plist)
        } else {
            None
        };
        let source = if is_svg {
            GridImageSource::FileWithSvgOptions {
                path,
                base_uri,
                css,
            }
        } else {
            GridImageSource::File {
                path,
                format: Some(format.to_owned()),
            }
        };
        return Some(DisplayReplacement::Image {
            source,
            object_source,
            pointer,
            index,
            conversion,
            transform_smoothing,
            width,
            height,
            margins: image_margins(i, value),
            masked,
            intrinsic_width,
            intrinsic_height,
            map,
            slice,
        });
    }

    let ImageSpecSource::Data(data) = source else {
        return None;
    };
    if !matches!(
        format,
        "png" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "tiff" | "pbm"
    ) {
        return None;
    }
    let format = format.to_owned();
    let bytes = if format == "svg" {
        data.borrow()
            .chars()
            .try_fold(Vec::new(), |mut bytes, character| {
                if let Some(byte) = character.byte8() {
                    bytes.push(byte);
                } else if let Some(unicode) = character.unicode() {
                    let mut encoded = [0; 4];
                    bytes.extend_from_slice(unicode.encode_utf8(&mut encoded).as_bytes());
                } else if let Ok(byte) = u8::try_from(character.code()) {
                    bytes.push(byte);
                } else {
                    return None;
                }
                Some(bytes)
            })?
    } else {
        data.borrow()
            .chars()
            .map(|character| {
                character
                    .byte8()
                    .or_else(|| u8::try_from(character.code()).ok())
            })
            .collect::<Option<Vec<_>>>()?
    };
    let base_uri = if format == "svg" {
        match image_property(i, &plist, ":base-uri") {
            Value::Str(base_uri) => Some(image_file_for_buffer(
                i,
                buffer_id,
                &base_uri.borrow(),
            )),
            _ => None,
        }
    } else {
        None
    };
    let css = if format == "svg" {
        svg_image_stylesheet(i, &plist)
    } else {
        None
    };
    let (intrinsic_width, intrinsic_height) = if format == "svg" {
        svg_intrinsic_dimensions(&bytes)
    } else {
        (None, None)
    };
    let bytes = Arc::<[u8]>::from(bytes);
    let source = if css.is_some() {
        GridImageSource::DataWithSvgOptions {
            format,
            bytes,
            base_uri,
            css,
        }
    } else if let Some(base_uri) = base_uri {
        GridImageSource::DataWithBaseUri {
            format,
            bytes,
            base_uri,
        }
    } else {
        GridImageSource::Data { format, bytes }
    };
    Some(DisplayReplacement::Image {
        source,
        object_source,
        pointer,
        index,
        conversion,
        transform_smoothing,
        width,
        height,
        margins: image_margins(i, value),
        masked,
        intrinsic_width,
        intrinsic_height,
        map,
        slice,
    })
}

pub(crate) struct ImageSpecInfo {
    pub(crate) max_image_size: Option<GridImageSizeLimit>,
    pub(crate) source: GridImageSource,
    pub(crate) index: Option<usize>,
    pub(crate) width: Option<usize>,
    pub(crate) height: Option<usize>,
    pub(crate) margins: (usize, usize),
    pub(crate) mask_requested: bool,
}

pub(crate) fn image_spec_info(
    i: &Interp,
    value: &Value,
    buffer_id: usize,
    default_font_height: u16,
) -> Option<ImageSpecInfo> {
    let DisplayReplacement::Image {
        source,
        index,
        width,
        height,
        margins,
        masked,
        ..
    } = image_display_replacement(
        i,
        value,
        buffer_id,
        default_font_height,
        None,
        None,
    )?
    else {
        return None;
    };
    Some(ImageSpecInfo {
        max_image_size: image_size_limit(i),
        source,
        index,
        width,
        height,
        margins,
        mask_requested: masked,
    })
}

fn image_margins(i: &Interp, spec: &Value) -> (usize, usize) {
    let Value::Cons(spec) = spec else {
        return (0, 0);
    };
    let plist = &spec.borrow().cdr;
    let pixels = |value: &Value| {
        value.int().and_then(|width| usize::try_from(width).ok()).unwrap_or(0)
    };
    let (horizontal, vertical) = match image_property(i, plist, ":margin") {
        Value::Cons(pair) => {
            let pair = pair.borrow();
            (pixels(&pair.car), pixels(&pair.cdr))
        }
        value => {
            let margin = pixels(&value);
            (margin, margin)
        }
    };
    let relief = image_property(i, plist, ":relief").int()
        .and_then(|relief| usize::try_from(relief.unsigned_abs()).ok()).unwrap_or(0);
    (horizontal.saturating_add(relief), vertical.saturating_add(relief))
}

pub(super) fn toolbar_grid_image(
    i: &Interp,
    value: &Value,
    buffer_id: usize,
    default_font_height: u16,
) -> Option<GridImage> {
    let DisplayReplacement::Image {
        source,
        object_source,
        pointer,
        index,
        conversion,
        transform_smoothing,
        width,
        height,
        intrinsic_width,
        intrinsic_height,
        map,
        slice,
        ..
    } = image_display_replacement(i, value, buffer_id, default_font_height, None, None)?
    else {
        return None;
    };
    let (width, height) =
        image_display_dimensions(width, height, intrinsic_width, intrinsic_height);
    Some(GridImage {
        row: 0,
        column: 0,
        object_source,
        pointer,
        source,
        index,
        conversion,
        transform_smoothing,
        max_image_size: image_size_limit(i),
        width: Some(width.unwrap_or(24)),
        height: Some(height.unwrap_or(24)),
        intrinsic_width,
        intrinsic_height,
        map,
        slice,
    })
}

fn display_spec_number(i: &Interp, value: &Value, depth: usize) -> Option<f64> {
    if depth >= 8 {
        return None;
    }
    if let Value::Sym(symbol) = value {
        return display_spec_number(i, &i.symbol_value(*symbol), depth + 1);
    }
    display_number(value)
}

fn display_number(value: &Value) -> Option<f64> {
    match value {
        Value::Int(number) => Some(*number as f64),
        Value::BigInt(number) => number.to_f64(),
        Value::Float(number) if number.is_finite() => Some(**number),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct FormattedRowGeometry {
    area: GridWindowTextPixels,
    fringes_outside_margins: bool,
    scroll_bar: Option<(bool, usize)>,
}

impl FormattedRowGeometry {
    fn alignment(self, name: &str) -> Option<(i128, Option<i128>)> {
        let (text_left, text_right) = self.area.text_edges;
        let (left_margin, left_margin_end) = self.area.left_margin_edges;
        let (right_margin, right_margin_end) = self.area.right_margin_edges;
        let right = self.area.bounds.2;
        let left_fringe = text_left - (left_margin_end - left_margin);
        let right_fringe = right - text_right - (right_margin_end - right_margin);
        let (left_fringe_start, right_fringe_start) = if self.fringes_outside_margins {
            (0, right_margin_end)
        } else {
            (left_margin_end, text_right)
        };
        Some(match name {
            "left" => (text_left, None),
            "center" => (text_left + (text_right - text_left) / 2, None),
            "right" => (text_right, None),
            "left-margin" => (left_margin, Some(left_margin_end - left_margin)),
            "right-margin" => (right_margin, Some(right_margin_end - right_margin)),
            "left-fringe" => (left_fringe_start, Some(left_fringe)),
            "right-fringe" => (right_fringe_start, Some(right_fringe)),
            "scroll-bar" => {
                let (on_left, pixels) = self.scroll_bar.unwrap_or_default();
                let pixels = pixels as i128;
                (if on_left { -pixels } else { right }, Some(pixels))
            }
            _ => return None,
        })
    }
}

#[derive(Clone, Copy)]
enum DisplaySpace {
    Width(usize),
    RelativeWidth(f64),
    AlignTo(usize),
}

impl DisplaySpace {
    fn new(i: &Interp, spec: &Value, width: usize, cell: usize) -> Self {
        Self::with_geometry(i, spec, width, cell, None)
    }

    fn with_geometry(
        i: &Interp,
        spec: &Value,
        width: usize,
        cell: usize,
        geometry: Option<FormattedRowGeometry>,
    ) -> Self {
        let advance = image_property(i, spec, ":width");
        if let Some(pixels) = display_pixel_spec(i, &advance, width, cell, 0) {
            return Self::Width(stretch_pixel_size(pixels));
        }
        let relative = image_property(i, spec, ":relative-width");
        if let Some(factor) = display_number(&relative).filter(|factor| *factor > 0.0) {
            return Self::RelativeWidth(factor);
        }
        let align = image_property(i, spec, ":align-to");
        let mut anchor = None;
        if let Some(offset) = display_pixel_spec_with_alignment(
            i, &align, width, cell, 0, geometry, &mut anchor,
        ) {
            // Formatted rows start at the window edge; numeric anchors start at the text edge.
            let origin = anchor.or_else(|| geometry.map(|geometry| geometry.area.text_edges.0)).unwrap_or(0);
            return Self::AlignTo((offset.trunc() + origin as f64) as usize);
        }
        Self::Width(cell)
    }

    fn relative(self) -> bool {
        matches!(self, Self::RelativeWidth(_))
    }

    fn advance(self, x: usize, available: usize, reference: usize) -> usize {
        match self {
            Self::Width(pixels) => pixels,
            Self::RelativeWidth(factor) => stretch_pixel_size(reference as f64 * factor).max(1),
            Self::AlignTo(position) => position.min(available).saturating_sub(x),
        }
    }
}

fn stretch_pixel_size(pixels: f64) -> usize {
    let pixels = pixels as i32;
    if pixels < 0 { 1 } else { pixels as usize }
}

#[derive(Clone, Copy)]
enum GlyphHeight {
    Ordinary(usize),
    Stretch { height: usize, ascent: Option<usize> },
}

impl GlyphHeight {
    fn vertical(self, baseline: Baseline) -> LineExtents {
        let (height, ascent) = match self {
            Self::Ordinary(height) => (height, None),
            Self::Stretch { height, ascent } => (height, ascent),
        };
        let ascent = ascent.unwrap_or_else(|| height.saturating_mul(baseline.ascent) / baseline.line);
        LineExtents {
            ascent,
            descent: height.saturating_sub(ascent),
        }
    }
}

#[derive(Clone, Copy)]
struct Baseline {
    ascent: usize,
    line: usize,
}

pub(crate) fn native_cursor_ascent(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    line_height: i128,
) -> Option<i128> {
    let mut faces = FaceCtx::new(i, Some(frame));
    let default_style = faces.builtin(i, "default", 0).finish();
    let style = font_at_style(&faces, default_style);
    let frame_id = frame.borrow().id;
    let font = i.font_family_list_backend.as_ref()?
        .native_font_at(frame_id, &style, None, &[]).ok().flatten()?;
    Some(font.info.ascent.clamp(0, line_height))
}

impl Baseline {
    fn native(i: &Interp, frame_id: usize, default_font: &FontAtStyle, line: usize) -> Self {
        let ascent = i.font_family_list_backend
            .as_ref()
            .and_then(|backend| backend.native_font_at(frame_id, default_font, None, &[]).ok())
            .flatten()
            .and_then(|opened| usize::try_from(opened.info.ascent).ok())
            .unwrap_or_else(|| line.saturating_mul(4) / 5)
            .min(line);
        Self { ascent, line }
    }
}

#[derive(Clone, Copy, Default)]
struct LineExtents {
    ascent: usize,
    descent: usize,
}

impl LineExtents {
    fn height(self) -> usize {
        self.ascent.saturating_add(self.descent)
    }

    fn include(&mut self, other: Self) {
        self.ascent = self.ascent.max(other.ascent);
        self.descent = self.descent.max(other.descent);
    }
}

fn display_space_height(i: &Interp, spec: &Value, default_height: usize, line: usize) -> GlyphHeight {
    let absolute = image_property(i, spec, ":height");
    let relative = image_property(i, spec, ":relative-height");
    let ascent_spec = image_property(i, spec, ":ascent");
    if absolute.is_nil() && relative.is_nil() && ascent_spec.is_nil() {
        return GlyphHeight::Ordinary(default_height);
    }
    let height = if let Some(pixels) = display_pixel_spec(i, &absolute, line, line, 0) {
        stretch_pixel_size(pixels)
    } else if let Some(factor) = display_number(&relative).filter(|factor| *factor > 0.0) {
        stretch_pixel_size(default_height as f64 * factor).max(1)
    } else {
        default_height
    };
    let ascent = if let Some(percent) = display_number(&ascent_spec)
        .filter(|percent| *percent > 0.0 && *percent <= 100.0)
    {
        Some((height as f64 * percent / 100.0) as usize)
    } else {
        display_pixel_spec(i, &ascent_spec, line, line, 0)
            .map(|pixels| (pixels as usize).min(height))
    };
    GlyphHeight::Stretch { height, ascent }
}

fn display_pixel_spec(i: &Interp, value: &Value, width: usize, cell: usize, depth: usize) -> Option<f64> {
    display_pixel_spec_with_alignment(i, value, width, cell, depth, None, &mut None)
}

fn display_pixel_spec_with_alignment(
    i: &Interp,
    value: &Value,
    width: usize,
    cell: usize,
    depth: usize,
    geometry: Option<FormattedRowGeometry>,
    anchor: &mut Option<i128>,
) -> Option<f64> {
    if depth == 8 {
        return None;
    }
    if let Value::Cons(_) = value {
        let values = value.list_to_vec().ok()?;
        return match values.as_slice() {
            [number] => display_spec_number(i, number, 0),
            [Value::Sym(operator), first, rest @ ..] => {
                let mut position = display_pixel_spec_with_alignment(
                    i, first, width, cell, depth + 1, geometry, anchor,
                )?;
                let sign = match i.symbol_name(*operator).as_str() {
                    "+" => 1.0,
                    "-" => -1.0,
                    _ => return None,
                };
                for part in rest {
                    position += sign * display_pixel_spec_with_alignment(
                        i, part, width, cell, depth + 1, geometry, anchor,
                    )?;
                }
                Some(position)
            }
            _ => None,
        };
    }
    if let Value::Sym(symbol) = value {
        let name = i.symbol_name(*symbol);
        if let Some(geometry) = geometry {
            if let Some((edge, pixels)) = geometry.alignment(&name) {
                if anchor.is_none() {
                    *anchor = Some(edge);
                    return Some(0.0);
                }
                return pixels.map(|pixels| pixels as f64);
            }
        } else {
            match name.as_str() {
                "left" => return Some(0.0),
                "center" => return Some(width as f64 / 2.0),
                "right" => return Some(width as f64),
                _ => {}
            }
        }
    }
    display_spec_number(i, value, 0).map(|value| value * cell as f64)
}

fn display_space_spec_width(i: &Interp, plist: &Value) -> usize {
    let width = image_property(i, plist, ":width");
    let align_to = image_property(i, plist, ":align-to");
    let value = if width.is_nil() { &align_to } else { &width };
    display_spec_number(i, value, 0)
        .unwrap_or(1.0)
        .ceil()
        .clamp(0.0, 1_000_000.0) as usize
}

fn image_slice_part(value: &Value) -> Option<GridImageSlicePart> {
    match value {
        Value::Int(pixels) => usize::try_from(*pixels).ok().map(GridImageSlicePart::Pixels),
        Value::BigInt(pixels) => pixels.to_usize().map(GridImageSlicePart::Pixels),
        Value::Float(fraction) if fraction.is_finite() && (0.0..=1.0).contains(&**fraction) => {
            Some(GridImageSlicePart::Fraction(fraction.to_bits()))
        }
        _ => None,
    }
}

fn image_slice_spec(i: &Interp, value: &Value) -> Option<(GridImageSlice, Value)> {
    let mut elements = value.list_to_vec().ok()?.into_iter();
    let slice_spec = elements.next()?;
    let image_desc = elements.next()?;
    if elements.next().is_some() {
        return None;
    }
    let mut parts = slice_spec.list_to_vec().ok()?.into_iter();
    let Value::Sym(name) = parts.next()? else {
        return None;
    };
    if i.symbol_name(name) != "slice" {
        return None;
    }
    let slice = GridImageSlice {
        x: image_slice_part(&parts.next()?)?,
        y: image_slice_part(&parts.next()?)?,
        width: image_slice_part(&parts.next()?)?,
        height: image_slice_part(&parts.next()?)?,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((slice, image_desc))
}

fn display_when_spec(i: &Interp, value: &Value) -> Option<(Value, Value)> {
    let Value::Cons(cell) = value else {
        return None;
    };
    let (head, tail) = {
        let cell = cell.borrow();
        (cell.car.clone(), cell.cdr.clone())
    };
    let Value::Sym(head) = head else {
        return None;
    };
    if i.symbol_name(head) != "when" {
        return None;
    }
    let Value::Cons(arguments) = tail else {
        return None;
    };
    let arguments = arguments.borrow();
    Some((arguments.car.clone(), arguments.cdr.clone()))
}

fn display_disable_eval_spec(i: &Interp, value: &Value) -> Option<Value> {
    let Value::Cons(cell) = value else {
        return None;
    };
    let (head, tail) = {
        let cell = cell.borrow();
        (cell.car.clone(), cell.cdr.clone())
    };
    let Value::Sym(head) = head else {
        return None;
    };
    if i.symbol_name(head) != "disable-eval" {
        return None;
    }
    let Value::Cons(argument) = tail else {
        return None;
    };
    let argument = argument.borrow();
    argument.cdr.is_nil().then(|| argument.car.clone())
}

#[derive(Clone)]
struct DisplayConditionResult {
    buffer_id: usize,
    position: usize,
    condition: Value,
    applies: bool,
}

thread_local! {
    static DISPLAY_CONDITION_CACHE: RefCell<HashMap<usize, Vec<DisplayConditionResult>>> =
        RefCell::new(HashMap::new());
    static DYNAMIC_HELP_ECHO_CACHE: RefCell<HashMap<usize, Vec<DynamicHelpEcho>>> =
        RefCell::new(HashMap::new());
}

pub(crate) struct DisplayConditionCacheGuard {
    interpreter_key: usize,
}

impl Drop for DisplayConditionCacheGuard {
    fn drop(&mut self) {
        DISPLAY_CONDITION_CACHE.with(|cache| {
            cache.borrow_mut().remove(&self.interpreter_key);
        });
    }
}

fn display_condition_cache_key(i: &Interp) -> usize {
    i as *const Interp as usize
}

pub(crate) struct DynamicHelpEchoCacheGuard {
    interpreter_key: usize,
}

impl Drop for DynamicHelpEchoCacheGuard {
    fn drop(&mut self) {
        DYNAMIC_HELP_ECHO_CACHE.with(|cache| {
            cache.borrow_mut().remove(&self.interpreter_key);
        });
    }
}

pub(crate) struct FrontendRenderCacheGuard {
    _display: DisplayConditionCacheGuard,
    _help_echo: DynamicHelpEchoCacheGuard,
    _automatic_compositions: automatic_composition::AutomaticCompositionCacheGuard,
}

pub(crate) fn prepare_frontend_render_cache(
    i: &mut Interp,
    targets: &[(crate::editor::FrameRef, MousePosition)],
) -> Result<FrontendRenderCacheGuard, crate::lisp::Flow> {
    let display = prepare_display_condition_cache(i);
    let automatic_compositions = automatic_composition::prepare_frames(i)?;
    let interpreter_key = display_condition_cache_key(i);
    let dynamic_help_echoes = targets
        .iter()
        .filter_map(|(frame, position)| resolve_dynamic_help_echo(i, frame, Some(*position)))
        .collect();
    DYNAMIC_HELP_ECHO_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .insert(interpreter_key, dynamic_help_echoes);
    });
    Ok(FrontendRenderCacheGuard {
        _display: display,
        _help_echo: DynamicHelpEchoCacheGuard { interpreter_key },
        _automatic_compositions: automatic_compositions,
    })
}

fn evaluate_display_condition(
    i: &mut Interp,
    condition: &Value,
    object: Value,
    buffer_id: usize,
    position: usize,
) -> bool {
    let let_symbol = i.q("let");
    let object_symbol = i.q("object");
    let position_symbol = i.q("position");
    let buffer_position_symbol = i.q("buffer-position");
    let position = Value::Int(position.saturating_add(1) as i128);
    let bindings = Value::list(vec![
        Value::list(vec![Value::Sym(object_symbol), object]),
        Value::list(vec![Value::Sym(position_symbol), position.clone()]),
        Value::list(vec![Value::Sym(buffer_position_symbol), position]),
    ]);
    let form = Value::list(vec![Value::Sym(let_symbol), bindings, condition.clone()]);
    let current_buffer = i.current_buffer;
    i.set_current_buffer(buffer_id);
    let applies = i.eval(&form).is_ok_and(|value| value.truthy());
    i.set_current_buffer(current_buffer);
    applies
}

fn collect_display_condition_results(
    i: &mut Interp,
    results: &mut Vec<DisplayConditionResult>,
    buffer_id: usize,
    position: usize,
    object: &Value,
    spec: &Value,
) {
    if display_disable_eval_spec(i, spec).is_some() {
        return;
    }
    let Some((condition, inner)) = display_when_spec(i, spec) else {
        return;
    };
    let applies = evaluate_display_condition(i, &condition, object.clone(), buffer_id, position);
    results.push(DisplayConditionResult {
        buffer_id,
        position,
        condition,
        applies,
    });
    if applies {
        collect_display_condition_results(i, results, buffer_id, position, object, &inner);
    }
}

/// Evaluate the conditional display specifications in buffers that may be
/// rendered, before the read-only grid renderer borrows their text.
pub(crate) fn prepare_display_condition_cache(
    i: &mut Interp,
) -> DisplayConditionCacheGuard {
    let interpreter_key = display_condition_cache_key(i);
    let mut results = Vec::new();
    let Some(display_property) = i.q_soft("display") else {
        DISPLAY_CONDITION_CACHE.with(|cache| {
            cache.borrow_mut().insert(interpreter_key, results);
        });
        return DisplayConditionCacheGuard { interpreter_key };
    };

    let mut buffers = HashMap::new();
    for frame in &i.frames {
        let frame = frame.borrow();
        if frame.dead {
            continue;
        }
        for window in frame.windows.iter().chain(frame.minibuffer.iter()) {
            let window_state = window.borrow();
            if window_state.dead {
                continue;
            }
            let buffer_id = window_state.buffer;
            drop(window_state);
            if let Some(buffer) = i.buffers.get(buffer_id) {
                buffers
                    .entry(buffer_id)
                    .or_insert_with(|| (buffer.clone(), Vec::new()))
                    .1
                    .push(window.clone());
            }
        }
    }
    if let Some(buffer) = i.buffers.get(i.current_buffer) {
        buffers
            .entry(i.current_buffer)
            .or_insert_with(|| (buffer.clone(), Vec::new()));
    }

    for (buffer_id, (buffer, windows)) in buffers {
        let (begv, zv, text_properties, overlays) = {
            let buffer_state = buffer.borrow();
            let text_properties = buffer_state
                .text
                .props
                .borrow()
                .iter()
                .filter(|property| {
                    property.prop == display_property
                        && property.start < buffer_state.zv
                        && property.end > buffer_state.begv
                })
                .map(|property| (property.start, property.value.clone()))
                .collect::<Vec<_>>();
            (
                buffer_state.begv,
                buffer_state.zv,
                text_properties,
                buffer_state.overlays.clone(),
            )
        };
        let object = Value::Buffer(buffer.clone());
        for (position, value) in text_properties {
            collect_display_condition_results(
                i,
                &mut results,
                buffer_id,
                position.max(begv).min(zv),
                &object,
                &value,
            );
        }
        for overlay in overlays {
            if overlay.buffer != Some(buffer_id)
                || overlay.start >= overlay.end
                || (!windows.is_empty()
                    && !windows.iter().any(|window| {
                        overlay.matches_window(i, &Value::Window(window.clone()))
                    }))
            {
                continue;
            }
            let value = overlay.property(i, &Value::Sym(display_property));
            if !value.is_nil() {
                collect_display_condition_results(
                    i,
                    &mut results,
                    buffer_id,
                    overlay.start,
                    &object,
                    &value,
                );
            }
        }
    }

    DISPLAY_CONDITION_CACHE.with(|cache| {
        cache.borrow_mut().insert(interpreter_key, results);
    });
    DisplayConditionCacheGuard { interpreter_key }
}

fn display_condition_result(
    i: &Interp,
    buffer_id: usize,
    position: usize,
    condition: &Value,
) -> Option<bool> {
    let interpreter_key = display_condition_cache_key(i);
    DISPLAY_CONDITION_CACHE.with(|cache| {
        cache
            .borrow()
            .get(&interpreter_key)?
            .iter()
            .rev()
            .find(|entry| {
                entry.buffer_id == buffer_id
                    && entry.position == position
                    && crate::lisp::eq_values(&entry.condition, condition)
            })
            .map(|entry| entry.applies)
    })
}

fn display_value_replacement(
    i: &Interp,
    faces: &mut FaceCtx,
    value: &Value,
    buffer_id: usize,
    position: usize,
    default_font_height: u16,
    mouse_face_active: bool,
    object_source: Option<MouseObjectSource>,
) -> Option<DisplayReplacement> {
    display_value_replacement_with_eval(
        i,
        faces,
        value,
        buffer_id,
        position,
        default_font_height,
        mouse_face_active,
        object_source,
        true,
    )
}

fn display_value_replacement_with_eval(
    i: &Interp,
    faces: &mut FaceCtx,
    value: &Value,
    buffer_id: usize,
    position: usize,
    default_font_height: u16,
    mouse_face_active: bool,
    object_source: Option<MouseObjectSource>,
    eval_enabled: bool,
) -> Option<DisplayReplacement> {
    if let Some(spec) = display_disable_eval_spec(i, value) {
        return display_value_replacement_with_eval(
            i,
            faces,
            &spec,
            buffer_id,
            position,
            default_font_height,
            mouse_face_active,
            object_source,
            false,
        );
    }
    if let Some((condition, spec)) = display_when_spec(i, value) {
        if !eval_enabled {
            return None;
        }
        let applies = display_condition_result(i, buffer_id, position, &condition).unwrap_or_else(|| {
            match &condition {
                Value::Nil => false,
                Value::Sym(symbol) => i.symbol_name(*symbol) == "t",
                Value::Cons(_) => false,
                _ => true,
            }
        });
        if !applies {
            return None;
        }
        return display_value_replacement_with_eval(
            i,
            faces,
            &spec,
            buffer_id,
            position,
            default_font_height,
            mouse_face_active,
            object_source,
            eval_enabled,
        );
    }
    if let Some((slice, image_desc)) = image_slice_spec(i, value) {
        return image_display_replacement(
            i,
            &image_desc,
            buffer_id,
            default_font_height,
            object_source,
            Some(slice),
        );
    }
    if let Value::Cons(spec) = value {
        let (head, tail) = {
            let spec = spec.borrow();
            (spec.car.clone(), spec.cdr.clone())
        };
        if let Value::Sym(head) = head {
            let name = i.symbol_name(head);
            if name == "xwidget" {
                let keyword = i.q_soft(":xwidget")?;
                let model = crate::lisp::eval::plist_get(&tail, keyword);
                let (widget, width, height) = crate::lisp::builtins::xwidget::display_size(&model)?;
                return Some(DisplayReplacement::Image {
                    source: GridImageSource::Xwidget(widget),
                    object_source: None,
                    pointer: None,
                    index: None,
                    conversion: None,
                    transform_smoothing: None,
                    width: Some(width),
                    height: Some(height),
                    margins: (0, 0),
                    masked: false,
                    intrinsic_width: None,
                    intrinsic_height: None,
                    map: Vec::new(),
                    slice: None,
                });
            }
            if matches!(name.as_str(), "left-fringe" | "right-fringe") {
                let Value::Cons(arguments) = tail else {
                    return None;
                };
                let (bitmap, tail) = {
                    let arguments = arguments.borrow();
                    (arguments.car.clone(), arguments.cdr.clone())
                };
                let bitmap = i
                    .sym_id(&bitmap)
                    .and_then(|symbol| {
                        i.q_soft("fringe")
                            .map(|property| i.get_prop(symbol, property))
                    })
                    .and_then(|index| index.int())
                    .and_then(|index| usize::try_from(index).ok())
                    .filter(|index| super::fringe::defined(*index));
                let Some(bitmap) = bitmap else {
                    return Some(DisplayReplacement::Hidden);
                };
                let mut style = faces.builtin(i, "default", 0);
                style.merge(&faces.builtin(i, "fringe", 0));
                if let Value::Cons(face) = tail {
                    style.merge(&faces.face_value(i, &face.borrow().car, 0));
                }
                return Some(DisplayReplacement::Fringe(RenderedFringe {
                    left: name == "left-fringe",
                    bitmap,
                    style: style.finish(),
                }));
            }
            if name == "space" {
                return Some(DisplayReplacement::Space {
                    columns: display_space_spec_width(i, &tail),
                    spec: tail,
                });
            }
        }
    }
    match value {
        Value::Str(string) => {
            let (mut display_text, has_styles) =
                display_text_from_string(i, faces, string, mouse_face_active);
            if let Some(source) = object_source {
                display_text.set_mouse_source(source);
                return Some(DisplayReplacement::StyledText(display_text));
            }
            if has_styles {
                Some(DisplayReplacement::StyledText(display_text))
            } else {
                Some(DisplayReplacement::Text(display_text.text))
            }
        }
        _ => {
            let mut replacement = image_display_replacement(
                i,
                value,
                buffer_id,
                default_font_height,
                object_source,
                None,
            )?;
            if let DisplayReplacement::Image {
                object_source: image_source,
                ..
            } = &mut replacement
            {
                *image_source = object_source;
            }
            Some(replacement)
        }
    }
}

fn display_text_from_string(
    i: &Interp,
    faces: &mut FaceCtx,
    string: &crate::lisp::value::StrRef,
    mouse_face_active: bool,
) -> (DisplayText, bool) {
    let text = string.borrow().to_unicode_lossy();
    let properties = i.str_props(string).to_vec();
    let char_count = text.chars().count();
    let mut face_styles = vec![StyleMix::default(); char_count];
    let mut mouse_face_styles = vec![StyleMix::default(); char_count];
    let mouse_face_active = vec![mouse_face_active; char_count];
    let mut has_face = false;
    let mut has_mouse_face = false;
    let cursor = i.q_soft("cursor");
    let mut cursor_chars = vec![false; char_count];
    for (start, end, plist) in properties {
        let mut face_style = StyleMix::default();
        let mut mouse_face_style = StyleMix::default();
        let mut cursor_here = false;
        for pair in plist.chunks_exact(2) {
            let Some(property) = i.sym_id(&pair[0]) else {
                continue;
            };
            if property == faces.face {
                has_face = true;
                face_style.merge(&faces.face_value(i, &pair[1], 0));
            } else if Some(property) == cursor {
                cursor_here = pair[1].truthy();
            } else if mouse_face_active.first().copied().unwrap_or(false)
                && property == faces.mouse_face
            {
                has_mouse_face = true;
                let mut style = faces.face_value(i, &pair[1], 0);
                style.font_family = None;
                style.font_weight = None;
                style.font_width = None;
                style.font_height = None;
                style.font_height_scale = None;
                style.bold = None;
                style.italic = None;
                mouse_face_style.merge(&style);
            }
        }
        let start = start.min(char_count);
        let end = end.min(char_count);
        if start >= end {
            continue;
        }
        cursor_chars[start..end].fill(cursor_here);
        for style in &mut face_styles[start..end] {
            style.merge(&face_style);
        }
        for style in &mut mouse_face_styles[start..end] {
            style.merge(&mouse_face_style);
        }
    }
    let base_style = faces.default_style.unwrap_or_default();
    let compositions = static_composition::for_display_string(i, faces, string, |position| {
        face_styles[position].overlay_on(base_style)
    });
    let has_compositions = !compositions.is_empty();
    let has_cursor = cursor_chars.iter().any(|&marked| marked);
    (
        DisplayText {
            text,
            face_styles,
            mouse_face_styles,
            mouse_face_active,
            mouse_objects: vec![None; char_count],
            cursor_chars,
            cursor_at_end: false,
            compositions,
        },
        has_face || has_mouse_face || has_compositions || has_cursor,
    )
}

fn display_replacement_span(
    faces: &WindowFaces,
    position: usize,
) -> Option<(usize, usize, &DisplayReplacement)> {
    fn from_property_run(
        properties: &[(usize, usize, Option<DisplayReplacement>, usize)],
        position: usize,
    ) -> Option<(usize, usize, &DisplayReplacement)> {
        let (start, end, replacement, _) = properties
            .iter()
            .filter(|(start, end, _, _)| position >= *start && position < *end)
            .max_by_key(|(_, _, _, insertion)| insertion)?;
        Some((*start, *end, replacement.as_ref()?))
    }

    from_property_run(&faces.display_props, position)
        .or_else(|| from_property_run(&faces.composition_props, position))
}

fn display_replacement_at(faces: &WindowFaces, position: usize) -> Option<DisplayReplacement> {
    let (start, _, replacement) = display_replacement_span(faces, position)?;
    Some(if start == position { replacement.clone() } else { DisplayReplacement::Hidden })
}

fn composition_display_replacement(i: &Interp, value: &Value) -> Option<DisplayReplacement> {
    let (width, components, _) = crate::lisp::builtins::misc::static_composition_display_components(i, value)?;
    if width == 0 {
        return None;
    }
    if components.is_nil() {
        return Some(DisplayReplacement::CompositionDefault(width));
    }
    let mut text = String::new();
    fn append_character(text: &mut String, value: &Value) {
        if let Value::Int(code) = value
            && let Ok(code) = u32::try_from(*code)
            && let Some(character) = EmacsChar::new(code).and_then(EmacsChar::unicode)
        {
            text.push(character);
        }
    }
    match components {
        Value::Int(code) => {
            let code = u32::try_from(code).ok()?;
            text.push(EmacsChar::new(code)?.unicode().unwrap_or('\u{fffd}'));
        }
        Value::Str(string) => text.push_str(&string.borrow().to_unicode_lossy()),
        Value::Vec(vector) => {
            for component in vector.borrow().iter() {
                append_character(&mut text, component);
            }
        }
        Value::Cons(_) => {
            let components = components.list_to_vec().ok()?;
            for component in &components {
                append_character(&mut text, component);
            }
        }
        _ => return None,
    }
    (!text.is_empty()).then_some(DisplayReplacement::Text(text))
}

fn raw_byte_text(i: &Interp, buffer_id: usize, byte: u8) -> String {
    if buffer_setting(i, "display-raw-bytes-as-hex", buffer_id).truthy() {
        format!("\\x{byte:02x}")
    } else {
        format!("\\{byte:03o}")
    }
}

fn emacs_character_display_text(i: &Interp, buffer_id: usize, character: EmacsChar) -> String {
    if let Some(byte) = character.byte8() {
        raw_byte_text(i, buffer_id, byte)
    } else {
        character.unicode().unwrap_or('\u{fffd}').to_string()
    }
}

pub(crate) fn display_glyph_character(glyph: &Value) -> EmacsChar {
    let code = match glyph {
        Value::Int(code) if *code >= 0 => {
            Some(*code & crate::lisp::builtins::misc::CT_MAX_CHAR as i128)
        }
        Value::Cons(pair) => pair.borrow().car.int(),
        _ => None,
    };
    code.and_then(|value| u32::try_from(value).ok())
        .and_then(EmacsChar::new)
        .unwrap_or_else(|| EmacsChar::from(' '))
}

fn display_table_replacement(
    i: &Interp,
    buffer_id: usize,
    faces: &WindowFaces,
    character: EmacsChar,
) -> Option<DisplayReplacement> {
    if !faces.display_table.is_nil() {
        let replacement = crate::lisp::builtins::misc::char_table_ref(
            i, &faces.display_table, character.code() as usize,
        );
        if let Value::Vec(glyphs) = replacement {
            let mut text = String::new();
            for glyph in glyphs.borrow().iter() {
                text.push_str(&emacs_character_display_text(i, buffer_id, display_glyph_character(glyph)));
            }
            return Some(DisplayReplacement::Text(text));
        }
    }
    let encoder = faces.terminal_encoder.as_ref()?;
    let character = character.unicode()?;
    if character.is_control() || display_char_width(character) == 0 || encoder.encodes(character) {
        return None;
    }
    Some(DisplayReplacement::Text(super::TerminalEncoder::display_escape(character)))
}

fn raw_byte_replacement(
    i: &Interp,
    buffer_id: usize,
    character: EmacsChar,
) -> Option<DisplayReplacement> {
    character
        .byte8()
        .map(|byte| DisplayReplacement::Text(raw_byte_text(i, buffer_id, byte)))
}

fn emoji_zwj_joiner(chars: &[EmacsChar], index: usize) -> bool {
    if chars.get(index).is_none_or(|character| character.code() != 0x200d) {
        return false;
    }
    let pictographic = |character: EmacsChar| {
        matches!(character.code(), 0x1f000..=0x1faff)
    };
    let extender = |character: EmacsChar| {
        matches!(character.code(), 0xfe0e..=0xfe0f | 0x1f3fb..=0x1f3ff)
    };
    let previous = chars[..index]
        .iter()
        .rev()
        .map(|character| *character)
        .find(|character| !extender(*character));
    let next = chars[index + 1..]
        .iter()
        .copied()
        .find(|character| !extender(*character));
    previous.is_some_and(pictographic) && next.is_some_and(pictographic)
}

fn glyphless_display_replacement(
    i: &Interp,
    buffer_id: usize,
    character: EmacsChar,
    graphical: bool,
    glyphless_style: CellStyle,
) -> Option<DisplayReplacement> {
    let table = buffer_setting(i, "glyphless-char-display", buffer_id);
    if !crate::lisp::builtins::misc::is_char_table(i, &table) {
        return None;
    }
    let value = crate::lisp::builtins::misc::char_table_ref(
        i,
        &table,
        character.code() as usize,
    );
    if value.is_nil() {
        return None;
    }

    let value = match value {
        Value::Cons(pair) => {
            let pair = pair.borrow();
            if graphical {
                pair.car.clone()
            } else {
                pair.cdr.clone()
            }
        }
        value => value,
    };
    if value.is_nil() {
        return None;
    }

    let (text, boxed) = match value {
        Value::Str(string) => (string.borrow().to_unicode_lossy(), true),
        Value::Sym(method) => match i.symbol_name(method).as_str() {
            "zero-width" => return Some(DisplayReplacement::Hidden),
            "thin-space" => (" ".to_owned(), false),
            "empty-box" => (" ".to_owned(), true),
            "hex-code" => (format!("{:X}", character.code()), true),
            "acronym" | "bidi-control" => {
                let acronym = i
                    .q_soft("char-acronym-table")
                    .map(|id| i.symbol_value(id))
                    .map(|table| {
                        crate::lisp::builtins::misc::char_table_ref(
                            i,
                            &table,
                            character.code() as usize,
                        )
                    })
                    .and_then(|value| match value {
                        Value::Str(string) => Some(string.borrow().to_unicode_lossy()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "UNK".to_owned());
                (acronym, true)
            }
            _ => return None,
        },
        _ => return None,
    };

    if graphical {
        let mut style = glyphless_style;
        if boxed && style.box_style.is_none() {
            style.box_style = Some(BoxStyle {
                vertical_width: 1,
                horizontal_width: 1,
                color: style.fg,
                kind: BoxStyleKind::Flat,
            });
        }
        Some(DisplayReplacement::GlyphlessText(text, style))
    } else if boxed {
        Some(DisplayReplacement::Text(format!("[{text}]")))
    } else {
        Some(DisplayReplacement::Text(text))
    }
}

fn nobreak_char_face(nobreak_display: &Value, character: EmacsChar) -> Option<&'static str> {
    if nobreak_display.is_nil() {
        return None;
    }
    let code = character.code();
    let space = matches!(
        code,
        0x00a0 | 0x1680 | 0x2000..=0x200a | 0x202f | 0x205f | 0x3000
    );
    let hyphen = matches!(code, 0x00ad | 0x2010 | 0x2011);
    if !space && !hyphen {
        return None;
    }
    if matches!(nobreak_display, Value::Sym(symbol) if *symbol == crate::lisp::obarray::sym::T)
    {
        Some(if space {
            "nobreak-space"
        } else {
            "nobreak-hyphen"
        })
    } else {
        Some("escape-glyph")
    }
}

fn nobreak_char_replacement(
    nobreak_display: &Value,
    character: EmacsChar,
) -> Option<DisplayReplacement> {
    if nobreak_display.is_nil() {
        return None;
    }
    let code = character.code();
    let space = matches!(
        code,
        0x00a0 | 0x1680 | 0x2000..=0x200a | 0x202f | 0x205f | 0x3000
    );
    let hyphen = matches!(code, 0x00ad | 0x2010 | 0x2011);
    if !space && !hyphen {
        return None;
    }
    let escaped = !matches!(
        nobreak_display,
        Value::Sym(symbol) if *symbol == crate::lisp::obarray::sym::T
    );
    if escaped {
        Some(DisplayReplacement::Text(if space {
            "\\ ".to_owned()
        } else {
            "\\-".to_owned()
        }))
    } else if code == 0x00ad {
        Some(DisplayReplacement::Text("-".to_owned()))
    } else {
        None
    }
}

fn ctl_arrow_replacement(character: EmacsChar, ctl_arrow: bool) -> Option<DisplayReplacement> {
    let code = character.code();
    if !ctl_arrow || (code >= 0x20 && code != 0x7f) || matches!(code, 0x09 | 0x0a) {
        return None;
    }
    let caret = char::from_u32(code ^ 0x40)?;
    Some(DisplayReplacement::Text(format!("^{caret}")))
}

fn c1_control_replacement(
    character: EmacsChar,
    escape_glyph_style: CellStyle,
) -> Option<DisplayReplacement> {
    let code = character.code();
    (0x80..=0x9f)
        .contains(&code)
        .then(|| DisplayReplacement::GlyphlessText(format!("\\{code:03o}"), escape_glyph_style))
}

pub(crate) fn invisibly_displayed(property: &Value, spec: &Value) -> bool {
    invisibility_for_property(property, spec) != Visibility::Visible
}

pub(crate) fn invisibility_for_property(property: &Value, spec: &Value) -> Visibility {
    if matches!(spec, Value::Sym(symbol) if *symbol == crate::lisp::obarray::sym::T) {
        return if property.is_nil() {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }

    fn match_spec(property: &Value, spec: &Value) -> Option<Visibility> {
        let mut tail = spec.clone();
        while let Value::Cons(cell) = tail {
            let (entry, next) = {
                let cell = cell.borrow();
                (cell.car.clone(), cell.cdr.clone())
            };
            if crate::lisp::builtins::eq_values(property, &entry) {
                return Some(Visibility::Hidden);
            }
            if let Value::Cons(pair) = &entry {
                let pair = pair.borrow();
                if crate::lisp::builtins::eq_values(property, &pair.car) {
                    return Some(if pair.cdr.is_nil() {
                        Visibility::Hidden
                    } else {
                        Visibility::Ellipsis
                    });
                }
            }
            tail = next;
        }
        None
    }

    if let Some(visibility) = match_spec(property, spec) {
        return visibility;
    }
    let mut property_tail = property.clone();
    while let Value::Cons(cell) = property_tail {
        let (element, next) = {
            let cell = cell.borrow();
            (cell.car.clone(), cell.cdr.clone())
        };
        if let Some(visibility) = match_spec(&element, spec) {
            return visibility;
        }
        property_tail = next;
    }
    Visibility::Visible
}

fn visibility_at_pos(i: &Interp, faces: &WindowFaces, pos: usize) -> Visibility {
    let mut overlays: Vec<_> = faces
        .invisible_overlays
        .iter()
        .enumerate()
        .filter(|(_, (overlay, _))| pos >= overlay.start && pos < overlay.end)
        .map(|(index, (overlay, _))| (overlay, index))
        .collect();
    crate::buffer::sort_overlays_by_priority(i, &mut overlays);
    let property = if let Some((_, index)) = overlays.into_iter().next_back() {
        Some(&faces.invisible_overlays[index].1)
    } else {
        faces.invisible_props.iter().rev()
            .find(|(start, end, _)| pos >= *start && pos < *end)
            .map(|(_, _, property)| property)
    };
    let visibility = property.map_or(Visibility::Visible, |property| {
        invisibility_for_property(property, &faces.invisibility_spec)
    });
    // xwidget.el keeps the URL invisible and places the native glyph on its
    // first character. The glyph must take the place of that hidden text.
    if visibility != Visibility::Visible
        && let Some((start, _, Some(DisplayReplacement::Image {
            source: GridImageSource::Xwidget(_), ..
        }), _)) = faces.display_props.iter()
            .filter(|(start, end, _, _)| pos >= *start && pos < *end)
            .max_by_key(|(_, _, _, insertion)| insertion)
        && *start == pos
    {
        return Visibility::Visible;
    }
    visibility
}

fn visibility_at_window_position(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer_id: usize,
    position: usize,
) -> Visibility {
    let Some(invisible) = i.q_soft("invisible") else {
        return Visibility::Visible;
    };
    let property = Value::Sym(invisible);
    let spec = buffer_setting(i, "buffer-invisibility-spec", buffer_id);
    let win = Value::Window(window.clone());
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return Visibility::Visible;
    };
    let (invisible_overlays, invisible_props) = {
        let bb = buffer.borrow();
        let invisible_overlays = bb
            .overlays
            .iter()
            .enumerate()
            .filter(|(_, overlay)| {
                overlay.buffer == Some(buffer_id)
                    && position >= overlay.start
                    && position < overlay.end
                    && overlay.matches_window(i, &win)
            })
            .filter_map(|(index, overlay)| {
                let value = overlay.property(i, &property);
                (!value.is_nil()).then(|| (overlay.clone(), value, index))
            })
            .collect::<Vec<_>>();
        let invisible_props = bb
            .text
            .props
            .borrow()
            .iter()
            .filter(|text_property| {
                text_property.prop == invisible
                    && position >= text_property.start
                    && position < text_property.end
            })
            .map(|text_property| text_property.value.clone())
            .collect::<Vec<_>>();
        (invisible_overlays, invisible_props)
    };
    let mut overlay_order = invisible_overlays
        .iter()
        .enumerate()
        .map(|(index, (overlay, _, _))| (overlay, index))
        .collect::<Vec<_>>();
    crate::buffer::sort_overlays_by_priority(i, &mut overlay_order);
    if let Some((_, index)) = overlay_order.into_iter().next_back() {
        return invisibility_for_property(&invisible_overlays[index].1, &spec);
    }
    if let Some(property) = invisible_props.last() {
        return invisibility_for_property(property, &spec);
    }
    Visibility::Visible
}

/// The end of a hidden run that can be skipped without dropping display
/// replacements, ellipses, or overlay strings.
pub(crate) fn hidden_text_end(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer_id: usize,
    start: usize,
) -> Option<usize> {
    if visibility_at_window_position(i, window, buffer_id, start) != Visibility::Hidden {
        return None;
    }
    let buffer = i.buffers.get(buffer_id)?;
    let buffer = buffer.borrow();
    let invisible = i.q_soft("invisible");
    let display = i.q_soft("display");
    let mut end = buffer.zv;
    for property in buffer.text.props.borrow().iter().filter(|property| {
        (Some(property.prop) == invisible || Some(property.prop) == display) && property.end > start
    }) {
        if Some(property.prop) == display && property.start <= start {
            return None;
        }
        end = end.min(if property.start > start { property.start } else { property.end });
    }
    let window = Value::Window(window.clone());
    for overlay in buffer.overlays.iter().filter(|overlay| {
        overlay.buffer == Some(buffer_id) && overlay.end >= start && overlay.matches_window(i, &window)
    }) {
        for name in ["display", "before-string", "after-string"] {
            if let Some(symbol) = i.q_soft(name)
                && overlay.property(i, &Value::Sym(symbol)).truthy()
            {
                return None;
            }
        }
        end = end.min(if overlay.start > start { overlay.start } else { overlay.end });
    }
    (end > start).then_some(end)
}

/// The merged face style for buffer position POS under WF.  GNU
/// `compute_char_face' order: `default' seeds, the active `region'
/// face, then text-property faces (insertion order — last write
/// wins), then overlays in ascending priority.
fn style_at_pos(i: &Interp, ctx: &mut FaceCtx, wf: &WindowFaces, pos: usize) -> CellStyle {
    style_at_pos_with_named_face(i, ctx, wf, pos, None)
}

fn font_at_style(ctx: &FaceCtx, style: CellStyle) -> FontAtStyle {
    FontAtStyle {
        family: style
            .font_family
            .and_then(|index| ctx.font_families.get(usize::from(index)).cloned()),
        weight: style.font_weight,
        width: style.font_width,
        height: style.font_height,
        bold: style.bold,
        italic: style.italic,
    }
}

fn appkit_tab_font_height(tenths: u16) -> u16 {
    // The AppKit font driver opens each tab's font at an integer pixel size.
    (((u32::from(tenths) + 5) / 10).clamp(1, u32::from(u16::MAX) / 10) * 10) as u16
}

fn font_family_alternatives(i: &Interp) -> Vec<Vec<String>> {
    let Some(variable) = i.q_soft("face-font-family-alternatives") else {
        return Vec::new();
    };
    i.symbol_value(variable).list_to_vec().unwrap_or_default().into_iter().filter_map(|entry| {
        let mut names = entry.list_to_vec().ok()?.into_iter().map(|name| match name {
            Value::Str(name) => Some(name.borrow().to_unicode_lossy()),
            _ => None,
        });
        let family = names.next()??;
        Some(std::iter::once(family).chain(names.flatten()).collect())
    }).collect()
}

fn measure_glyph_advances(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    glyphs: &[FontGlyphKey],
) -> Option<Vec<Option<u32>>> {
    let backend = i.font_family_list_backend.as_ref()?;
    let fallbacks = crate::editor::fontsets::fallbacks_for_characters(
        i, frame, glyphs.iter().map(|glyph| glyph.character),
    );
    backend.glyph_advances(frame.borrow().id, glyphs, &font_family_alternatives(i), &fallbacks).ok()
}

fn ensure_frame_glyph_metrics(
    i: &mut Interp,
    frame: &crate::editor::FrameRef,
    glyphs: impl IntoIterator<Item = FontGlyphKey>,
) -> bool {
    if i.font_family_list_backend.is_none() {
        return false;
    }
    let id = frame.borrow().id;
    let cached = i.frame_font_metrics.get(&id);
    let missing = glyphs.into_iter()
        .filter(|glyph| cached.is_none_or(|metrics| !metrics.glyph_widths_64.contains_key(glyph)))
        .collect::<HashSet<_>>().into_iter().collect::<Vec<_>>();
    if missing.is_empty() {
        return false;
    }
    let Some(widths) = measure_glyph_advances(i, frame, &missing) else {
        return false;
    };
    if widths.len() != missing.len() {
        return false;
    }
    let cell = crate::editor::frame_char_width(i, frame);
    let fontset_revision = crate::editor::fontsets::revision(i);
    let metrics = i.frame_font_metrics.entry(id).or_insert_with(|| FrameFontMetrics {
        signature: 0,
        default_cell_width_64: cell.saturating_mul(64).min(u32::MAX as usize) as u32,
        glyph_widths_64: HashMap::new(),
        glyph_line_metrics: HashMap::new(),
        fontset_revision,
        opened_fontset_candidates: Vec::new(),
    });
    metrics.glyph_widths_64.extend(missing.into_iter().zip(widths)
        .filter_map(|(glyph, width)| width.map(|width| (glyph, width))));
    true
}

pub(crate) fn default_face_font_style(i: &Interp, frame: &crate::editor::FrameRef) -> FontAtStyle {
    let mut ctx = FaceCtx::new(i, Some(frame));
    let style = ctx.builtin(i, "default", 0).finish();
    font_at_style(&ctx, style)
}

/// Resolve a named line face using the same base font as redisplay.
pub(crate) fn line_face_style(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    face: &str,
) -> (FontAtStyle, Option<BoxStyle>) {
    let mut ctx = FaceCtx::new(i, Some(frame));
    let mut mix = ctx.builtin(i, "default", 0);
    ctx.default_style = Some(mix.finish());
    mix.merge(&ctx.builtin(i, face, 0));
    let style = mix.finish();
    (font_at_style(&ctx, style), style.box_style)
}

pub(crate) fn future_default_face_font_style(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    defaults: &Value,
) -> FontAtStyle {
    let mut ctx = FaceCtx::new(i, Some(frame));
    let mut style = ctx.builtin(i, "default", 0);
    style.merge(&ctx.face_plist(i, defaults, 0));
    font_at_style(&ctx, style.finish())
}

/// Resolve the same face stack used by redisplay at a buffer position.
pub(crate) fn font_at_style_for_buffer_position(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    window: &crate::lisp::value::WindowRef,
    buffer: &crate::lisp::value::BufferRef,
    position: usize,
) -> Option<FontAtPosition> {
    let mut ctx = FaceCtx::new(i, Some(frame));
    ctx.default_style = Some(ctx.builtin(i, "default", 0).finish());
    let faces = window_faces(
        i,
        &mut ctx,
        buffer,
        &Value::Window(window.clone()),
        None,
    );
    let style = style_at_pos(i, &mut ctx, &faces, position);
    let mut height_specified = |value: &Value| {
        let mix = ctx.face_value(i, value, 0);
        mix.font_height.is_some() || mix.font_height_scale.is_some()
    };
    let explicit_height = faces.prop_faces.iter()
        .any(|(start, end, face, _)| (*start..*end).contains(&position) && height_specified(face))
        || faces.overlays.iter().any(|(overlay, face)| {
            (overlay.start..overlay.end).contains(&position) && height_specified(face)
        });
    let b = buffer.borrow();
    let character = (position < b.zv).then(|| b.text.char_at(position).unicode()).flatten();
    Some(FontAtPosition { style: font_at_style(&ctx, style), character, explicit_height })
}

/// Resolve a window's face against the same default and remapping as redisplay.
pub(crate) fn window_face_font_styles(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    window: &crate::lisp::value::WindowRef,
    name: &str,
) -> Option<(FontAtStyle, FontAtStyle)> {
    let buffer_id = window.borrow().buffer;
    let buffer = i.buffers.get(buffer_id)?;
    let mut ctx = FaceCtx::new(i, Some(frame));
    let default = ctx.builtin(i, "default", 0).finish();
    ctx.default_style = Some(default);
    let faces = window_faces(
        i,
        &mut ctx,
        &buffer,
        &Value::Window(window.clone()),
        None,
    );
    let mut remapped = remapped_named_face(i, &mut ctx, &faces, "default", 0);
    if name != "default" {
        remapped.merge(&remapped_named_face(i, &mut ctx, &faces, name, 0));
    }
    Some((font_at_style(&ctx, default), font_at_style(&ctx, remapped.finish())))
}

/// Resolve face text properties attached directly to a string character.
pub(crate) fn font_at_style_for_string_position(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    string: &crate::lisp::value::StrRef,
    position: usize,
) -> Option<FontAtPosition> {
    let mut ctx = FaceCtx::new(i, Some(frame));
    ctx.default_style = Some(ctx.builtin(i, "default", 0).finish());
    let mut style = ctx.builtin(i, "default", 0);
    let mut explicit_height = false;
    let properties = i.str_props(string);
    for (start, end, plist) in properties {
        if position < *start || position >= *end {
            continue;
        }
        for pair in plist.chunks_exact(2) {
            let Some(property) = i.sym_id(&pair[0]) else {
                continue;
            };
            if property == ctx.face || property == ctx.font_lock_face {
                let face = ctx.face_value(i, &pair[1], 0);
                explicit_height |= face.font_height.is_some() || face.font_height_scale.is_some();
                style.merge(&face);
            }
        }
    }
    let character = string.borrow().chars().nth(position).and_then(EmacsChar::unicode);
    Some(FontAtPosition { style: font_at_style(&ctx, style.finish()), character, explicit_height })
}

fn echo_message_style(
    i: &Interp,
    ctx: &mut FaceCtx,
    properties: &[(usize, usize, Vec<Value>)],
    position: usize,
) -> CellStyle {
    let face = ctx.face;
    let font_lock_face = ctx.font_lock_face;
    let mut mix = ctx.builtin(i, "default", 0);
    for (_, _, plist) in properties
        .iter()
        .filter(|(start, end, _)| position >= *start && position < *end)
    {
        for pair in plist.chunks_exact(2) {
            let Some(property) = i.sym_id(&pair[0]) else {
                continue;
            };
            if property == face || property == font_lock_face {
                mix.merge(&ctx.face_value(i, &pair[1], 0));
            }
        }
    }
    mix.finish()
}

pub(crate) fn grid_tooltip_from_string(
    i: &Interp,
    string: &crate::lisp::value::StrRef,
    frame: &crate::editor::FrameRef,
) -> GridTooltip {
    let text_value = string.borrow().clone();
    let properties = i.str_props(string);
    let mut ctx = FaceCtx::new(i, Some(frame));
    ctx.default_style = Some(ctx.builtin(i, "default", 0).finish());
    let tooltip_mix = ctx.builtin(i, "tooltip", 0);
    let tooltip_style = tooltip_mix.finish();
    let face = ctx.face;
    let font_lock_face = ctx.font_lock_face;
    let mut text = String::new();
    let mut runs = Vec::<GridTooltipRun>::new();

    for (position, character) in text_value.chars().enumerate() {
        let mut mix = tooltip_mix;
        for (start, end, plist) in properties {
            if position < *start || position >= *end {
                continue;
            }
            for pair in plist.chunks_exact(2) {
                if matches!(
                    pair.first(),
                    Some(Value::Sym(property)) if *property == face || *property == font_lock_face
                ) {
                    mix.merge(&ctx.face_value(i, &pair[1], 0));
                }
            }
        }

        let style = mix.finish();
        let character = character.unicode().unwrap_or('\u{fffd}');
        text.push(character);
        let len = character.len_utf8();
        if let Some(run) = runs.last_mut()
            && run.style == style
        {
            run.len = run.len.saturating_add(len);
        } else {
            runs.push(GridTooltipRun { len, style });
        }
    }

    GridTooltip {
        text,
        style: tooltip_style,
        font_families: ctx.font_families,
        runs,
        max_size: tooltip_max_size(i),
    }
}

fn tooltip_max_size(i: &Interp) -> (u32, u32) {
    let limit = i.intern_soft("x-max-tooltip-size").map(|symbol| i.symbol_value(symbol));
    if let Some(Value::Cons(limit)) = limit {
        let limit = limit.borrow();
        if let (Some(columns), Some(lines)) = (limit.car.int(), limit.cdr.int())
            && (1..=i32::MAX as i128).contains(&columns)
            && (1..=i32::MAX as i128).contains(&lines)
        {
            return (columns as u32, lines as u32);
        }
    }
    (80, 40)
}

fn style_at_pos_with_named_face(
    i: &Interp,
    ctx: &mut FaceCtx,
    wf: &WindowFaces,
    pos: usize,
    extra_face: Option<&str>,
) -> CellStyle {
    let mut mix = remapped_named_face(i, ctx, wf, "default", 0);
    if let Some((rs, re)) = wf.region {
        if pos >= rs && pos < re {
            mix.merge(&remapped_named_face(i, ctx, wf, "region", 0));
        }
    }
    for (s, e, v, _) in &wf.prop_faces {
        if pos >= *s && pos < *e {
            let v = v.clone();
            mix.merge(&face_value_with_remapping(
                i,
                ctx,
                wf,
                &v,
                0,
                &mut Vec::new(),
            ));
        }
    }
    let mut overlays: Vec<_> = wf
        .overlays
        .iter()
        .enumerate()
        .filter(|(_, (overlay, _))| pos >= overlay.start && pos < overlay.end)
        .map(|(index, (overlay, _))| (overlay, index))
        .collect();
    crate::buffer::sort_overlays_by_priority(i, &mut overlays);
    for (_, index) in overlays {
        let face = wf.overlays[index].1.clone();
        mix.merge(&face_value_with_remapping(
            i,
            ctx,
            wf,
            &face,
            0,
            &mut Vec::new(),
        ));
    }
    if wf.show_trailing_whitespace
        && wf
            .trailing_whitespace
            .as_ref()
            .is_some_and(|range| pos >= range.start && pos < range.end)
    {
        mix.merge(&remapped_named_face(i, ctx, wf, "trailing-whitespace", 0));
    }
    if let Some((start, end, face)) = &wf.mouse_face
        && pos >= *start
        && pos < *end
    {
        let mut mouse_face = face_value_with_remapping(i, ctx, wf, face, 0, &mut Vec::new());
        // GNU keeps the underlying text metrics while applying mouse-face.
        mouse_face.font_family = None;
        mouse_face.font_weight = None;
        mouse_face.font_width = None;
        mouse_face.font_height = None;
        mouse_face.bold = None;
        mouse_face.italic = None;
        mix.merge(&mouse_face);
    }
    if let Some(face) = extra_face {
        mix.merge(&remapped_named_face(i, ctx, wf, face, 0));
    }
    mix.finish()
}

/// Return the face specs in a `face-remap-add-relative' entry in the
/// order the renderer must merge them. The helper stores relative specs
/// before the base face, while the base has the lowest priority.
fn face_remapping_specs(
    i: &Interp,
    remapping: &Value,
    face: crate::lisp::value::SymId,
) -> (Vec<Value>, bool) {
    let Ok(specs) = remapping.list_to_vec() else {
        return (vec![remapping.clone()], false);
    };
    let is_plist = specs
        .first()
        .and_then(|value| i.sym_id(value))
        .is_some_and(|symbol| i.symbol_name(symbol).starts_with(':'));
    if is_plist {
        return (vec![remapping.clone()], false);
    }
    let is_relative_sequence =
        specs.len() > 1 && matches!(specs.last(), Some(Value::Sym(symbol)) if *symbol == face);
    if is_relative_sequence {
        (specs, true)
    } else {
        (vec![remapping.clone()], false)
    }
}

fn remapped_named_face(
    i: &Interp,
    ctx: &mut FaceCtx,
    faces: &WindowFaces,
    name: &str,
    depth: u32,
) -> StyleMix {
    if let Some(face) = i.q_soft(name) {
        face_value_with_remapping(i, ctx, faces, &Value::Sym(face), depth, &mut Vec::new())
    } else {
        ctx.builtin(i, name, depth)
    }
}

fn filtered_face_spec(i: &Interp, value: &Value) -> Option<(Value, Value)> {
    let Value::Cons(_) = value else {
        return None;
    };
    let items = value.list_to_vec().ok()?;
    if items.len() != 3
        || !i
            .sym_id(&items[0])
            .is_some_and(|symbol| i.symbol_name(symbol) == ":filtered")
    {
        return None;
    }
    Some((items[1].clone(), items[2].clone()))
}

fn face_filter_matches(i: &Interp, filter: &Value, window: &Value) -> bool {
    if i.q_soft("face-filters-always-match")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy())
    {
        return true;
    }
    let Value::Window(window) = window else {
        return false;
    };
    let Ok(items) = filter.list_to_vec() else {
        return false;
    };
    if items.len() != 3
        || !i
            .sym_id(&items[0])
            .is_some_and(|symbol| i.symbol_name(symbol) == ":window")
    {
        return false;
    }
    let parameters = window.borrow().params.clone();
    let actual = crate::lisp::eval::plist_get_v(&parameters, &items[1]);
    crate::lisp::builtins::eq_values_with_interp(i, &actual, &items[2])
}

/// Resolve a face spec while replacing named faces through the current
/// buffer's face-remapping-alist. A remapped face can refer to itself
/// as its base; that reference must use the normal face definition.
fn face_value_with_remapping(
    i: &Interp,
    ctx: &mut FaceCtx,
    faces: &WindowFaces,
    value: &Value,
    depth: u32,
    remapping_stack: &mut Vec<crate::lisp::value::SymId>,
) -> StyleMix {
    if depth >= 16 {
        return StyleMix::default();
    }
    if let Some((filter, face_spec)) = filtered_face_spec(i, value) {
        return if face_filter_matches(i, &filter, &faces.window) {
            face_value_with_remapping(
                i,
                ctx,
                faces,
                &face_spec,
                depth + 1,
                remapping_stack,
            )
        } else {
            StyleMix::default()
        };
    }
    let face = crate::editor::face_symbol(i, value);
    if let Some(face) = face {
        if remapping_stack.contains(&face) {
            return ctx.face_value(i, value, depth);
        }
        if let Some(remapping) = faces
            .face_remappings
            .iter()
            .find(|(candidate, _)| *candidate == face)
            .map(|(_, remapping)| remapping.clone())
        {
            let (specs, reverse) = face_remapping_specs(i, &remapping, face);
            let mut mix = StyleMix::default();
            remapping_stack.push(face);
            if reverse {
                for spec in specs.iter().rev() {
                    mix.merge(&face_value_with_remapping(
                        i,
                        ctx,
                        faces,
                        spec,
                        depth + 1,
                        remapping_stack,
                    ));
                }
            } else {
                for spec in &specs {
                    mix.merge(&face_value_with_remapping(
                        i,
                        ctx,
                        faces,
                        spec,
                        depth + 1,
                        remapping_stack,
                    ));
                }
            }
            remapping_stack.pop();
            return mix;
        }
    }

    if let Value::Cons(_) = value {
        let Ok(items) = value.list_to_vec() else {
            return ctx.face_value(i, value, depth);
        };
        let is_plist = items
            .first()
            .and_then(|item| i.sym_id(item))
            .is_some_and(|symbol| i.symbol_name(symbol).starts_with(':'));
        if is_plist {
            let inherit = crate::lisp::eval::plist_get(value, ctx.inherit);
            let mut mix = StyleMix::default();
            if inherit.truthy() {
                mix.merge(&face_value_with_remapping(
                    i,
                    ctx,
                    faces,
                    &inherit,
                    depth + 1,
                    remapping_stack,
                ));
            }
            mix.merge(&ctx.attrs(i, value));
            return mix;
        }
        let mut mix = StyleMix::default();
        for spec in items.iter().rev() {
            mix.merge(&face_value_with_remapping(
                i,
                ctx,
                faces,
                spec,
                depth + 1,
                remapping_stack,
            ));
        }
        return mix;
    }
    ctx.face_value(i, value, depth)
}

fn grid_pointer_shape(i: &Interp, value: Option<&Value>) -> GridPointerShape {
    let Some(Value::Sym(symbol)) = value else {
        return GridPointerShape::Text;
    };
    match i.symbol_name(*symbol).as_str() {
        "text" | "nil" => GridPointerShape::Text,
        "hand" => GridPointerShape::Hand,
        "hourglass" => GridPointerShape::Hourglass,
        "hdrag" => GridPointerShape::ResizeHorizontal,
        "vdrag" | "nhdrag" => GridPointerShape::ResizeVertical,
        "arrow" | "modeline" => GridPointerShape::Arrow,
        _ => GridPointerShape::Arrow,
    }
}

/// Compute the screen contents for the selected frame at `width` ×
/// `height` text cells.  Like GNU's `redisplay_window' it also keeps
/// each window's point on screen: a window's `start' is scrolled the
/// minimal amount to show point, and recentered when point sits more
/// than a window-height away (scrolling can't reach it cheaply).
pub fn render_grid(i: &Interp, width: usize, height: usize) -> Grid {
    render_grid_internal(i, width, height, false, None, None, None, None, None)
}

pub fn render_terminal_frame(i: &Interp, frame: &crate::editor::FrameRef) -> Grid {
    let (mut width, mut height) = {
        let frame = frame.borrow();
        (frame.width, frame.height)
    };
    if let Some((physical_width, physical_height)) = crate::editor::tty_layout::physical_size(frame) {
        width = width.min(physical_width);
        height = height.min(physical_height);
    }
    render_grid_internal(i, width, height, false, None, Some(frame), None, None, None)
}

/// Render the selected frame while allowing display conditions to evaluate Lisp.
pub fn render_grid_mut(i: &mut Interp, width: usize, height: usize) -> Grid {
    let _condition_cache = prepare_display_condition_cache(i);
    let _automatic_compositions = automatic_composition::prepare_frames(i).ok();
    render_grid(i, width, height)
}

/// Render a GUI input grid, reusing TEXT from a previous snapshot when
/// the same buffer has not changed.
pub fn render_grid_with_input_cached(
    i: &Interp,
    width: usize,
    height: usize,
    cached: Option<&GridInput>,
) -> Grid {
    render_grid_internal(i, width, height, true, cached, None, None, None, None)
}

/// Render a GUI input grid with mouse-face highlighting at MOUSE_POSITION.
pub fn render_grid_with_mouse_position_cached(
    i: &Interp,
    width: usize,
    height: usize,
    cached: Option<&GridInput>,
    mouse_position: Option<MousePosition>,
) -> Grid {
    render_grid_internal(i, width, height, true, cached, None, mouse_position, None, None)
}

/// Render a GUI input grid and evaluate a dynamic `help-echo` at the hovered
/// buffer position. The read-only renderer keeps its existing string-only
/// behavior for callers that cannot run Lisp callbacks.
pub fn render_grid_with_mouse_position_cached_mut(
    i: &mut Interp,
    width: usize,
    height: usize,
    cached: Option<&GridInput>,
    mouse_position: Option<MousePosition>,
) -> Grid {
    let frame = i.selected_frame.clone();
    let dynamic_help_echo = frame
        .as_ref()
        .and_then(|frame| resolve_dynamic_help_echo(i, frame, mouse_position));
    render_grid_internal(
        i,
        width,
        height,
        true,
        cached,
        None,
        mouse_position,
        dynamic_help_echo.as_ref(),
        None,
    )
}

/// Render FRAME without changing the interpreter's selected frame. This is
/// used by multi-window front-ends to keep every native frame up to date.
pub fn render_frame_grid_with_input_cached(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    width: usize,
    height: usize,
    cached: Option<&GridInput>,
) -> Grid {
    render_grid_internal(i, width, height, true, cached, Some(frame), None, None, None)
}

fn visible_buffer_row_range(buffer: &Buffer, start: usize, rows: usize) -> Range<usize> {
    let start = start.clamp(buffer.begv, buffer.zv);
    let first_line = buffer.text.line_of_pos(start);
    let last_line = first_line
        .saturating_add(rows.max(1))
        .min(buffer.text.line_of_pos(buffer.zv));
    let first = buffer.text.line_start(first_line).max(buffer.begv);
    let last = buffer.text.line_end(buffer.text.line_start(last_line));
    first..last.saturating_add(1).min(buffer.zv)
}

fn buffer_range_has_rtl_text(buffer: &Buffer, mut range: Range<usize>) -> bool {
    range.any(|position| buffer.text.char_at(position).unicode().is_some_and(character_uses_rtl_metrics))
}

fn buffer_is_explicitly_rtl(i: &Interp, buffer: usize) -> bool {
    buffer_setting(i, "bidi-display-reordering", buffer).truthy()
        && matches!(buffer_setting(i, "bidi-paragraph-direction", buffer),
                    Value::Sym(symbol) if i.symbol_name(symbol) == "right-to-left")
}

fn window_has_bidi_positions(i: &Interp, window: &crate::editor::WindowRef) -> bool {
    let (buffer, start, height) = {
        let window = window.borrow();
        (window.buffer, window.start(), window.height)
    };
    buffer_is_explicitly_rtl(i, buffer) || i.buffers.get(buffer).is_some_and(|buffer| {
        let buffer = buffer.borrow();
        buffer_range_has_rtl_text(&buffer, visible_buffer_row_range(&buffer, start, height))
    })
}

fn window_has_visible_display_property(i: &Interp, window: &crate::editor::WindowRef) -> bool {
    let Some(display) = i.q_soft("display") else {
        return false;
    };
    let (buffer_id, start, height) = {
        let window = window.borrow();
        (window.buffer, window.start(), window.height)
    };
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return false;
    };
    let native = crate::editor::frame_of_window(i, window)
        .is_some_and(|frame| crate::editor::ns_frame::has_native_layout(&frame));
    let composition = native.then(|| i.q_soft("composition")).flatten();
    let prefixes = [i.q_soft("line-prefix"), i.q_soft("wrap-prefix")];
    let (range, text_has_display, overlays) = {
        let buffer = buffer.borrow();
        let range = visible_buffer_row_range(&buffer, start, height);
        let native_tabs = native && range.clone().any(|position| buffer.text.char_at(position) == '\t');
        let text_has_display = native_tabs || buffer.text.props.borrow().iter().any(|property| {
            (property.prop == display || composition == Some(property.prop)
                || native && prefixes.contains(&Some(property.prop)) && nonempty_display_string(&property.value))
                && property.start < range.end
                && property.end > range.start
        });
        (range, text_has_display, buffer.overlays.clone())
    };
    let window_value = Value::Window(window.clone());
    text_has_display
        || native && ["line-prefix", "wrap-prefix"].into_iter().any(|name| {
            let prefix = prefix_value_at_pos(i, buffer_id, &window_value, start, name);
            nonempty_display_string(&prefix)
        })
        || overlays.iter().any(|overlay| {
            if overlay.buffer != Some(buffer_id) || !overlay.matches_window(i, &window_value) {
                return false;
            }
            (overlay.start < range.end
                && overlay.end > range.start
                && (!overlay.property(i, &Value::Sym(display)).is_nil()
                    || native && prefixes.iter().flatten().any(|property| {
                        nonempty_display_string(&overlay.property(i, &Value::Sym(*property)))
                    })))
                || native && [("before-string", overlay.start), ("after-string", overlay.end)]
                    .into_iter().any(|(name, position)| {
                        (range.start..=range.end).contains(&position)
                            && i.q_soft(name).is_some_and(|property| {
                                nonempty_display_string(&overlay.property(i, &Value::Sym(property)))
                            })
                    })
        })
}

fn window_has_variable_line_metrics(i: &Interp, window: &crate::editor::WindowRef) -> bool {
    let (buffer_id, start, height) = {
        let window = window.borrow();
        (window.buffer, window.start(), window.height)
    };
    let Some(frame) = crate::editor::frame_of_window(i, window) else {
        return false;
    };
    if crate::editor::frame_is_graphical(i, &frame) {
        let buffer_spacing = buffer_setting(i, "line-spacing", buffer_id);
        let frame_spacing = i
            .q_soft("line-spacing")
            .map(|property| {
                crate::lisp::eval::plist_get_v(
                    &frame.borrow().params,
                    &Value::Sym(property),
                )
            })
            .unwrap_or(Value::Nil);
        let spacing = if buffer_spacing.is_nil() {
            frame_spacing
        } else {
            buffer_spacing
        };
        if line_spacing_pixels(&spacing, crate::editor::frame_char_height(i, &frame).max(1))
            .is_some_and(|pixels| pixels > 0)
        {
            return true;
        }
    } else {
        return false;
    }
    if !buffer_setting(i, "face-remapping-alist", buffer_id).is_nil() {
        return true;
    }
    let line_spacing = i.q_soft("line-spacing");
    let line_height = i.q_soft("line-height");
    let face = i.q_soft("face");
    let font_lock_face = i.q_soft("font-lock-face");
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return false;
    };
    let bb = buffer.borrow();
    let range = visible_buffer_row_range(&bb, start, height);
    if i.font_family_list_backend.is_some() && crate::editor::ns_frame::has_native_layout(&frame)
        && range.clone().any(|position| bb.text.char_at(position).unicode()
            .is_some_and(|character| !character.is_ascii()))
    {
        return true;
    }
    let mut faces = None;
    let mut changes_height = |value: &Value| {
        let ctx = faces.get_or_insert_with(|| {
            let mut ctx = FaceCtx::new(i, Some(&frame));
            ctx.default_style = Some(ctx.builtin(i, "default", 0).finish());
            ctx
        });
        let style = ctx.face_value(i, value, 0).finish();
        style.font_height.is_some_and(|height| {
            Some(height) != ctx.default_style.and_then(|style| style.font_height)
        }) || style.box_style.is_some_and(|style| style.horizontal_width > 0)
    };
    if bb.text.props.borrow().iter().any(|property| {
        if property.start >= range.end || property.end <= range.start {
            return false;
        }
        let name = Some(property.prop);
        name == line_spacing
            || name == line_height
            || ((name == face || name == font_lock_face) && changes_height(&property.value))
    }) {
        return true;
    }
    let win = Value::Window(window.clone());
    bb.overlays.iter().any(|overlay| {
        overlay.buffer == Some(buffer_id)
            && overlay.start < overlay.end
            && overlay.start < range.end
            && overlay.end > range.start
            && overlay.matches_window(i, &win)
            && (line_spacing.is_some_and(|property| {
                !overlay.property(i, &Value::Sym(property)).is_nil()
            }) || line_height.is_some_and(|property| {
                !overlay.property(i, &Value::Sym(property)).is_nil()
            }) || face.is_some_and(|property| changes_height(&overlay.property(i, &Value::Sym(property)))))
    })
}

/// The dimensions of the text rows emitted by the renderer for one window.
pub(crate) struct RenderedWindowRowMetrics {
    pub heights: Vec<usize>,
    pub pixel_widths: Vec<(usize, usize)>,
}

struct WindowRowCapture<'a> {
    window_id: usize,
    widths: Option<&'a mut Vec<(usize, usize)>>,
    glyph_positions: Option<&'a mut Vec<WindowTextRowPositions>>,
    window_end: Option<&'a mut usize>,
}

pub(crate) fn measure_window_end(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    window: &crate::editor::WindowRef,
) -> usize {
    let (width, height) = {
        let frame = frame.borrow();
        (frame.width.max(1), frame.height.max(1))
    };
    let (window_id, mut end) = {
        let window = window.borrow();
        (window.id, window.start())
    };
    let capture = WindowRowCapture {
        window_id,
        widths: None,
        glyph_positions: None,
        window_end: Some(&mut end),
    };
    render_grid_internal(i, width, height, false, None, Some(frame), None, None, Some(capture));
    end
}

pub(crate) fn window_rendered_row_metrics(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    window: &crate::editor::WindowRef,
) -> Option<RenderedWindowRowMetrics> {
    let (width, height) = {
        let frame = frame.borrow();
        (frame.width.max(1), frame.height.max(1))
    };
    let window_id = window.borrow().id;
    let mut pixel_widths = Vec::new();
    let capture = WindowRowCapture {
        window_id, widths: Some(&mut pixel_widths), glyph_positions: None, window_end: None,
    };
    let measured = render_grid_internal(i, width, height, false, None, Some(frame), None, None, Some(capture))
        .window_row_heights
        .into_iter()
        .find(|rows| rows.window_id == window_id)?;
    Some(RenderedWindowRowMetrics { heights: measured.heights, pixel_widths })
}

/// Return the rendered pixel heights of WINDOW's decoration rows and text
/// rows when display properties or line metrics may make rows nonuniform.
pub(crate) fn window_text_pixel_rows(
    i: &Interp,
    window: &crate::editor::WindowRef,
) -> Option<(usize, Vec<usize>)> {
    window_text_geometry(i, window, false).map(|geometry| (geometry.prefix_height, geometry.heights))
}

pub(crate) struct WindowTextGeometry {
    pub prefix_height: usize,
    pub heights: Vec<usize>,
    pub glyph_positions: Vec<WindowTextRowPositions>,
    position_heights: Option<Vec<usize>>,
}

impl WindowTextGeometry {
    pub fn position_heights(&self) -> &[usize] {
        self.position_heights.as_deref().unwrap_or(&self.heights)
    }
}

pub(crate) fn window_text_geometry(
    i: &Interp,
    window: &crate::editor::WindowRef,
    track_positions: bool,
) -> Option<WindowTextGeometry> {
    let (window_id, buffer) = {
        let window = window.borrow();
        (window.id, window.buffer)
    };
    let frame = crate::editor::frame_of_window(i, window)?;
    let explicit_rtl = track_positions && buffer_is_explicitly_rtl(i, buffer);
    let word_positions = track_positions && crate::editor::ns_frame::has_native_layout(&frame)
        && buffer_setting(i, "word-wrap", buffer).truthy();
    if !window_has_visible_display_property(i, window)
        && !window_has_variable_line_metrics(i, window)
        && !explicit_rtl
        && !word_positions
        && automatic_composition::cached(i, window_id, buffer).is_none()
    {
        return None;
    }
    let (width, height) = {
        let frame = frame.borrow();
        (frame.width.max(1), frame.height.max(1))
    };
    let (window_id, window_top) = {
        let window = window.borrow();
        (window.id, window.top)
    };
    let mut glyph_positions = Vec::new();
    let capture = WindowRowCapture {
        window_id,
        widths: None,
        glyph_positions: track_positions.then_some(&mut glyph_positions),
        window_end: None,
    };
    let grid = render_grid_internal(i, width, height, false, None, Some(&frame), None, None, Some(capture));
    let area = grid
        .window_text_areas
        .iter()
        .find(|area| area.window_id == window_id)?;
    let window_metrics = grid
        .window_row_heights
        .iter()
        .find(|metrics| metrics.window_id == window_id);
    let line_height = grid.default_line_height.max(1);
    let row_height = |row: usize| {
        grid.row_heights
            .get(row)
            .copied()
            .unwrap_or(line_height)
            .max(1)
    };
    let prefix_height = (window_top..area.top)
        .map(row_height)
        .fold(0usize, usize::saturating_add);
    let text_rows: Vec<usize> = window_metrics
        .filter(|metrics| metrics.top == area.top)
        .map(|metrics| metrics.heights.iter().take(area.rows).copied().collect())
        .unwrap_or_else(|| {
            (0..area.rows)
                .map(|row| row_height(area.top.saturating_add(row)))
                .collect()
        });
    let mut position_heights = None;
    for positions in &glyph_positions {
        if let Some(height) = positions.position_height
            && let Some(row) = position_heights.get_or_insert_with(|| text_rows.clone()).get_mut(positions.row)
        {
            *row = height;
        }
    }
    Some(WindowTextGeometry { prefix_height, heights: text_rows, glyph_positions, position_heights })
}

pub(crate) fn window_text_display_pixel_size(
    i: &Interp,
    window: &crate::editor::WindowRef,
    segment: &EmacsText,
    start: usize,
    tab_width: usize,
    cell_width: usize,
    line_height: usize,
) -> Option<(usize, Vec<usize>)> {
    fn add_columns(
        columns: usize,
        cell_width: usize,
        line_columns: &mut usize,
        line_width: &mut usize,
    ) {
        *line_columns = line_columns.saturating_add(columns);
        *line_width = line_width.saturating_add(columns.saturating_mul(cell_width));
    }

    fn next_line(
        line_width: &mut usize,
        line_columns: &mut usize,
        max_width: &mut usize,
        row_heights: &mut Vec<usize>,
        image_heights: &mut Vec<usize>,
        default_row_height: usize,
    ) {
        *max_width = (*max_width).max(*line_width);
        *line_width = 0;
        *line_columns = 0;
        row_heights.push(default_row_height);
        image_heights.push(0);
    }

    fn add_text(
        text: &str,
        cell_width: usize,
        tab_width: usize,
        line_columns: &mut usize,
        line_width: &mut usize,
        max_width: &mut usize,
        row_heights: &mut Vec<usize>,
        image_heights: &mut Vec<usize>,
        default_row_height: usize,
    ) {
        for character in text.chars() {
            if character == '\n' {
                next_line(
                    line_width,
                    line_columns,
                    max_width,
                    row_heights,
                    image_heights,
                    default_row_height,
                );
            } else if character == '\t' {
                let columns = tab_width - *line_columns % tab_width;
                add_columns(columns, cell_width, line_columns, line_width);
            } else {
                add_columns(
                    display_char_width(character),
                    cell_width,
                    line_columns,
                    line_width,
                );
            }
        }
    }

    let frame = crate::editor::frame_of_window(i, window)?;
    let buffer_id = window.borrow().buffer;
    let buffer = i.buffers.get(buffer_id)?;
    let mut ctx = FaceCtx::new(i, Some(&frame));
    ctx.default_style = Some(ctx.builtin(i, "default", 0).finish());
    let faces = window_faces(i, &mut ctx, &buffer, &Value::Window(window.clone()), None);
    let wrap_starts = {
        let mut starts = HashSet::new();
        if !active_buffer_setting(i, "truncate-lines", buffer_id).truthy() {
            let text = buffer.borrow();
            let first_line = text.text.line_of_pos(start);
            let last_position = start.saturating_add(segment.chars().count());
            let last_line = text.text.line_of_pos(last_position);
            let width = crate::editor::win_body_width(i, window).max(1);
            let ctl_arrow = buffer_setting(i, "ctl-arrow", buffer_id).truthy();
            for line_number in first_line..=last_line {
                let line_start = text.text.line_start(line_number).max(text.begv);
                let line_end = text.text.line_end(line_start).min(text.zv);
                let line = text.text.substring(line_start, line_end);
                for range in wrap_ranges_for_window(
                    i, buffer_id, window, &line, line_start, width, tab_width, ctl_arrow,
                )
                .into_iter()
                .skip(1)
                {
                    let row_start = line_start.saturating_add(range.start);
                    if row_start >= start && row_start < last_position {
                        starts.insert(row_start);
                    }
                }
            }
        }
        starts
    };
    let cell_width = cell_width.max(1);
    let tab_width = tab_width.max(1);
    let line_height = line_height.max(1);
    let graphical = crate::editor::frame_is_graphical(i, &frame);
    let buffer_spacing = buffer_setting(i, "line-spacing", buffer_id);
    let frame_spacing = i
        .q_soft("line-spacing")
        .map(|property| crate::lisp::eval::plist_get(&frame.borrow().params, property))
        .unwrap_or(Value::Nil);
    let spacing_value = if buffer_spacing.is_nil() {
        frame_spacing
    } else {
        buffer_spacing
    };
    let default_spacing = if graphical {
        line_spacing_pixels(&spacing_value, line_height).unwrap_or(0)
    } else {
        0
    };
    let default_row_height = line_height.saturating_add(default_spacing);
    let end = start.saturating_add(segment.chars().count());
    let has_replacement = faces
        .display_props
        .iter()
        .chain(faces.composition_props.iter())
        .any(|(range_start, range_end, replacement, _)| {
            *range_start < end && *range_end > start && replacement.is_some()
        });
    let has_line_metrics = default_spacing > 0
        || !faces.line_spacing_props.is_empty()
        || !faces.line_spacing_overlays.is_empty()
        || !faces.line_height_props.is_empty()
        || !faces.line_height_overlays.is_empty();
    if !has_replacement && !has_line_metrics && wrap_starts.is_empty() {
        return None;
    }

    let mut line_columns = 0usize;
    let mut line_width = 0usize;
    let mut max_width = 0usize;
    let mut row_heights = vec![default_row_height];
    let mut image_heights = vec![0usize];
    for (offset, source_character) in segment.chars().enumerate() {
        let position = start.saturating_add(offset);
        if wrap_starts.contains(&position) {
            next_line(
                &mut line_width,
                &mut line_columns,
                &mut max_width,
                &mut row_heights,
                &mut image_heights,
                default_row_height,
            );
        }
        if let Some(replacement) = display_replacement_at(&faces, position) {
            match replacement {
                DisplayReplacement::Text(text) | DisplayReplacement::GlyphlessText(text, _) => {
                    add_text(
                        &text,
                        cell_width,
                        tab_width,
                        &mut line_columns,
                        &mut line_width,
                        &mut max_width,
                        &mut row_heights,
                        &mut image_heights,
                        default_row_height,
                    );
                }
                DisplayReplacement::StyledText(text) => {
                    add_text(
                        &text.text,
                        cell_width,
                        tab_width,
                        &mut line_columns,
                        &mut line_width,
                        &mut max_width,
                        &mut row_heights,
                        &mut image_heights,
                        default_row_height,
                    );
                }
                DisplayReplacement::Space { columns, .. } => add_columns(
                    columns,
                    cell_width,
                    &mut line_columns,
                    &mut line_width,
                ),
                DisplayReplacement::CompositionDefault(columns) => add_columns(
                    columns,
                    cell_width,
                    &mut line_columns,
                    &mut line_width,
                ),
                DisplayReplacement::NativeComposition(composition) => {
                    line_columns = line_columns.saturating_add(composition.width.div_ceil(cell_width.max(1)));
                    line_width = line_width.saturating_add(composition.width);
                    if let Some(height) = row_heights.last_mut() {
                        *height = (*height).max(composition.layout.ascent.saturating_add(composition.layout.descent));
                    }
                }
                DisplayReplacement::Image {
                    width,
                    height,
                    intrinsic_width,
                    intrinsic_height,
                    slice,
                    ..
                } => {
                    let (image_width, image_height) = image_visible_dimensions(
                        width,
                        height,
                        intrinsic_width,
                        intrinsic_height,
                        slice,
                    );
                    let image_width = image_width.unwrap_or(cell_width).max(1);
                    let image_columns = image_width.div_ceil(cell_width).max(1);
                    line_columns = line_columns.saturating_add(image_columns);
                    line_width = line_width.saturating_add(image_width);
                    if let Some(image_height) = image_height {
                        let row = row_heights.len().saturating_sub(1);
                        image_heights[row] = image_heights[row].max(image_height);
                        row_heights[row] = row_heights[row].max(image_heights[row]);
                    }
                }
                DisplayReplacement::Fringe(_) | DisplayReplacement::Hidden => {}
            }
            continue;
        }

        let character = source_character.unicode().unwrap_or('\u{fffd}');
        if matches!(character, '\n' | '\r') {
            let newline_spacing = line_spacing_at_pos(
                i,
                &faces,
                position,
                default_spacing,
                line_height,
            );
            let explicit_line_height =
                line_height_at_pos(i, &faces, &mut ctx, position, line_height);
            let display_row_height = match explicit_line_height {
                Some(LineHeightProperty::ContentsOnly) => line_height,
                Some(LineHeightProperty::Total { height, total }) => {
                    line_height.max(height).max(total)
                }
                Some(LineHeightProperty::Minimum(height)) => {
                    line_height.max(height).saturating_add(newline_spacing)
                }
                None => line_height.saturating_add(newline_spacing),
            };
            let row = row_heights.len().saturating_sub(1);
            row_heights[row] = display_row_height.max(image_heights[row]);
            next_line(
                &mut line_width,
                &mut line_columns,
                &mut max_width,
                &mut row_heights,
                &mut image_heights,
                default_row_height,
            );
        } else if character == '\t' {
            let columns = tab_width - line_columns % tab_width;
            add_columns(columns, cell_width, &mut line_columns, &mut line_width);
        } else {
            add_columns(
                UnicodeWidthChar::width(character).unwrap_or(1),
                cell_width,
                &mut line_columns,
                &mut line_width,
            );
        }
    }
    max_width = max_width.max(line_width);
    Some((max_width, row_heights))
}

/// Render FRAME with mouse-face highlighting at MOUSE_POSITION without
/// changing the interpreter's selected frame.
pub fn render_frame_grid_with_mouse_position_cached(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    width: usize,
    height: usize,
    cached: Option<&GridInput>,
    mouse_position: Option<MousePosition>,
) -> Grid {
    render_grid_internal(
        i,
        width,
        height,
        true,
        cached,
        Some(frame),
        mouse_position,
        None,
        None,
    )
}

/// Render FRAME and evaluate a dynamic `help-echo` at its hovered buffer
/// position without changing the interpreter's selected frame.
pub fn render_frame_grid_with_mouse_position_cached_mut(
    i: &mut Interp,
    frame: &crate::editor::FrameRef,
    width: usize,
    height: usize,
    cached: Option<&GridInput>,
    mouse_position: Option<MousePosition>,
) -> Grid {
    let dynamic_help_echo = resolve_dynamic_help_echo(i, frame, mouse_position);
    render_grid_internal(
        i,
        width,
        height,
        true,
        cached,
        Some(frame),
        mouse_position,
        dynamic_help_echo.as_ref(),
        None,
    )
}

fn frame_gamma_exponent(i: &Interp, frame: &crate::editor::FrameRef) -> Option<f64> {
    let parameters = frame.borrow().params.clone().list_to_vec().unwrap_or_default();
    let parameter = i.q_soft("screen-gamma");
    let entry = parameter
        .and_then(|parameter| {
            parameters.chunks_exact(2).find(|pair| {
                matches!(&pair[0], Value::Sym(symbol) if *symbol == parameter)
            })
        })
        .or_else(|| {
            parameters.chunks_exact(2).find(|pair| {
                matches!(&pair[0], Value::Sym(symbol) if i.symbol_name(*symbol) == "screen-gamma")
            })
        });
    let value = entry.map(|pair| pair[1].clone()).unwrap_or(Value::Nil);
    let screen_gamma = match value {
        Value::Int(value) if value > 0 => value as f64,
        Value::Float(value) if value.is_finite() && *value > 0.0 => *value,
        _ => return None,
    };
    // GNU's viewing gamma is 0.4545. `screen-gamma' specifies the
    // display's gamma, so a value of 2.2 leaves the colors unchanged.
    let exponent = 1.0 / (0.4545 * screen_gamma);
    exponent.is_finite().then_some(exponent)
}

fn face_near_same_color_threshold(i: &Interp) -> i128 {
    i.q_soft("face-near-same-color-threshold")
        .and_then(|symbol| i.symbol_value(symbol).int())
        .unwrap_or(30_000)
}

fn color_distance(first: CellColor, second: CellColor) -> i128 {
    let channel = |value: u8| i64::from(value) * 257;
    let red = channel(first.0) - channel(second.0);
    let green = channel(first.1) - channel(second.1);
    let blue = channel(first.2) - channel(second.2);
    let red_mean = (channel(first.0) + channel(second.0)) >> 1;
    let red_term = ((2 * 65_536 + red_mean) * red * red) >> 16;
    let blue_term = ((2 * 65_536 + 65_535 - red_mean) * blue * blue) >> 16;
    let distance = (red_term + 4 * green * green + blue_term) >> 16;
    i128::from(distance)
}

fn gamma_correct_color(color: CellColor, exponent: f64) -> CellColor {
    let channel = |value: u8| {
        ((f64::from(value) / 255.0).powf(exponent) * 255.0 + 0.5)
            .floor()
            .clamp(0.0, 255.0) as u8
    };
    CellColor(channel(color.0), channel(color.1), channel(color.2))
}

fn gamma_correct_style(style: &mut CellStyle, exponent: f64) {
    let correct = |color: &mut Option<CellColor>| {
        if let Some(color) = color {
            *color = gamma_correct_color(*color, exponent);
        }
    };
    correct(&mut style.fg);
    correct(&mut style.bg);
    correct(&mut style.distant_foreground);
    correct(&mut style.underline_color);
    correct(&mut style.strike_color);
    if let Some(box_style) = &mut style.box_style {
        correct(&mut box_style.color);
    }
}

fn resolve_grid_style(
    style: &mut CellStyle,
    exponent: Option<f64>,
    threshold: i128,
    default_foreground: Option<CellColor>,
    default_background: Option<CellColor>,
) {
    if let Some(exponent) = exponent {
        gamma_correct_style(style, exponent);
    }
    if let Some(distant_foreground) = style.distant_foreground.take() {
        let (foreground, background) = if style.inverse {
            (style.bg.or(default_background), style.fg.or(default_foreground))
        } else {
            (style.fg.or(default_foreground), style.bg.or(default_background))
        };
        if threshold > 0
            && let (Some(foreground), Some(background)) = (foreground, background)
            && color_distance(foreground, background) < threshold
        {
            if style.inverse {
                style.bg = Some(distant_foreground);
                style.tty_bg = None;
            } else {
                style.fg = Some(distant_foreground);
                style.tty_fg = None;
            }
        }
    }
}

fn resolve_grid_colors(grid: &mut Grid, exponent: Option<f64>, threshold: i128, graphical: bool) {
    let correct_default = |color: CellColor| {
        exponent.map_or(color, |exponent| gamma_correct_color(color, exponent))
    };
    let default_foreground = grid
        .default_style
        .fg
        .or_else(|| graphical.then_some(GUI_DEFAULT_FOREGROUND))
        .map(correct_default);
    let default_background = grid
        .default_bg
        .or_else(|| graphical.then_some(GUI_DEFAULT_BACKGROUND))
        .map(correct_default);
    resolve_grid_style(
        &mut grid.default_style,
        exponent,
        threshold,
        default_foreground,
        default_background,
    );
    resolve_grid_style(
        &mut grid.internal_border_style,
        exponent,
        threshold,
        default_foreground,
        default_background,
    );
    if let Some(color) = &mut grid.default_bg {
        if let Some(exponent) = exponent {
            *color = gamma_correct_color(*color, exponent);
        }
    }
    for row in &mut grid.attrs {
        for style in row {
            resolve_grid_style(
                style,
                exponent,
                threshold,
                default_foreground,
                default_background,
            );
        }
    }
    for row in &mut grid.char_attrs {
        for style in row {
            resolve_grid_style(
                style,
                exponent,
                threshold,
                default_foreground,
                default_background,
            );
        }
    }
    for indicator in &mut grid.fill_column_indicators {
        resolve_grid_style(
            &mut indicator.style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
    }
    for bar in &mut grid.scroll_bars {
        resolve_grid_style(
            &mut bar.style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
    }
    for bitmap in &mut grid.fringe_bitmaps {
        resolve_grid_style(
            &mut bitmap.style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
    }
    for divider in &mut grid.bottom_dividers {
        resolve_grid_style(
            &mut divider.style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
        resolve_grid_style(
            &mut divider.first_pixel_style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
        resolve_grid_style(
            &mut divider.last_pixel_style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
    }
    for divider in &mut grid.right_dividers {
        resolve_grid_style(
            &mut divider.style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
        resolve_grid_style(
            &mut divider.first_pixel_style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
        resolve_grid_style(
            &mut divider.last_pixel_style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
    }
    for composition in &mut grid.compositions {
        resolve_grid_style(
            &mut composition.style,
            exponent,
            threshold,
            default_foreground,
            default_background,
        );
    }
    for cursor in &mut grid.cursors {
        if let Some(color) = &mut cursor.color {
            if let Some(exponent) = exponent {
                *color = gamma_correct_color(*color, exponent);
            }
        }
    }
}

struct MinibufferDisplayRow {
    range: Range<usize>,
    continuation: Option<usize>,
    tab_advances: Vec<(usize, usize)>,
    display: Option<(usize, DisplayRowPlan)>,
}

impl MinibufferDisplayRow {
    fn marks_cursor_at(&self, point: usize) -> bool {
        let Some((line_start, plan)) = &self.display else {
            return false;
        };
        let Some(index) = point.checked_sub(*line_start) else {
            return false;
        };
        plan.boundaries.get(&index)
            .is_some_and(|strings| strings.iter().any(DisplayText::has_cursor))
            || matches!(plan.replacements.get(&index), Some(DisplayReplacement::StyledText(text)) if text.has_cursor())
    }

    fn continues(&self) -> bool {
        self.continuation.is_some()
            || self.display.as_ref().is_some_and(|(_, plan)| plan.hard_break)
    }
}

fn terminal_minibuffer_display_rows(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    window: &crate::editor::WindowRef,
    characters: &[EmacsChar],
    width: usize,
    tab_width: usize,
    wrap_lines: bool,
    ctl_arrow: bool,
) -> Vec<MinibufferDisplayRow> {
    let id = window.borrow().buffer;
    let faces = i.buffers.get(id).map(|buffer| {
        let mut ctx = FaceCtx::new(i, Some(frame));
        ctx.default_style = Some(ctx.builtin(i, "default", 0).finish());
        window_faces(i, &mut ctx, &buffer, &Value::Window(window.clone()), None)
    });
    minibuffer_display_rows(
        characters, width, tab_width, wrap_lines, ctl_arrow,
        faces.as_ref().map(|faces| (i, id, faces)),
    )
}

fn minibuffer_display_rows(
    characters: &[EmacsChar],
    width: usize,
    tab_width: usize,
    wrap_lines: bool,
    ctl_arrow: bool,
    terminal: Option<(&Interp, usize, &WindowFaces)>,
) -> Vec<MinibufferDisplayRow> {
    let mut rows = Vec::new();
    let mut line_start = 0;
    for line_end in 0..=characters.len() {
        if line_end != characters.len() && characters[line_end].unicode() != Some('\n') {
            continue;
        }
        let source = &characters[line_start..line_end];
        let line: EmacsText = source.iter().copied().collect();
        if let Some((i, buffer, faces)) = terminal {
            let plans = display_row_plans(
                i, Some(faces), &line, buffer, line_start, 0..line.len(), line.len(),
                usize::MAX, width.max(1), 0, 0, tab_width, 1, ctl_arrow, wrap_lines,
            );
            if plans.len() > 1 || plans.iter().any(|plan| !plan.boundaries.is_empty() || !plan.replacements.is_empty()) {
                rows.extend(plans.into_iter().map(|plan| MinibufferDisplayRow {
                    continuation: (plan.hard_break && !plan.newline_in_display)
                        .then(|| line_start + plan.continuing_replacement.unwrap_or(plan.range.end)),
                    range: line_start + plan.range.start..line_start + plan.range.end,
                    tab_advances: Vec::new(),
                    display: Some((line_start, plan)),
                }));
                line_start = line_end.saturating_add(1);
                continue;
            }
        }
        if terminal.is_some() && wrap_lines && width != 0
            && source.iter().any(|character| character.unicode() == Some('\t'))
        {
            for row in terminal_bidi::minibuffer_tab_rows(source, width, tab_width, ctl_arrow) {
                let start = row.source_indices.first().copied().unwrap_or(source.len());
                let end = row.source_indices.last().map_or(start, |index| index + 1);
                let tab_advances = row.glyph_order.iter().zip(row.glyph_advances)
                    .filter_map(|(&glyph, advance)| {
                        let index = row.source_indices[glyph];
                        (source[index].unicode() == Some('\t')).then_some((index - start, advance))
                    }).collect();
                rows.push(MinibufferDisplayRow {
                    range: line_start + start..line_start + end,
                    continuation: row.next_source.map(|source| line_start + source),
                    tab_advances,
                    display: None,
                });
            }
            line_start = line_end.saturating_add(1);
            continue;
        }
        let ranges = if wrap_lines {
            wrap_ranges(&line, width, tab_width, ctl_arrow)
        } else {
            vec![0..line.len()]
        };
        rows.extend(
            ranges
                .into_iter()
                .map(|range| MinibufferDisplayRow {
                    continuation: (line_start + range.end < line_end).then_some(line_start + range.end),
                    range: line_start + range.start..line_start + range.end,
                    tab_advances: Vec::new(),
                    display: None,
                }),
        );
        line_start = line_end.saturating_add(1);
    }
    rows
}

fn minibuffer_display_height(
    i: &Interp,
    current_height: usize,
    requested_rows: usize,
    frame_height: usize,
    chrome_rows: usize,
    tty: bool,
) -> usize {
    let available = frame_height.saturating_sub(chrome_rows);
    if available == 0 {
        return 0;
    }
    let current_height = current_height.max(1).min(available);
    let resize_mode = i
        .q_soft("resize-mini-windows")
        .map(|id| i.symbol_value(id))
        .unwrap_or(Value::Nil);
    if resize_mode.is_nil() {
        return current_height;
    }
    if tty && requested_rows == 0 {
        return 1;
    }

    let configured_max = i
        .q_soft("max-mini-window-height")
        .map(|id| i.symbol_value(id))
        .map_or(1, |value| match value {
            Value::Int(lines) => usize::try_from(lines).unwrap_or(1),
            Value::Float(ratio) if ratio.is_finite() => {
                if tty {
                    (ratio.max(0.0) * available as f64) as usize
                } else {
                    (ratio.max(0.0) * frame_height as f64).ceil() as usize
                }
            }
            _ => 1,
        });
    let grow_capacity = available.saturating_sub(1).max(1).min(available);
    let maximum = configured_max.max(1).min(grow_capacity);
    let requested = requested_rows.max(1).min(maximum);
    let grow_only = i.q_soft("grow-only");
    if matches!(resize_mode, Value::Sym(id) if Some(id) == grow_only) {
        current_height.max(requested).min(available)
    } else {
        requested
    }
}

fn limit_terminal_minibuffer_growth(
    i: &Interp,
    frame: &crate::editor::FrameRef,
    current_height: usize,
    requested_height: usize,
) -> usize {
    if requested_height <= current_height {
        return requested_height;
    }
    let root = frame.borrow().root.clone();
    let Some(root) = root else {
        return requested_height;
    };
    let root_height = root.borrow().height;
    let minimum = crate::editor::window_minimum(i, &root, false, &Value::Nil, false).max(1) as usize;
    // A terminal resize can already leave the root below its preferred
    // minimum. In that case the minibuffer cannot take any more rows.
    requested_height.min(current_height.saturating_add(root_height.saturating_sub(minimum)))
}

fn echo_area_wraps(i: &Interp) -> bool {
    !i.q_soft("message-truncate-lines")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy())
}

pub(crate) fn update_tty_echo_area(i: &mut Interp) {
    update_tty_echo_area_with(i, false);
}

pub(crate) fn update_tty_echo_area_after_resize(i: &mut Interp) {
    update_tty_echo_area_with(i, true);
}

fn update_tty_echo_area_with(i: &mut Interp, physical_resize: bool) {
    if i.noninteractive
        || i.q_soft("inhibit-redisplay").is_some_and(|symbol| {
            i.bound_p(symbol) && i.symbol_value(symbol).truthy()
        })
    {
        return;
    }
    let Some(frame) = i.selected_frame.clone() else {
        return;
    };
    let (minibuffer, width, height, chrome_rows, resize_deferred) = {
        let Ok(state) = frame.try_borrow_mut() else {
            return;
        };
        let (Some(layout), Some(minibuffer)) = (&state.tty_layout, state.separate_minibuffer()) else {
            return;
        };
        if layout.resizing_minibuffer {
            return;
        }
        let (menu, tabs) = layout.visible_rows(state.height);
        let width = if layout.resize_deferred {
            state.width.min(layout.physical_size.0)
        } else {
            state.width
        };
        (minibuffer.clone(), width, state.height, menu + tabs, layout.resize_deferred)
    };
    let (buffer, current_height) = {
        let minibuffer = minibuffer.borrow();
        (minibuffer.buffer, minibuffer.height)
    };
    let active = i.active_minibuffer().is_some_and(|window| std::rc::Rc::ptr_eq(window, &minibuffer));
    let contents = if active {
        i.buffers.get(buffer).map(|buffer| buffer.borrow().text.text()).unwrap_or_default()
    } else {
        i.echo_message.clone()
    };
    let wraps = if active {
        !active_buffer_setting(i, "truncate-lines", buffer).truthy()
    } else {
        echo_area_wraps(i)
    };
    if active && !wraps
        && let Some(buffer_ref) = i.buffers.get(buffer)
    {
        let buffer_data = buffer_ref.borrow();
        let mut window = minibuffer.borrow_mut();
        let point = buffer_data.point();
        let line = buffer_data.text.line_of_pos(point);
        let line_start = buffer_data.text.line_start(line).max(buffer_data.begv);
        let line_end = buffer_data.text.line_end(line_start).min(buffer_data.zv);
        let tab_width = buffer_tab_width(i, buffer);
        let mode = buffer_setting(i, "auto-hscroll-mode", buffer);
        let only_current_line = i.q_soft("current-line").is_some_and(|symbol| i.sym_is(&mode, symbol));
        let scroll = if only_current_line
            && buffer_data.text.line_of_pos(window.point()) != line
        {
            window.min_hscroll
        } else {
            window.hscroll.max(window.min_hscroll)
        };
        window.hscroll = if mode.truthy() {
            let column = display_columns(&buffer_data.text.substring(line_start, point), tab_width);
            let line_columns = display_columns(&buffer_data.text.substring(line_start, line_end), tab_width);
            let margin = buffer_setting(i, "hscroll-margin", buffer)
                .int().unwrap_or(0).clamp(0, 1_000_000) as usize;
            automatic_hscroll_position(
                column, line_columns, point == line_end && line_end < buffer_data.zv,
                scroll, width, margin, hscroll_step_setting(i, buffer), window.min_hscroll,
            ).unwrap_or(scroll)
        } else {
            scroll
        };
        window.set_point(point);
    }
    if resize_deferred {
        // The input can scroll inside the physical terminal without
        // changing the retained window tree or minibuffer height.
        return;
    }
    let rows = if contents.is_empty() {
        0
    } else {
        let characters: Vec<_> = contents.chars().collect();
        let tab_width = buffer_tab_width(i, buffer);
        let ctl_arrow = buffer_setting(i, "ctl-arrow", buffer).truthy();
        if active {
            terminal_minibuffer_display_rows(
                i, &frame, &minibuffer, &characters, width.saturating_sub(usize::from(width > 1)),
                tab_width, wraps, ctl_arrow,
            ).len()
        } else {
            minibuffer_display_rows(&characters, width, tab_width, wraps, ctl_arrow, None).len()
        }
    };
    let fresh_height = if physical_resize
        && i.q_soft("resize-mini-windows").is_some_and(|symbol| {
            i.q_soft("grow-only").is_some_and(|mode| i.sym_is(&i.symbol_value(symbol), mode))
        })
    {
        1
    } else {
        current_height
    };
    let desired = minibuffer_display_height(i, fresh_height, rows, height, chrome_rows, true);
    let desired = limit_terminal_minibuffer_growth(i, &frame, current_height, desired);
    if current_height != desired {
        let handled = crate::editor::resize_terminal_minibuffer(i, &frame, &minibuffer, desired);
        if handled.is_ok_and(|resized| !resized) {
            minibuffer.borrow_mut().height = desired;
            crate::editor::reflow_frame_windows(&frame, width, height);
        }
    }
}

fn minibuffer_horizontal_scroll_bar_explicit(
    i: &Interp,
    window: &crate::editor::WindowRef,
    buffer_id: usize,
) -> bool {
    match window.borrow().scroll_bars {
        Some((
            _,
            _,
            _,
            crate::editor::HorizontalScrollBarType::Bottom,
            _,
        )) => true,
        Some(_) => false,
        None => matches!(
            buffer_setting(i, "horizontal-scroll-bar", buffer_id),
            Value::Sym(symbol) if i.symbol_name(symbol) == "bottom"
        ),
    }
}

fn render_grid_internal(
    i: &Interp,
    width: usize,
    height: usize,
    include_input: bool,
    cached_input: Option<&GridInput>,
    frame_override: Option<&crate::editor::FrameRef>,
    mouse_position: Option<MousePosition>,
    dynamic_help_echo: Option<&DynamicHelpEcho>,
    mut row_capture: Option<WindowRowCapture<'_>>,
) -> Grid {
    let record_formatted_lines = row_capture.is_none();
    let measuring_window_end = row_capture.as_ref().is_some_and(|capture| capture.window_end.is_some());
    let max_image_size = image_size_limit(i);
    let frame = frame_override.cloned().or_else(|| i.selected_frame.clone());
    let frame_id = frame.as_ref().map(|frame| frame.borrow().id);
    let frame_font_cell_size = frame.as_ref().and_then(|frame| frame.borrow().font_cell_size);
    let frame_font_metrics = frame_id.and_then(|frame_id| i.frame_font_metrics.get(&frame_id));
    let frame_resize_pixelwise = i
        .q_soft("frame-resize-pixelwise")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy());
    let frame_font_size_request_id = frame
        .as_ref()
        .and_then(|frame| {
            i.q_soft("remacs--frame-font-size-request").map(|parameter| {
                crate::lisp::eval::plist_get_v(
                    &frame.borrow().params,
                    &Value::Sym(parameter),
                )
            })
        })
        .and_then(|value| value.int())
        .unwrap_or(0);
    let frame_font_keep_size = frame
        .as_ref()
        .and_then(|frame| {
            i.q_soft("remacs--frame-font-keep-size").map(|parameter| {
                crate::lisp::eval::plist_get_v(
                    &frame.borrow().params,
                    &Value::Sym(parameter),
                )
            })
        })
        .is_some_and(|value| value.truthy());
    let gamma_exponent = frame
        .as_ref()
        .filter(|frame| crate::editor::frame_is_graphical(i, frame))
        .and_then(|frame| frame_gamma_exponent(i, frame));
    let mut rows = vec![String::new(); height];
    let mut fctx = FaceCtx::new(i, frame.as_ref());
    let default_style = fctx.builtin(i, "default", 0).finish();
    fctx.default_style = Some(default_style);
    let internal_border_style = fctx.builtin(i, "internal-border", 0).finish();
    let default_bg = default_style.bg;
    let mut attrs = vec![vec![default_style; width]; height];
    let mut row_heights = vec![19; height];
    let mut default_line_height = 19;
    let mut default_row_height = 19;
    let mut char_attrs = vec![Vec::new(); height];
    let mut images = Vec::new();
    let mut bidi_disabled_cell_ranges = Vec::<(usize, usize, usize)>::new();
    let mut fringe_bitmaps = Vec::new();
    let mut bidi_paragraph_cell_ranges =
        Vec::<(usize, usize, usize, GridBidiDirection)>::new();
    let mut pending_compositions = Vec::<(usize, usize, Vec<char>, CellStyle, Option<GridCompositionLayout>, usize)>::new();
    let mut fill_column_indicators = Vec::new();
    let menus = render_menu_bar(i);
    let mut tool_bar_items = Vec::new();
    let mut tab_bar_items = Vec::new();
    let mut native_tab_rows = Vec::new();
    let mut help_echoes = Vec::new();
    let mut pointer_regions = Vec::new();
    let tooltip = (i.gui_tip_frame_id == frame_id)
        .then(|| i.gui_tip.clone())
        .flatten();
    let tooltip_position = tooltip.as_ref().and(i.gui_tip_position);
    let mut popup_menu_items = Vec::new();
    let mut scroll_bars = Vec::new();
    let mut pending_scrollbar_geometry = Vec::new();
    let mut bottom_dividers = Vec::new();
    let mut right_dividers = Vec::new();
    let mut vertical_lines = Vec::new();
    let mut mode_lines = Vec::new();
    let mut header_lines = Vec::new();
    let mut tab_lines = Vec::new();
    let mut window_text_areas = Vec::new();
    let mut window_row_heights = Vec::new();
    let mut vscrolls = Vec::new();
    let mut mode_rows = Vec::new();
    let mut cursor_pos: Option<(usize, usize)> = None;
    let mut positioned_cursors = Vec::new();
    let mut input_screen_lefts = Vec::new();
    let mut cursor_index = None;
    let mut hover_cursor = None;
    let void_text_area_pointer = i
        .q_soft("void-text-area-pointer")
        .map(|symbol| {
            let value = i.symbol_value(symbol);
            grid_pointer_shape(i, Some(&value))
        })
        .unwrap_or(GridPointerShape::Arrow);
    let dragging_symbol = i.q_soft("dragging");
    let freeze_pointer_shape = i
        .q_soft("track-mouse")
        .map(|symbol| i.symbol_value(symbol))
        .is_some_and(
            |value| matches!(value, Value::Sym(symbol) if Some(symbol) == dragging_symbol),
        );
    let (blink_cursor, blink_interval, blink_delay, blink_blinks) = blink_cursor_settings(i);
    let mut input = if include_input {
        input_snapshot(i, frame.as_ref(), cached_input)
    } else {
        None
    };
    let frame = match frame {
        Some(f) => f,
        None => {
            return Grid {
                title: "Remacs".to_owned(),
                font_families: fctx.font_families,
                font_family_alternatives: Vec::new(),
                fontset_fallbacks: HashMap::new(),
                fontset_revision: 0,
                default_style,
                internal_border_style,
                rows,
                images,
                fringe_bitmaps,
                fill_column_indicators,
                stipples: fctx.stipples,
                menus,
                tool_bar_items,
                tab_bar_items,
                tab_bar_rows: Vec::new(),
                help_echoes,
                pointer_regions,
                tooltip,
                tooltip_position,
                popup_menu_items,
                scroll_bars,
                bottom_dividers,
                right_dividers,
                vertical_lines,
                mode_lines,
                header_lines,
                tab_lines,
                window_text_areas,
                window_row_heights: Vec::new(),
                vscrolls,
                compositions: Vec::new(),
                attrs,
                char_attrs,
                mode_rows,
                cursor: cursor_pos,
                cursors: Vec::new(),
                cursor_index,
                bidi_disabled_ranges: Vec::new(),
                bidi_paragraph_ranges: Vec::new(),
                frame_resize_pixelwise,
                frame_font_cell_size,
                frame_font_size_request_id,
                frame_font_keep_size,
                pixelwise_segments: Vec::new(),
                stretch_glyphs: Vec::new(),
                text_offsets: Vec::new(),
                bidi_glyph_rows: Vec::new(),
                blink_cursor,
                blink_interval,
                blink_delay,
                blink_blinks,
                blink_elapsed_since_input: 0.0,
                default_bg,
                gamma_exponent: None,
                row_heights,
                default_line_height,
                default_row_height,
                hover_cursor,
                void_text_area_pointer,
                freeze_pointer_shape,
                pointer_visible: true,
                mouse_color: None,
                input,
            };
        }
    };
    let selected_frame = i
        .selected_frame
        .as_ref()
        .is_some_and(|selected| std::rc::Rc::ptr_eq(selected, &frame));
    let fb = frame.borrow();
    let graphical = crate::editor::frame_is_graphical(i, &frame);
    let cursor_color = frame_cursor_color(i, &mut fctx, &fb);
    let scroll_bar_style = if graphical {
        frame_scroll_bar_style(i, &mut fctx, &fb)
    } else {
        CellStyle::default()
    };
    let tty = fb.tty_layout.is_some();
    let frame_char_width = if tty {
        1
    } else if let Some((width, _)) = frame_font_cell_size {
        width.max(1)
    } else {
        i.q_soft("char-width")
            .map(|id| crate::lisp::eval::plist_get(&fb.params, id))
            .and_then(|value| match value {
                Value::Int(width) if width > 0 => usize::try_from(width).ok(),
                _ => None,
            })
            .unwrap_or(8)
    };
    let frame_char_height = crate::editor::frame_char_height(i, &frame).max(1);
    row_heights.fill(frame_char_height);
    default_line_height = frame_char_height;
    default_row_height = frame_char_height;
    let bottom_divider_width = if graphical {
        crate::editor::frame_parameter_positive_size(i, &frame, "bottom-divider-width", 0)
    } else {
        0
    };
    let right_divider_width = if graphical {
        crate::editor::frame_parameter_positive_size(i, &frame, "right-divider-width", 0)
    } else {
        0
    };
    let bottom_divider_styles = (bottom_divider_width > 0).then(|| {
        (
            fctx.builtin(i, "window-divider", 0).finish(),
            fctx.builtin(i, "window-divider-first-pixel", 0).finish(),
            fctx.builtin(i, "window-divider-last-pixel", 0).finish(),
        )
    });
    let right_divider_styles = (right_divider_width > 0).then(|| {
        (
            fctx.builtin(i, "window-divider", 0).finish(),
            fctx.builtin(i, "window-divider-first-pixel", 0).finish(),
            fctx.builtin(i, "window-divider-last-pixel", 0).finish(),
        )
    });
    let frame_line_spacing = i
        .q_soft("line-spacing")
        .map(|property| crate::lisp::eval::plist_get(&fb.params, property))
        .unwrap_or(Value::Nil);
    let default_fringe_left = if graphical {
        frame_fringe_pixels(i, &fb.params, "left-fringe")
    } else {
        0
    };
    let default_fringe_right = if graphical {
        frame_fringe_pixels(i, &fb.params, "right-fringe")
    } else {
        0
    };
    let mini_buf = fb
        .minibuffer
        .as_ref()
        .and_then(|w| i.buffers.get(w.borrow().buffer));
    let mini_text = mini_buf
        .as_ref()
        .map(|buffer| buffer.borrow().text.text())
        .unwrap_or_default();
    let (mini_message, mini_styled) = if mini_text.is_empty() {
        (i.echo_message.clone(), None)
    } else {
        (mini_text, mini_buf.as_ref())
    };
    let mini_tab_width = mini_buf
        .as_ref()
        .map(|buffer| buffer_tab_width(i, buffer.borrow().id))
        .unwrap_or(8);
    let mini_wrap_lines = if mini_styled.is_none() {
        echo_area_wraps(i)
    } else {
        mini_buf.as_ref().is_none_or(|buffer| {
            !active_buffer_setting(i, "truncate-lines", buffer.borrow().id).truthy()
        })
    };
    let mini_ctl_arrow = mini_buf
        .as_ref()
        .is_some_and(|buffer| buffer_setting(i, "ctl-arrow", buffer.borrow().id).truthy());
    let mini_characters: Vec<_> = mini_message.chars().collect();
    let tty_minibuffer = (tty && mini_styled.is_some())
        .then_some(fb.minibuffer.as_ref())
        .flatten()
        .filter(|window| {
            i.active_minibuffer().is_some_and(|active| std::rc::Rc::ptr_eq(active, window))
        });
    let mini_text_width = width.saturating_sub(usize::from(tty_minibuffer.is_some() && width > 1));
    let mini_rows = if let Some(window) = tty_minibuffer {
        terminal_minibuffer_display_rows(
            i, &frame, window, &mini_characters, mini_text_width,
            mini_tab_width, mini_wrap_lines, mini_ctl_arrow,
        )
    } else {
        minibuffer_display_rows(
            &mini_characters, width, mini_tab_width, mini_wrap_lines, mini_ctl_arrow, None,
        )
    };
    let chrome = frame_chrome_layout(i, &frame, height);
    let (tty_menu_rows, tty_tab_rows) = fb.tty_layout.as_ref()
        .map_or((0, 0), |layout| layout.visible_rows(height));
    let tool_bar_rows = chrome.tool_bar_rows;
    let tab_bar_rows = chrome.tab_bar_rows + tty_tab_rows;
    let tab_bar_at_bottom = chrome.tab_bar_at_bottom;
    let tool_bar_at_bottom = chrome.tool_bar_at_bottom;
    let top_chrome_rows = chrome.top_rows.saturating_add(tty_menu_rows + tty_tab_rows);
    let bottom_chrome_rows = chrome.bottom_rows;
    let chrome_rows = top_chrome_rows.saturating_add(bottom_chrome_rows);
    let current_minibuffer_height = fb
        .minibuffer
        .as_ref()
        .map(|window| window.borrow().height)
        .unwrap_or(1);
    let mini_height = if fb.minibuffer_only() {
        height.saturating_sub(chrome_rows)
    } else if fb.minibuffer.is_none() && crate::editor::frame_is_nextstep(i, &frame) {
        0
    } else {
        let rows = if tty && mini_message.is_empty() { 0 } else { mini_rows.len() };
        let desired = minibuffer_display_height(i, current_minibuffer_height, rows, height, chrome_rows, tty);
        if tty {
            limit_terminal_minibuffer_growth(i, &frame, current_minibuffer_height, desired)
        } else {
            desired
        }
    };
    let minibuffer_scroll_bar = fb.minibuffer.as_ref().and_then(|window| {
        if !graphical || i.minibuf_level == 0 || mini_wrap_lines {
            return None;
        }
        let buffer_id = window.borrow().buffer;
        if !minibuffer_horizontal_scroll_bar_explicit(i, window, buffer_id) {
            return None;
        }
        let (_, _, scroll_height, horizontal_side, _) =
            crate::editor::winxtra::window_scroll_bar_settings(i, window);
        if horizontal_side != Some(false) || width == 0 || mini_height == 0 {
            return None;
        }
        let bar_height = scroll_height
            .unwrap_or(0)
            .min(mini_height.saturating_mul(frame_char_height));
        if bar_height == 0 {
            return None;
        }
        let bar_rows = bar_height.div_ceil(frame_char_height);
        if bar_rows >= mini_height {
            return None;
        }
        let max_columns = mini_rows
            .iter()
            .map(|row| {
                let line: EmacsText = mini_characters[row.range.clone()].iter().copied().collect();
                display_columns(&line, mini_tab_width)
            })
            .max()
            .unwrap_or(0);
        let track_width = width.saturating_mul(frame_char_width);
        let hscroll = window.borrow().hscroll;
        let (thumb_start, thumb_size) = scroll_thumb(
            track_width,
            max_columns,
            width,
            hscroll,
            frame_char_width.saturating_mul(2),
        )?;
        Some((
            window.borrow().id,
            buffer_id,
            bar_height,
            bar_rows,
            thumb_start,
            thumb_size,
            max_columns.saturating_sub(width),
        ))
    });
    let minibuffer_scroll_bar_rows = minibuffer_scroll_bar
        .as_ref()
        .map_or(0, |(_, _, _, bar_rows, _, _, _)| *bar_rows);
    let minibuffer_text_height = mini_height.saturating_sub(minibuffer_scroll_bar_rows);
    let body_height = height
        .saturating_sub(mini_height)
        .saturating_sub(chrome_rows);
    let body_bottom = top_chrome_rows.saturating_add(body_height);
    let mut popup_pixel_position = i
        .gui_popup_menu
        .as_ref()
        .filter(|menu| {
            menu.position.frame_id == fb.id
                && matches!(menu.position.anchor,
                    super::PopupMenuAnchor::Frame | super::PopupMenuAnchor::TerminalMenuBar)
        })
        .map(|menu| (menu.position.x, menu.position.y));
    let (root_left, root_top, root_width, root_height) = fb
        .root
        .as_ref()
        .map(|root| {
            let root = root.borrow();
            (root.left, root.top, root.width, root.height)
        })
        .unwrap_or((0, 0, width, body_height));
    let deferred_terminal_resize = fb.tty_layout.as_ref().is_some_and(|layout| layout.resize_deferred);
    let scale_x = if !deferred_terminal_resize && root_width > 0 {
        width as f64 / root_width as f64
    } else {
        1.0
    };
    let scale_y = if !deferred_terminal_resize && root_height > 0 {
        body_height as f64 / root_height as f64
    } else {
        1.0
    };
    let scale_edge = |position: usize, origin: usize, scale: f64, limit: usize| {
        ((position.saturating_sub(origin) as f64 * scale).round() as usize).min(limit)
    };
    let mut screen_rows: Vec<Vec<ScreenCell>> = (0..height)
        .map(|_| (0..width).map(|_| ScreenCell::new(default_style)).collect())
        .collect();
    if tty_menu_rows > 0 && let Some(layout) = &fb.tty_layout {
        let row = &mut screen_rows[0];
        let style = fctx.builtin(i, "menu", 0).finish();
        row.fill(ScreenCell::new(style));
        for item in layout.menu.iter().filter(|item| item.column < width) {
            let (label, columns) = clip_text_to_cells(&item.label, width - item.column, 8);
            let characters = label.chars().count();
            place_text_row(
                row,
                item.column,
                &label,
                &vec![style; columns],
                &vec![style; characters],
                false,
            );
        }
    }
    let mut pixelwise_row_boundaries = Vec::<(usize, i128)>::new();
    let mut pixelwise_cell_segments = Vec::<(usize, usize, usize, i128, i128)>::new();
    let mut stretch_cells = Vec::new();
    let mut text_cell_offsets = Vec::new();
    let mut bidi_cell_positions = Vec::new();
    let native_layout = crate::editor::ns_frame::has_native_layout(&frame);
    if tab_bar_rows > 0 {
        let row_offset = if tty {
            tty_menu_rows
        } else if tool_bar_at_bottom {
            if tab_bar_at_bottom {
                height.saturating_sub(chrome_rows)
            } else {
                0
            }
        } else if tab_bar_at_bottom {
            tool_bar_rows
        } else {
            0
        };
        if native_layout {
            let row_height = chrome.tab_bar_pixels / tab_bar_rows;
            let extra = chrome.tab_bar_pixels % tab_bar_rows;
            for (row, height) in row_heights.iter_mut().skip(row_offset).take(tab_bar_rows).enumerate() {
                *height = row_height + usize::from(row < extra);
            }
        }
        if native_layout && i.gui_popup_menu.is_none()
            && let Some(bar) = i.native_menu_commands.prepared_tab_bar(fb.id)
        {
            (native_tab_rows, tab_bar_items) = tab_bar::render(
                i, &frame, &mut fctx, bar, row_offset, tab_bar_rows, &mut images,
            );
            let rendered_height = native_tab_rows.iter().map(|row| row.height)
                .fold(0, usize::saturating_add);
            if rendered_height == chrome.tab_bar_pixels {
                for row in &native_tab_rows {
                    if let Some(height) = row_heights.get_mut(row.layout.row) {
                        *height = row.height;
                    }
                }
            }
        } else {
            tab_bar_items = render_tab_bar(
                i,
                fb.id,
                &fb.params,
                fb.selected.borrow().buffer,
                width,
                tab_bar_rows,
                row_offset,
                tty,
                native_layout,
                default_style,
                &mut fctx,
                &mut screen_rows,
            );
        }
    }
    if tool_bar_rows > 0 {
        let row_offset = if tool_bar_at_bottom {
            height.saturating_sub(tool_bar_rows)
        } else if tab_bar_at_bottom {
            0
        } else {
            tab_bar_rows
        };
        tool_bar_items = render_tool_bar(
            i,
            &fb,
            width,
            tool_bar_rows,
            row_offset,
            frame_char_width,
            default_style,
            &mut fctx,
            &mut screen_rows,
            &mut row_heights,
            &mut help_echoes,
            &mut images,
        );
    }
    let mut selected_cursor: Option<(usize, usize, usize, usize)> = None;
    let pixelwise_cell_size = (frame_char_width as i128, frame_char_height as i128);
    let mut pixelwise_windows = fb.root.iter().cloned().collect::<Vec<_>>();
    while let Some(window) = pixelwise_windows.pop() {
        let (top, window_height, children) = {
            let window = window.borrow();
            (
                window.top,
                window.height,
                window.children.clone(),
            )
        };
        pixelwise_windows.extend(children);
        if window_height > 0 {
            let top_row = scale_edge(top, root_top, scale_y, body_height)
                .saturating_add(top_chrome_rows);
            let bottom = scale_edge(
                top.saturating_add(window_height),
                root_top,
                scale_y,
                body_height,
            )
            .saturating_add(top_chrome_rows)
            .min(height);
            if bottom > top_row {
                let (_, top_offset) =
                    crate::editor::winxtra::pixelwise_window_origin_offset(&window, pixelwise_cell_size);
                let height_adjustment = crate::editor::winxtra::pixelwise_window_extent_adjustment(
                    &window, false,
                );
                pixelwise_row_boundaries.push((bottom - 1, top_offset + height_adjustment));
            }
        }
    }

    let mut automatic_bidi_directions_by_buffer =
        HashMap::<usize, HashMap<usize, GridBidiDirection>>::new();
    let mut font_heights = HashMap::new();
    let mut rtl_font_metrics = HashMap::new();
    let mut arabic_clusters = HashMap::new();
    let mut hebrew_clusters = HashMap::new();
    let mut static_composition_fonts = NativeCompositionFonts::default();
    let mut font_baseline = None;
    for w in &fb.windows {
        let (
            window_id,
            minibuffer_window,
            buf_id,
            start,
            hscroll,
            vscroll,
            raw_left,
            raw_top,
            raw_width,
            raw_height,
            margins,
            fringes,
        ) = {
            let wb = w.borrow();
            (
                wb.id,
                wb.minibuffer,
                wb.buffer,
                wb.start(),
                wb.hscroll,
                wb.vscroll,
                wb.left,
                wb.top,
                wb.width,
                wb.height,
                wb.margins,
                wb.fringes,
            )
        };
        let raw_window_left = scale_edge(raw_left, root_left, scale_x, width);
        let raw_window_top = scale_edge(raw_top, root_top, scale_y, body_height)
            .saturating_add(top_chrome_rows);
        if deferred_terminal_resize && (raw_window_left >= width || raw_window_top >= body_bottom) {
            continue;
        }
        let raw_window_right = scale_edge(
            raw_left.saturating_add(raw_width),
            root_left,
            scale_x,
            width,
        );
        let raw_window_bottom = scale_edge(
            raw_top.saturating_add(raw_height),
            root_top,
            scale_y,
            body_height,
        )
        .saturating_add(top_chrome_rows);
        let raw_window_width = raw_window_right.saturating_sub(raw_window_left);
        let raw_window_height = raw_window_bottom
            .saturating_sub(raw_window_top)
            .max(2)
            .min(body_bottom.saturating_sub(raw_window_top));
        let (window_right_divider, window_bottom_divider) =
            crate::editor::winxtra::window_divider_widths(i, &frame, w);
        let native_window_edges = native_layout
            .then(|| crate::editor::winxtra::window_pixel_edges_in_frame(i, &frame, w));
        let native_text_edges = native_layout.then(|| crate::editor::native_window_text_edges(i, &frame, w));
        let (x_offset, y_offset) =
            crate::editor::winxtra::pixelwise_window_origin_offset(w, pixelwise_cell_size);
        let width_adjustment = crate::editor::winxtra::pixelwise_window_extent_adjustment(w, true);
        if raw_window_width > 0
            && raw_window_bottom > 0
            && window_bottom_divider > 0
            && let Some((style, first_pixel_style, last_pixel_style)) = bottom_divider_styles
        {
            let height_adjustment =
                crate::editor::winxtra::pixelwise_window_extent_adjustment(w, false);
            bottom_dividers.push(GridBottomDivider {
                window_id,
                buffer_id: buf_id,
                native_window_edges,
                row_boundary: raw_window_bottom,
                top: raw_window_top,
                left: raw_window_left,
                width: raw_window_width,
                x_offset,
                width_adjustment,
                bottom_offset: y_offset + height_adjustment,
                top_offset: y_offset,
                thickness: window_bottom_divider,
                style,
                first_pixel_style,
                last_pixel_style,
            });
        }
        if raw_window_width > 0
            && raw_window_height > 0
            && window_right_divider > 0
            && let Some((style, first_pixel_style, last_pixel_style)) = right_divider_styles
        {
            let height_adjustment =
                crate::editor::winxtra::pixelwise_window_extent_adjustment(w, false);
            right_dividers.push(GridRightDivider {
                window_id,
                buffer_id: buf_id,
                native_window_edges: native_window_edges.map(|(left, top, right, bottom)| {
                    (left, top, right, bottom - window_bottom_divider as i128)
                }),
                column_boundary: raw_window_right,
                left: raw_window_left,
                top: raw_window_top,
                bottom: raw_window_bottom,
                x_offset,
                right_offset: x_offset + width_adjustment,
                y_offset,
                bottom_offset: y_offset + height_adjustment - window_bottom_divider as i128,
                thickness: window_right_divider,
                style,
                first_pixel_style,
                last_pixel_style,
            });
        }
        let (
            scroll_width,
            vertical_scroll_side,
            scroll_height,
            horizontal_scroll_side,
            _,
        ) = crate::editor::winxtra::window_scroll_bar_settings(i, w);
        let vertical_scroll_cells = if vertical_scroll_side.is_some() {
            let pixels = scroll_width.unwrap_or(0);
            let cells = if native_layout {
                pixels / frame_char_width
            } else {
                pixels.div_ceil(frame_char_width)
            };
            cells.min(raw_window_width)
        } else {
            0
        };
        let horizontal_scroll_rows = if horizontal_scroll_side.is_some() {
            scroll_height
                .unwrap_or(0)
                .div_ceil(frame_char_height)
                .min(raw_window_height)
        } else {
            0
        };
        let left_scroll_cells = if vertical_scroll_side == Some(true) {
            vertical_scroll_cells
        } else {
            0
        };
        let top_scroll_rows = if horizontal_scroll_side == Some(true) {
            horizontal_scroll_rows
        } else {
            0
        };
        let window_left = raw_window_left.saturating_add(left_scroll_cells);
        let window_top = raw_window_top.saturating_add(top_scroll_rows);
        let terminal_border = !graphical && raw_window_width > 0
            && raw_left.saturating_add(raw_width) < root_left.saturating_add(root_width);
        let window_width = raw_window_width.saturating_sub(vertical_scroll_cells)
            .saturating_sub(usize::from(terminal_border));
        let window_height = raw_window_height.saturating_sub(horizontal_scroll_rows);
        if terminal_border {
            let marker = terminal_marker(i, w, buf_id, TerminalMarkerKind::VerticalBorder);
            let character = if marker.columns() == 1 { marker.character } else { '|' };
            let glyph = character.to_string();
            let style = match marker.face {
                Some(face) => fctx.face_value(i, &Value::Sym(face), 0),
                None => fctx.builtin(i, "vertical-border", 0),
            }.overlay_on(default_style);
            let column = raw_window_right - 1;
            for row in raw_window_top..raw_window_bottom.min(height) {
                place_fringe_glyph(&mut screen_rows, row, column, 1, &glyph, style);
            }
        }
        let pixelwise_x_offset = x_offset;
        let pixelwise_width_adjustment = width_adjustment;
        if pixelwise_x_offset != 0 || pixelwise_width_adjustment != 0 {
            let left = window_left.min(width);
            let right = window_left.saturating_add(window_width).min(width);
            for row in window_top..window_top.saturating_add(window_height).min(height) {
                pixelwise_cell_segments.push((
                    row,
                    left,
                    right,
                    pixelwise_x_offset,
                    pixelwise_width_adjustment,
                ));
            }
        }
        let (fringe_left_pixels, fringe_right_pixels) = if graphical {
            fringes
                .map(|(left, right, _, _)| {
                    (
                        left.unwrap_or(default_fringe_left),
                        right.unwrap_or(default_fringe_right),
                    )
                })
                .unwrap_or((default_fringe_left, default_fringe_right))
        } else {
            (0, 0)
        };
        let fringe_cells = |pixels: usize| {
            if native_layout {
                (pixels / frame_char_width).max(usize::from(pixels > 0))
            } else {
                fringe_pixels_to_cells(pixels, frame_char_width)
            }
        };
        let fringe_left_cells = fringe_cells(fringe_left_pixels)
            .min(window_width.saturating_sub(1));
        let fringe_right_cells = fringe_cells(fringe_right_pixels)
            .min(window_width.saturating_sub(fringe_left_cells.saturating_add(1)));
        let right_fringe_left = window_left
            .saturating_add(window_width.saturating_sub(fringe_right_cells));
        let width_after_fringes =
            window_width.saturating_sub(fringe_left_cells.saturating_add(fringe_right_cells));
        let margin_left = margins.0.min(width_after_fringes.saturating_sub(1));
        let margin_right = margins
            .1
            .min(width_after_fringes.saturating_sub(margin_left.saturating_add(1)));
        let content_left_with_margin = window_left
            .saturating_add(fringe_left_cells)
            .saturating_add(margin_left);
        let available_text_columns =
            width_after_fringes.saturating_sub(margin_left.saturating_add(margin_right));
        if window_width == 0 || window_height == 0 {
            continue;
        }
        let selected_window = std::rc::Rc::ptr_eq(w, &fb.selected);
        let use_buffer_point = selected_frame && selected_window;
        // Untagged legacy input refers to this frame's selected window.
        let mouse_position = mouse_position.filter(|position| {
            position.buffer_id == buf_id
                && position.window_id.map_or(selected_window, |id| id == window_id)
        });
        let cursor_style = cursor_type_for_window(i, w, buf_id, selected_frame && selected_window);
        let bidi_display_reordering =
            buffer_setting(i, "bidi-display-reordering", buf_id).truthy();
        let inhibit_bidi_mirroring = buffer_setting(i, "inhibit-bidi-mirroring", buf_id).truthy();
        let bidi_paragraph_direction = match buffer_setting(i, "bidi-paragraph-direction", buf_id)
        {
            Value::Sym(symbol) if i.symbol_name(symbol) == "left-to-right" => {
                Some(GridBidiDirection::LeftToRight)
            }
            Value::Sym(symbol) if i.symbol_name(symbol) == "right-to-left" => {
                Some(GridBidiDirection::RightToLeft)
            }
            _ => None,
        };
        let automatic_bidi_paragraph_direction = bidi_display_reordering
            && bidi_paragraph_direction.is_none()
            && buffer_setting(i, "enable-multibyte-characters", buf_id).truthy();
        let stretch_cursor = buffer_setting(i, "x-stretch-cursor", buf_id).truthy();
        let shape_arabic = native_layout && automatic_arabic_shaping(i, buf_id);
        let shape_hebrew = native_layout && buffer_setting(i, "auto-composition-mode", buf_id).truthy();
        let automatic_compositions = if native_layout {
            automatic_composition::cached(i, window_id, buf_id)
        } else {
            None
        };
        let tab_width = buffer_tab_width(i, buf_id);
        let ctl_arrow = buffer_setting(i, "ctl-arrow", buf_id).truthy();
        let nobreak_char_display = buffer_setting(i, "nobreak-char-display", buf_id);
        let partial_width_truncation = truncate_for_partial_width(i, buf_id, raw_width, root_width);
        let wrap_lines = !active_buffer_setting(i, "truncate-lines", buf_id).truthy()
            && !partial_width_truncation
            && hscroll == 0;
        let body_pixel_width = native_text_edges.map(|(left, right)| (right - left) as usize);
        let content_width_with_margins = body_pixel_width.map_or(available_text_columns, |pixels| {
            let columns = if wrap_lines {
                pixels / frame_char_width
            } else {
                pixels.div_ceil(frame_char_width)
            };
            columns.min(available_text_columns)
        });
        let mode_line_format = super::mode_line::format(i, &w.borrow(), "mode-line-format");
        let mode_line_enabled = super::mode_line::window_line_format(i, &w.borrow(), "mode-line-format").truthy();
        let tab_line_format = super::mode_line::format(i, &w.borrow(), "tab-line-format");
        let tab_line_enabled = super::mode_line::window_line_format(i, &w.borrow(), "tab-line-format").truthy();
        let header_line_format = super::mode_line::format(i, &w.borrow(), "header-line-format");
        let header_line_enabled = super::mode_line::window_line_format(i, &w.borrow(), "header-line-format").truthy();
        let line_number_mode = buffer_setting(i, "display-line-numbers", buf_id);
        let numbering = line_number_display_settings(i, buf_id, content_width_with_margins);
        let line_number_offset = numbering.offset;
        let line_numbers_widen =
            buffer_setting(i, "display-line-numbers-widen", buf_id).truthy()
                || line_number_offset != 0;
        let gutter_width = numbering.gutter;
        let gutter_left = content_left_with_margin;
        let content_left = gutter_left.saturating_add(gutter_width);
        let content_width = content_width_with_margins.saturating_sub(gutter_width);
        let special_glyphs = frame_shows_special_glyphs(i, &fb.params, graphical);
        let terminal_marker = (!graphical && special_glyphs).then(|| {
            let kind = if wrap_lines { TerminalMarkerKind::Continuation } else { TerminalMarkerKind::Truncation };
            terminal_marker(i, w, buf_id, kind)
        });
        let continuation_columns = if special_glyphs && wrap_lines
            && (!graphical || native_layout && fringe_right_pixels == 0)
        {
            terminal_marker.as_ref().map_or(1, TerminalMarker::columns).min(content_width.saturating_sub(1))
        } else {
            0
        };
        let truncation_columns = if !wrap_lines {
            terminal_marker.as_ref().map_or(0, TerminalMarker::columns).min(content_width.saturating_sub(1))
        } else {
            0
        };
        let wrap_width = content_width - continuation_columns;
        let text_pixel_width = body_pixel_width.map_or_else(
            || content_width.saturating_mul(frame_char_width),
            |pixels| pixels.saturating_sub(gutter_width.saturating_mul(frame_char_width)),
        );
        let line_numbers_visual =
            matches!(&line_number_mode, Value::Sym(symbol) if i.symbol_name(*symbol) == "visual");
        let line_numbers_relative = matches!(
            &line_number_mode,
            Value::Sym(symbol) if i.symbol_name(*symbol) == "relative"
        );
        let line_numbers_current_absolute =
            buffer_setting(i, "display-line-numbers-current-absolute", buf_id).truthy();
        let point_position = i.buffers.get(buf_id).map_or(start, |buffer| {
            let buffer = buffer.borrow();
            let point = if use_buffer_point {
                buffer.point()
            } else {
                w.borrow().point()
            };
            point.clamp(buffer.begv, buffer.zv)
        });
        let visual_number_limit = 100_000usize;
        let visual_point_absolute = if line_numbers_visual {
            i.buffers.get(buf_id).map_or(1, |buffer| {
                let buffer = buffer.borrow();
                let visual_begv = if line_numbers_widen { 0 } else { buffer.begv };
                let visual_zv = if line_numbers_widen {
                    buffer.text_len()
                } else {
                    buffer.zv
                };
                display_row_distance_from_start(
                    i,
                    w,
                    &buffer.text,
                    visual_begv,
                    visual_zv,
                    visual_begv,
                    point_position,
                    wrap_lines,
                    content_width,
                    tab_width,
                    ctl_arrow,
                    visual_number_limit,
                )
                .max(0) as i128
                    + 1
                    + line_number_offset
            })
        } else {
            0
        };
        let fringe_style = fctx.builtin(i, "fringe", 0).finish();
        let indicate_boundaries = buffer_setting(i, "indicate-buffer-boundaries", buf_id);
        let top_boundary_position =
            indicate_buffer_boundary_position(i, &indicate_boundaries, "top");
        let bottom_boundary_position =
            indicate_buffer_boundary_position(i, &indicate_boundaries, "bottom");
        let up_boundary_position =
            indicate_buffer_boundary_position(i, &indicate_boundaries, "up");
        let down_boundary_position =
            indicate_buffer_boundary_position(i, &indicate_boundaries, "down");
        let indicate_empty_lines = buffer_setting(i, "indicate-empty-lines", buf_id).truthy();
        let overlay_arrows = overlay_arrow_positions(i, buf_id);
        let (buffer_begv, buffer_zv, first_buffer_line, last_buffer_line) = i
            .buffers
            .get(buf_id)
            .map(|buffer| {
                let bb = buffer.borrow();
                (
                    bb.begv,
                    bb.zv,
                    bb.text.line_of_pos(bb.begv),
                    bb.text.line_of_pos(bb.zv),
                )
            })
            .unwrap_or((usize::MAX, usize::MAX, usize::MAX, usize::MAX));
        let requested_top_rows = usize::from(tab_line_enabled) + usize::from(header_line_enabled);
        let top_rows = requested_top_rows.min(window_height.saturating_sub(usize::from(mode_line_enabled)));
        let text_rows = window_height
            .saturating_sub(top_rows + usize::from(mode_line_enabled));
        let content_top = window_top + top_rows;
        let content_bottom = content_top.saturating_add(text_rows);
        if let Some((left, _)) = native_text_edges {
            let grid_left = (gutter_left.saturating_mul(frame_char_width)) as i128 + pixelwise_x_offset;
            let offset = left - grid_left;
            if offset != 0 {
                let right = content_left.saturating_add(content_width).min(width);
                for row in content_top..content_bottom.min(height) {
                    text_cell_offsets.push((row, gutter_left, right, offset));
                }
            }
        }
        let native_text_pixels = native_window_edges.map(|(left, top, right, bottom)| {
            let scroll_width = scroll_width.unwrap_or(0) as i128;
            let scroll_height = scroll_height.unwrap_or(0) as i128;
            let body_left = left + if vertical_scroll_side == Some(true) { scroll_width } else { 0 };
            let body_right = right - window_right_divider as i128
                - if vertical_scroll_side == Some(false) { scroll_width } else { 0 };
            let body_top = top + top_rows as i128 * frame_char_height as i128
                + if horizontal_scroll_side == Some(true) { scroll_height } else { 0 };
            let body_bottom = bottom
                - window_bottom_divider as i128
                - i128::from(mode_line_enabled) * frame_char_height as i128
                - if horizontal_scroll_side == Some(false) { scroll_height } else { 0 };
            let left_margin = margins.0 as i128 * frame_char_width as i128;
            let right_margin = margins.1 as i128 * frame_char_width as i128;
            GridWindowTextPixels::new(
                left,
                (body_left, body_top, body_right, body_bottom),
                (fringe_left_pixels as i128, fringe_right_pixels as i128),
                (left_margin, right_margin),
                fringes.is_some_and(|(_, _, outside, _)| outside),
            )
        });
        if window_right_divider == 0 && !minibuffer_window
            && let Some((left, top, right, bottom)) = native_window_edges
        {
            let right_neighbor = crate::editor::winxtra::has_window_neighbor(w, true);
            let column = frame_char_width as i128;
            let line = frame_char_height as i128;
            let bottom = bottom - window_bottom_divider as i128;
            let after_header = top + top_rows as i128 * line;
            let before_mode = bottom - i128::from(mode_line_enabled) * line;
            let mut add_line = |x0: i128, y0: i128, x1: i128, y1: i128| {
                if x0 < x1 && y0 < y1 {
                    vertical_lines.push(GridVerticalLine {
                        window_id,
                        buffer_id: buf_id,
                        bounds: (x0, y0, x1, y1),
                        window_origin: (left, top),
                    });
                }
            };
            if vertical_scroll_side.is_none() && right_neighbor {
                let scroll = scroll_height.unwrap_or(0) as i128;
                let mut body_top = after_header;
                let mut body_bottom = before_mode;
                match horizontal_scroll_side {
                    Some(true) => body_top += scroll,
                    Some(false) => body_bottom -= scroll,
                    None => {}
                }
                add_line((right - column).max(left), body_top, right, body_bottom);
            }
            let decorated_edge = match vertical_scroll_side {
                Some(true) if left > 0 => Some((left, (left + column).min(right))),
                Some(true) => None,
                _ if right_neighbor => Some(((right - column + 1).max(left), right)),
                _ => None,
            };
            if let Some((x0, x1)) = decorated_edge {
                add_line(x0, top, x1, after_header);
                add_line(x0, before_mode, x1, bottom);
            }
        }
        let mut current_window_row_heights = vec![frame_char_height; text_rows];
        let mut current_window_row_text_offsets = vec![0; text_rows];
        let mut tty_display_rows = Vec::new();
        let mut capture = row_capture.as_mut().filter(|capture| capture.window_id == window_id);
        let window_bidi_positions = capture.as_ref().is_some_and(|capture| capture.glyph_positions.is_some())
            && window_has_bidi_positions(i, w);
        let mut current_window_row_widths = if capture.as_ref().is_some_and(|capture| capture.widths.is_some()) {
            let empty_width = if (margins.0 != 0 || margins.1 != 0) && body_pixel_width.is_some() {
                body_pixel_width.unwrap_or(0).saturating_add(frame_char_width)
            } else {
                gutter_width.saturating_add(1).saturating_mul(frame_char_width)
            };
            vec![(empty_width, frame_char_width); text_rows]
        } else {
            Vec::new()
        };
        let mut rtl_tail = None;
        if !minibuffer_window && text_rows > 0 && width_after_fringes > 0 {
            window_text_areas.push(GridWindowTextArea {
                window_id,
                left: window_left.saturating_add(fringe_left_cells),
                top: content_top,
                width: width_after_fringes,
                rows: text_rows,
                left_fringe: fringe_left_cells,
                right_fringe: fringe_right_cells,
                text_left: content_left,
                text_width: content_width,
                left_margin: margin_left,
                right_margin: margin_right,
                native_pixels: native_text_pixels,
            });
        }
        if let Some(menu) = &i.gui_popup_menu
            && menu.position.frame_id == fb.id
        {
            let position = &menu.position;
            let origin = match position.anchor {
                super::PopupMenuAnchor::Window(id) if id == window_id => {
                    Some((raw_window_left, raw_window_top))
                }
                super::PopupMenuAnchor::TextArea(id) if id == window_id => {
                    Some((content_left_with_margin, content_top))
                }
                _ => None,
            };
            if let Some((left, top)) = origin {
                let (x_offset, y_offset) = crate::editor::winxtra::pixelwise_window_origin_offset(w, pixelwise_cell_size);
                popup_pixel_position = Some((
                    (left.saturating_mul(frame_char_width) as i128)
                        .saturating_add(x_offset)
                        .saturating_add(position.x),
                    (top.saturating_mul(frame_char_height) as i128)
                        .saturating_add(y_offset)
                        .saturating_add(position.y),
                ));
            }
        }
        if graphical && vscroll > 0 && text_rows > 0 && window_width > 0 {
            vscrolls.push(crate::frontend::GridVScroll {
                window_id,
                left: window_left,
                top: content_top,
                width: window_width,
                rows: text_rows,
                pixels: vscroll,
            });
        }
        // Keep point in the visible rows using GNU's automatic scroll
        // settings. `start' and `hscroll' are redisplay state, so updating
        // them here is correct.
        let mut point_line_hscroll = None;
        let mut hide_offscreen_cursor = false;
        let (start, hscroll) = match i.buffers.get(buf_id) {
            Some(buffer) if measuring_window_end => {
                let buffer = buffer.borrow();
                (start.clamp(buffer.begv, buffer.zv), hscroll)
            }
            Some(b) if text_rows > 0 && !deferred_terminal_resize => {
                let (suspend_hs, suspend_vs, old_pt, min_hs, start_pending) = {
                    let wb = w.borrow();
                    (
                        wb.suspend_hscroll,
                        wb.suspend_vscroll,
                        wb.old_point_position(),
                        wb.min_hscroll,
                        wb.start_request.is_some(),
                    )
                };
                let bb = b.borrow();
                let previous_start = start;
                let start = start.clamp(bb.begv, bb.zv);
                let pt = (if use_buffer_point {
                    bb.point()
                } else {
                    w.borrow().point()
                })
                .clamp(bb.begv, bb.zv);
                // GNU xdisp.c: point movement since the last redisplay
                // lifts an hscroll suspension; then record it as the
                // new old_point.
                let mut wb_mut = w.borrow_mut();
                if wb_mut.suspend_hscroll && pt != old_pt {
                    wb_mut.suspend_hscroll = false;
                }
                if wb_mut.suspend_vscroll && pt != old_pt {
                    wb_mut.suspend_vscroll = false;
                }
                wb_mut.record_old_point(pt);
                drop(wb_mut);
                let suspend_hs = suspend_hs && pt == old_pt;
                let suspend_vs = start_pending || (suspend_vs && pt == old_pt);
                let pt_line = bb.text.line_of_pos(pt);
                let margin = effective_scroll_margin(i, buf_id, text_rows);
                let scroll_conservatively = if minibuffer_window
                    && buffer_setting(i, "scroll-minibuffer-conservatively", buf_id).truthy()
                {
                    101
                } else {
                    buffer_setting(i, "scroll-conservatively", buf_id)
                        .int()
                        .unwrap_or(0)
                        .max(0) as usize
                };
                let scroll_step = buffer_setting(i, "scroll-step", buf_id)
                    .int()
                    .unwrap_or(0)
                    .max(0) as usize;
                let row_limit = text_rows
                    .saturating_add(margin)
                    .saturating_add(scroll_conservatively.min(100))
                    .saturating_add(scroll_step.min(10_000))
                    .saturating_add(2)
                    .max(1);
                let point_row = display_row_distance_from_start(
                    i,
                    w,
                    &bb.text,
                    bb.begv,
                    bb.zv,
                    start,
                    pt,
                    wrap_lines,
                    content_width,
                    tab_width,
                    ctl_arrow,
                    row_limit,
                );
                let bottom_margin_row = text_rows.saturating_sub(1).saturating_sub(margin);
                let scroll_direction = if point_row < 0
                    || (margin > 0 && point_row < margin as isize)
                {
                    Some(false)
                } else if point_row >= text_rows as isize
                    || (margin > 0 && point_row > bottom_margin_row as isize)
                {
                    Some(true)
                } else {
                    None
                };
                let mut new_start = if suspend_vs {
                    start
                } else {
                    let target_row = scroll_direction.map(|scrolling_down| {
                        let aggressive_name = if scrolling_down {
                            "scroll-up-aggressively"
                        } else {
                            "scroll-down-aggressively"
                        };
                        let aggressive = match buffer_setting(i, aggressive_name, buf_id) {
                            Value::Int(value) => Some(value as f64),
                            Value::Float(value) => Some(*value),
                            _ => None,
                        }
                        .filter(|value| value.is_finite());
                        automatic_scroll_target_row(
                            point_row,
                            scrolling_down,
                            text_rows,
                            margin,
                            scroll_conservatively,
                            scroll_step,
                            aggressive,
                        )
                    });
                    target_row.map_or(start, |rows_before| {
                        display_row_start_before_point(
                            i,
                            buf_id,
                            w,
                            &bb.text,
                            bb.begv,
                            bb.zv,
                            pt,
                            rows_before,
                            wrap_lines,
                            content_width,
                            tab_width,
                            ctl_arrow,
                        )
                    })
                };
                if native_layout && wrap_lines && !start_pending && new_start > bb.begv {
                    new_start = normalize_visual_window_start(i, w, &bb, new_start, Some(content_width));
                }
                if wrap_lines && content_width > 0 && !suspend_vs {
                    let new_start_line = bb.text.line_of_pos(new_start);
                    let new_start_line_pos = bb.text.line_start(new_start_line).max(bb.begv);
                    let mut start_offset = new_start.saturating_sub(new_start_line_pos);
                    let point_line_pos = bb.text.line_start(pt_line).max(bb.begv);
                    let point_index = pt.saturating_sub(point_line_pos);
                    if new_start_line == pt_line && point_index < start_offset {
                        // Point may move to an earlier visual row within the
                        // same physical line. The physical-line scroll pass
                        // above cannot move `start' back in that case, so
                        // anchor it to the visual row containing point.
                        let line_end = bb.text.line_end(point_line_pos).min(bb.zv);
                        let line = bb.text.substring(point_line_pos, line_end);
                        let line_len = line.chars().count();
                        if let Some(range) = wrap_ranges(&line, content_width, tab_width, ctl_arrow)
                            .into_iter()
                            .find(|range| {
                                point_index >= range.start
                                    && (point_index < range.end
                                        || (point_index == range.end && range.end == line_len))
                            })
                        {
                            new_start = point_line_pos.saturating_add(range.start);
                            start_offset = new_start.saturating_sub(new_start_line_pos);
                        }
                    }
                    let mut recent_starts = VecDeque::new();
                    let mut visual_row = 0usize;
                    let mut point_visual_row = None;
                    'lines: for line_number in new_start_line..=pt_line {
                        let line_pos = bb.text.line_start(line_number).max(bb.begv);
                        if line_pos > bb.zv {
                            break;
                        }
                        let line_end = bb.text.line_end(line_pos).min(bb.zv);
                        if hidden_text_end(i, w, buf_id, line_pos.max(new_start))
                            .is_some_and(|end| end > line_end)
                        {
                            continue;
                        }
                        let line = bb.text.substring(line_pos, line_end);
                        let line_len = line.chars().count();
                        for range in wrap_ranges(&line, content_width, tab_width, ctl_arrow) {
                            if line_number == new_start_line
                                && range.end <= start_offset
                                && range.end < line_len
                            {
                                continue;
                            }
                            recent_starts.push_back(line_pos + range.start);
                            if recent_starts.len() > text_rows {
                                recent_starts.pop_front();
                            }
                            if line_number == pt_line
                                && point_index >= range.start
                                && (point_index < range.end
                                    || (point_index == range.end && range.end == line_len))
                            {
                                point_visual_row = Some(visual_row);
                                break 'lines;
                            }
                            visual_row = visual_row.saturating_add(1);
                        }
                    }
                    if point_visual_row.is_some_and(|row| row >= text_rows)
                        && let Some(row_start) = recent_starts.front()
                    {
                        new_start = *row_start;
                    }
                }
                // Auto-hscroll only when `auto-hscroll-mode' allows it
                // for this window's buffer and not suspended by an
                // explicit `scroll-left'/`-right'/`set-window-hscroll'.
                // GNU's min_hscroll floors the automatic value.
                let ahs_id = i.q_soft("auto-hscroll-mode").unwrap_or(u32::MAX);
                let auto_hscroll_mode = i
                    .buffer_local_toplevel_value(ahs_id, buf_id)
                    .or_else(|| i.default_toplevel_value(ahs_id))
                    .unwrap_or_else(Value::t);
                let ahs_on = auto_hscroll_mode.truthy();
                let current_line_only = matches!(
                    &auto_hscroll_mode,
                    Value::Sym(mode) if i.symbol_name(*mode) == "current-line"
                );
                hide_offscreen_cursor = graphical && !wrap_lines && !ahs_on;
                let new_hscroll = if wrap_lines {
                    0
                } else if current_line_only {
                    // Keep the current line's automatic offset in the
                    // window state; other lines render at min_hscroll.
                    let old_point_line = bb.text.line_of_pos(old_pt.clamp(bb.begv, bb.zv));
                    let base_hscroll = if old_point_line == pt_line {
                        hscroll.max(min_hs)
                    } else {
                        min_hs
                    };
                    let line_hscroll = if content_width > 0 && ahs_on && !suspend_hs {
                        let line_start = bb.text.line_start(pt_line).max(bb.begv);
                        let line_end = bb.text.line_end(line_start).min(bb.zv);
                        let col = display_columns(&bb.text.substring(line_start, pt), tab_width);
                        let line_columns =
                            display_columns(&bb.text.substring(line_start, line_end), tab_width);
                        let margin = buffer_setting(i, "hscroll-margin", buf_id)
                            .int()
                            .unwrap_or(0)
                            .clamp(0, 1_000_000) as usize;
                        automatic_hscroll_position(
                            col,
                            line_columns,
                            pt == line_end && line_end < bb.zv && bb.text.char_at(line_end) == '\n',
                            base_hscroll,
                            content_width,
                            margin,
                            hscroll_step_setting(i, buf_id),
                            min_hs,
                        )
                        .unwrap_or(base_hscroll)
                    } else {
                        base_hscroll
                    };
                    point_line_hscroll = Some((pt_line, line_hscroll, min_hs));
                    line_hscroll
                } else if content_width > 0 && ahs_on && !suspend_hs {
                    let line_start = bb.text.line_start(pt_line).max(bb.begv);
                    let line_end = bb.text.line_end(line_start).min(bb.zv);
                    let col = display_columns(&bb.text.substring(line_start, pt), tab_width);
                    let line_columns =
                        display_columns(&bb.text.substring(line_start, line_end), tab_width);
                    let margin = buffer_setting(i, "hscroll-margin", buf_id)
                        .int()
                        .unwrap_or(0)
                        .clamp(0, 1_000_000) as usize;
                    automatic_hscroll_position(
                        col,
                        line_columns,
                        pt == line_end && line_end < bb.zv && bb.text.char_at(line_end) == '\n',
                        hscroll,
                        content_width,
                        margin,
                        hscroll_step_setting(i, buf_id),
                        min_hs,
                    )
                    .unwrap_or(hscroll)
                } else {
                    hscroll
                };
                {
                    let mut wb = w.borrow_mut();
                    if new_start != previous_start {
                        wb.set_start(new_start);
                    }
                    if new_hscroll != hscroll {
                        wb.hscroll = new_hscroll;
                    }
                }
                (new_start, new_hscroll)
            }
            _ => (start, hscroll),
        };
        if graphical {
            let minibuffer_horizontal_scroll_bar_enabled = !minibuffer_window
                || minibuffer_horizontal_scroll_bar_explicit(i, w, buf_id);
            let (first_line, last_line) = i
                .buffers
                .get(buf_id)
                .map(|buffer| {
                    let bb = buffer.borrow();
                    (bb.text.line_of_pos(bb.begv), bb.text.line_of_pos(bb.zv))
                })
                .unwrap_or((0, 0));
            let total_lines = last_line.saturating_sub(first_line).saturating_add(1);
            if let (Some(side), Some(bar_width)) =
                (vertical_scroll_side, scroll_width)
                && !minibuffer_window
                && bar_width > 0
                && text_rows > 0
            {
                let (total_display_rows, top_display_row) = i
                    .buffers
                    .get(buf_id)
                    .map(|buffer| {
                        let buffer = buffer.borrow();
                        vertical_scrollbar_metrics(
                            i,
                            buf_id,
                            w,
                            &buffer.text,
                            buffer.begv,
                            buffer.zv,
                            start,
                            content_width,
                        )
                    })
                    .unwrap_or((total_lines, 0));
                let track_height = text_rows.saturating_mul(frame_char_height);
                if let Some((thumb_start, thumb_size)) = scroll_thumb(
                    track_height,
                    total_display_rows,
                    text_rows,
                    top_display_row,
                    frame_char_height.saturating_mul(2),
                ) {
                    let bar_left = if side {
                        raw_window_left.saturating_mul(frame_char_width)
                    } else {
                        raw_window_right
                            .saturating_mul(frame_char_width)
                            .saturating_sub(bar_width)
                    };
                    let index = scroll_bars.len();
                    scroll_bars.push(GridScrollBar {
                        window_id,
                        buffer_id: buf_id,
                        orientation: GridScrollBarOrientation::Vertical,
                        text_width: content_width,
                        style: scroll_bar_style,
                        left: bar_left,
                        top: content_top.saturating_mul(frame_char_height),
                        width: bar_width,
                        height: track_height,
                        thumb_start,
                        thumb_size,
                        max_offset: total_display_rows.saturating_sub(text_rows),
                    });
                    pending_scrollbar_geometry.push(PendingScrollBarGeometry::Vertical {
                        index,
                        window_id,
                        top_row: content_top,
                        bottom_row: content_bottom,
                        total: total_display_rows,
                        visible: text_rows,
                        offset: top_display_row,
                        minimum_thumb_size: frame_char_height.saturating_mul(2),
                    });
                }
            }
            if let (Some(side), Some(bar_height)) = (horizontal_scroll_side, scroll_height)
                && minibuffer_horizontal_scroll_bar_enabled
                && bar_height > 0
                && content_width > 0
                && text_rows > 0
                && !wrap_lines
            {
                let max_columns = i.buffers.get(buf_id).map_or(0, |buffer| {
                    let bb = buffer.borrow();
                    let first = bb.text.line_of_pos(bb.begv);
                    let last = bb.text.line_of_pos(bb.zv);
                    (first..=last)
                        .map(|line| {
                            let line_start = bb.text.line_start(line).max(bb.begv);
                            let line_end = bb.text.line_end(line_start).min(bb.zv);
                            display_columns(&bb.text.substring(line_start, line_end), tab_width)
                        })
                        .max()
                        .unwrap_or(0)
                });
                let track_width = content_width.saturating_mul(frame_char_width);
                if let Some((thumb_start, thumb_size)) = scroll_thumb(
                    track_width,
                    max_columns,
                    content_width,
                    hscroll,
                    frame_char_width.saturating_mul(2),
                ) {
                    let top = if side {
                        raw_window_top.saturating_mul(frame_char_height)
                    } else {
                        raw_window_bottom
                            .saturating_mul(frame_char_height)
                            .saturating_sub(bar_height)
                    };
                    let index = scroll_bars.len();
                    scroll_bars.push(GridScrollBar {
                        window_id,
                        buffer_id: buf_id,
                        orientation: GridScrollBarOrientation::Horizontal,
                        text_width: content_width,
                        style: scroll_bar_style,
                        left: content_left.saturating_mul(frame_char_width),
                        top,
                        width: track_width,
                        height: bar_height,
                        thumb_start,
                        thumb_size,
                        max_offset: max_columns.saturating_sub(content_width),
                    });
                    pending_scrollbar_geometry.push(PendingScrollBarGeometry::Horizontal {
                        index,
                        row: if side {
                            raw_window_top
                        } else {
                            raw_window_bottom
                        },
                        subtract_bar_height: !side,
                    });
                }
            }
        }
        // Per-window face context (overlays, text props, region).
        let mut wf = i
            .buffers
            .get(buf_id)
            .map(|b| window_faces(i, &mut fctx, &b, &Value::Window(w.clone()), mouse_position));
        let glyphless_style = fctx.builtin(i, "glyphless-char", 0).finish();
        let escape_glyph_style = fctx.builtin(i, "escape-glyph", 0).finish();
        let fill_column_indicator =
            buffer_fill_column_indicator(i, &mut fctx, wf.as_ref(), buf_id);
        let buffer_line_spacing = buffer_setting(i, "line-spacing", buf_id);
        let default_spacing_value = if buffer_line_spacing.is_nil() {
            frame_line_spacing.clone()
        } else {
            buffer_line_spacing
        };
        let default_line_spacing = if graphical {
            line_spacing_pixels(&default_spacing_value, frame_char_height).unwrap_or(0)
        } else {
            0
        };
        if selected_window {
            default_row_height = frame_char_height.saturating_add(default_line_spacing);
        }
        if let Some(position) = mouse_position
            && position.buffer_id == buf_id
            && position.area.is_none()
            && position
                .window_id
                .map_or(selected_window, |hovered_window_id| hovered_window_id == window_id)
        {
            hover_cursor = Some(grid_pointer_shape(
                i,
                wf.as_ref().and_then(|faces| faces.pointer.as_ref()),
            ));
        }
        let mut visible_end = start;
        let mut terminal_redisplay_end = None;
        let mut screen_row = content_top;
        let selective_display = buffer_setting(i, "selective-display", buf_id);
        let (first_line, last_line) = i.buffers.get(buf_id).map_or((0, text_rows.saturating_sub(1)), |buffer| {
            let bb = buffer.borrow();
            let start = if native_layout && wf.as_ref().is_some_and(|faces| !faces.composition_props.is_empty()) {
                composed_display_line_bounds(i, &bb.text, bb.begv..bb.zv, start).start
            } else {
                start
            };
            let first = bb.text.line_of_pos(start);
            let last = bb.text.line_of_pos(bb.zv);
            (first, last)
        });
        let window_prefix_positions = if native_layout && wrap_lines {
            i.buffers.get(buf_id).map_or_else(Vec::new, |buffer| {
                let (begin, end) = {
                    let buffer = buffer.borrow();
                    (buffer.begv, buffer.zv)
                };
                wrap_prefix_changes(i, &buffer, &Value::Window(w.clone()), begin, end)
            })
        } else {
            Vec::new()
        };
        let mut next_line = first_line;
        let mut track_following_rows = false;
        let mut track_tab_rows = false;
        while next_line <= last_line {
            if screen_row >= body_bottom || screen_row >= content_bottom {
                break;
            }
            let line_index = next_line;
            next_line += 1;
            let row = line_index - first_line;
            let (
                mut line,
                line_pos,
                row_end,
                mut point_index,
                line_number,
                point_line_number,
                line_is_complete,
            ) =
                match i.buffers.get(buf_id) {
                Some(b) => {
                    let bb = b.borrow();
                    let physical_start = bb.text.line_start(line_index);
                    if physical_start > bb.zv {
                        break;
                    }
                    let physical_end = bb.text.line_end(physical_start);
                    let logical_end = if native_layout && wf.as_ref().is_some_and(|faces| !faces.composition_props.is_empty()) {
                        composed_display_line_bounds(i, &bb.text, bb.begv..bb.zv, physical_start.max(bb.begv)).end
                    } else {
                        physical_end.min(bb.zv)
                    };
                    let composed_newline = logical_end > physical_end;
                    if composed_newline {
                        next_line = bb.text.line_of_pos(logical_end) + 1;
                        track_following_rows = true;
                    }
                    let line_is_complete = physical_end <= bb.zv;
                    let ls = physical_start.max(bb.begv);
                    let le = logical_end;
                    let row_end = if line_is_complete && le < bb.zv && bb.text.char_at(le) == '\n' {
                        le + 1
                    } else {
                        le
                    };
                    let point = if use_buffer_point {
                        bb.point()
                    } else {
                        w.borrow().point()
                    }
                    .clamp(bb.begv, bb.zv);
                    let line_number_base = if line_numbers_widen {
                        0
                    } else {
                        first_buffer_line
                    };
                    let point_line = bb.text.line_of_pos(point);
                    let point_line_number = point_line.saturating_sub(line_number_base);
                    let point_index = (point >= ls
                        && (point_line == line_index || composed_newline && point <= le))
                        .then(|| point - ls);
                    (
                        bb.text.substring(ls, le),
                        ls,
                        row_end,
                        point_index,
                        line_index
                            .saturating_sub(line_number_base)
                            .saturating_add(1),
                        point_line_number,
                        line_is_complete,
                    )
                }
                None => (EmacsText::new(), 0, 0, None, 1, usize::MAX, false),
            };
            // GNU extends the number field only on the physical lines that
            // need it. Continuation rows retain that line's text width.
            let gutter_width = if !graphical && line_number_offset != 0
                && !line_numbers_relative && !line_numbers_visual
            {
                numbering.gutter_for_absolute_line(line_number, content_width_with_margins)
            } else {
                gutter_width
            };
            let extra_text_columns = numbering.gutter.saturating_sub(gutter_width);
            let content_left = gutter_left.saturating_add(gutter_width);
            let content_width = content_width + extra_text_columns;
            let wrap_width = wrap_width + extra_text_columns;
            let text_pixel_width = text_pixel_width + extra_text_columns * frame_char_width;
            let mut hidden_selective_suffix = false;
            let hidden_start = if matches!(selective_display, Value::Sym(symbol) if i.symbol_name(symbol).as_str() == "t")
            {
                line.chars()
                    .position(|character| character.unicode() == Some('\r'))
            } else {
                None
            };
            if let Some(hidden_start) = hidden_start {
                hidden_selective_suffix = hidden_start < line.chars().count();
                let visible_line: EmacsText = line.chars().take(hidden_start).collect();
                line = visible_line;
                point_index = point_index.map(|point| point.min(hidden_start));
            }
            let selective_ellipsis = buffer_setting(i, "selective-display-ellipses", buf_id)
                .truthy()
                && (hidden_selective_suffix
                    || selective_display_next_line_is_hidden(
                        i,
                        buf_id,
                        line_number,
                        &selective_display,
                        tab_width,
                    ));
            visible_end = row_end;
            if line_is_complete && row_end > line_pos + line.chars().count()
                && let Some(end) = hidden_text_end(i, w, buf_id, line_pos)
                && end >= row_end
            {
                if let Some(buffer) = i.buffers.get(buf_id) {
                    next_line = next_line.max(buffer.borrow().text.line_of_pos(end));
                }
                continue;
            }
            let line_len = line.chars().count();
            let trailing_whitespace = if line_is_complete
                && point_index != Some(line_len)
                && wf
                    .as_ref()
                    .is_some_and(|faces| faces.show_trailing_whitespace)
            {
                let trailing_chars = line
                    .chars()
                    .rev()
                    .take_while(|character| {
                        character
                            .unicode()
                            .is_some_and(|character| matches!(character, ' ' | '\t'))
                    })
                    .count();
                (trailing_chars > 0).then(|| {
                    line_pos + line_len - trailing_chars..line_pos + line_len
                })
            } else {
                None
            };
            if let Some(faces) = wf.as_mut() {
                faces.trailing_whitespace = trailing_whitespace;
            }
            if selective_display_hides_line(&selective_display, &line, tab_width) {
                continue;
            }
            let start_offset = if row == 0 {
                start.saturating_sub(line_pos).min(line_len)
            } else {
                0
            };
            let line_prefix_value = (start_offset == 0).then(|| {
                prefix_value_at_pos(
                    i,
                    buf_id,
                    &Value::Window(w.clone()),
                    line_pos,
                    "line-prefix",
                )
            });
            let line_prefix_replacement = line_prefix_value.as_ref().and_then(|value| {
                if matches!(value, Value::Str(_)) && !native_layout {
                    None
                } else {
                    display_value_replacement(
                        i,
                        &mut fctx,
                        value,
                        buf_id,
                        line_pos,
                        default_style.font_height.unwrap_or(140),
                        false,
                        None,
                    )
                }
            });
            let line_prefix = if line_prefix_replacement.is_none() {
                line_prefix_value.as_ref().and_then(line_prefix_text)
            } else {
                None
            };
            let requested_prefix_width = line_prefix
                .as_ref()
                .map(|prefix| display_columns(prefix, tab_width))
                .or_else(|| {
                    line_prefix_replacement
                        .as_ref()
                        .map(|prefix| prefix.columns_after(0, tab_width, frame_char_width))
                })
                .unwrap_or(0)
                .min(content_width);
            // Fringe display specifications consume source characters but no
            // text columns. Keep their source indices for wrapping and input.
            let metric_line: Option<EmacsText> = wf
                .as_ref()
                .filter(|faces| {
                    faces
                        .display_props
                        .iter()
                        .any(|(start, end, replacement, _)| {
                            *start < line_pos.saturating_add(line_len)
                                && *end > line_pos
                                && matches!(
                                    replacement,
                                    Some(DisplayReplacement::Fringe(_) | DisplayReplacement::Hidden)
                                )
                        })
                        || faces
                            .invisible_props
                            .iter()
                            .any(|(start, end, _)| {
                                *start < line_pos.saturating_add(line_len) && *end > line_pos
                            })
                        || faces.invisible_overlays.iter().any(|(overlay, _)| {
                            overlay.start < line_pos.saturating_add(line_len)
                                && overlay.end > line_pos
                        })
                })
                .map(|faces| {
                    let mut hidden_run = false;
                    line.chars()
                        .enumerate()
                        .map(|(index, character)| {
                            let position = line_pos + index;
                            let visibility = visibility_at_pos(i, faces, position);
                            if visibility != Visibility::Visible {
                                let replacement = if visibility == Visibility::Ellipsis
                                    && !hidden_run
                                {
                                    EmacsChar::new('…' as u32).unwrap()
                                } else {
                                    EmacsChar::new(0x200b).unwrap()
                                };
                                hidden_run = true;
                                return replacement;
                            }
                            hidden_run = false;
                            let zero_width = faces
                                .display_props
                                .iter()
                                .filter(|(start, end, _, _)| position >= *start && position < *end)
                                .max_by_key(|(_, _, _, order)| *order)
                                .is_some_and(|(_, _, replacement, _)| {
                                    matches!(
                                        replacement,
                                        Some(DisplayReplacement::Fringe(_) | DisplayReplacement::Hidden)
                                    )
                                });
                            if zero_width {
                                EmacsChar::new(0x200b).unwrap()
                            } else {
                                character
                            }
                        })
                        .collect()
                });
            let metric_line = metric_line.as_ref().unwrap_or(&line);
            let first_character_width = metric_line.chars().next().map_or(0, |character| {
                let byte8 = character.byte8().is_some();
                let code = character.code();
                let character = character.unicode().unwrap_or('\u{fffd}');
                if character == '\t' {
                    tab_width - requested_prefix_width % tab_width.max(1)
                } else if byte8 {
                    4
                } else if ctl_arrow && (code < 0x20 || code == 0x7f) {
                    2
                } else {
                    display_char_width(character)
                }
            });
            let line_prefix_width = if wrap_lines
                && line_len > 0
                && requested_prefix_width.saturating_add(first_character_width) > wrap_width
            {
                0
            } else {
                requested_prefix_width
            };
            let wrap_prefix_replacement = if wrap_lines {
                let value = prefix_value_at_pos(
                    i,
                    buf_id,
                    &Value::Window(w.clone()),
                    line_pos,
                    "wrap-prefix",
                );
                display_value_replacement(
                    i,
                    &mut fctx,
                    &value,
                    buf_id,
                    line_pos,
                    default_style.font_height.unwrap_or(140),
                    false,
                    None,
                )
            } else {
                None
            };
            let requested_wrap_prefix_width = wrap_prefix_replacement
                .as_ref()
                .map(|prefix| prefix.columns_after(0, tab_width, frame_char_width))
                .unwrap_or(0);
            let word_wrap = buffer_setting(i, "word-wrap", buf_id).truthy();
            let word_wrap_by_category = buffer_setting(i, "word-wrap-by-category", buf_id).truthy();
            let row_bidi_paragraph_direction = bidi_paragraph_direction.filter(|_| bidi_display_reordering).or_else(|| {
                if !automatic_bidi_paragraph_direction {
                    return None;
                }
                let line_number = i
                    .buffers
                    .get(buf_id)
                    .map(|buffer| buffer.borrow().text.line_of_pos(line_pos))?;
                let directions = automatic_bidi_directions_by_buffer
                    .entry(buf_id)
                    .or_insert_with(|| automatic_bidi_paragraph_directions(i, buf_id));
                directions.get(&line_number).copied()
            });
            let reverse_arabic = row_bidi_paragraph_direction == Some(GridBidiDirection::LeftToRight);
            let mut line_clusters = if shape_arabic && wrap_lines && let Some(faces) = wf.as_ref() {
                arabic_line_clusters(
                    i, &frame, metric_line, line_pos, &mut fctx, faces, &mut arabic_clusters, reverse_arabic,
                )
            } else {
                Vec::new()
            };
            let mut native_compositions = if native_layout && let Some(faces) = wf.as_ref() {
                static_composition::for_range(
                    i, &frame, &mut fctx, faces, &mut static_composition_fonts, line_pos..line_pos + line_len,
                )
            } else {
                HashMap::new()
            };
            let omitted_compositions = static_composition::omit_backward_runs(
                &mut native_compositions, &line, line_pos, row_bidi_paragraph_direction,
            );
            let has_static_compositions = !native_compositions.is_empty();
            let plan_automatic_bidi = native_layout && wrap_lines && row_bidi_paragraph_direction.is_some()
                && (row_bidi_paragraph_direction == Some(GridBidiDirection::RightToLeft)
                    || contains_right_to_left(metric_line));
            let mut automatic_bidi = false;
            let mut automatic_interiors = Vec::new();
            if let Some(automatic) = &automatic_compositions
                && let Some(faces) = &wf
                && std::ptr::eq(metric_line, &line)
            {
                let cell_characters = line.chars().collect::<Vec<_>>();
                for (&start, cluster) in automatic.range(line_pos..line_pos + line_len) {
                    let Some(shaped) = &cluster.shaped else { continue };
                    let Some(source) = cell_characters.get(
                        start - line_pos..cluster.source.end - line_pos,
                    ) else { continue };
                    if !usable_automatic_composition(
                        i, faces, source, cluster.source.clone(), shape_arabic, shape_hebrew,
                    ) || cluster.source.clone().any(|position| native_compositions.contains_key(&position)) {
                        continue;
                    }
                    if cluster.source.len() > 1 {
                        automatic_interiors.push(start + 1..cluster.source.end);
                    }
                    if plan_automatic_bidi && !has_static_compositions {
                        automatic_bidi = true;
                        let characters = start - line_pos..cluster.source.end - line_pos;
                        // A join control inside this composition may also
                        // have been shaped on its own in the Arabic pass.
                        replace_shaped_cluster(&mut line_clusters, ShapedCluster {
                            characters,
                            advance: cluster.width,
                            vertical: LineExtents { ascent: cluster.ascent, descent: cluster.descent },
                        });
                    }
                    native_compositions.insert(start, Rc::new(static_composition::NativeComposition {
                        length: cluster.source.len(),
                        width: cluster.width,
                        layout: GridCompositionLayout {
                            components: Vec::new(),
                            shaped: Some(shaped.clone()),
                            ascent: cluster.ascent,
                            descent: cluster.descent,
                        },
                    }));
                }
            }
            if automatic_bidi {
                line_clusters.sort_by_key(|cluster| cluster.characters.start);
            }
            let mut shaped_widths = shaped_character_widths(&line_clusters, line_len);
            static_composition::override_advances(&native_compositions, &mut shaped_widths, line_pos, line_len);
            let scrolled_line_has_prefix = native_layout && start_offset != 0
                && !prefix_value_at_pos(i, buf_id, &Value::Window(w.clone()), line_pos, "line-prefix").is_nil();
            let visual_wrap = native_layout && wrap_lines && !scrolled_line_has_prefix
                && (native_compositions.is_empty() || automatic_bidi)
                && !selective_ellipsis && std::ptr::eq(metric_line, &line);
            let has_tabs = visual_wrap && metric_line.chars().any(|character| character == '\t');
            let reorder_tabs = has_tabs && (!word_wrap || shaped_widths.is_empty());
            let mut visual_order = visual_wrap.then(|| plain_bidi_glyph_order(
                i, metric_line, line_pos, wf.as_ref()?, &line_clusters, &shaped_widths,
                row_bidi_paragraph_direction?, reorder_tabs, automatic_bidi,
            )).flatten();
            let logical_tabs = has_tabs && visual_order.is_none()
                && shaped_widths.is_empty()
                && row_bidi_paragraph_direction != Some(GridBidiDirection::RightToLeft)
                && (!bidi_display_reordering || !contains_right_to_left(metric_line))
                && wf.as_ref().is_some_and(|faces| {
                    plain_bidi_line(i, metric_line, line_pos, faces, None, true, false)
                });
            let paint_tabs = logical_tabs || reorder_tabs && visual_order.is_some();
            let visual_direction = if logical_tabs {
                visual_order = Some((0..line_len).collect());
                Some(GridBidiDirection::LeftToRight)
            } else {
                row_bidi_paragraph_direction
            };
            let line_prefix_width = if paint_tabs && requested_prefix_width < wrap_width {
                requested_prefix_width
            } else {
                line_prefix_width
            };
            let max_wrap_prefix = if paint_tabs {
                wrap_width.saturating_sub(1)
            } else {
                wrap_width.saturating_sub(first_character_width.min(wrap_width))
            };
            let wrap_prefix_width = requested_wrap_prefix_width.min(max_wrap_prefix);
            let word_boundaries = if native_layout && wrap_lines && word_wrap
                && (visual_order.is_none() || paint_tabs) && shaped_widths.is_empty()
                && (paint_tabs || row_bidi_paragraph_direction != Some(GridBidiDirection::RightToLeft)
                    && !contains_right_to_left(metric_line))
                && let Some(faces) = wf.as_ref()
            {
                let order = (paint_tabs && !logical_tabs).then_some(visual_order.as_deref()).flatten();
                native_word_boundaries(i, metric_line, line_pos, faces, word_wrap_by_category, paint_tabs, order)
            } else {
                Vec::new()
            };
            let prefix_width_changes = if !window_prefix_positions.is_empty() && start_offset == 0
                && (visual_order.is_none() || paint_tabs) && shaped_widths.is_empty()
                && row_bidi_paragraph_direction != Some(GridBidiDirection::RightToLeft)
                && !contains_right_to_left(metric_line)
                && let Some(faces) = wf.as_ref()
                && plain_bidi_line(i, metric_line, line_pos, faces, None, paint_tabs, false)
                && let Some(buffer) = i.buffers.get(buf_id)
            {
                native_continuation_prefix_widths(
                    i, &Value::Window(w.clone()), &buffer, line_pos..line_pos + line_len,
                    tab_width, frame_char_width, max_wrap_prefix,
                    Some(&window_prefix_positions),
                )
            } else {
                Vec::new()
            };
            let measure_native = paint_tabs || !word_boundaries.is_empty() || !prefix_width_changes.is_empty();
            let native_advances = (visual_order.is_some() || measure_native).then(|| {
                let faces = wf.as_ref().expect("native rows have window faces");
                native_wrap_advances(i, &frame, metric_line, &shaped_widths, measure_native, paint_tabs, |index| {
                    let style = style_at_pos(i, &mut fctx, faces, line_pos + index);
                    font_at_style(&fctx, style)
                })
            });
            let pixel_metric_ranges = if hscroll == 0
                && (frame_font_metrics.is_some() || !shaped_widths.is_empty() || visual_order.is_some()
                    || !word_boundaries.is_empty() || !prefix_width_changes.is_empty())
            {
                let metric_characters = metric_line.chars().collect::<Vec<_>>();
                let rows = wrap_ranges_with_pixel_metrics(
                    metric_line,
                    wrap_width,
                    line_prefix_width,
                    wrap_prefix_width,
                    tab_width,
                    ctl_arrow,
                    word_wrap,
                    word_wrap_by_category,
                    RowWrapMetrics {
                        fonts: frame_font_metrics,
                        cell_width: frame_char_width,
                        pixel_limit: (!shaped_widths.is_empty() || visual_order.is_some()
                            || !word_boundaries.is_empty() || !prefix_width_changes.is_empty()).then(|| {
                            text_pixel_width.saturating_sub(continuation_columns.saturating_mul(frame_char_width))
                        }),
                        shaped_widths: native_advances.as_ref()
                            .map_or(shaped_widths.as_slice(), |advances| advances.characters.as_slice()),
                        wrap_visual_rows: wrap_lines,
                        include_clipped_composition: !wrap_lines && !native_compositions.is_empty(),
                        word_boundaries: &word_boundaries,
                        prefix_width_changes: &prefix_width_changes,
                        tab_wrap: paint_tabs.then_some(TabWrap::Paint),
                        tab_spaces: native_advances.as_ref().map_or(&[][..], |advances| advances.tab_spaces.as_slice()),
                        visual: visual_order.as_deref().zip(visual_direction)
                            .map(|(order, direction)| VisualWrapMetrics {
                                order, clusters: &line_clusters, direction, motion_start: None,
                            }),
                    },
                    |index| {
                        let style = wf.as_ref().map_or(default_style, |faces| {
                            let position = line_pos + index;
                            let extra_face = metric_characters.get(index).and_then(|character| {
                                let has_display_override = display_replacement_at(faces, position)
                                    .is_some()
                                    || display_table_replacement(i, buf_id, faces, *character)
                                        .is_some();
                                (!has_display_override)
                                    .then(|| nobreak_char_face(&nobreak_char_display, *character))
                                    .flatten()
                            });
                            style_at_pos_with_named_face(
                                i,
                                &mut fctx,
                                faces,
                                position,
                                extra_face,
                            )
                        });
                        font_at_style(&fctx, style)
                    },
                );
                (rows.variable_width || !rows.visual.is_empty() || !word_boundaries.is_empty()
                    || !prefix_width_changes.is_empty()).then_some(rows)
            } else {
                None
            };
            let terminal_bidi_layout = if !graphical && !selective_ellipsis
                && let Some(direction) = row_bidi_paragraph_direction
                && (direction == GridBidiDirection::RightToLeft || contains_right_to_left(&line))
                && let Some(faces) = wf.as_ref()
            {
                let width = if wrap_lines { wrap_width } else { content_width.saturating_sub(truncation_columns) };
                terminal_bidi::layout(i, &line, line_pos, faces, terminal_bidi::Options {
                    direction, reorder: true, width, prefix_columns: [line_prefix_width, wrap_prefix_width],
                    tab_width, wrap: wrap_lines, word_wrap, word_wrap_by_category, hscroll,
                    start_source: None, initial_column: None,
                })
            } else {
                None
            };
            let (ranges, pixel_width_line, mut visual_rows, terminal_levels) = if let Some(layout) = terminal_bidi_layout {
                (Vec::new(), false, layout.rows, Some(layout.levels))
            } else if let Some(rows) = pixel_metric_ranges {
                if wrap_lines {
                    (rows.logical, true, rows.visual, None)
                } else {
                    (vec![rows.logical.first().cloned().unwrap_or(0..line_len)], true, Vec::new(), None)
                }
            } else if wrap_lines {
                (
                    wrap_ranges_with_prefix(
                        metric_line,
                        wrap_width,
                        line_prefix_width,
                        wrap_prefix_width,
                        tab_width,
                        ctl_arrow,
                        word_wrap,
                        word_wrap_by_category,
                    ),
                    false,
                    Vec::new(),
                    None,
                )
            } else {
                (vec![0..line_len], false, Vec::new(), None)
            };
            let max_rows = body_bottom
                .min(content_bottom)
                .saturating_sub(screen_row);
            let mut plans = Vec::new();
            let first_visual_row = retain_visible_visual_rows(&mut visual_rows, start_offset);
            let visual_row_count = visual_rows.len();
            plans.extend(visual_rows.into_iter().enumerate().take(max_rows).map(|(index, row)| {
                DisplayRowPlan::visually_wrapped(row, line_len, first_visual_row + index == 0, index + 1 == visual_row_count)
            }));
            for mut range in ranges.into_iter().filter(|_| visual_row_count == 0) {
                if range.end < start_offset || (range.end == start_offset && range.end < line_len) {
                    continue;
                }
                if plans.len() == max_rows {
                    break;
                }
                range.start = range.start.max(start_offset);
                plans.extend(display_row_plans(
                    i,
                    wf.as_ref(),
                    &line,
                    buf_id,
                    line_pos,
                    range,
                    line_len,
                    max_rows - plans.len(),
                    wrap_width,
                    line_prefix_width,
                    wrap_prefix_width,
                    tab_width,
                    frame_char_width,
                    ctl_arrow,
                    wrap_lines,
                ));
            }
            if selective_ellipsis
                && let Some(plan) = plans
                    .iter_mut()
                    .rev()
                    .find(|plan| plan.include_end_boundary)
            {
                plan.boundaries
                    .entry(line_len)
                    .or_default()
                    .push(DisplayText::plain("…".to_owned()));
            }
            let source_characters = (visual_row_count > 0).then(|| line.chars().collect::<Vec<_>>());
            let mut previous_visual_extents: Option<LineExtents> = None;
            for plan in plans {
                let range = &plan.range;
                if plan.visual.is_none() && (range.end < start_offset
                    || (range.end == start_offset && range.end < line_len
                        && !(range.is_empty() && plan.include_end_boundary)))
                {
                    continue;
                }
                if screen_row >= body_bottom || screen_row >= content_bottom {
                    break;
                }
                let segment_start = if plan.visual.is_some() { range.start } else { range.start.max(start_offset) };
                let segment_end = range.end;
                let segment_len = plan.visual.as_ref().map_or_else(
                    || segment_end.saturating_sub(segment_start),
                    |visual| visual.source_indices.len(),
                );
                let ends_line = if plan.visual.is_some() { plan.include_end_boundary }
                    else { segment_end == line_len && !plan.hard_break };
                let continuation_row = if plan.visual.is_some() { plan.continued }
                    else { segment_start > 0 || plan.continued || plan.repeated_start };
                let prefix_width = if continuation_row {
                    continuation_prefix_at(&prefix_width_changes, segment_start, wrap_prefix_width)
                } else if segment_start == 0 || plan.visual.is_some() {
                    line_prefix_width
                } else {
                    0
                };
                let text_width = content_width.saturating_sub(prefix_width).saturating_sub(truncation_columns);
                let segment_text: EmacsText = if let Some(visual) = &plan.visual {
                    let characters = source_characters.as_ref().expect("visual row source");
                    visual.source_indices.iter().map(|&index| {
                        let character = characters[index];
                        if terminal_levels.is_some() && character == '\t' { EmacsChar::from(' ') }
                        else { character }
                    }).collect()
                } else {
                    line.chars().skip(segment_start).take(segment_len).collect()
                };
                let segment_chars: Vec<_> = segment_text.chars().collect();
                let segment_pos = line_pos + segment_start;
                let buffer_position = |index| line_pos + plan.visual.as_ref().map_or(
                    segment_start + index,
                    |visual| visual.source_indices.get(index).copied().or(visual.next_source).unwrap_or(line_len),
                );
                let point_index = point_index.and_then(|point| {
                    if let Some(visual) = &plan.visual {
                        return visual.source_index(point).filter(|_| visual.continuing_tab != Some(point))
                            .or_else(|| (ends_line && point == line_len).then_some(segment_len));
                    }
                    (point >= segment_start
                        && !(plan.repeated_start && point == range.start)
                        && (point < segment_end
                            || (point == segment_end && segment_end == line_len && !plan.hard_break)))
                        .then(|| point - segment_start)
                });
                let y = screen_row;
                let newline_spacing = if graphical
                    && ends_line
                    && row_end > line_pos.saturating_add(line_len)
                {
                    wf.as_ref()
                        .map(|faces| {
                            line_spacing_at_pos(
                                i,
                                faces,
                                line_pos.saturating_add(line_len),
                                default_line_spacing,
                                frame_char_height,
                            )
                        })
                        .unwrap_or(default_line_spacing)
                } else {
                    default_line_spacing
                };
                let explicit_line_height = if graphical
                    && ends_line
                    && row_end > line_pos.saturating_add(line_len)
                {
                    wf.as_ref().and_then(|faces| {
                        line_height_at_pos(
                            i,
                            faces,
                            &mut fctx,
                            line_pos.saturating_add(line_len),
                            frame_char_height,
                        )
                    })
                } else {
                    None
                };
                visible_end = if ends_line {
                    row_end
                } else {
                    line_pos + segment_end
                };
                if !graphical && !wrap_lines {
                    // Horizontal clipping does not change the terminal row's
                    // buffer extent. Keep it for window-end and the mode line.
                    terminal_redisplay_end = Some(visible_end);
                }
                let row_hscroll = if wrap_lines {
                    0
                } else if let Some((point_line, point_scroll, other_scroll)) = point_line_hscroll {
                    if line_number.saturating_sub(1) == point_line {
                        point_scroll
                    } else {
                        other_scroll
                    }
                } else {
                    hscroll
                };
                if gutter_width > 0 {
                    let visual_distance = if line_numbers_visual {
                        i.buffers.get(buf_id).map_or(0, |buffer| {
                            let buffer = buffer.borrow();
                            display_row_distance_from_start(
                                i,
                                w,
                                &buffer.text,
                                buffer.begv,
                                buffer.zv,
                                segment_pos,
                                point_position,
                                wrap_lines,
                                content_width,
                                tab_width,
                                ctl_arrow,
                                visual_number_limit,
                            )
                            .unsigned_abs() as i128
                        })
                    } else {
                        0
                    };
                    let current_number_line = if line_numbers_visual {
                        visual_distance == 0
                    } else {
                        point_line_number + 1 == line_number
                    };
                    let number_style = if current_number_line {
                        fctx.builtin(i, "line-number-current-line", 0).finish()
                    } else {
                        fctx.builtin(i, "line-number", 0).finish()
                    };
                    let show_number = if line_numbers_visual {
                        true
                    } else {
                        segment_start == 0 && !plan.continued && !plan.repeated_start
                    };
                    let number = if show_number {
                        let absolute = (line_number as i128).saturating_add(line_number_offset);
                        let value = if line_numbers_visual && visual_distance == 0 {
                            if line_numbers_current_absolute {
                                visual_point_absolute
                            } else {
                                0
                            }
                        } else if line_numbers_visual {
                            visual_distance
                        } else if line_numbers_relative {
                            if point_line_number + 1 == line_number {
                                if line_numbers_current_absolute {
                                    absolute
                                } else {
                                    0
                                }
                            } else {
                                ((point_line_number as i128 + 1) - line_number as i128).abs()
                            }
                        } else {
                            absolute
                        };
                        let value = value.unsigned_abs();
                        let field_width = gutter_width.saturating_sub(1);
                        format!("{value:>field_width$} ")
                    } else {
                        String::new()
                    };
                    let prefix = fit_text_to_cells_with_tab_width(
                        &number,
                        gutter_width,
                        tab_width,
                    )
                    .0;
                    let prefix_cells = vec![number_style; gutter_width];
                    let prefix_chars = prefix.chars().map(|_| number_style).collect::<Vec<_>>();
                    place_text_row(
                        &mut screen_rows[y],
                        gutter_left,
                        &prefix,
                        &prefix_cells,
                        &prefix_chars,
                        false,
                    );
                }
                let tab_row = plan.visual.as_ref().filter(|row| row.paint_tabs);
                let mut rendered = render_text_row(
                    &segment_text,
                    if terminal_levels.is_some() { 0 } else { row_hscroll },
                    text_width,
                    frame_char_width,
                    prefix_width,
                    tab_width,
                    default_style,
                    |index| {
                        let mut style = wf.as_ref().map_or(default_style, |wf| {
                            let position = buffer_position(index);
                            let extra_face = segment_chars.get(index).and_then(|character| {
                                let has_display_override = display_replacement_at(wf, position)
                                    .is_some()
                                    || display_table_replacement(
                                        i,
                                        buf_id,
                                        wf,
                                        *character,
                                    )
                                    .is_some();
                                (!has_display_override)
                                    .then(|| nobreak_char_face(&nobreak_char_display, *character))
                                    .flatten()
                            });
                            style_at_pos_with_named_face(
                                i,
                                &mut fctx,
                                wf,
                                position,
                                extra_face,
                            )
                        });
                        if tab_row.is_some() && segment_chars.get(index) == Some(&EmacsChar::from('\t')) {
                            style.box_style = None;
                            style.font_height = style.font_height.map(appkit_tab_font_height);
                        }
                        style
                    },
                    |index| {
                        wf.as_ref()
                            .map(|wf| visibility_at_pos(i, wf, buffer_position(index)))
                            .unwrap_or(Visibility::Visible)
                    },
                    |index| {
                        let position = buffer_position(index);
                        native_compositions.get(&position).map(|layout| {
                            DisplayReplacement::NativeComposition(layout.clone())
                        })
                            .or_else(|| automatic_interiors.iter().any(|range| range.contains(&position))
                                .then_some(DisplayReplacement::Hidden))
                            .or_else(|| plan.replacements.get(&(segment_start + index)).cloned())
                            .or_else(|| {
                                if segment_chars.get(index).is_none_or(|character| *character != '\t') {
                                    return None;
                                }
                                let row = tab_row?;
                                let glyph = row.glyph_order.iter().position(|&source| source == index)?;
                                let width = row.glyph_advances[glyph];
                                let property = Value::Sym(i.q_soft(":width")?);
                                Some(DisplayReplacement::Space {
                                    columns: 1,
                                    spec: Value::list(vec![property, Value::list(vec![Value::Int(width as i128)])]),
                                })
                            })
                            .or_else(|| {
                                let (start, _, replacement) = display_replacement_span(wf.as_ref()?, position)?;
                                if omitted_compositions.iter().any(|range| start == range.start && range.contains(&position)) {
                                    None
                                } else if start == position {
                                    Some(replacement.clone())
                                } else {
                                    Some(DisplayReplacement::Hidden)
                                }
                            })
                            .or_else(|| {
                                let wf = wf.as_ref()?;
                                let character = *segment_chars.get(index)?;
                                display_table_replacement(i, buf_id, wf, character)
                            })
                            .or_else(|| {
                                let character = *segment_chars.get(index)?;
                                nobreak_char_replacement(&nobreak_char_display, character)
                            })
                            .or_else(|| {
                                let character = *segment_chars.get(index)?;
                                (!(graphical && emoji_zwj_joiner(&segment_chars, index))).then(|| {
                                    glyphless_display_replacement(
                                        i,
                                        buf_id,
                                        character,
                                        graphical,
                                        glyphless_style,
                                    )
                                })?
                            })
                            .or_else(|| {
                                let character = *segment_chars.get(index)?;
                                c1_control_replacement(character, escape_glyph_style)
                            })
                            .or_else(|| {
                                let character = *segment_chars.get(index)?;
                                raw_byte_replacement(i, buf_id, character)
                            })
                            .or_else(|| {
                                segment_chars
                                    .get(index)
                                    .and_then(|character| ctl_arrow_replacement(*character, ctl_arrow))
                            })
                    },
                    |index| {
                        plan.boundaries.get(&(segment_start + index)).cloned()
                            .unwrap_or_else(|| wf.as_ref()
                                .map(|wf| overlay_strings_at(wf, buffer_position(index)))
                                .unwrap_or_default())
                    },
                    plan.include_end_boundary,
                    graphical,
                    pixel_width_line,
                );
                if prefix_width > 0 {
                    if continuation_row {
                        let row_prefix = if prefix_width_changes.is_empty() {
                            None
                        } else {
                            let value = prefix_value_at_pos(
                                i, buf_id, &Value::Window(w.clone()), segment_pos, "wrap-prefix",
                            );
                            display_value_replacement(
                                i, &mut fctx, &value, buf_id, segment_pos,
                                default_style.font_height.unwrap_or(140), false, None,
                            )
                        };
                        let active_prefix = if prefix_width_changes.is_empty() {
                            wrap_prefix_replacement.as_ref()
                        } else {
                            row_prefix.as_ref()
                        };
                        if let Some(prefix) = active_prefix {
                            let prefix_row = render_display_prefix(
                                prefix,
                                prefix_width,
                                frame_char_width,
                                tab_width,
                                default_style,
                                graphical,
                                native_layout,
                            );
                            rendered = prepend_rendered_prefix_row(
                                prefix_row,
                                prefix_width,
                                rendered,
                            );
                        }
                    } else if let Some(prefix) = line_prefix.as_ref() {
                        rendered = prepend_rendered_prefix(
                            prefix,
                            prefix_width,
                            tab_width,
                            default_style,
                            rendered,
                        );
                    } else if let Some(prefix) = line_prefix_replacement.as_ref() {
                        let prefix_row = render_display_prefix(
                            prefix,
                            prefix_width,
                            frame_char_width,
                            tab_width,
                            default_style,
                            graphical,
                            native_layout,
                        );
                        rendered = prepend_rendered_prefix_row(
                            prefix_row,
                            prefix_width,
                            rendered,
                        );
                    }
                }

                let terminal_painted = terminal_levels.as_ref().and_then(|levels| {
                    terminal_bidi::PaintedRow::new(&rendered, plan.visual.as_ref()?, levels,
                        row_bidi_paragraph_direction?, content_width, inhibit_bidi_mirroring)
                });
                let terminal_rtl = terminal_painted.is_some()
                    && row_bidi_paragraph_direction == Some(GridBidiDirection::RightToLeft);
                let tab_clusters = tab_row.is_some() && rendered.compositions.is_empty() && rendered.images.is_empty();
                let mut contextual_clusters = if !line_clusters.is_empty()
                    && (tab_clusters || (prefix_width == 0 && rendered.text == segment_text.to_unicode_lossy()))
                {
                    line_clusters.iter().filter_map(|cluster| {
                        let start = if let Some(visual) = &plan.visual {
                            visual.source_indices.binary_search(&cluster.characters.start).ok()?
                        } else {
                            if cluster.characters.end > segment_end { return None; }
                            cluster.characters.start.checked_sub(segment_start)?
                        };
                        let start = if tab_clusters {
                            let byte = *rendered.source_offsets.get(start)?;
                            rendered.text.get(..byte)?.chars().count()
                        } else {
                            start
                        };
                        Some(ShapedCluster { characters: start..start + cluster.characters.len(), ..cluster.clone() })
                    }).collect()
                } else if shape_arabic && !rendered.text.is_ascii()
                    && rendered.images.is_empty() && rendered.stretches.is_empty()
                {
                    rendered.arabic_clusters(i, &frame, &fctx, &mut arabic_clusters, reverse_arabic)
                } else {
                    Vec::new()
                };
                if shape_hebrew && rendered.images.is_empty() && rendered.stretches.is_empty() {
                    contextual_clusters.extend(rendered.hebrew_clusters(i, &frame, &fctx, &mut hebrew_clusters));
                }
                let (contents_height, stretch_offset) = if graphical {
                    rendered.styled_line_metrics(
                        i,
                        &frame,
                        &fctx,
                        default_style,
                        frame_char_height,
                        &mut font_heights,
                        frame_font_metrics,
                        &mut rtl_font_metrics,
                        &contextual_clusters,
                        &mut font_baseline,
                    )
                } else {
                    (frame_char_height, 0)
                };
                let (line_height, text_offset) = match explicit_line_height {
                    Some(LineHeightProperty::ContentsOnly) => (contents_height, 0),
                    Some(LineHeightProperty::Total { height, total }) => (
                        contents_height.max(height).max(total),
                        height.saturating_sub(contents_height),
                    ),
                    Some(LineHeightProperty::Minimum(height)) => {
                        (contents_height.max(height).saturating_add(newline_spacing), 0)
                    }
                    None => (contents_height.saturating_add(newline_spacing), 0),
                };
                let row_height = rendered
                    .images
                    .iter()
                    .filter_map(|image| image.visible_dimensions().1)
                    .fold(line_height, usize::max);
                if let Some(height) = row_heights.get_mut(y) {
                    // Each window retains its own height for the shared grid row.
                    *height = (*height).max(row_height);
                }
                let text_row = y.saturating_sub(content_top);
                if let Some(height) = current_window_row_heights.get_mut(text_row) {
                    *height = row_height;
                }
                if let Some(offset) = current_window_row_text_offsets.get_mut(text_row) {
                    *offset = text_offset.saturating_add(stretch_offset);
                }
                let truncated_columns = (segment_end == line_len && !wrap_lines)
                    .then(|| display_columns(&line, tab_width));
                if native_layout && truncated_columns.is_some_and(|columns| columns < row_hscroll) {
                    visible_end = line_pos;
                } else if truncated_columns.is_some_and(|columns| columns > row_hscroll.saturating_add(text_width)) {
                    // For a truncated line, the logical row ends beyond the
                    // last glyph in the display row.  Limit `window-end' to
                    // the last source character that produced visible text.
                    let rendered_end = rendered
                        .source_offsets
                        .windows(2)
                        .rposition(|offsets| offsets[1] > offsets[0])
                        .map_or(0, |index| index + 1);
                    let visible_prefix = rendered
                        .source_columns
                        .iter()
                        .take(segment_len)
                        .take_while(|column| {
                            **column
                                < row_hscroll
                                    .saturating_add(prefix_width)
                                    .saturating_add(text_width)
                        })
                        .count();
                    visible_end = segment_pos + rendered_end.min(visible_prefix);
                }
                pending_compositions.extend(rendered.compositions.iter().filter_map(
                    |composition| {
                        let column = content_left.saturating_add(composition.column);
                        (column < width).then(|| {
                            (
                                y,
                                column,
                                composition.components.clone(),
                                composition.style,
                                composition.native.as_ref().map(|native| native.layout.layout.clone()),
                                font_baseline.map_or(0, |baseline| baseline.ascent),
                            )
                        })
                    },
                ));
                if let Some(wf) = &wf {
                    for index in 0..segment_len {
                        let Some((text, inhibit_substitution)) = help_echo_at(
                            i,
                            wf,
                            buffer_position(index),
                            dynamic_help_echo,
                        ) else {
                            continue;
                        };
                        let source_column = rendered
                            .source_columns
                            .get(index)
                            .copied()
                            .unwrap_or(0);
                        let source_end = rendered
                            .source_columns
                            .get(index + 1)
                            .copied()
                            .unwrap_or_else(|| source_column.saturating_add(1));
                        let visible_column = source_column.saturating_sub(row_hscroll);
                        if visible_column >= content_width {
                            continue;
                        }
                        let visible_width = source_end
                            .saturating_sub(source_column)
                            .max(1)
                            .min(content_width.saturating_sub(visible_column));
                        push_help_echo(&mut help_echoes, GridHelpEcho {
                            row: y,
                            left: content_left.saturating_add(visible_column),
                            width: visible_width,
                            text,
                            inhibit_substitution,
                            source: Some(GridHelpEchoSource {
                                buffer_id: buf_id,
                                window_id,
                                start: buffer_position(index),
                                end: buffer_position(index) + 1,
                            }),
                        });
                    }
                }
                let first_line = line_number.saturating_sub(1) == first_buffer_line;
                let last_line = line_number.saturating_sub(1) == last_buffer_line;
                let scrolls_above = y == content_top && start > buffer_begv;
                let scrolls_below = content_bottom > content_top
                    && y.saturating_add(1) == content_bottom
                    && ((if plan.visual.is_some() { !ends_line } else { segment_end < line_len })
                        || row_end < buffer_zv);
                let last_line_without_newline = last_line
                    && i.buffers.get(buf_id).is_some_and(|buffer| {
                        let buffer = buffer.borrow();
                        buffer.zv == buffer.text_len()
                            && buffer.zv > 0
                            && buffer.text.char_at(buffer.zv - 1).unicode() != Some('\n')
                    });
                let continuation_indicator = wrap_lines
                    && if plan.visual.is_some() { continuation_row } else { segment_start > 0 };
                let empty_line_indicator = indicate_empty_lines && line_len == 0 && last_line;
                let truncation_indicator = graphical && !wrap_lines
                    && display_columns(metric_line, tab_width)
                        > row_hscroll.saturating_add(text_width);
                let mut left_indicator = if continuation_indicator && graphical && special_glyphs
                    && (fringe_left_cells > 0 || prefix_width == 0)
                {
                    "↪".to_owned()
                } else {
                    String::new()
                };
                let mut right_indicator = String::new();
                if first_line
                    && last_line
                    && top_boundary_position != FringeIndicatorPosition::Hidden
                    && top_boundary_position == bottom_boundary_position
                {
                    set_fringe_indicator(
                        &mut left_indicator,
                        &mut right_indicator,
                        top_boundary_position,
                        "↕",
                    );
                } else {
                    if first_line {
                        set_fringe_indicator(
                            &mut left_indicator,
                            &mut right_indicator,
                            top_boundary_position,
                            "↑",
                        );
                    }
                    if last_line {
                        set_fringe_indicator(
                            &mut left_indicator,
                            &mut right_indicator,
                            bottom_boundary_position,
                            "↓",
                        );
                    }
                }
                if scrolls_above {
                    set_fringe_indicator(
                        &mut left_indicator,
                        &mut right_indicator,
                        up_boundary_position,
                        "↑",
                    );
                }
                if scrolls_below {
                    set_fringe_indicator(
                        &mut left_indicator,
                        &mut right_indicator,
                        down_boundary_position,
                        "↓",
                    );
                }
                if empty_line_indicator {
                    right_indicator = "·".to_owned();
                }
                if truncation_indicator {
                    right_indicator = "›".to_owned();
                }
                let word_boundary = if terminal_painted.is_some() {
                    plan.visual.as_ref().is_some_and(|row| row.word_break)
                } else {
                    !graphical && word_wrap && !plan.hard_break
                    && segment_chars.last().is_some_and(|&previous| {
                        previous.unicode().is_some_and(char::is_whitespace)
                            || word_wrap_by_category && segment_end < line_len
                                && i.buffers.get(buf_id).is_some_and(|buffer| {
                                    let next = buffer.borrow().text.char_at(line_pos + segment_end);
                                    !word_wrap_categories_equal(previous, next)
                                })
                    })
                };
                let continuation_in_text = continuation_columns != 0 && !ends_line
                    && (if graphical { !plan.hard_break } else { !plan.newline_in_display && !word_boundary });
                if !graphical && continuation_in_text && bidi_display_reordering
                    && plan.visual.is_none() && y + 1 == content_bottom.min(body_bottom)
                {
                    let remaining = wrap_width.saturating_sub(rendered.visible_columns);
                    let next = metric_line.chars().nth(segment_end).and_then(EmacsChar::unicode);
                    if remaining > 0 && next.is_some_and(|ch| {
                        !ch.is_control() && display_char_width(ch) > remaining
                    }) {
                        // The bidi row records the first cell of a wide glyph before
                        // replacing the glyph with continuation markers. Motion still
                        // resumes at the deferred character on the next row.
                        terminal_redisplay_end = Some(visible_end.saturating_add(1).min(row_end));
                    }
                }
                let clipped_end = if terminal_painted.is_some() {
                    plan.visual.as_ref().is_some_and(|row| row.clipped_end)
                } else {
                    rendered.clipped_right
                };
                let truncated_on_right = truncation_columns > 0 && clipped_end;
                let truncated_on_left = truncation_columns > 0 && row_hscroll > 0
                    && row_end > line_pos;
                let mut left_indicator_style = fringe_style;
                let mut right_indicator_style = fringe_style;
                if let Some(marker) = &terminal_marker {
                    let style = marker.face.map_or(default_style, |face| {
                        fctx.face_value(i, &Value::Sym(face), 0).overlay_on(default_style)
                    });
                    if continuation_in_text || truncated_on_right {
                        if terminal_rtl {
                            let character = if marker.character == '\\' {
                                '/'
                            } else {
                                unicode_bidi_mirroring::get_mirrored(marker.character).unwrap_or(marker.character)
                            };
                            left_indicator = character.to_string();
                            left_indicator_style = style;
                        } else {
                            right_indicator = marker.character.to_string();
                            right_indicator_style = style;
                        }
                    }
                    if truncated_on_left {
                        if terminal_rtl {
                            right_indicator = marker.character.to_string();
                            right_indicator_style = style;
                        } else {
                            left_indicator = marker.character.to_string();
                            left_indicator_style = style;
                        }
                    }
                } else if continuation_in_text {
                    right_indicator = "\\".to_owned();
                }
                let overlay_arrow = overlay_arrows.iter().find(|(position, _)| {
                    if let Some(visual) = &plan.visual {
                        return position.checked_sub(line_pos).is_some_and(|index| {
                            visual.source_indices.binary_search(&index).is_ok()
                                || (ends_line && index == line_len)
                        });
                    }
                    !(plan.repeated_start && *position == segment_pos)
                        && !(plan.hard_break && *position == segment_pos + segment_len)
                        && *position >= segment_pos
                        && (*position < segment_pos.saturating_add(segment_len)
                            || (*position == segment_pos.saturating_add(segment_len)
                                && segment_end == line_len))
                });
                if let Some((_, arrow)) = overlay_arrow {
                    left_indicator = arrow.clone();
                    left_indicator_style = fringe_style;
                    if graphical {
                        remove_fringe_bitmap_at(&mut fringe_bitmaps, y, window_left);
                    }
                }
                if graphical {
                    let mut place_bitmap =
                        |indicator: &str,
                         position: FringeIndicatorPosition,
                         use_last_line_bitmaps: bool|
                         -> bool {
                            let Some(bitmaps) = fringe_indicator_bitmaps(i, buf_id, indicator)
                            else {
                                return false;
                            };
                            if matches!(
                                position,
                                FringeIndicatorPosition::Left
                            ) {
                                if fringe_left_cells > 0 {
                                    left_indicator.clear();
                                }
                                remove_fringe_bitmap_at(&mut fringe_bitmaps, y, window_left);
                                let bitmap = if use_last_line_bitmaps {
                                    bitmaps.left1.unwrap_or(bitmaps.left)
                                } else {
                                    bitmaps.left
                                };
                                if let Some(bitmap) = bitmap {
                                    place_fringe_bitmap(
                                        &mut screen_rows,
                                        &mut fringe_bitmaps,
                                        y,
                                        window_left,
                                        fringe_left_cells,
                                        fringe_left_pixels,
                                        frame_char_width,
                                        bitmap,
                                        fringe_style,
                                    );
                                }
                            }
                            if matches!(
                                position,
                                FringeIndicatorPosition::Right
                            ) {
                                if fringe_right_cells > 0 {
                                    right_indicator.clear();
                                }
                                remove_fringe_bitmap_at(&mut fringe_bitmaps, y, right_fringe_left);
                                let bitmap = if use_last_line_bitmaps {
                                    bitmaps.right1.unwrap_or(bitmaps.right)
                                } else {
                                    bitmaps.right
                                };
                                if let Some(bitmap) = bitmap {
                                    place_fringe_bitmap(
                                        &mut screen_rows,
                                        &mut fringe_bitmaps,
                                        y,
                                        right_fringe_left,
                                        fringe_right_cells,
                                        fringe_right_pixels,
                                        frame_char_width,
                                        bitmap,
                                        fringe_style,
                                    );
                                }
                            }
                            true
                        };
                    if continuation_indicator {
                        place_bitmap("continuation", FringeIndicatorPosition::Left, false);
                    }
                    if first_line
                        && last_line
                        && top_boundary_position != FringeIndicatorPosition::Hidden
                        && top_boundary_position == bottom_boundary_position
                    {
                        place_bitmap(
                            "top-bottom",
                            top_boundary_position,
                            last_line_without_newline,
                        );
                    } else {
                        if first_line {
                            place_bitmap("top", top_boundary_position, false);
                        }
                        if last_line {
                            place_bitmap(
                                "bottom",
                                bottom_boundary_position,
                                last_line_without_newline,
                            );
                        }
                    }
                    if scrolls_above {
                        place_bitmap("up", up_boundary_position, false);
                    }
                    if scrolls_below {
                        place_bitmap("down", down_boundary_position, false);
                    }
                    if empty_line_indicator {
                        place_bitmap("empty-line", FringeIndicatorPosition::Right, false);
                    }
                    if truncation_indicator {
                        place_bitmap("truncation", FringeIndicatorPosition::Right, false);
                    }
                    if let Some((_, arrow)) = overlay_arrow
                        && !arrow.is_empty()
                    {
                        place_bitmap("overlay-arrow", FringeIndicatorPosition::Left, false);
                    }
                }
                // The marker replaces the leading padding cell of the
                // number gutter rather than adding another cell to it.
                let marker_before_number = gutter_width > 0
                    && !graphical && fringe_left_cells == 0
                    && truncated_on_left && !terminal_rtl && overlay_arrow.is_none();
                let left_indicator_column = if marker_before_number {
                    gutter_left
                } else if fringe_left_cells == 0 {
                    content_left
                } else {
                    window_left
                };
                let left_indicator_width = if terminal_rtl && continuation_in_text && overlay_arrow.is_none() {
                    continuation_columns
                } else if (truncated_on_left && !terminal_rtl || terminal_rtl && truncated_on_right)
                    && overlay_arrow.is_none() {
                    truncation_columns
                } else if fringe_left_cells == 0 {
                    usize::from(content_width > 0)
                } else {
                    fringe_left_cells
                };
                let right_marker_columns = if terminal_rtl { if truncated_on_left { truncation_columns } else { 0 } }
                    else if continuation_in_text { continuation_columns }
                    else if truncated_on_right { truncation_columns } else { 0 };
                let right_indicator_column = if right_marker_columns > 0 {
                    content_left + content_width - right_marker_columns
                } else if fringe_right_cells == 0 {
                    content_left.saturating_add(content_width.saturating_sub(1))
                } else {
                    right_fringe_left
                };
                let right_indicator_width = if right_marker_columns > 0 {
                    right_marker_columns
                } else if fringe_right_cells == 0 {
                    usize::from(content_width > 0)
                } else {
                    fringe_right_cells
                };
                // User display specifications override automatic indicators.
                // The last specification encountered on each side wins.
                for left in [true, false] {
                    // GNU paints the overlay arrow over a left user bitmap.
                    if left && overlay_arrow.is_some() {
                        continue;
                    }
                    let Some(fringe) = rendered
                        .fringes
                        .iter()
                        .rev()
                        .find(|fringe| fringe.left == left)
                    else {
                        continue;
                    };
                    let (column, cells, pixels) = if left {
                        (window_left, fringe_left_cells, fringe_left_pixels)
                    } else {
                        (right_fringe_left, fringe_right_cells, fringe_right_pixels)
                    };
                    if cells == 0 {
                        continue;
                    }
                    let pixel_width = pixels.min(cells.saturating_mul(frame_char_width));
                    if let Some(bitmap) = super::fringe::get(fringe.bitmap) {
                        if let Some(row) = screen_rows.get_mut(y) {
                            for cell in row.iter_mut().skip(column).take(cells) {
                                *cell = ScreenCell::new(fringe_style);
                            }
                        }
                        fringe_bitmaps.push(GridFringeBitmap {
                            row: y,
                            column,
                            pixel_width,
                            bits: Arc::from(bitmap.rows),
                            align: bitmap.align,
                            repeat: bitmap.repeat,
                            style: fringe.style,
                        });
                    }
                }
                images.extend(rendered.images.iter().filter_map(|image| {
                    let column = content_left.saturating_add(image.column);
                    if column >= width {
                        return None;
                    }
                    Some(GridImage {
                        row: y,
                        column,
                        object_source: image.object_source,
                        pointer: image.pointer,
                        source: image.source.clone(),
                        index: image.index,
                        conversion: image.conversion,
                        transform_smoothing: image.transform_smoothing,
                        max_image_size,
                        width: image.width,
                        height: image.height,
                        intrinsic_width: image.intrinsic_width,
                        intrinsic_height: image.intrinsic_height,
                        map: image.map.clone(),
                        slice: image.slice,
                    })
                }));
                // The newline's face determines the background of the row tail.
                let end_pos = line_pos + line_len;
                let has_newline = (if plan.visual.is_some() { ends_line } else { segment_end == line_len })
                    && end_pos < row_end
                    && i.buffers.get(buf_id).is_some_and(|buffer| end_pos < buffer.borrow().zv);
                let row_widths = current_window_row_widths.get_mut(y.saturating_sub(content_top));
                let rtl_row = row_bidi_paragraph_direction == Some(GridBidiDirection::RightToLeft);
                rtl_tail = rtl_row.then_some(y.saturating_sub(content_top).saturating_add(1));
                let map_source_offsets = rendered.compositions.iter().any(|composition| {
                    composition.native.as_ref().is_some_and(|native| native.layout.layout.shaped.is_some())
                });
                let prefixed_order = plan.visual.as_ref()
                    .filter(|_| native_layout && (rendered.prefix_characters > 0 || map_source_offsets))
                    .zip(visual_direction)
                    .map(|(visual, direction)| rendered.visual_order_with_prefix(visual, direction, map_source_offsets));
                let visual_order = prefixed_order.as_deref().or_else(|| {
                    plan.visual.as_ref().map(|visual| visual.glyph_order.as_slice())
                });
                let direct_glyphs = (window_bidi_positions || (native_layout && rtl_row) || visual_order.is_some())
                    && rendered.stretches.is_empty() && rendered.images.is_empty()
                    && !rendered.text.chars().enumerate().any(|(index, character)| {
                        !character.is_ascii()
                            && matches!(bidi_class(character), BidiClass::AL | BidiClass::NSM)
                            && !(native_layout && row_bidi_paragraph_direction.is_some()
                                && (is_arabic_shaping_character(character) || native_combining_mark(character)))
                            && !contextual_clusters.iter().any(|cluster| cluster.characters.contains(&index))
                    });
                let native_tab_positions = plan.visual.as_ref().is_some_and(|row| row.paint_tabs);
                track_tab_rows |= native_tab_positions;
                let following_prefix_positions = track_tab_rows && !rtl_row
                    && rendered.prefix_characters > 0 && rendered.stretches.is_empty() && rendered.images.is_empty();
                let bidi_positions = native_tab_positions || following_prefix_positions
                    || direct_glyphs && window_bidi_positions;
                let align_rtl = (direct_glyphs || native_tab_positions) && native_layout && rtl_row;
                let native_composition_positions = rendered.compositions.iter().any(|composition| composition.native.is_some());
                track_following_rows |= rendered.compositions.iter().any(|composition| {
                    composition.native.as_ref().is_some_and(|native| {
                        native.source_index.is_none() || native.layout.layout.shaped.is_some()
                    })
                }) || native_layout && rendered.display_text;
                let track_native_glyphs = native_layout && rendered.text.chars()
                    .take(rendered.padding_char_start).any(|character| !character.is_ascii());
                let native_word_wrapped = !word_boundaries.is_empty();
                track_following_rows |= track_native_glyphs || native_word_wrapped || native_tab_positions;
                let track_source_positions = native_composition_positions
                    || ((track_following_rows || track_native_glyphs)
                        && capture.as_ref().is_some_and(|capture| capture.glyph_positions.is_some()));
                let trailing_glyph = (ends_line || native_layout && plan.newline_in_display)
                    && (native_layout || rendered.visible_columns < content_width || !contextual_clusters.is_empty());
                if row_widths.is_some() || !rendered.stretches.is_empty() || track_source_positions
                    || bidi_positions || align_rtl || visual_order.is_some() {
                    let widths = rendered.pixel_widths(
                        i,
                        &frame,
                        &fctx,
                        frame_char_width,
                        text_pixel_width,
                        gutter_width,
                        trailing_glyph,
                        row_bidi_paragraph_direction,
                        &contextual_clusters,
                        visual_order,
                    );
                    if let Some(row_widths) = row_widths {
                        *row_widths = widths.extents;
                        if right_marker_columns > 0 {
                            row_widths.0 = row_widths.0.saturating_add(right_marker_columns.saturating_mul(frame_char_width));
                        }
                    }
                    if align_rtl && let Some((_, right)) = native_text_edges {
                        let positions = rendered.rtl_glyph_positions(
                            &widths.advances, right - pixelwise_x_offset, &contextual_clusters, visual_order,
                        );
                        bidi_cell_positions.push((y, content_left, positions));
                    } else if let Some(order) = visual_order && let Some((left, _)) = native_text_edges {
                        let origin = left + gutter_width.saturating_mul(frame_char_width) as i128 - pixelwise_x_offset;
                        let positions = rendered.grid_glyph_positions(&widths.advances, origin, order);
                        bidi_cell_positions.push((y, content_left, positions));
                    }
                    if (bidi_positions || !rendered.stretches.is_empty() || track_source_positions)
                        && let Some(positions) = capture.as_mut().and_then(|capture| capture.glyph_positions.as_deref_mut())
                    {
                        let baseline = *font_baseline.get_or_insert_with(|| {
                            Baseline::native(i, fb.id, &font_at_style(&fctx, default_style), frame_char_height)
                        });
                        let boundary = buffer_position(segment_len);
                        let boundary_after_string = native_layout && plan.hard_break
                            && plan.continuing_replacement.is_none() && !plan.include_end_boundary
                            && boundary.checked_sub(1).and_then(|previous| display_replacement_span(wf.as_ref()?, previous))
                                .is_some_and(|(start, end, display)| end == boundary && display.is_text()
                                    && !native_compositions.contains_key(&start));
                        let source_end = if track_source_positions && plan.visual.is_none() {
                            let overflow = native_composition_positions && !wrap_lines
                                && widths.extents.0 > text_pixel_width + gutter_width.saturating_mul(frame_char_width);
                            if overflow { line_pos + line_len + 1 }
                            else { boundary.min(visible_end) + usize::from(ends_line || boundary_after_string) }
                        } else {
                            (if plan.visual.is_some() { boundary } else { boundary.min(visible_end) }) + 1
                        };
                        let row = y.saturating_sub(content_top);
                        let source = segment_pos..source_end;
                        let gutter = gutter_width.saturating_mul(frame_char_width);
                        let visual_geometry = plan.visual.as_ref().map(|visual| {
                            let padding_source = if visual.word_break {
                                visual.glyph_order.last().map(|&index| visual.source_indices[index])
                            } else {
                                visual.next_source
                            };
                            let padding_composition = if rtl_row && visual.word_break {
                                visual.glyph_order.iter().rev()
                                    .map(|&index| visual.source_indices[index])
                                    .find(|&source| {
                                        source_characters.as_ref()
                                            .and_then(|characters| characters.get(source))
                                            .and_then(|character| character.unicode())
                                            .is_some_and(|character| !matches!(character, ' ' | '\t'))
                                    })
                                    .and_then(|source| native_compositions.get(&(line_pos + source)))
                                    .filter(|composition| composition.layout.shaped.is_some())
                            } else {
                                None
                            };
                            let padding_height = if let Some(composition) = padding_composition {
                                Some(composition.vertical().height())
                            } else if rtl_row
                                && let Some(next) = padding_source
                                && let Some(character) = source_characters.as_ref()
                                    .and_then(|characters| characters.get(next))
                                    .and_then(|character| character.unicode())
                                && let Some(faces) = wf.as_ref()
                            {
                                let style = style_at_pos(i, &mut fctx, faces, line_pos + next);
                                let key = FontGlyphKey { character, style: font_at_style(&fctx, style) };
                                native_glyph_extents(i, &frame, frame_font_metrics, &mut rtl_font_metrics, key)
                                    .map(LineExtents::height)
                            } else {
                                None
                            };
                            let word_wrap_y_offset = if let Some(previous) = previous_visual_extents
                                && let Some(overflow) = &visual.word_wrap_overflow
                                && let Some(characters) = &source_characters
                                && let Some(faces) = &wf
                            {
                                let mut trial = previous;
                                for &source in &overflow.omitted_glyphs {
                                    let metrics = line_clusters.iter()
                                        .find(|cluster| cluster.characters.start == source)
                                        .map(|cluster| cluster.vertical)
                                        .or_else(|| {
                                            let character = characters.get(source)?.unicode()?;
                                            let style = style_at_pos(i, &mut fctx, faces, line_pos + source);
                                            let key = FontGlyphKey { character, style: font_at_style(&fctx, style) };
                                            native_glyph_extents(
                                                i, &frame, frame_font_metrics, &mut rtl_font_metrics, key,
                                            )
                                        });
                                    if let Some(metrics) = metrics {
                                        trial.include(metrics);
                                    }
                                }
                                trial.height().saturating_sub(previous.height())
                            } else {
                                0
                            };
                            let count = segment_len + usize::from(ends_line);
                            VisualRowPositions {
                                row: visual,
                                glyph_order: visual_order.expect("visual glyph order"),
                                buffer_positions: (0..count).map(buffer_position).collect(),
                                line_start: line_pos,
                                prefix_position: if continuation_row {
                                    line_pos + visual.leading_source()
                                } else {
                                    line_pos
                                },
                                rtl_padding_height: padding_height,
                                word_wrap_y_offset,
                                left_fringe: fringe_left_pixels > 0,
                            }
                        });
                        let glyph_vertical = |character, style| {
                            let font = font_at_style(&fctx, style);
                            let tab = character == '\t';
                            let character = if tab { ' ' } else { character };
                            if tab && font != font_at_style(&fctx, default_style)
                                && let Some(vertical) = static_composition::display_font_line(i, &fctx, character, style)
                            {
                                return vertical;
                            }
                            let key = FontGlyphKey { character, style: font };
                            frame_font_metrics.and_then(|metrics| metrics.glyph_line_metrics.get(&key))
                                .map(|&(ascent, descent)| LineExtents { ascent, descent })
                                .or_else(|| rtl_font_metrics.get(&key).copied().flatten())
                                .unwrap_or_else(|| GlyphHeight::Ordinary(frame_char_height).vertical(baseline))
                        };
                        let mut positions_for_row = if bidi_positions
                            && (!native_composition_positions || rtl_row || map_source_offsets && plan.visual.is_some())
                        {
                            let (positions, extents) = rendered.bidi_glyph_positions(
                                row, source, &widths.advances, text_pixel_width, gutter,
                                frame_char_width, row_bidi_paragraph_direction, widths.trailing_glyph,
                                row_height, baseline, &contextual_clusters, visual_geometry,
                                glyph_vertical,
                            );
                            previous_visual_extents = Some(extents);
                            positions
                        } else {
                            previous_visual_extents = None;
                            rendered.glyph_positions(
                                i, row, source, &widths.advances, gutter,
                                frame_char_width, baseline, row_height, track_source_positions,
                                native_word_wrapped, glyph_vertical,
                            )
                        };
                        if native_layout && !plan.newline_in_display
                            && let Some(index) = plan.continuing_replacement
                            && !(plan.repeated_start && index == range.start)
                            && let Some(faces) = &wf
                        {
                            let position = line_pos + index;
                            if let Some((start, end, display)) = display_replacement_span(faces, position)
                                && start == position && end - start > 1 && display.is_text()
                                && !native_compositions.contains_key(&start)
                                && let Some(mut glyph) = positions_for_row.glyph_at_position(start)
                            {
                                let style = style_at_pos(i, &mut fctx, faces, start);
                                glyph.x = display.text_end_pixel(
                                    i, &fctx, style, glyph.x.max(0) as usize, frame_char_width, tab_width,
                                ) as i128;
                                positions_for_row.interior_of_display_string = Some((start + 1..end, glyph));
                            }
                        }
                        if !ends_line && !rtl_row
                            && let Some((&start, _)) = native_compositions.iter().find(|(start, composition)| {
                                composition.layout.shaped.is_some() && **start + composition.length == boundary
                            })
                            && let Some(glyph) = positions_for_row.glyph_at_position(start)
                        {
                            positions_for_row.composition_boundary =
                                Some((glyph.x + glyph.width as i128, boundary, row_height));
                        }
                        positions.push(positions_for_row);
                    }
                    stretch_cells.extend(widths.stretches.into_iter().map(|stretch| {
                        (
                            y,
                            content_left + stretch.columns.start,
                            content_left + stretch.columns.end,
                            content_left + content_width,
                            stretch.width,
                        )
                    }));
                }
                if has_newline
                    && let Some(wf) = &wf
                {
                    let mut tail = style_at_pos(i, &mut fctx, wf, end_pos);
                    if tail.extend {
                        // Synthetic cells keep the grid's base font metrics.
                        tail.box_style = None;
                        tail.font_family = None;
                        tail.font_weight = None;
                        tail.font_width = None;
                        tail.font_height = None;
                        tail.fg = None;
                        tail.tty_fg = None;
                        tail.bold = false;
                        tail.italic = false;
                        tail.underline = false;
                        tail.overline = false;
                        tail.strike = false;
                        tail.inverse = false;
                        tail.extend = false;
                        let padding = rendered.visible_columns.min(content_width);
                        rendered.cell_attrs[padding..content_width].fill(tail);
                        rendered.char_attrs[rendered.padding_char_start..].fill(tail);
                    }
                }
                if let Some(point_index) = point_index
                    && content_width > 0
                {
                    let point_col = rendered
                        .source_columns
                        .get(point_index)
                        .copied()
                        .unwrap_or(0);
                    let col = point_col
                        .saturating_sub(row_hscroll)
                        .min(content_width - 1);
                    let byte_index = if pixel_width_line || terminal_painted.is_some() {
                        rendered
                            .source_offsets
                            .get(point_index)
                            .copied()
                            .unwrap_or(rendered.text.len())
                    } else if point_col < row_hscroll {
                        0
                    } else if point_col.saturating_sub(row_hscroll) >= content_width {
                        rendered.cell_offsets[content_width - 1]
                    } else {
                        rendered
                            .source_offsets
                            .get(point_index)
                            .copied()
                            .unwrap_or(rendered.text.len())
                    };
                    let point_visible = pixel_width_line || terminal_painted.is_some()
                        || (point_col >= row_hscroll
                            && point_col.saturating_sub(row_hscroll) < content_width);
                    let hide_cursor = hide_offscreen_cursor && !point_visible;
                    let col = terminal_painted.as_ref().map_or(col, |row| row.column_at(byte_index));
                    if selected_frame && selected_window && !hide_cursor {
                        selected_cursor = Some((y, content_left, col, byte_index));
                    }
                    if !hide_cursor
                        && let Some(cursor_style) = cursor_style
                    {
                        let mut shape = cursor_style.shape;
                        if shape == GridCursorShape::Block
                            && point_visible
                            && let Some(image) = rendered
                                .images
                                .iter()
                                .find(|image| image.column == col)
                        {
                            let large_masked_image = cursor_style.box_size.is_some_and(|size| {
                                let (width, height) = image.cursor_dimensions();
                                let size = size as f64;
                                image.masked
                                    && (width.is_some_and(|width| width > size)
                                        || height.is_some_and(|height| height > size))
                            });
                            if large_masked_image {
                                shape = GridCursorShape::Hollow;
                            }
                        }
                        let stretch = segment_text.chars().nth(point_index).and_then(|ch| {
                            let ch = ch.unicode().unwrap_or('\u{fffd}');
                            let char_width = if ch == '\t' {
                                tab_width - point_col % tab_width
                            } else {
                                display_char_width(ch)
                            };
                            let stretchable = if ch.is_whitespace() {
                                stretch_cursor && char_width > 1
                            } else {
                                char_width > 1
                            };
                            (point_col >= row_hscroll
                                && point_col.saturating_sub(row_hscroll) < content_width
                                && stretchable)
                                .then(|| rendered.source_offsets.get(point_index + 1).copied())
                                .flatten()
                        });
                        positioned_cursors.push((
                            GridCursor {
                                window_id,
                                row: y,
                                column: col,
                                index: byte_index,
                                after_index: stretch,
                                shape,
                                thickness: cursor_style.thickness,
                                color: cursor_color,
                                selected: selected_frame && selected_window,
                            },
                        content_left,
                        ));
                    }
                }
                if !graphical && record_formatted_lines
                    && let Some(painted) = terminal_painted.as_ref()
                {
                    let mut columns: Vec<_> = rendered.source_offsets.iter().take(segment_len)
                        .enumerate()
                        .map(|(index, byte)| {
                            let (column, cell_width) = painted.cell_at(*byte);
                            TtyDisplayColumn {
                                column: (content_left + column) as i128,
                                source: buffer_position(index),
                                cursor_offset: if terminal_rtl { cell_width.saturating_sub(1) as i128 } else { 0 },
                            }
                        })
                        .collect();
                    let marker = if terminal_rtl {
                        left_indicator_column
                    } else {
                        right_indicator_column
                    };
                    let visual = plan.visual.as_ref().expect("painted terminal row");
                    if terminal_rtl && truncated_on_left {
                        columns.extend(visual.terminal_hscrolled_sources.iter().map(
                            |&(source, distance)| {
                                TtyDisplayColumn {
                                    column: (right_indicator_column + distance) as i128,
                                    source: line_pos + source,
                                    cursor_offset: 0,
                                }
                            },
                        ));
                    }
                    let truncated = truncated_on_right.then_some(&visual.terminal_truncated_sources)
                        .filter(|sources| !sources.is_empty());
                    let marker_end = if terminal_rtl {
                        columns.iter().map(|cell| cell.column as usize).min()
                            .unwrap_or(marker + 1).max(marker + 1)
                    } else {
                        marker + 1
                    };
                    let first_clipped_column = marker_end as i128 - 1;
                    let clipped_tail_column = if terminal_rtl && marker_end > marker + 1 {
                        first_clipped_column - visual.terminal_truncated_width as i128
                    } else {
                        marker as i128
                    };
                    if let Some(sources) = truncated {
                        columns.extend(sources.iter().enumerate().map(|(index, source)| {
                            TtyDisplayColumn {
                                column: if index == 0 { first_clipped_column } else { clipped_tail_column },
                                source: line_pos + source,
                                cursor_offset: 0,
                            }
                        }));
                    }
                    if ends_line {
                        let end = truncated.map_or_else(
                            || (content_left + painted.column_at(usize::MAX)) as i128,
                            |_| clipped_tail_column,
                        );
                        columns.push(TtyDisplayColumn {
                            column: end,
                            source: line_pos + line_len,
                            cursor_offset: 0,
                        });
                    }
                    let indicator_source = truncated.and_then(|sources| sources.first().copied())
                        .or_else(|| continuation_in_text.then_some(visual.next_source).flatten());
                    columns.sort_by_key(|cell| cell.column);
                    tty_display_rows.push(TtyDisplayRow {
                        row: y,
                        right: content_left.saturating_add(content_width),
                        continues: false,
                        truncation_column: None,
                        truncated_positions: None,
                        right_to_left: terminal_rtl,
                        indicator_hit: indicator_source.map(|source| (marker..marker_end, line_pos + source)),
                        columns,
                        objects: Vec::new(),
                    });
                } else if !graphical && record_formatted_lines
                    && (!rendered.object_hits.is_empty() || (truncated_on_right && !terminal_rtl))
                {
                    let origin = content_left.saturating_add(prefix_width);
                    let scroll_origin = prefix_width + if terminal_levels.is_some() { 0 } else { row_hscroll };
                    let truncation_column = (truncated_on_right && !terminal_rtl)
                        .then_some(right_indicator_column);
                    let (columns, truncated_positions) = if rendered.object_hits.is_empty() {
                        let truncation_offset = scroll_origin.saturating_add(text_width);
                        let first_clipped = rendered.source_columns.iter()
                            .position(|column| *column >= truncation_offset)
                            .map_or(visible_end, buffer_position);
                        (Vec::new(), Some(first_clipped..=line_pos.saturating_add(line_len)))
                    } else {
                        (rendered.source_columns.iter().enumerate()
                            .map(|(index, column)| {
                                TtyDisplayColumn {
                                    column: origin as i128 + *column as i128 - scroll_origin as i128,
                                    source: buffer_position(index),
                                    cursor_offset: 0,
                                }
                            })
                            .collect(), None)
                    };
                    let objects = rendered.object_hits.iter().copied()
                        .filter_map(|mut hit| {
                            if hit.clipped {
                                hit.left = truncation_column?;
                                hit.right = hit.left.saturating_add(1);
                            } else {
                                hit.left = hit.left.saturating_add(origin);
                                hit.right = hit.right.saturating_add(origin);
                            }
                            hit.buffer_offset = buffer_position(hit.buffer_offset);
                            Some(hit)
                        })
                        .collect();
                    tty_display_rows.push(TtyDisplayRow {
                        row: y,
                        right: origin.saturating_add(text_width),
                        continues: plan.hard_break,
                        truncation_column,
                        truncated_positions,
                        right_to_left: false,
                        indicator_hit: None,
                        columns,
                        objects,
                    });
                }
                if let Some(snapshot) = input.as_mut() {
                    // HSCROLL makes the source byte offsets of hidden
                    // characters tie with the first visible character.
                    // Skip that hidden prefix when resolving mouse hits.
                    let scroll_origin = row_hscroll.saturating_add(prefix_width);
                    let first_visible_source = rendered
                        .source_columns
                        .windows(2)
                        .position(|columns| {
                            columns[0] >= scroll_origin || columns[1] > scroll_origin
                        })
                        .unwrap_or_else(|| rendered.source_columns.len().saturating_sub(1));
                    let source_positions = plan.visual.as_ref().map(|_| {
                        (0..segment_len + usize::from(ends_line)).map(buffer_position).collect::<Vec<_>>()
                    });
                    snapshot.add_hit_test_row(
                        i,
                        y,
                        buf_id,
                        segment_pos,
                        ends_line,
                        rendered.source_offsets.clone(),
                        source_positions.clone(),
                        plan.visual.as_ref().map(|_| buffer_position(segment_len)),
                        first_visible_source,
                        Some(window_id),
                        content_left,
                        content_left.saturating_add(content_width),
                        content_left,
                        rendered.object_hits.clone(),
                    );
                    if selected_window && snapshot.buffer_id == buf_id {
                        let row_index = snapshot.rows.len();
                        snapshot.rows.push(GridInputRow {
                            row: y,
                            buffer_start: segment_pos,
                            source_offsets: rendered.source_offsets.clone(),
                            source_positions,
                            source_aliases: plan.visual.as_ref()
                                .map_or_else(Vec::new, |visual| visual.buffer_aliases(line_pos)),
                        });
                        input_screen_lefts.push((row_index, content_left));
                    }
                }
                if let Some(painted) = terminal_painted {
                    painted.place(&mut screen_rows[y], content_left);
                } else {
                    place_rendered_row(&mut screen_rows[y], content_left, &rendered);
                }
                place_fringe_glyph(
                    &mut screen_rows,
                    y,
                    left_indicator_column,
                    left_indicator_width,
                    &left_indicator,
                    left_indicator_style,
                );
                place_fringe_glyph(
                    &mut screen_rows,
                    y,
                    right_indicator_column,
                    right_indicator_width,
                    &right_indicator,
                    right_indicator_style,
                );
                if !bidi_display_reordering && content_width > 0 {
                    bidi_disabled_cell_ranges.push((
                        y,
                        content_left,
                        content_left.saturating_add(content_width).min(width),
                    ));
                }
                if let Some(direction) = row_bidi_paragraph_direction
                    && content_width > 0
                {
                    bidi_paragraph_cell_ranges.push((
                        y,
                        content_left,
                        content_left.saturating_add(content_width).min(width),
                        direction,
                    ));
                }
                if (!wrap_lines || segment_start == 0)
                    && let Some((indicator_column, character, style)) = fill_column_indicator
                    && indicator_column >= row_hscroll
                {
                    let visible_column = indicator_column - row_hscroll;
                    if visible_column < content_width {
                        let column = content_left.saturating_add(visible_column);
                        if screen_rows[y]
                            .get(column)
                            .is_some_and(|cell| !cell.occupied)
                        {
                            fill_column_indicators.push(GridFillColumnIndicator {
                                row: y,
                                column,
                                character,
                                style,
                            });
                        }
                    }
                }
                screen_row += 1;
            }
        }
        let blank_end = content_bottom.min(body_bottom);
        if let Some(first_empty) = rtl_tail
            && let Some(tail) = current_window_row_widths.get_mut(first_empty..)
        {
            let width = text_pixel_width.saturating_add(gutter_width.saturating_mul(frame_char_width));
            tail.fill((width, width.saturating_sub(frame_char_width)));
        }
        if native_layout && screen_row < blank_end {
            let prefix = prefix_value_at_pos(i, buf_id, &Value::Window(w.clone()), buffer_zv, "line-prefix");
            if nonempty_display_string(&prefix)
                && let Some(replacement) = display_value_replacement(
                    i, &mut fctx, &prefix, buf_id, buffer_zv, default_style.font_height.unwrap_or(140), false, None,
                ).filter(DisplayReplacement::is_text)
            {
                let columns = replacement.columns_after(0, tab_width, frame_char_width).min(content_width);
                let rendered = render_display_prefix(&replacement, columns, frame_char_width, tab_width, default_style, true, true);
                let (height, text_offset) = rendered.styled_line_metrics(
                    i, &frame, &fctx, default_style, frame_char_height, &mut font_heights,
                    frame_font_metrics, &mut rtl_font_metrics, &[], &mut font_baseline,
                );
                let height = height.saturating_add(default_line_spacing);
                let direction = rtl_tail.map(|_| GridBidiDirection::RightToLeft);
                let widths = rendered.pixel_widths(
                    i, &frame, &fctx, frame_char_width, text_pixel_width, gutter_width,
                    columns < content_width, direction, &[], None,
                );
                for row in screen_row..blank_end {
                    if direction.is_some() && let Some((_, right)) = native_text_edges {
                        let positions = rendered.rtl_glyph_positions(
                            &widths.advances, right - pixelwise_x_offset, &[], None,
                        );
                        bidi_cell_positions.push((row, content_left, positions));
                    }
                    place_rendered_row(&mut screen_rows[row], content_left, &rendered);
                    row_heights[row] = row_heights[row].max(height);
                    let row_index = row - content_top;
                    current_window_row_heights[row_index] = height;
                    current_window_row_text_offsets[row_index] = text_offset;
                    if let Some(row_width) = current_window_row_widths.get_mut(row_index) {
                        *row_width = widths.extents;
                    }
                    for composition in &rendered.compositions {
                        pending_compositions.push((
                            row, content_left + composition.column, composition.components.clone(), composition.style,
                            composition.native.as_ref().map(|native| native.layout.layout.clone()),
                            font_baseline.map_or(0, |baseline| baseline.ascent),
                        ));
                    }
                    stretch_cells.extend(widths.stretches.iter().map(|stretch| (
                        row, content_left + stretch.columns.start, content_left + stretch.columns.end,
                        content_left + content_width, stretch.width,
                    )));
                }
            }
        }
        if indicate_empty_lines && fringe_right_cells > 0 {
            let empty_line_bitmaps = if graphical {
                fringe_indicator_bitmaps(i, buf_id, "empty-line")
            } else {
                None
            };
            for row in screen_row..content_bottom.min(body_bottom) {
                if let Some(bitmaps) = empty_line_bitmaps {
                    remove_fringe_bitmap_at(&mut fringe_bitmaps, row, right_fringe_left);
                    if let Some(bitmap) = bitmaps.right {
                        place_fringe_bitmap(
                            &mut screen_rows,
                            &mut fringe_bitmaps,
                            row,
                            right_fringe_left,
                            fringe_right_cells,
                            fringe_right_pixels,
                            frame_char_width,
                            bitmap,
                            fringe_style,
                        );
                    }
                } else {
                    place_fringe_glyph(
                        &mut screen_rows,
                        row,
                        right_fringe_left,
                        fringe_right_cells,
                        "·",
                        fringe_style,
                    );
                }
            }
        }
        let (tick, buffer_len) = i
            .buffers
            .get(buf_id)
            .map(|b| {
                let b = b.borrow();
                (b.text.mod_tick.get(), b.text.len())
            })
            .unwrap_or((0, 0));
        let redisplay_end = terminal_redisplay_end.map_or(visible_end, |end| end.max(visible_end));
        if measuring_window_end {
            if let Some(end) = capture.as_deref_mut().and_then(|capture| capture.window_end.as_deref_mut())
            {
                *end = redisplay_end;
            }
        } else {
            let mut window = w.borrow_mut();
            window.redisplay_end = Some((buf_id, tick, start, redisplay_end));
            if record_formatted_lines {
                window.last_display_end = Some((buf_id, buffer_len.saturating_sub(redisplay_end)));
            }
        }
        let mode_point = i.buffers.get(buf_id).map_or(0, |buffer| {
            let bb = buffer.borrow();
            (if use_buffer_point {
                bb.point()
            } else {
                w.borrow().point()
            })
            .clamp(bb.begv, bb.zv)
        });
        let mode_context = mode_line_context(
            i, buf_id, mode_point, start, redisplay_end, tab_width, &w,
        );
        let fringes_outside_margins = fringes.is_some_and(|(_, _, outside, _)| outside);
        let scroll_bar = vertical_scroll_side.map(|on_left| (on_left, scroll_width.unwrap_or(0)));
        let formatted_width = native_window_edges.map_or_else(
            || window_width.saturating_mul(mode_context.cell_width),
            |(left, _, right, _)| {
                let scroll_width = scroll_bar.map_or(0, |(_, pixels)| pixels);
                (right - left - window_right_divider as i128 - scroll_width as i128).max(0) as usize
            },
        );
        let formatted_geometry = FormattedRowGeometry {
            area: GridWindowTextPixels::new(
                0,
                (0, 0, formatted_width as i128, 0),
                (fringe_left_pixels as i128, fringe_right_pixels as i128),
                (
                    (margin_left * mode_context.cell_width) as i128,
                    (margin_right * mode_context.cell_width) as i128,
                ),
                fringes_outside_margins,
            ),
            fringes_outside_margins,
            scroll_bar,
        };
        let mut formatted_lines =
            ((native_layout || !graphical) && record_formatted_lines)
                .then(super::FormattedWindowLines::default);
        let mut auxiliary_row = window_top;
        if tab_line_enabled && auxiliary_row < content_top {
            let _ = place_formatted_window_row(
                i,
                &mut fctx,
                wf.as_ref(),
                &mut screen_rows,
                auxiliary_row,
                window_left,
                window_width,
                tab_width,
                buf_id,
                &tab_line_format,
                &mode_context,
                formatted_geometry,
                "tab-line",
                formatted_row_mouse_column(
                    mouse_position,
                    window_id,
                    buf_id,
                    auxiliary_row,
                    MouseArea::TabLine,
                ),
                &mut help_echoes,
                &mut pointer_regions,
                &mut stretch_cells,
                formatted_lines.as_mut().map(|lines| &mut lines.tab),
            );
            tab_lines.push(GridTabLine {
                window_id,
                buffer_id: buf_id,
                row: auxiliary_row,
                left: window_left,
                width: window_width,
            });
            auxiliary_row += 1;
        }
        if header_line_enabled && auxiliary_row < content_top {
            let _ = place_formatted_window_row(
                i,
                &mut fctx,
                wf.as_ref(),
                &mut screen_rows,
                auxiliary_row,
                window_left,
                window_width,
                tab_width,
                buf_id,
                &header_line_format,
                &mode_context,
                formatted_geometry,
                "header-line",
                formatted_row_mouse_column(
                    mouse_position,
                    window_id,
                    buf_id,
                    auxiliary_row,
                    MouseArea::HeaderLine,
                ),
                &mut help_echoes,
                &mut pointer_regions,
                &mut stretch_cells,
                formatted_lines.as_mut().map(|lines| &mut lines.header),
            );
            header_lines.push(GridHeaderLine {
                window_id,
                buffer_id: buf_id,
                row: auxiliary_row,
                left: window_left,
                width: window_width,
            });
        }
        // Mode line.
        let my = content_bottom;
        if mode_line_enabled && my < body_bottom {
            // GNU draws mode lines under `mode-line-active' on the
            // selected window, `mode-line-inactive' elsewhere — both
            // resolve through `mode-line' (inverse on a mono tty).
            // An unresolved (pre-faces.el) mode-line face falls back
            // to plain inverse so the row still reads as a divider.
            let ml_name = if selected_frame && selected_window {
                "mode-line-active"
            } else {
                "mode-line-inactive"
            };
            let buffer_name_range = place_formatted_window_row(
                i,
                &mut fctx,
                wf.as_ref(),
                &mut screen_rows,
                my,
                window_left,
                window_width,
                tab_width,
                buf_id,
                &mode_line_format,
                &mode_context,
                formatted_geometry,
                ml_name,
                formatted_row_mouse_column(
                    mouse_position,
                    window_id,
                    buf_id,
                    my,
                    MouseArea::ModeLine,
                ),
                &mut help_echoes,
                &mut pointer_regions,
                &mut stretch_cells,
                formatted_lines.as_mut().map(|lines| &mut lines.mode),
            );
            mode_lines.push(crate::frontend::GridModeLine {
                window_id,
                buffer_id: buf_id,
                row: my,
                left: window_left,
                width: window_width,
                buffer_name_range,
                native_window_edges: native_window_edges.map(|(left, top, right, bottom)| {
                    (left, top, right - window_right_divider as i128,
                        bottom - window_bottom_divider as i128)
                }),
            });
            mode_rows.push(my);
        }
        if let Some(formatted_lines) = formatted_lines {
            w.borrow_mut().formatted_lines = formatted_lines;
        }
        if !graphical && record_formatted_lines && !deferred_terminal_resize {
            w.borrow_mut().tty_display_rows = (buf_id, tty_display_rows);
        }
        window_row_heights.push(GridWindowRowHeights {
            window_id,
            top: content_top,
            heights: current_window_row_heights,
            text_offsets: current_window_row_text_offsets,
        });
        if let Some(widths) = capture.and_then(|capture| capture.widths.as_deref_mut())
        {
            *widths = current_window_row_widths;
        }
    }
    // Render visible minibuffer lines at the bottom of the frame. When
    // sourced from the minibuffer buffer, styles and input positions keep
    // offsets relative to the full buffer.
    let mini_visible_rows = minibuffer_text_height.min(mini_rows.len());
    let mini_point = if mini_styled.is_some() {
        mini_buf
            .as_ref()
            .map(|buffer| buffer.borrow().point())
            .unwrap_or(mini_characters.len())
    } else {
        mini_characters.len()
    };
    let display_cursor_row = tty_minibuffer.and_then(|_| {
        mini_rows.iter().position(|row| row.marks_cursor_at(mini_point))
    });
    let point_row = display_cursor_row.or_else(|| mini_rows
        .iter()
        .position(|row| {
            let range = &row.range;
            (mini_point >= range.start && mini_point < range.end)
                || (range.start == range.end && mini_point == range.start && !row.continues())
                || (mini_point == range.end && !row.continues()
                    && (range.end == mini_characters.len()
                        || mini_characters
                            .get(range.end)
                            .is_some_and(|character| character.unicode() == Some('\n'))))
        }))
        .unwrap_or_else(|| mini_rows.len().saturating_sub(1));
    let max_first_row = mini_rows.len().saturating_sub(mini_visible_rows);
    let first_row_showing_point = point_row
        .saturating_sub(mini_visible_rows.saturating_sub(1))
        .min(max_first_row);
    let mini_first_row = tty_minibuffer.map_or(first_row_showing_point, |window| {
        let start = window.borrow().start();
        let previous_row = mini_rows.partition_point(|row| row.range.start <= start)
            .saturating_sub(1);
        // Leave the active minibuffer's viewport in place whenever it
        // already contains point. Only scroll far enough to reveal point.
        previous_row.clamp(first_row_showing_point, point_row.min(max_first_row))
    });
    let minibuffer_range = mini_rows.get(mini_first_row)
        .zip(mini_visible_rows.checked_sub(1)
            .and_then(|last| mini_rows.get(mini_first_row + last)))
        .map(|(first, last)| {
            let end = last.continuation.unwrap_or(last.range.end);
            let newline = mini_characters.get(end)
                .is_some_and(|character| character.unicode() == Some('\n'));
            first.range.start..end + usize::from(newline)
        });
    if let (Some(window), Some(range), Some(capture)) =
        (tty_minibuffer, &minibuffer_range, row_capture.as_mut())
        && capture.window_id == window.borrow().id
        && let Some(end) = capture.window_end.as_deref_mut()
    {
        *end = range.end;
    }
    let mut tty_minibuffer_rows = Vec::new();
    let mini_top = rows.len().saturating_sub(mini_height);
    if let Some((window_id, buffer_id, bar_height, _, thumb_start, thumb_size, max_offset)) =
        minibuffer_scroll_bar
    {
        let index = scroll_bars.len();
        scroll_bars.push(GridScrollBar {
            window_id,
            buffer_id,
            orientation: GridScrollBarOrientation::Horizontal,
            text_width: width,
            style: scroll_bar_style,
            left: 0,
            top: mini_top
                .saturating_add(minibuffer_text_height)
                .saturating_mul(frame_char_height),
            width: width.saturating_mul(frame_char_width),
            height: bar_height,
            thumb_start,
            thumb_size,
            max_offset,
        });
        pending_scrollbar_geometry.push(PendingScrollBarGeometry::Horizontal {
            index,
            row: mini_top.saturating_add(minibuffer_text_height),
            subtract_bar_height: false,
        });
    }
    if i.minibuf_level > 0 && mini_height > 0 && let Some(minibuffer) = &fb.minibuffer {
        window_text_areas.push(GridWindowTextArea {
            window_id: minibuffer.borrow().id,
            left: 0,
            top: mini_top,
            width,
            rows: minibuffer_text_height,
            left_fringe: 0,
            right_fringe: 0,
            text_left: 0,
            text_width: width,
            left_margin: 0,
            right_margin: 0,
            native_pixels: None,
        });
    }
    if let Some(menu) = &i.gui_popup_menu
        && menu.position.frame_id == fb.id
        && let Some(minibuffer) = &fb.minibuffer
        && matches!(menu.position.anchor,
            super::PopupMenuAnchor::Window(id) | super::PopupMenuAnchor::TextArea(id)
                if id == minibuffer.borrow().id)
    {
        let position = &menu.position;
        popup_pixel_position = Some((
            position.x,
            (mini_top.saturating_mul(frame_char_height) as i128).saturating_add(position.y),
        ));
    }
    if mini_visible_rows > 0 {
        let mini_window_value = tty_minibuffer.map_or(Value::Nil, |window| Value::Window(window.clone()));
        let wf = mini_styled.map(|buffer| {
            window_faces(i, &mut fctx, buffer, &mini_window_value, mouse_position)
        });
        if let (Some(position), Some(buffer)) = (mouse_position, mini_buf.as_ref())
            && position.buffer_id == buffer.borrow().id
            && position.area.is_none()
        {
            hover_cursor = Some(grid_pointer_shape(
                i,
                wf.as_ref().and_then(|faces| faces.pointer.as_ref()),
            ));
        }
        for (row_index, mini_row) in mini_rows
            .iter()
            .enumerate()
            .skip(mini_first_row)
            .take(mini_visible_rows)
        {
            let range = &mini_row.range;
            let Some(y) = mini_top.checked_add(row_index - mini_first_row) else {
                continue;
            };
            let line: EmacsText = mini_characters[range.clone()].iter().copied().collect();
            let hscroll = tty_minibuffer.filter(|_| !mini_wrap_lines)
                .map_or(0, |window| {
                    let window = window.borrow();
                    let mode = buffer_setting(i, "auto-hscroll-mode", window.buffer);
                    let current_line_only = i.q_soft("current-line")
                        .is_some_and(|symbol| i.sym_is(&mode, symbol));
                    if current_line_only && row_index != point_row {
                        window.min_hscroll
                    } else {
                        window.hscroll
                    }
                });
            let continues = mini_row.continues();
            let rendered = render_text_row(
                &line,
                hscroll,
                mini_text_width,
                frame_char_width,
                0,
                mini_tab_width,
                default_style,
                |index| {
                    wf.as_ref()
                        .map(|wf| style_at_pos(i, &mut fctx, wf, range.start + index))
                        .unwrap_or_else(|| {
                            echo_message_style(
                                i,
                                &mut fctx,
                                &i.echo_message_props,
                                range.start + index,
                            )
                        })
                },
                |_| Visibility::Visible,
                |index| {
                    mini_row.display.as_ref().and_then(|(line_start, plan)| {
                        plan.replacements.get(&(range.start + index - line_start)).cloned()
                    })
                        .or_else(|| wf.as_ref().and_then(|wf| display_replacement_at(wf, range.start + index)))
                        .or_else(|| mini_row.tab_advances.iter().find(|(source, _)| *source == index)
                            .map(|(_, width)| DisplayReplacement::Text(" ".repeat(*width))))
                },
                |index| {
                    if let Some((line_start, plan)) = &mini_row.display {
                        plan.boundaries.get(&(range.start + index - line_start)).cloned().unwrap_or_default()
                    } else {
                        wf.as_ref().map(|wf| overlay_strings_at(wf, range.start + index))
                            .unwrap_or_default()
                    }
                },
                mini_row.display.as_ref().map_or_else(|| !continues && (range.end == mini_characters.len()
                    || mini_characters
                        .get(range.end)
                        .is_some_and(|character| character.unicode() == Some('\n'))),
                    |(_, plan)| plan.include_end_boundary),
                graphical,
                false,
            );
            pending_compositions.extend(rendered.compositions.iter().filter_map(
                |composition| {
                    (composition.column < width).then(|| {
                        (
                            y,
                            composition.column,
                            composition.components.clone(),
                            composition.style,
                            composition.native.as_ref().map(|native| native.layout.layout.clone()),
                            0,
                        )
                    })
                },
            ));
            if tty_minibuffer.is_some() && row_index == point_row
                && let Some(width_limit) = width.checked_sub(1)
            {
                let index = mini_point.saturating_sub(range.start);
                if let Some((_, column, byte)) = rendered.display_cursors.iter()
                    .find(|(source, _, _)| *source == index)
                {
                    selected_cursor = Some((y, 0, (*column).min(width_limit), *byte));
                } else if let (Some(column), Some(byte)) =
                    (rendered.source_columns.get(index), rendered.source_offsets.get(index))
                {
                    selected_cursor = Some((y, 0, column.saturating_sub(hscroll).min(width_limit), *byte));
                }
            }
            images.extend(rendered.images.iter().map(|image| {
                GridImage {
                    row: y,
                    column: image.column,
                    object_source: image.object_source,
                    pointer: image.pointer,
                    source: image.source.clone(),
                    index: image.index,
                    conversion: image.conversion,
                    transform_smoothing: image.transform_smoothing,
                    max_image_size,
                    width: image.width,
                    height: image.height,
                    intrinsic_width: image.intrinsic_width,
                    intrinsic_height: image.intrinsic_height,
                    map: image.map.clone(),
                    slice: image.slice,
                }
            }));
            if let (Some(snapshot), Some(buffer)) = (input.as_mut(), mini_buf.as_ref()) {
                let buffer_id = buffer.borrow().id;
                // Echo-area messages do not live in the minibuffer buffer.
                // Map the whole message row to its empty buffer position so
                // clicks still identify the minibuffer window.
                let (buffer_start, source_offsets) = if mini_styled.is_some() {
                    (range.start, rendered.source_offsets.clone())
                } else {
                    (0, vec![0])
                };
                snapshot.add_hit_test_row(
                    i,
                    y,
                    buffer_id,
                    buffer_start,
                    true,
                    source_offsets,
                    None,
                    None,
                    0,
                    fb.minibuffer.as_ref().map(|window| window.borrow().id),
                    0,
                    width,
                    0,
                    rendered.object_hits.clone(),
                );
                if snapshot.buffer_id == buffer_id {
                    snapshot.rows.push(GridInputRow {
                        row: y,
                        buffer_start: range.start,
                        source_offsets: rendered.source_offsets.clone(),
                        source_positions: None,
                        source_aliases: Vec::new(),
                    });
                    input_screen_lefts.push((snapshot.rows.len() - 1, 0));
                }
            }
            if tty_minibuffer.is_some() && record_formatted_lines {
                let truncation_column = (!mini_wrap_lines && rendered.clipped_right)
                    .then_some(mini_text_width);
                let continuing_boundary = mini_row.display.as_ref()
                    .and_then(|(line_start, plan)| plan.continuing_boundary.map(|index| line_start + index));
                let columns = rendered.source_columns.iter().enumerate().map(|(index, column)| {
                    let source = range.start.saturating_add(index);
                    let column = *column as i128 - hscroll as i128;
                    TtyDisplayColumn {
                        column,
                        source,
                        // Hit testing still uses the actual buffer column.
                        // The inverse lookup enters a continued display
                        // string at the start of its last visible row.
                        cursor_offset: if continuing_boundary == Some(source) { -column } else { 0 },
                    }
                }).collect();
                let objects = rendered.object_hits.iter().copied()
                    .filter_map(|mut hit| {
                        if hit.clipped {
                            hit.left = truncation_column?;
                            hit.right = hit.left.saturating_add(1);
                        }
                        hit.buffer_offset = hit.buffer_offset.saturating_add(range.start);
                        Some(hit)
                    }).collect();
                tty_minibuffer_rows.push(TtyDisplayRow {
                    row: y,
                    right: truncation_column.unwrap_or(width),
                    continues,
                    truncation_column,
                    truncated_positions: None,
                    right_to_left: false,
                    indicator_hit: mini_row.continuation.filter(|_| mini_text_width < width)
                        .map(|source| (mini_text_width..width, source)),
                    columns,
                    objects,
                });
            }
            place_rendered_row(&mut screen_rows[y], 0, &rendered);
            if let Some(window) = tty_minibuffer.filter(|_| mini_text_width < width) {
                let kind = if mini_wrap_lines { TerminalMarkerKind::Continuation }
                    else { TerminalMarkerKind::Truncation };
                let marker = terminal_marker(i, window, window.borrow().buffer, kind);
                let fallback = if mini_wrap_lines { '\\' } else { '$' };
                let glyph = if marker.columns() == 1 { marker.character } else { fallback }.to_string();
                let style = marker.face
                    .map_or(default_style, |face| fctx.face_value(i, &Value::Sym(face), 0).overlay_on(default_style));
                if hscroll != 0 {
                    place_fringe_glyph(&mut screen_rows, y, 0, 1, &glyph, style);
                }
                if mini_row.continuation.is_some() || (!mini_wrap_lines && rendered.clipped_right) {
                    place_fringe_glyph(&mut screen_rows, y, mini_text_width, 1, &glyph, style);
                }
            }
        }
    }
    if record_formatted_lines
        && let (Some(window), Some(range), Some(buffer)) =
            (tty_minibuffer, minibuffer_range, mini_styled)
    {
        let buffer = buffer.borrow();
        let mut window = window.borrow_mut();
        window.set_start(range.start);
        window.redisplay_end = Some((buffer.id, buffer.text.mod_tick.get(), range.start, range.end));
        window.last_display_end = Some((buffer.id, buffer.text.len().saturating_sub(range.end)));
        window.tty_display_rows = (window.buffer, tty_minibuffer_rows);
    }
    if (graphical || tty)
        && let Some(menu) = &i.gui_popup_menu
        && let Some((x, y)) = popup_pixel_position
    {
        let pixel_position = if tty { (x.max(1) - 1, y.max(1) - 1) } else { (x, y) };
        popup_menu_items = render_popup_menu(
            i,
            menu,
            pixel_position,
            width,
            height.saturating_sub(mini_height),
            frame_char_width,
            frame_char_height,
            tty,
            default_style,
            &mut fctx,
            &mut screen_rows,
            &mut help_echoes,
        );
    }
    pixelwise_row_boundaries.sort_unstable_by_key(|(row, offset)| (*row, offset.unsigned_abs()));
    let mut boundary_offsets = vec![None; row_heights.len()];
    let mut entries = pixelwise_row_boundaries.into_iter().peekable();
    while let Some((row, offset)) = entries.next() {
        let row = row.min(row_heights.len().saturating_sub(1));
        let mut chosen = offset;
        while entries.peek().is_some_and(|(next_row, _)| *next_row == row) {
            if let Some((_, candidate)) = entries.next()
                && candidate.unsigned_abs() > chosen.unsigned_abs()
            {
                chosen = candidate;
            }
        }
        if let Some(boundary) = boundary_offsets.get_mut(row) {
            *boundary = Some(chosen);
        }
    }
    let mut previous_offset = 0i128;
    for (row, boundary) in boundary_offsets.into_iter().enumerate() {
        let Some(offset) = boundary else {
            continue;
        };
        let delta = offset - previous_offset;
        if let Some(height) = row_heights.get_mut(row) {
            *height = (*height as i128 + delta).clamp(1, usize::MAX as i128) as usize;
        }
        previous_offset = offset;
    }
    let (mut composed_rows, composed_attrs, mut composed_char_attrs, cell_offsets) =
        compose_screen_rows(&screen_rows, width, default_style);
    let mut tab_bar_rows = Vec::new();
    for row in native_tab_rows {
        let index = row.layout.row;
        if let (Some(text), Some(styles)) =
            (composed_rows.get_mut(index), composed_char_attrs.get_mut(index))
        {
            *text = row.text;
            *styles = row.styles;
            tab_bar_rows.push(row.layout);
        }
    }
    if graphical {
        let default_font_height = default_style
            .font_height
            .map(usize::from)
            .unwrap_or(140)
            .max(1);
        for (row, (text, styles)) in composed_rows
            .iter()
            .zip(&composed_char_attrs)
            .enumerate()
        {
            let font_height = styles.iter().take(text.chars().count())
                .filter_map(|style| style.font_height).max();
            if let Some(font_height) = font_height
                && let Some(row_height) = row_heights.get_mut(row)
            {
                let scaled_height = frame_char_height
                    .saturating_mul(usize::from(font_height))
                    .div_ceil(default_font_height)
                    .max(1);
                *row_height = (*row_height).max(scaled_height);
            }
        }
    }
    rows = composed_rows;
    attrs = composed_attrs;
    char_attrs = composed_char_attrs;
    pixelwise_cell_segments.sort_unstable_by_key(|(row, left, right, _, _)| {
        (*row, *left, *right)
    });
    let mut pixelwise_segments = Vec::<GridPixelwiseSegment>::new();
    for (row, left, right, x_offset, width_adjustment) in pixelwise_cell_segments {
        let Some(offsets) = cell_offsets.get(row) else {
            continue;
        };
        let (Some(start), Some(end)) = (offsets.get(left), offsets.get(right)) else {
            continue;
        };
        if start >= end {
            continue;
        }
        pixelwise_segments.push(GridPixelwiseSegment {
            row,
            start: *start,
            end: *end,
            left_column: left,
            right_column: right,
            x_offset,
            width_adjustment,
        });
    }
    let stretch_glyphs = stretch_cells.into_iter().filter_map(|(row, start, end, text_end, width)| {
        let offsets = cell_offsets.get(row)?;
        let (start, end, text_end) = (*offsets.get(start)?, *offsets.get(end)?, *offsets.get(text_end)?);
        (start < end).then_some(GridStretchGlyph { row, start, end, text_end, width })
    }).collect();
    let text_offsets = text_cell_offsets.into_iter().filter_map(|(row, start, end, pixels)| {
        let offsets = cell_offsets.get(row)?;
        let (start, end) = (*offsets.get(start)?, *offsets.get(end)?);
        (start < end).then_some(GridTextOffset { row, start, end, pixels })
    }).collect();
    let mut bidi_rows = BTreeMap::<usize, Vec<(usize, i128)>>::new();
    for (row, column, positions) in bidi_cell_positions {
        if let Some(&first_byte) = cell_offsets.get(row).and_then(|offsets| offsets.get(column)) {
            bidi_rows.entry(row).or_default().extend(positions.into_iter().map(|(byte, x)| (first_byte + byte, x)));
        }
    }
    let bidi_glyph_rows = bidi_rows.into_iter().map(|(row, mut positions)| {
        positions.sort_unstable_by_key(|(byte, _)| *byte);
        GridBidiGlyphRow { row, positions }
    }).collect();
    let compositions = pending_compositions
        .into_iter()
        .filter_map(|(row, column, components, style, layout, baseline)| {
            Some(GridComposition {
                row,
                column,
                byte_index: *cell_offsets.get(row)?.get(column)?,
                components,
                style,
                layout,
                baseline,
            })
        })
        .collect();
    bidi_disabled_cell_ranges.sort_unstable();
    let mut bidi_disabled_ranges = Vec::<GridBidiDisabledRange>::new();
    for (row, left, right) in bidi_disabled_cell_ranges {
        let Some(offsets) = cell_offsets.get(row) else {
            continue;
        };
        let (Some(start), Some(end)) = (offsets.get(left), offsets.get(right)) else {
            continue;
        };
        if start >= end {
            continue;
        }
        if let Some(previous) = bidi_disabled_ranges.last_mut()
            && previous.row == row
            && *start <= previous.end
        {
            previous.end = previous.end.max(*end);
        } else {
            bidi_disabled_ranges.push(GridBidiDisabledRange {
                row,
                start: *start,
                end: *end,
            });
        }
    }
    bidi_paragraph_cell_ranges.sort_unstable_by_key(|(row, left, right, direction)| {
        (*row, *left, *right, *direction)
    });
    let mut bidi_paragraph_ranges = Vec::<GridBidiParagraphRange>::new();
    for (row, left, right, direction) in bidi_paragraph_cell_ranges {
        let Some(offsets) = cell_offsets.get(row) else {
            continue;
        };
        let (Some(start), Some(end)) = (offsets.get(left), offsets.get(right)) else {
            continue;
        };
        if start >= end {
            continue;
        }
        if let Some(previous) = bidi_paragraph_ranges.last_mut()
            && previous.row == row
            && previous.direction == direction
            && *start <= previous.end
        {
            previous.end = previous.end.max(*end);
        } else {
            bidi_paragraph_ranges.push(GridBidiParagraphRange {
                row,
                start: *start,
                end: *end,
                direction,
            });
        }
    }
    let cursors = positioned_cursors
        .into_iter()
        .map(|(mut cursor, screen_left)| {
            let base = cell_offsets[cursor.row][screen_left.min(width)];
            cursor.column += screen_left;
            cursor.index += base;
            cursor.after_index = cursor.after_index.map(|index| index + base);
            cursor
        })
        .collect();
    if let Some((row, left, column, index)) = selected_cursor {
        let base = cell_offsets[row][left.min(width)];
        cursor_pos = Some((left + column, row));
        cursor_index = Some(base + index);
    }
    if let Some(input) = input.as_mut() {
        for (row_index, screen_left) in input_screen_lefts {
            let row = &mut input.rows[row_index];
            let base = cell_offsets[row.row][screen_left.min(width)];
            for offset in &mut row.source_offsets {
                *offset += base;
            }
        }
        for row in &mut input.hit_test_rows {
            let base = cell_offsets[row.row][row.screen_left.min(width)];
            for offset in &mut row.source_offsets {
                *offset += base;
            }
        }
        let active_buffer = input.buffer_id;
        let visible_buffers = input
            .hit_test_rows
            .iter()
            .map(|row| row.buffer_id)
            .collect::<HashSet<_>>();
        input
            .hit_test_char_offsets
            .retain(|buffer_id, _| {
                *buffer_id == active_buffer || visible_buffers.contains(buffer_id)
            });
    }
    for item in &mut popup_menu_items {
        if let Some(offsets) = cell_offsets.get(item.row)
            && let (Some(start), Some(end)) = (
                offsets.get(item.left),
                offsets.get(item.left.saturating_add(item.width)),
            )
        {
            item.byte_range = Some((*start, *end));
        }
    }
    for item in &mut tab_bar_items {
        if item.byte_range.is_none()
            && let Some(offsets) = cell_offsets.get(item.row)
            && let (Some(start), Some(end)) = (
                offsets.get(item.left),
                offsets.get(item.left.saturating_add(item.width)),
            )
        {
            item.byte_range = Some((*start, *end));
        }
    }
    for item in &mut tool_bar_items {
        if let Some(offsets) = cell_offsets.get(item.row)
            && let (Some(start), Some(end)) = (
                offsets.get(item.left),
                offsets.get(item.left.saturating_add(item.width)),
            )
        {
            item.byte_range = Some((*start, *end));
        }
    }
    for geometry in pending_scrollbar_geometry {
        match geometry {
            PendingScrollBarGeometry::Vertical {
                index,
                window_id,
                top_row,
                bottom_row,
                total,
                visible,
                offset,
                minimum_thumb_size,
            } => {
                let window_metrics = window_row_heights
                    .iter()
                    .find(|metrics| metrics.window_id == window_id);
                let top = window_metrics.map_or_else(
                    || row_top_from_heights(&row_heights, default_line_height, top_row),
                    |metrics| {
                        row_top_from_heights(&row_heights, default_line_height, metrics.top)
                            .saturating_add(row_top_from_heights(
                                &metrics.heights,
                                default_line_height,
                                top_row.saturating_sub(metrics.top),
                            ))
                    },
                );
                let bottom = window_metrics.map_or_else(
                    || row_top_from_heights(&row_heights, default_line_height, bottom_row),
                    |metrics| {
                        row_top_from_heights(&row_heights, default_line_height, metrics.top)
                            .saturating_add(row_top_from_heights(
                                &metrics.heights,
                                default_line_height,
                                bottom_row.saturating_sub(metrics.top),
                            ))
                    },
                );
                let track_height = bottom.saturating_sub(top);
                let Some((thumb_start, thumb_size)) = scroll_thumb(
                    track_height,
                    total,
                    visible,
                    offset,
                    minimum_thumb_size,
                ) else {
                    continue;
                };
                let Some(scroll_bar) = scroll_bars.get_mut(index) else {
                    continue;
                };
                scroll_bar.top = top;
                scroll_bar.height = track_height;
                scroll_bar.thumb_start = thumb_start;
                scroll_bar.thumb_size = thumb_size;
            }
            PendingScrollBarGeometry::Horizontal {
                index,
                row,
                subtract_bar_height,
            } => {
                let Some(scroll_bar) = scroll_bars.get_mut(index) else {
                    continue;
                };
                let top = row_top_from_heights(&row_heights, default_line_height, row);
                scroll_bar.top = if subtract_bar_height {
                    top.saturating_sub(scroll_bar.height)
                } else {
                    top
                };
            }
        }
    }
    let mouse_color = frame_mouse_color(i, &mut fctx, &frame.borrow());
    let fontset_fallbacks = if crate::editor::ns_frame::has_native_layout(&frame) {
        crate::editor::fontsets::fallbacks_for_characters(
            i, &frame, rows.iter().flat_map(|row| row.chars().filter(|ch| !ch.is_ascii())),
        )
    } else {
        HashMap::new()
    };
    let mut grid = Grid {
        // Redisplay has now published each window's actual endpoint, including
        // wrapping, narrowing, header rows and scrolling in inactive frames.
        title: frame_title(i, &frame, graphical, None),
        font_families: fctx.font_families,
        font_family_alternatives: if graphical { font_family_alternatives(i) } else { Vec::new() },
        fontset_fallbacks,
        fontset_revision: crate::editor::fontsets::revision(i),
        default_style,
        internal_border_style,
        rows,
        images,
        fringe_bitmaps,
        fill_column_indicators,
        stipples: fctx.stipples,
        menus,
        tool_bar_items,
        tab_bar_items,
        tab_bar_rows,
        help_echoes,
        pointer_regions,
        tooltip,
        tooltip_position,
        popup_menu_items,
        scroll_bars,
        bottom_dividers,
        right_dividers,
        vertical_lines,
        mode_lines,
        header_lines,
        tab_lines,
        window_text_areas,
        window_row_heights,
        vscrolls,
        compositions,
        bidi_disabled_ranges,
        bidi_paragraph_ranges,
        frame_resize_pixelwise,
        frame_font_cell_size,
        frame_font_size_request_id,
        frame_font_keep_size,
        pixelwise_segments,
        stretch_glyphs,
        text_offsets,
        bidi_glyph_rows,
        attrs,
        char_attrs,
        mode_rows,
        cursor: cursor_pos,
        cursors,
        cursor_index,
        blink_cursor,
        blink_interval,
        blink_delay,
        blink_blinks,
        blink_elapsed_since_input: 0.0,
        default_bg,
        gamma_exponent,
        row_heights,
        default_line_height,
        default_row_height,
        hover_cursor,
        void_text_area_pointer,
        freeze_pointer_shape,
        pointer_visible: fb.pointer_visible,
        mouse_color,
        input,
    };
    resolve_grid_colors(
        &mut grid,
        gamma_exponent,
        face_near_same_color_threshold(i),
        graphical,
    );
    if !graphical && i.tty_suppress_bold_inverse_default_colors {
        for style in grid.attrs.iter_mut().chain(&mut grid.char_attrs).flatten() {
            // Inverse video maps the two terminal defaults to one another.
            // An explicit RGB or palette index is a different color source.
            if style.inverse
                && style.fg.is_none()
                && style.bg.is_none()
                && style.tty_fg.is_none()
                && style.tty_bg.is_none()
            {
                style.bold = false;
            }
        }
    }
    grid
}

#[cfg(test)]
mod mode_line_size_tests {
    use super::{ModeLineContext, format_mode_line_string, readable_mode_line_size};
    use crate::lisp::{Interp, Value};

    #[test]
    fn short_and_readable_accessible_size_constructs() {
        let i = Interp::new();
        let Value::Str(format) = Value::string("%i/%I") else {
            unreachable!();
        };
        let mut context = ModeLineContext::default();
        context.buffer_size = 1234;
        let mut fill_remaining = false;

        assert_eq!(
            format_mode_line_string(&i, 0, &format, &context, &mut fill_remaining),
            "1234/1.2k"
        );
    }

    #[test]
    fn decimal_rounding_and_large_units() {
        for (size, expected) in [
            (0u128, "0"),
            (999, "999"),
            (1000, "1.0k"),
            (1049, "1.0k"),
            (1050, "1.1k"),
            (9949, "9.9k"),
            (9950, "10k"),
            (10000, "10k"),
            (10500, "11k"),
            (999499, "999k"),
            (999500, "1.0M"),
            (1049999, "1.0M"),
            (1050000, "1.1M"),
            (9950000, "10M"),
            (1000000000, "1.0G"),
            (1500000000, "1.5G"),
            (1000000000000, "1.0T"),
            (1000000000000000, "1.0P"),
            (999500000000000000, "1.0E"),
            (9223372036854775807, "9.2E"),
            (18446744073709551615, "18E"),
        ] {
            if let Ok(size) = usize::try_from(size) {
                assert_eq!(readable_mode_line_size(size), expected, "{size}");
            }
        }
    }
}

#[cfg(test)]
mod box_padding_tests {
    use super::render_grid;
    use crate::{editor::Frame, lisp::{Interp, Value}};

    fn interp_with_frame(text: &str) -> Interp {
        let mut i = Interp::new();
        let buffer_id = i.create_buffer("test-buf");
        {
            let buffer = i.buffers.get(buffer_id).unwrap();
            buffer.borrow_mut().insert(text);
            buffer.borrow_mut().set_point(0);
        }
        let minibuffer_id = i.create_buffer(" *Minibuf-0*");
        let frame = Frame::new_tty(buffer_id, minibuffer_id, 80, 25);
        i.selected_frame = Some(frame.clone());
        i.frames.push(frame);
        i.set_current_buffer(buffer_id);
        i
    }

    #[test]
    fn synthetic_row_padding_does_not_inherit_face_box() {
        let mut i = interp_with_frame("x\n");
        i.eval_str("(set-face-attribute 'default nil :box t :extend t)")
            .unwrap();

        let grid = render_grid(&i, 6, 24);
        let chars = &grid.char_attrs[0];
        assert!(chars[0].box_style.is_some());
        assert!(chars[1..].iter().all(|style| style.box_style.is_none()));
        assert!(grid.attrs[0][1..]
            .iter()
            .all(|style| style.box_style.is_none()));
    }

    #[test]
    fn stretch_ascent_offsets_the_text_drawn_on_its_baseline() {
        let mut i = interp_with_frame("aXc\n");
        let frame = i.selected_frame.clone().unwrap();
        let window_system = i.q("window-system");
        let gui = i.q("gpui");
        {
            let mut frame = frame.borrow_mut();
            frame.params = Value::list(vec![Value::Sym(window_system), Value::Sym(gui)]);
            frame.font_cell_size = Some((7, 14));
        }
        i.eval_str("(put-text-property 2 3 'display '(space :width (17) :relative-height 2.5))")
            .unwrap();

        let grid = render_grid(&i, 80, 25);
        let window_id = frame.borrow().selected.borrow().id;
        let metrics = grid.window_row_heights.iter().find(|metrics| metrics.window_id == window_id)
            .unwrap();
        assert_eq!(metrics.heights[0], 35);
        assert_eq!(metrics.text_offsets[0], 16);
    }
}

#[cfg(test)]
mod long_rgb_face_color_tests {
    use super::{CellColor, FaceCtx, frame_cursor_color};
    use crate::lisp::{Interp, Value};

    #[test]
    fn native_face_colors_match_the_reported_named_palette() {
        let mut interp = Interp::new();
        let reported = interp.eval_str(
            r#"(x-open-connection "test") (xw-color-values "red")"#,
        ).unwrap();
        let mut face_ctx = FaceCtx::new(&interp, None);
        assert_eq!(face_ctx.color(&Value::string("red")), Some(CellColor(255, 0, 0)));

        face_ctx.native_frame = interp.selected_frame.clone();
        assert_eq!(face_ctx.color(&Value::string("red")), face_ctx.color(&reported));
        assert_ne!(face_ctx.color(&Value::string("red")), face_ctx.color(&Value::string("#ff0000")));
    }

    #[test]
    fn cursor_face_override_is_local_to_its_frame() {
        let mut interp = Interp::new();
        let first = interp.selected_frame.clone().unwrap();
        let second = crate::editor::Frame::new_tty(0, 0, 80, 24);
        interp.frames.push(second.clone());
        let first_symbol = interp.q("qa-cursor-first");
        let second_symbol = interp.q("qa-cursor-second");
        interp.store_internal_value(first_symbol, Value::Frame(first.clone()));
        interp.store_internal_value(second_symbol, Value::Frame(second.clone()));
        interp.eval_str(r##"
            (set-frame-parameter qa-cursor-first 'cursor-color "#000000")
            (set-face-attribute 'cursor qa-cursor-first :background "#112233")
            (set-frame-parameter qa-cursor-second 'cursor-color "#445566")
        "##).unwrap();
        let color = |i: &Interp, frame: &crate::editor::FrameRef| {
            frame_cursor_color(i, &mut FaceCtx::new(i, Some(frame)), &frame.borrow())
        };
        assert_eq!(color(&interp, &first), Some(CellColor(0x11, 0x22, 0x33)));
        assert_eq!(color(&interp, &second), Some(CellColor(0x44, 0x55, 0x66)));
        interp.eval_str(r##"(set-frame-parameter qa-cursor-first 'cursor-color "#abcdef")"##).unwrap();
        assert_eq!(color(&interp, &first), Some(CellColor(0xab, 0xcd, 0xef)));
    }

    #[test]
    fn face_colors_accept_nine_and_twelve_digit_rgb_triplets() {
        let interp = Interp::new();
        let face_ctx = FaceCtx::new(&interp, None);

        assert_eq!(
            face_ctx.color(&Value::string("#000000fff")),
            Some(CellColor(0, 0, 255))
        );
        assert_eq!(
            face_ctx.color(&Value::string("#00000000ffff")),
            Some(CellColor(0, 0, 255))
        );
    }
}

#[cfg(test)]
mod display_symbol_tests {
    use super::*;
    use crate::lisp::obarray::Obarray;

    #[test]
    fn screen_gamma_parameter_keeps_its_cell_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let parameter = interp.q("screen-gamma");
        let frame = crate::editor::Frame::new_tty(0, 0, 80, 24);
        frame.borrow_mut().params = Value::list(vec![
            Value::Sym(parameter),
            Value::Int(2),
        ]);
        assert!(interp.obarray.unintern_symbol(parameter));

        assert_eq!(frame_gamma_exponent(&interp, &frame), Some(1.0 / (0.4545 * 2.0)));
    }

    #[test]
    fn face_color_threshold_keeps_its_cell_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let threshold = interp.q("face-near-same-color-threshold");
        interp.obarray.symbol_mut(threshold).value = Value::Int(1234);
        assert!(interp.obarray.unintern_symbol(threshold));

        assert_eq!(face_near_same_color_threshold(&interp), 1234);
    }
}
