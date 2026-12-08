//! Text area, AppKit viewport, and Lisp frame dimensions.

use super::super::{
    FrameRef, FrameSizeParameter, WindowRef, frame_char_height, frame_char_width,
    frame_internal_border_width, frame_parameter_positive_size, frame_parameter_value,
    frame_pixel_height, frame_pixel_width, frame_size_parameter, frame_workarea_pixel_size,
    winxtra::{self, frame_scroll_bar_dimensions},
};
use crate::frontend::frame_fringe_pixels;
use crate::lisp::{Flow, Interp, Value, sym};
use std::rc::Rc;

pub(crate) struct Layout {
    viewport_request: Option<ViewportRequest>,
    viewport_generation: u64,
    report_pending_size: (bool, bool),
    window_rounding: WindowRounding,
    tab_bar: TabBarSize,
    last_tab_measurement: Option<TabBarSize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewportRequest {
    pub generation: u64,
    pub size: (usize, usize),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TabBarSize {
    pub rows: usize,
    pub pixels: usize,
}

#[derive(Clone, Copy, Default)]
struct WindowRounding {
    width: Option<usize>,
    height: Option<MinibufferHeight>,
}

#[derive(Clone, Copy)]
struct MinibufferHeight {
    inner_height: usize,
    rows: usize,
    pixels: usize,
}

pub(crate) struct Dimensions {
    pub native: (usize, usize),
    pub text: (usize, usize),
    pub total: (usize, usize),
    pub text_cells: (usize, usize),
}

pub fn requested_viewport(frame: &FrameRef) -> Option<(usize, usize)> {
    viewport_request(frame).map(|request| request.size)
}

pub fn viewport_request(frame: &FrameRef) -> Option<ViewportRequest> {
    frame.borrow().ns_layout.as_ref()?.viewport_request
}

pub fn has_native_layout(frame: &FrameRef) -> bool {
    frame.borrow().ns_layout.is_some()
}

pub(crate) fn tab_bar_size(i: &Interp, frame: &FrameRef) -> TabBarSize {
    if let Some(layout) = &frame.borrow().ns_layout {
        return layout.tab_bar;
    }
    configured_tab_bar(i, frame, &frame_parameter_value(i, frame, "tab-bar-lines"))
}

fn configured_tab_bar(i: &Interp, frame: &FrameRef, value: &Value) -> TabBarSize {
    let rows = if frame.borrow().minibuffer_only() {
        0
    } else {
        value.int()
            .and_then(|number| i32::try_from(number).ok())
            .and_then(|number| usize::try_from(number).ok())
            .unwrap_or(0)
    };
    TabBarSize {
        rows,
        pixels: rows.saturating_mul(frame_char_height(i, frame)),
    }
}

pub(crate) fn set_tab_bar_lines(i: &mut Interp, frame: &FrameRef, value: Value) {
    let size = configured_tab_bar(i, frame, &value);
    let old = tab_bar_size(i, frame);
    let value = if old.rows != 0 && size.rows == 0 { Value::Int(0) } else { value };
    let parameter = i.q("tab-bar-lines");
    let mut frame = frame.borrow_mut();
    if (old.rows == 0 || size.rows == 0) && let Some(layout) = &mut frame.ns_layout {
        layout.tab_bar = size;
        layout.last_tab_measurement = None;
        i.native_menu_commands.invalidate_tab_bar(frame.id);
    }
    frame.params = crate::lisp::eval::plist_put_front(&frame.params, &Value::Sym(parameter), value);
}

pub(crate) fn redisplay_tab_bar(
    i: &mut Interp,
    frame: &FrameRef,
    size: TabBarSize,
    refresh: bool,
) {
    let lines = (size.pixels / frame_char_height(i, frame)).max(usize::from(size.rows > 0));
    let setting = i.q("auto-resize-tab-bars");
    let setting = i.symbol_value(setting);
    let grow_only = i.q_soft("grow-only").is_some_and(|symbol| i.sym_is(&setting, symbol));
    let parameter = i.q("tab-bar-lines");
    let mut frame = frame.borrow_mut();
    let Some(layout) = &mut frame.ns_layout else {
        return;
    };
    let last = layout.last_tab_measurement.replace(size);
    if layout.tab_bar.rows == 0 || layout.tab_bar == size || (!refresh && last == Some(size)) {
        return;
    }
    let resized = last.is_some_and(|last| size.rows > last.rows)
        || (size.pixels < layout.tab_bar.pixels && !grow_only)
        || (size.pixels > layout.tab_bar.pixels && setting.truthy());
    if !resized {
        return;
    }
    layout.tab_bar = size;
    frame.params = crate::lisp::eval::plist_put_front(
        &frame.params,
        &Value::Sym(parameter),
        Value::Int(lines as i128),
    );
}

pub fn mark_viewport_realized(
    i: &Interp,
    frame: &FrameRef,
    measured: (usize, usize),
    native_window_mode: bool,
    applied_generation: Option<u64>,
) {
    let windows = frame.borrow().ns_layout.as_ref().and_then(|layout| {
        (layout.window_rounding.width.is_some() || layout.window_rounding.height.is_some())
            .then_some(layout.window_rounding)
    });
    let window_rounding = windows.map(|mut windows| {
        let inner = inner_size(i, frame, measured);
        if windows.width != Some(inner.0) {
            windows.width = None;
        }
        windows.height = windows.height.filter(|height| {
            height.inner_height == inner.1 && height.rows == minibuffer_rows(frame)
        });
        windows
    });
    if let Some(layout) = frame.borrow_mut().ns_layout.as_mut() {
        if !native_window_mode && layout.viewport_request.is_some_and(|request| {
            applied_generation != Some(request.generation)
        })
        {
            // The previous viewport can already have the requested size
            // while an intervening resize is still in flight.
            return;
        }
        layout.viewport_request = None;
        layout.report_pending_size = (false, false);
        if let Some(window_rounding) = window_rounding {
            layout.window_rounding = window_rounding;
        }
    }
}

pub(crate) fn initialize_layout(
    i: &mut Interp,
    frame: &FrameRef,
    reference: Option<&FrameRef>,
    raw: bool,
) -> Option<(usize, usize)> {
    let width = frame_parameter_value(i, frame, "width");
    let height = frame_parameter_value(i, frame, "height");
    let explicit_font = frame_parameter_value(i, frame, "font-parameter").truthy();
    let text = text_area(i, frame, reference, width, height)?;
    Some(configure_viewport(
        i,
        frame,
        text,
        raw || !explicit_font,
    ))
}

pub(super) fn initialize_primary(
    i: &mut Interp,
    frame: &FrameRef,
    width: Value,
    height: Value,
) -> Option<(usize, usize)> {
    let text = text_area(i, frame, Some(frame), width, height)?;
    Some(configure_viewport(i, frame, text, false))
}

fn text_area(
    i: &Interp,
    frame: &FrameRef,
    reference: Option<&FrameRef>,
    width: Value,
    height: Value,
) -> Option<(usize, usize)> {
    let (col, line) = frame.borrow().font_cell_size?;
    let (cols, rows) = {
        let frame = frame.borrow();
        (frame.width, frame.height)
    };
    let available = reference.and_then(|frame| frame_workarea_pixel_size(i, frame));
    Some((
        requested_pixels(i, &width, cols, col, available.map(|size| size.0)),
        requested_pixels(i, &height, rows, line, available.map(|size| size.1)),
    ))
}

fn configure_viewport(
    i: &mut Interp,
    frame: &FrameRef,
    (text_width, text_height): (usize, usize),
    report_pending_size: bool,
) -> (usize, usize) {
    let col = frame_char_width(i, frame);
    let line = frame_char_height(i, frame);
    let tab_bar = tab_bar_size(i, frame);
    let bars = bars_and_borders(i, frame);
    let border = frame_internal_border_width(i, frame).saturating_mul(2);
    let min_cols = frame_parameter_positive_size(i, frame, "min-width", 10).max(10);
    let window_min_rows = i
        .q_soft("window-min-height")
        .and_then(|symbol| i.symbol_value(symbol).int())
        .and_then(|rows| usize::try_from(rows).ok())
        .unwrap_or(4);
    let minibuffer_rows = frame
        .borrow()
        .separate_minibuffer()
        .map_or(0, |window| window.borrow().height);
    let min_rows = frame_parameter_positive_size(
        i,
        frame,
        "min-height",
        window_min_rows.saturating_add(minibuffer_rows),
    )
    .max(3);
    let min_width = min_cols.saturating_mul(col).saturating_add(border);
    let min_height = min_rows.saturating_mul(line).saturating_add(border);
    let viewport = (
        text_width.saturating_add(bars.0).max(min_width),
        text_height.saturating_add(bars.1).max(min_height),
    );
    let grid = (
        viewport.0.saturating_sub(border) / col,
        viewport.1.saturating_sub(border) / line,
    );
    let properties = [
        (i.q("pixel-width"), viewport.0),
        (i.q("pixel-height"), viewport.1),
        // The native placement now carries the exact request, including
        // non-cell-aligned text pixels. Keep the regular parameters numeric.
        (i.q("width"), viewport.0.saturating_sub(bars.0) / col),
        (i.q("height"), viewport.1.saturating_sub(bars.1) / line),
    ];
    let mut frame = frame.borrow_mut();
    for (property, value) in properties {
        frame.params = crate::lisp::eval::plist_put_front(
            &frame.params,
            &Value::Sym(property),
            Value::Int(value as i128),
        );
    }
    let generation = frame.ns_layout.as_ref()
        .map_or(1, |layout| layout.viewport_generation.wrapping_add(1).max(1));
    frame.ns_layout = Some(Layout {
        viewport_request: Some(ViewportRequest { generation, size: viewport }),
        viewport_generation: generation,
        report_pending_size: (report_pending_size, report_pending_size),
        tab_bar,
        last_tab_measurement: frame.ns_layout.as_ref().and_then(|layout| layout.last_tab_measurement),
        window_rounding: frame.ns_layout.as_ref().map_or_else(
            WindowRounding::default,
            |layout| layout.window_rounding,
        ),
    });
    grid
}

pub(crate) fn dimensions(i: &Interp, frame: &FrameRef) -> Option<Dimensions> {
    frame.borrow().ns_layout.as_ref()?;
    let col = frame_char_width(i, frame);
    let line = frame_char_height(i, frame);
    let (width, height) = requested_viewport(frame)
        .unwrap_or_else(|| (frame_pixel_width(i, frame), frame_pixel_height(i, frame)));
    let bars = bars_and_borders(i, frame);
    let text_width = width.saturating_sub(bars.0);
    let text_height = height.saturating_sub(bars.1);
    Some(Dimensions {
        native: (width, height),
        text: (text_width, text_height),
        total: (width / col, height / line),
        text_cells: (text_width / col, text_height / line),
    })
}

pub(crate) fn reported_size(i: &Interp, frame: &FrameRef) -> Option<(usize, usize)> {
    let pending = frame.borrow().ns_layout.as_ref()?.report_pending_size;
    dimensions(i, frame).map(|size| (
        if pending.0 { size.total.0 } else { size.text_cells.0 },
        if pending.1 { size.total.1 } else { size.text_cells.1 },
    ))
}

pub(crate) fn decoration_changed(
    i: &mut Interp,
    frame: &FrameRef,
    parameter: crate::lisp::SymId,
    previous: Dimensions,
) {
    implied_resize(i, frame, parameter, previous.text, previous);
}

pub(crate) fn change_font_metrics(
    i: &mut Interp,
    frame: &FrameRef,
    cell_size: (usize, usize),
    keep_size: bool,
) {
    let old = (frame_char_width(i, frame), frame_char_height(i, frame));
    let previous = dimensions(i, frame);
    let reported = reported_size(i, frame);
    let old_window_sizes = previous.as_ref().map(|size| {
        let inner = inner_size(i, frame, size.native);
        (inner, minibuffer_height(i, frame, inner.1))
    });
    frame.borrow_mut().font_cell_size = Some(cell_size);
    let Some(previous) = previous else {
        return;
    };
    if old == cell_size && !keep_size {
        return;
    }
    if keep_size {
        // The Lisp command rounds the old frame-parameter dimensions in
        // pixels to the nearest whole number of cells of the new font.
        let cells = reported.unwrap_or(previous.text_cells);
        let resize_dimension = |count: usize, old_unit: usize, new_unit: usize| {
            rounded_ratio(count.saturating_mul(old_unit), new_unit).saturating_mul(new_unit)
        };
        let text = (
            resize_dimension(cells.0, old.0, cell_size.0),
            resize_dimension(cells.1, old.1, cell_size.1),
        );
        resize_text_area(i, frame, text, true);
    } else {
        let text = (
            previous.text_cells.0.saturating_mul(cell_size.0),
            previous.text_cells.1.saturating_mul(cell_size.1),
        );
        let font = i.q("font");
        implied_resize(i, frame, font, text, previous);
    }
    if let Some((old_inner, mini_height)) = old_window_sizes
        && let Some(new_size) = dimensions(i, frame)
    {
        let inner = inner_size(i, frame, new_size.native);
        let mini_rows = minibuffer_rows(frame);
        let mut frame = frame.borrow_mut();
        if let Some(layout) = frame.ns_layout.as_mut() {
            // An unchanged pixel axis keeps the window allocations and
            // recomputes their cell counts with the newly selected font.
            if old.0 != cell_size.0 && old_inner.0 == inner.0 {
                layout.window_rounding.width = Some(inner.0);
            }
            if old.1 != cell_size.1 && old_inner.1 == inner.1 {
                layout.window_rounding.height = Some(MinibufferHeight {
                    inner_height: inner.1,
                    rows: mini_rows,
                    pixels: mini_height,
                });
            }
        }
    }
}

fn implied_resize(
    i: &mut Interp,
    frame: &FrameRef,
    parameter: crate::lisp::SymId,
    (mut width, mut height): (usize, usize),
    previous: Dimensions,
) {
    let bars = bars_and_borders(i, frame);
    let setting = i
        .q_soft("frame-inhibit-implied-resize")
        .map_or(Value::Nil, |symbol| i.symbol_value(symbol));
    let fullscreen = frame_parameter_value(i, frame, "fullscreen");
    let single_axis = match fullscreen {
        Value::Sym(symbol) => i.symbol_name(symbol),
        _ => String::new(),
    };
    let inhibit = i.sym_is(&setting, sym::T)
        || i.q_soft("force").is_some_and(|force| i.sym_is(&setting, force))
        || setting.list_to_vec().is_ok_and(|settings| {
            settings.iter().any(|setting| i.sym_is(setting, parameter))
        });
    if inhibit || (fullscreen.truthy() && single_axis != "fullheight") {
        width = previous.native.0.saturating_sub(bars.0);
    }
    if inhibit || (fullscreen.truthy() && single_axis != "fullwidth") {
        height = previous.native.1.saturating_sub(bars.1);
    }
    if matches!(i.symbol_name(parameter).as_str(), "vertical-scroll-bars" | "scroll-bar-width") {
        resize_for_vertical_scrollbar(i, frame, (width, height), previous.native, bars);
        return;
    }
    let pending_size = i.q_soft("font") != Some(parameter)
        && (width.saturating_add(bars.0), height.saturating_add(bars.1)) != previous.native;
    resize_text_area(i, frame, (width, height), pending_size);
}

fn resize_for_vertical_scrollbar(
    i: &mut Interp,
    frame: &FrameRef,
    text: (usize, usize),
    previous: (usize, usize),
    decorations: (usize, usize),
) {
    let native_width = text.0.saturating_add(decorations.0);
    if native_width == previous.0 {
        return;
    }
    let inner_width = inner_size(i, frame, (native_width, previous.1)).0 as i128;
    let root = frame.borrow().root.clone();
    let planned = root.as_ref().is_some_and(|root| {
        if root.borrow().horiz.is_none() {
            return false;
        }
        let (left, _, right, _) = winxtra::window_pixel_edges_in_frame(i, frame, root);
        let delta = inner_width - (right - left);
        let resize = i.q("window--resize-root-window");
        if !i.fbound_p(resize) {
            return false;
        }
        for ignore in [Value::Nil, Value::t()] {
            if i.apply(
                &Value::Sym(resize),
                vec![
                    Value::Window(root.clone()),
                    Value::Int(delta),
                    Value::t(),
                    ignore,
                    Value::t(),
                ],
            )
            .is_ok()
                && root.borrow().new_pixel == inner_width
            {
                return true;
            }
        }
        false
    });
    let (cols, rows) = configure_viewport(i, frame, text, false);
    if planned
        && super::super::window_layout::apply_pending_pixels(i, frame, true)
            .is_ok_and(|value| value.truthy())
    {
        {
            let mut data = frame.borrow_mut();
            data.width = cols;
            if let Some(minibuffer) = data.separate_minibuffer() {
                minibuffer.borrow_mut().width = cols;
            }
        }
        let pixel_to_total = i.q("window--pixel-to-total");
        if i.fbound_p(pixel_to_total) {
            let _ = i.apply(
                &Value::Sym(pixel_to_total),
                vec![Value::Frame(frame.clone()), Value::t()],
            );
        }
    } else {
        super::super::reflow_frame_windows(frame, cols, rows);
    }
}

fn resize_text_area(i: &mut Interp, frame: &FrameRef, text: (usize, usize), pending: bool) {
    let (cols, rows) = configure_viewport(i, frame, text, pending);
    super::super::reflow_frame_windows(frame, cols, rows);
}

/// Resize the text area of an NS frame in character units or exact pixels.
pub(crate) fn resize(
    i: &mut Interp,
    frame: &FrameRef,
    width: Option<i128>,
    height: Option<i128>,
    pixelwise: bool,
) -> Result<bool, Flow> {
    let Some(current) = dimensions(i, frame) else {
        return Ok(false);
    };
    if width.is_none() && height.is_none() {
        return Ok(true);
    }
    let (col, line) = (frame_char_width(i, frame), frame_char_height(i, frame));
    let pixels = |value: i128, cell: usize, previous| {
        let unit = if pixelwise { 1 } else { cell as i128 };
        let min = i128::from(i32::MIN) / unit;
        let max = i128::from(i32::MAX) / unit;
        if !(min..=max).contains(&value) {
            return Err(i.signal_data(
                sym::ARGS_OUT_OF_RANGE,
                vec![Value::Int(value), Value::Int(min), Value::Int(max)],
            ));
        }
        Ok(if value < 0 {
            previous
        } else {
            (value * unit) as usize
        })
    };
    let text_width = width
        .map(|width| pixels(width, col, current.text.0))
        .transpose()?;
    let text_height = height
        .map(|height| pixels(height, line, current.text.1))
        .transpose()?;
    let text = (
        text_width.unwrap_or(current.text.0),
        text_height.unwrap_or(current.text.1),
    );
    if text == current.text {
        return Ok(true);
    }
    resize_text_area(i, frame, text, true);
    if let Some(layout) = frame.borrow_mut().ns_layout.as_mut() {
        layout.report_pending_size = (text_width.is_some(), text_height.is_some());
    }
    Ok(true)
}

pub(crate) fn resize_parameter(
    i: &mut Interp,
    frame: &FrameRef,
    parameter: &Value,
    horizontal: bool,
) -> Result<bool, Flow> {
    if frame.borrow().ns_layout.is_none() {
        return Ok(false);
    }
    let (pixels, pixelwise) = match frame_size_parameter(i, parameter) {
        Some(FrameSizeParameter::TextPixels(pixels)) => (pixels as i128, true),
        Some(FrameSizeParameter::Ratio(ratio)) => {
            let Some((width, height)) = frame_workarea_pixel_size(i, frame) else {
                return Ok(true);
            };
            let available = if horizontal { width } else { height };
            ((available as f64 * ratio).floor() as i128, true)
        }
        None => {
            let Some(cells) = parameter.int() else {
                return Ok(true);
            };
            (cells, false)
        }
    };
    let cell = if horizontal {
        frame_char_width(i, frame)
    } else {
        frame_char_height(i, frame)
    };
    let maximum = i128::from(i32::MAX) / if pixelwise { 1 } else { cell as i128 };
    if !(0..=maximum).contains(&pixels) {
        return Ok(true);
    }
    let (width, height) = if horizontal {
        (Some(pixels), None)
    } else {
        (None, Some(pixels))
    };
    resize(i, frame, width, height, pixelwise)
}

pub(crate) fn root_window_pixels(
    i: &Interp,
    frame: &FrameRef,
    window: &WindowRef,
) -> Option<(usize, usize)> {
    let size = dimensions(i, frame)?;
    if !frame.borrow().root.as_ref().is_some_and(|root| Rc::ptr_eq(root, window)) {
        return None;
    }
    let (width, height) = inner_size(i, frame, size.native);
    Some((width, height.saturating_sub(minibuffer_height(i, frame, height))))
}

pub(crate) fn minibuffer_pixel_edges(
    i: &Interp,
    frame: &FrameRef,
    window: &WindowRef,
) -> Option<(i128, i128, i128, i128)> {
    let size = dimensions(i, frame)?;
    if !frame.borrow().separate_minibuffer().is_some_and(|mini| Rc::ptr_eq(&mini, window)) {
        return None;
    }
    let (width, height) = inner_size(i, frame, size.native);
    let bottom = tab_bar_size(i, frame).pixels.saturating_add(height);
    let top = bottom.saturating_sub(minibuffer_height(i, frame, height));
    Some((0, top as i128, width as i128, bottom as i128))
}

pub(crate) fn set_minibuffer_pixel_height(
    i: &Interp,
    frame: &FrameRef,
    rows: usize,
    pixels: usize,
) {
    if let Some(size) = dimensions(i, frame) {
        let (_, inner_height) = inner_size(i, frame, size.native);
        if let Some(layout) = frame.borrow_mut().ns_layout.as_mut() {
            layout.window_rounding.height = Some(MinibufferHeight { inner_height, rows, pixels });
        }
    }
}

pub(crate) fn root_window_cells(
    i: &Interp,
    frame: &FrameRef,
    window: &WindowRef,
    horizontal: bool,
) -> Option<usize> {
    let (width, height) = root_window_pixels(i, frame, window)?;
    let rounding = frame.borrow().ns_layout.as_ref()?.window_rounding;
    if horizontal {
        let col = frame_char_width(i, frame);
        return Some(if rounding.width == Some(width) { rounded_ratio(width, col) } else { width / col });
    }
    let line = frame_char_height(i, frame);
    let Some(mini) = rounding.height.filter(|mini| {
        mini.rows == minibuffer_rows(frame) && mini.inner_height == height.saturating_add(mini.pixels)
    }) else {
        return Some(height / line);
    };
    if mini.rows == 0 {
        return Some(rounded_ratio(height, line));
    }
    let root = (height / line).max(1);
    let mini_lines = (mini.pixels / line).max(1);
    let remaining = rounded_ratio(mini.inner_height, line).saturating_sub(root + mini_lines);
    // `window--pixel-to-total' assigns the spare line to the window
    // with the larger remainder, breaking ties in favor of the root.
    Some(root + usize::from(remaining > 0 && height % root >= mini.pixels % mini_lines))
}

fn rounded_ratio(pixels: usize, unit: usize) -> usize {
    let whole = pixels / unit;
    let rest = pixels % unit;
    let other_half = unit - rest;
    whole + usize::from(rest > other_half || (rest == other_half && whole % 2 != 0))
}

fn inner_size(i: &Interp, frame: &FrameRef, native: (usize, usize)) -> (usize, usize) {
    let border = frame_internal_border_width(i, frame).saturating_mul(2);
    let tab = tab_bar_size(i, frame).pixels;
    (native.0.saturating_sub(border), native.1.saturating_sub(border).saturating_sub(tab))
}

fn minibuffer_rows(frame: &FrameRef) -> usize {
    frame.borrow().separate_minibuffer()
        .map_or(0, |mini| mini.borrow().height)
}

fn minibuffer_height(i: &Interp, frame: &FrameRef, inner_height: usize) -> usize {
    let rows = minibuffer_rows(frame);
    frame.borrow().ns_layout.as_ref()
        .and_then(|layout| layout.window_rounding.height)
        .filter(|height| height.rows == rows && height.inner_height == inner_height)
        .map_or_else(|| rows.saturating_mul(frame_char_height(i, frame)), |height| height.pixels)
}

fn requested_pixels(
    i: &Interp,
    parameter: &Value,
    default_cells: usize,
    cell_size: usize,
    available: Option<usize>,
) -> usize {
    if let Some(cells) = parameter
        .int()
        .and_then(|cells| usize::try_from(cells).ok())
    {
        return cells.saturating_mul(cell_size);
    }
    let default = default_cells.saturating_mul(cell_size);
    match frame_size_parameter(i, parameter) {
        Some(FrameSizeParameter::TextPixels(pixels)) => pixels,
        Some(FrameSizeParameter::Ratio(ratio)) => {
            available.map_or(default, |pixels| (pixels as f64 * ratio).floor() as usize)
        }
        None => default,
    }
}

/// Borders, fringes and scroll bars surround the text area in the native
/// view. AppKit Emacs hosts the tool bar outside that view.
fn bars_and_borders(i: &Interp, frame: &FrameRef) -> (usize, usize) {
    let border = frame_internal_border_width(i, frame).saturating_mul(2);
    let (scroll_width, scroll_height) = frame_scroll_bar_dimensions(i, frame);
    let parameters = frame.borrow().params.clone();
    let fringe_width = frame_fringe_pixels(i, &parameters, "left-fringe")
        .saturating_add(frame_fringe_pixels(i, &parameters, "right-fringe"));
    let tab_height = tab_bar_size(i, frame).pixels;
    (
        border
            .saturating_add(fringe_width)
            .saturating_add(scroll_width),
        border
            .saturating_add(tab_height)
            .saturating_add(scroll_height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_old_viewport_does_not_acknowledge_a_new_request() {
        let mut interp = Interp::new();
        let frame = interp.selected_frame.clone().unwrap();
        configure_viewport(&mut interp, &frame, (560, 480), false);
        let original = viewport_request(&frame).unwrap();
        configure_viewport(&mut interp, &frame, (545, 480), false);
        let intermediate = viewport_request(&frame).unwrap();
        configure_viewport(&mut interp, &frame, (560, 480), false);
        let latest = viewport_request(&frame).unwrap();

        assert_eq!(original.size, latest.size);
        mark_viewport_realized(
            &interp,
            &frame,
            original.size,
            false,
            Some(original.generation),
        );
        assert_eq!(viewport_request(&frame), Some(latest));
        mark_viewport_realized(
            &interp,
            &frame,
            intermediate.size,
            false,
            Some(intermediate.generation),
        );
        assert_eq!(viewport_request(&frame), Some(latest));
        mark_viewport_realized(&interp, &frame, latest.size, false, Some(latest.generation));
        assert_eq!(viewport_request(&frame), None);
    }
}
