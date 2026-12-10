use super::{
    EvalResult, Flow, FrameRef, Interp, Value, WindowRef, arg, frame_char_height, frame_char_width,
    frame_live, frame_of_window, ns_frame, w_parent, win_valid, window_minimum, winxtra,
};
use crate::lisp::Argv;
use crate::lisp::builtins::misc::window_is_size_fixed;
use std::rc::Rc;

#[derive(Clone, Copy)]
struct Axis {
    horizontal: bool,
    native: bool,
    preserve_pixels: bool,
    cell_size: i128,
    increment: i128,
}

impl Axis {
    fn for_frame(i: &Interp, frame: &FrameRef, horizontal: bool) -> Self {
        let native = ns_frame::has_native_layout(frame);
        let cell_size = if !native {
            1
        } else if horizontal {
            frame_char_width(i, frame).max(1) as i128
        } else {
            frame_char_height(i, frame).max(1) as i128
        };
        let pixelwise = i
            .q_soft("window-resize-pixelwise")
            .is_some_and(|symbol| i.symbol_value(symbol).truthy());
        Self {
            horizontal,
            native,
            preserve_pixels: native,
            cell_size,
            increment: if pixelwise { 1 } else { cell_size },
        }
    }

    fn cells(self, window: &WindowRef) -> (usize, usize) {
        let window = window.borrow();
        if self.horizontal {
            (window.left, window.width)
        } else {
            (window.top, window.height)
        }
    }

    fn pixels(self, i: &mut Interp, window: &WindowRef) -> Result<i128, Flow> {
        if self.preserve_pixels {
            winxtra::window_pixel_extent(i, window, self.horizontal)
        } else {
            Ok(self.cells(window).1 as i128)
        }
    }
}

struct WindowSize {
    window: WindowRef,
    start: usize,
    cells: usize,
    pixels: i128,
    normal: Option<f64>,
}

#[derive(Clone, Copy, Default)]
struct ChildExtent {
    pixels: i128,
    fixed_pixels: Option<i128>,
}

pub(super) fn resize_terminal_siblings(
    windows: &[WindowRef],
    mut sizes: Vec<usize>,
    horizontal: bool,
    extent: usize,
) -> Vec<usize> {
    let mut total: usize = sizes.iter().sum();
    let normals: Vec<_> = windows.iter().zip(&sizes).map(|(window, size)| {
        let window = window.borrow();
        let normal = if horizontal { window.normal_size.1 } else { window.normal_size.0 };
        if normal.is_finite() && normal > 0.0 {
            normal
        } else {
            *size as f64 / total.max(1) as f64
        }
    }).collect();
    let minimum = usize::from(extent >= sizes.len());
    // A user can set a logical frame size larger than a terminal can
    // report. Start the cell-by-cell allocation near the new extent.
    if total.saturating_sub(extent) > u16::MAX as usize {
        for size in &mut sizes {
            *size = ((*size as u128 * extent as u128 / total as u128) as usize).max(minimum);
        }
        total = sizes.iter().sum();
    }
    let grow = total < extent;
    // GNU compares each proposed size with its saved normal fraction,
    // scanning from the last sibling so ties go to the later window.
    for _ in 0..total.abs_diff(extent) {
        let best = (0..sizes.len()).rev()
            .filter(|&index| grow || sizes[index] > minimum)
            .min_by(|&left, &right| {
                let distance = |index: usize| {
                    let excess = sizes[index] as f64 / extent.max(1) as f64 - normals[index];
                    if grow { excess } else { -excess }
                };
                distance(left).total_cmp(&distance(right))
            });
        let Some(best) = best else { break; };
        if grow {
            sizes[best] += 1;
        } else {
            sizes[best] -= 1;
        }
    }
    sizes
}

pub(super) fn record_split_normals(
    root: &WindowRef,
    old: &WindowRef,
    new: &WindowRef,
    horizontal: bool,
    created_parent: bool,
) {
    let mut pending = vec![root.clone()];
    while let Some(window) = pending.pop() {
        let mut data = window.borrow_mut();
        data.new_normal = Value::Nil;
        pending.extend(data.children.iter().cloned());
    }
    let mut changed = vec![old.clone(), new.clone()];
    if created_parent && let Some(parent) = w_parent(new) {
        changed.push(parent);
    }
    for window in changed {
        let mut data = window.borrow_mut();
        let normal = if horizontal {
            data.normal_size.1
        } else {
            data.normal_size.0
        };
        data.new_normal = Value::float(normal);
    }
}

pub(super) fn f_balance_windows(i: &mut Interp, a: Argv) -> EvalResult {
    let target = arg(&a, 0);
    let root = match &target {
        Value::Nil => frame_live(i, &target)?.borrow().root.clone(),
        Value::Frame(frame) if !frame.borrow().dead => frame.borrow().root.clone(),
        _ => Some(win_valid(i, &target)?),
    };
    let Some(root) = root.filter(|root| root.borrow().horiz.is_some()) else {
        return Ok(Value::t());
    };
    let frame = frame_of_window(i, &root).ok_or_else(|| i.error("No frame"))?;
    for horizontal in [false, true] {
        let axis = Axis::for_frame(i, &frame, horizontal);
        let (start, cells) = axis.cells(&root);
        let pixels = axis.pixels(i, &root)?;
        let size = WindowSize {
            window: root.clone(),
            start,
            cells,
            pixels,
            normal: None,
        };
        let mut plan = Vec::new();
        if plan_axis(i, axis, size, &mut plan)? {
            apply_axis(i, axis, &plan)?;
        }
    }
    Ok(Value::t())
}

pub(super) fn apply_pending_pixels(
    i: &mut Interp,
    frame: &FrameRef,
    horizontal: bool,
) -> EvalResult {
    let Some(root) = frame.borrow().root.clone() else {
        return Ok(Value::Nil);
    };
    let axis = Axis::for_frame(i, frame, horizontal);
    if root.borrow().new_pixel != axis.pixels(i, &root)? {
        return Ok(Value::Nil);
    }
    let mut plan = Vec::new();
    let start = axis.cells(&root).0 as i128 * axis.cell_size;
    if !plan_pending_pixels(axis, &root, start, &mut plan) {
        return Ok(Value::Nil);
    }
    apply_axis(i, axis, &plan)?;
    Ok(Value::t())
}

fn plan_root_axis(
    i: &mut Interp,
    root: &WindowRef,
    axis: Axis,
    start: usize,
    size: usize,
    ignore: Value,
) -> Result<Option<Vec<WindowSize>>, Flow> {
    let resize = Value::Sym(i.q("window--resize-root-window"));
    if !i.function_p(&resize) {
        return Ok(None);
    }
    let old_size = axis.cells(root).1 as i128;
    // A refused resize may leave the pending size untouched. Clear a
    // previous axis's plan before checking the result of this request.
    root.borrow_mut().new_pixel = old_size;
    i.apply(&resize, vec![
        Value::Window(root.clone()),
        Value::Int(size as i128 - old_size),
        Value::from_bool(axis.horizontal),
        ignore,
        Value::Nil,
    ])?;
    let mut plan = Vec::new();
    Ok((root.borrow().new_pixel == size as i128
        && plan_pending_pixels(axis, root, start as i128, &mut plan))
        .then_some(plan))
}

pub(super) fn reflow_terminal_root(
    i: &mut Interp,
    frame: &FrameRef,
    root: &WindowRef,
    top: usize,
    width: usize,
    height: usize,
) -> bool {
    let preserved = Value::Sym(i.q("preserved"));
    let safe = Value::Sym(i.q("safe"));
    let mut plans = Vec::new();
    for (horizontal, start, size) in [(true, 0, width), (false, top, height)] {
        let axis = Axis::for_frame(i, frame, horizontal);
        if axis.cells(root).1 == size {
            continue;
        }
        // Prefer a layout that respects fixed and preserved window sizes.
        // If there is no such layout, the physical terminal still changed.
        let Some(plan) = [Value::Nil, preserved.clone(), Value::t(), safe.clone()]
            .into_iter()
            .find_map(|ignore| plan_root_axis(i, root, axis, start, size, ignore).ok().flatten())
        else {
            return false;
        };
        plans.push((axis, plan));
    }
    // Either both axes fit, or the previous tree remains available for
    // the next resize. Do not commit a successful width before height.
    plans.into_iter().all(|(axis, plan)| apply_axis(i, axis, &plan).is_ok())
}

pub(super) fn reflow_batch_frame(
    i: &mut Interp,
    frame: &FrameRef,
    root: &WindowRef,
    top: usize,
    width: usize,
    height: usize,
) -> Result<(), Flow> {
    let minibuffer = frame.borrow().separate_minibuffer().cloned();
    for (horizontal, start, size) in [(true, 0, width), (false, top, height)] {
        let axis = Axis::for_frame(i, frame, horizontal);
        let (old_start, old_size) = axis.cells(root);
        if old_start == start && old_size == size {
            continue;
        }
        if let Some(plan) = plan_root_axis(i, root, axis, start, size, Value::Nil)? {
            apply_axis(i, axis, &plan)?;
        } else {
            {
                let mut root = root.borrow_mut();
                if horizontal {
                    root.left = start;
                    root.width = size;
                } else {
                    root.top = start;
                    root.height = size;
                }
            }
            super::relay_children(root);
        }
        // Complete this axis before asking Lisp to plan the next one.
        // The vertical planner can signal after the width has changed.
        if let Some(minibuffer) = &minibuffer {
            let mut minibuffer = minibuffer.borrow_mut();
            if horizontal {
                minibuffer.width = size;
            } else {
                minibuffer.top = start + size;
            }
            minibuffer.redisplay_end = None;
        }
        let mut frame = frame.borrow_mut();
        if !frame.batch_resized {
            frame.batch_native_height = Some(frame.height);
        }
        frame.batch_resized = true;
        if !horizontal {
            frame.menu_shift = start != 0;
        }
    }
    Ok(())
}

pub(super) fn apply_pending_minibuffer(
    i: &mut Interp,
    frame: &FrameRef,
    minibuffer: &WindowRef,
) -> EvalResult {
    let root = frame
        .borrow()
        .root
        .clone()
        .ok_or_else(|| i.error("Cannot resize mini window"))?;
    if Rc::ptr_eq(&root, minibuffer) {
        return Err(i.error("Cannot resize a minibuffer-only frame"));
    }
    let axis = Axis::for_frame(i, frame, false);
    let total = axis.pixels(i, &root)? + axis.pixels(i, minibuffer)?;
    let root_pixels = root.borrow().new_pixel;
    let mini_pixels = minibuffer.borrow().new_pixel;
    let start = axis.cells(&root).0 as i128 * axis.cell_size;
    let mut plan = Vec::new();
    if mini_pixels <= 0
        || root_pixels + mini_pixels != total
        || !plan_pending_pixels(axis, &root, start, &mut plan)
    {
        return Err(i.error("Cannot resize mini window"));
    }
    let cells = (mini_pixels / axis.cell_size) as usize;
    plan.push(WindowSize {
        window: minibuffer.clone(),
        start: ((start + root_pixels) / axis.cell_size) as usize,
        cells,
        pixels: mini_pixels,
        normal: None,
    });
    if axis.native {
        ns_frame::set_minibuffer_pixel_height(i, frame, cells, mini_pixels as usize);
    }
    apply_axis(i, axis, &plan)?;
    Ok(Value::t())
}

pub(crate) fn resize_terminal_minibuffer(
    i: &mut Interp,
    frame: &FrameRef,
    minibuffer: &WindowRef,
    desired_height: usize,
) -> Result<bool, Flow> {
    {
        let mut frame = frame.borrow_mut();
        let Some(layout) = &mut frame.tty_layout else {
            return Ok(false);
        };
        if layout.resize_deferred || layout.resizing_minibuffer {
            return Ok(true);
        }
        layout.resizing_minibuffer = true;
    }
    let result = resize_terminal_minibuffer_planned(i, frame, minibuffer, desired_height);
    if let Some(layout) = &mut frame.borrow_mut().tty_layout {
        layout.resizing_minibuffer = false;
    }
    result
}

fn resize_terminal_minibuffer_planned(
    i: &mut Interp,
    frame: &FrameRef,
    minibuffer: &WindowRef,
    desired_height: usize,
) -> Result<bool, Flow> {
    let Some(root) = frame.borrow().root.clone() else {
        return Ok(false);
    };
    if Rc::ptr_eq(&root, minibuffer) {
        return Ok(false);
    }
    let function = Value::Sym(i.q("window--resize-root-window-vertically"));
    if !i.function_p(&function) {
        return Ok(false);
    }
    let height = minibuffer.borrow().height as i128;
    let delta = height - desired_height as i128;
    let result = i.apply(&function, vec![Value::Window(root), Value::Int(delta), Value::t()])?;
    let Some(applied_delta) = result.int() else {
        return Ok(false);
    };
    if applied_delta != 0 {
        minibuffer.borrow_mut().new_pixel = height - applied_delta;
        apply_pending_minibuffer(i, frame, minibuffer)?;
    }
    Ok(true)
}

fn plan_pending_pixels(
    axis: Axis,
    window: &WindowRef,
    start: i128,
    plan: &mut Vec<WindowSize>,
) -> bool {
    let (pixels, normal, split, children) = {
        let data = window.borrow();
        let normal = match &data.new_normal {
            Value::Int(normal) => Some(*normal as f64),
            Value::Float(normal) => Some(**normal),
            _ => None,
        };
        (
            data.new_pixel,
            normal,
            data.horiz == Some(axis.horizontal),
            data.children.clone(),
        )
    };
    let minimum = axis.cell_size * if axis.horizontal { 2 } else { 1 };
    if !(0..=crate::lisp::value::FIXNUM_MAX).contains(&pixels)
        || (children.is_empty() && pixels < minimum)
    {
        return false;
    }
    let (Ok(cells), Ok(cell_start)) = (
        usize::try_from(pixels / axis.cell_size),
        usize::try_from(start / axis.cell_size),
    ) else {
        return false;
    };
    plan.push(WindowSize {
        window: window.clone(),
        start: cell_start,
        cells,
        pixels,
        normal,
    });
    let mut used = 0;
    for child in children {
        let child_pixels = child.borrow().new_pixel;
        if split {
            if child_pixels < 0
                || child_pixels > pixels - used
                || !plan_pending_pixels(axis, &child, start + used, plan)
            {
                return false;
            }
            used += child_pixels;
        } else if child_pixels != pixels || !plan_pending_pixels(axis, &child, start, plan) {
            return false;
        }
    }
    !split || used == pixels
}

pub(super) fn apply_pending_totals(
    i: &mut Interp,
    frame: &FrameRef,
    horizontal: bool,
) -> EvalResult {
    let (root, minibuffer, text_margin) = {
        let frame = frame.borrow();
        (
            frame.root.clone(),
            frame.separate_minibuffer().cloned(),
            frame.text_margin.max(usize::from(frame.menu_shift)),
        )
    };
    let Some(root) = root.or_else(|| minibuffer.clone()) else {
        return Ok(Value::t());
    };
    let batch_rows = super::batch_frame_bar_rows(i, frame);
    let mut axis = Axis::for_frame(i, frame, horizontal);
    axis.preserve_pixels |= batch_rows.is_some();
    let mut plan = Vec::new();
    let start = if horizontal { 0 } else { batch_rows.unwrap_or(text_margin) };
    let old_root_top = root.borrow().top;
    let old_mini_top = minibuffer.as_ref().map(|mini| mini.borrow().top);
    let total = plan_pending_totals(i, axis, &root, start, &mut plan)?;
    if let Some(minibuffer) = minibuffer.filter(|window| !Rc::ptr_eq(window, &root)) {
        let start = if horizontal {
            axis.cells(&minibuffer).0
        } else {
            start.saturating_add(total)
        };
        let current_rows = axis.cells(&minibuffer).1;
        let cells = plan_pending_totals(i, axis, &minibuffer, start, &mut plan)?;
        if axis.native && !horizontal && current_rows != cells {
            let pixels = axis.pixels(i, &minibuffer)?;
            ns_frame::set_minibuffer_pixel_height(i, frame, cells, pixels as usize);
        }
    }
    if let Some(rows) = batch_rows {
        let mut frame = frame.borrow_mut();
        if horizontal && root.borrow().horiz.is_some() {
            frame.batch_root_top = Some(rows);
        } else {
            root.borrow_mut().top = rows;
            frame.batch_root_top = None;
            frame.menu_shift = rows != 0;
            frame.batch_pixel_row_offsets.0 += rows as i128 - old_root_top as i128;
        }
        if !horizontal && let Some(old_top) = old_mini_top {
            frame.batch_pixel_row_offsets.1 += start.saturating_add(total) as i128 - old_top as i128;
        }
    } else if horizontal {
        root.borrow_mut().top = text_margin;
    } else {
        root.borrow_mut().left = 0;
    }
    apply_axis(i, axis, &plan)?;
    Ok(Value::t())
}

fn plan_pending_totals(
    i: &mut Interp,
    axis: Axis,
    window: &WindowRef,
    start: usize,
    plan: &mut Vec<WindowSize>,
) -> Result<usize, Flow> {
    let (total, split, children) = {
        let data = window.borrow();
        (
            data.new_total,
            data.horiz == Some(axis.horizontal),
            data.children.clone(),
        )
    };
    let cells = usize::try_from(total)
        .ok()
        .filter(|_| total <= crate::lisp::value::FIXNUM_MAX)
        .ok_or_else(|| i.wrong_type_mut("wholenump", &Value::Int(total)))?;
    let pixels = axis.pixels(i, window)?;
    plan.push(WindowSize {
        window: window.clone(),
        start,
        cells,
        pixels,
        normal: None,
    });
    let mut edge = start;
    for child in children {
        let child_cells = plan_pending_totals(i, axis, &child, edge, plan)?;
        if split {
            edge = edge.saturating_add(child_cells);
        }
    }
    Ok(cells)
}

fn plan_axis(
    i: &mut Interp,
    axis: Axis,
    size: WindowSize,
    plan: &mut Vec<WindowSize>,
) -> Result<bool, Flow> {
    let (split, children) = {
        let window = size.window.borrow();
        (
            window.horiz == Some(axis.horizontal),
            window.children.clone(),
        )
    };
    let (mut start, cells, pixels) = (size.start, size.cells, size.pixels);
    plan.push(size);
    if children.is_empty() {
        return Ok(true);
    }
    if !split {
        for window in children {
            let size = WindowSize {
                window,
                start,
                cells,
                pixels,
                normal: None,
            };
            if !plan_axis(i, axis, size, plan)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }

    let Some(extents) = balanced_extents(i, axis, &children, pixels)? else {
        return Ok(false);
    };
    let Some(totals) = split_cells(axis.cell_size, cells, &extents) else {
        return Ok(false);
    };
    for ((window, extent), total) in children.into_iter().zip(extents).zip(totals) {
        let size = WindowSize {
            window,
            start,
            cells: total,
            pixels: extent.pixels,
            normal: Some(extent.fixed_pixels.unwrap_or(extent.pixels) as f64 / pixels as f64),
        };
        if !plan_axis(i, axis, size, plan)? {
            return Ok(false);
        }
        start += total;
    }
    Ok(true)
}

fn balanced_extents(
    i: &mut Interp,
    axis: Axis,
    windows: &[WindowRef],
    total: i128,
) -> Result<Option<Vec<ChildExtent>>, Flow> {
    let mut left = total;
    let mut adjustable = Vec::new();
    let mut extents = vec![ChildExtent::default(); windows.len()];
    for (index, window) in windows.iter().enumerate() {
        if window_is_size_fixed(
            i,
            &Value::Window(window.clone()),
            axis.horizontal,
            &Value::Nil,
        )? {
            let pixels = axis.pixels(i, window)?;
            extents[index] = ChildExtent {
                pixels,
                fixed_pixels: Some(pixels),
            };
            left -= pixels;
        } else {
            let minimum = window_minimum(i, window, axis.horizontal, &Value::Nil, axis.native);
            adjustable.push((index, minimum.max(axis.cell_size)));
        }
    }
    // Reserve space for branches that need more than the current even share.
    adjustable.sort_by_key(|(_, minimum)| *minimum);
    while let Some(&(index, minimum)) = adjustable.last() {
        if minimum <= left / adjustable.len() as i128 {
            break;
        }
        extents[index].pixels = minimum;
        left -= minimum;
        adjustable.pop();
    }
    if adjustable.is_empty() {
        return Ok((left == 0).then_some(extents));
    }

    let count = adjustable.len() as i128;
    let base = left / count;
    let mut spare = left % count;
    for (index, _) in adjustable {
        extents[index].pixels = base;
    }
    // GNU assigns the leftover pixels in sibling order, including fixed
    // windows. Their normal sizes still use their original extents.
    for extent in &mut extents {
        let extra = spare.min(axis.increment);
        extent.pixels += extra;
        spare -= extra;
    }
    Ok(Some(extents))
}

fn split_cells(cell_size: i128, cells: usize, extents: &[ChildExtent]) -> Option<Vec<usize>> {
    let mut totals: Vec<_> = extents
        .iter()
        .map(|extent| (extent.pixels / cell_size).max(1) as usize)
        .collect();
    let spare = cells.checked_sub(totals.iter().sum())?;
    if spare > extents.len() {
        return None;
    }
    // Use the largest pixel remainder first, preferring later siblings on ties.
    let mut order: Vec<_> = (0..extents.len()).rev().collect();
    order.sort_by_key(|&index| std::cmp::Reverse(extents[index].pixels % cell_size));
    for index in order.into_iter().take(spare) {
        totals[index] += 1;
    }
    Some(totals)
}

fn apply_axis(i: &mut Interp, axis: Axis, plan: &[WindowSize]) -> Result<(), Flow> {
    for size in plan {
        let mut window = size.window.borrow_mut();
        if axis.horizontal {
            window.left = size.start;
            window.width = size.cells;
            if let Some(normal) = size.normal {
                window.normal_size.1 = normal;
            }
        } else {
            window.top = size.start;
            window.height = size.cells;
            if let Some(normal) = size.normal {
                window.normal_size.0 = normal;
            }
        }
        window.redisplay_end = None;
    }
    if axis.preserve_pixels {
        // Parent geometry contributes to each child's effective pixel adjustment.
        for size in plan {
            let delta = size.pixels - axis.pixels(i, &size.window)?;
            let mut window = size.window.borrow_mut();
            if axis.horizontal {
                window.pixelwise_width_adjustment += delta;
            } else {
                window.pixelwise_height_adjustment += delta;
            }
        }
    }
    Ok(())
}
