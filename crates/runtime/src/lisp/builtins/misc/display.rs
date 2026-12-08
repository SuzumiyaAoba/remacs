//! Frame/window/display compatibility primitives.

use crate::editor::{FrameRef, WindowRef, sel_frame, sel_window, w_parent};
use crate::lisp::eq_values;

use crate::lisp::builtins::{arg, want_int};
use crate::lisp::{
    Interp,
    error::{EvalResult, Flow},
    obarray::sym,
    value::Value,
};

pub(super) fn f_display_screens(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU batch: one screen (the initial terminal).
    let v = a.get(0).cloned().unwrap_or(Value::Nil);
    let _ = decode_display(i, &v)?;
    Ok(Value::Int(1))
}

/// GNU's optional FRAME argument check for face/window readers:
/// nil ok, live frame ok, else `wrong-type-argument frame-live-p'
/// (decode_live_frame).
pub(super) fn want_opt_frame(i: &mut Interp, v: &Value) -> Result<(), Flow> {
    match v {
        Value::Nil => Ok(()),
        Value::Frame(f) if !f.borrow().dead => Ok(()),
        other => Err(i.wrong_type_mut("frame-live-p", other)),
    }
}

/// GNU Fframe_or_buffer_changed_p (dispnew.c): the state snapshot
/// records every frame (object + name) and every LIVE buffer whose
/// name doesn't start with a space (object + read_only +
/// `buffer-modified-p' flag — NOT the modtick, so edits to an
/// already-dirty buffer don't count).  Space-named scratch buffers
/// like the driver's " *temp*" are skipped entirely.
pub(super) fn frame_buffer_state(i: &mut Interp) -> Vec<Value> {
    let mut v: Vec<Value> = Vec::new();
    for f in &i.frames {
        let name = f.borrow().name.clone();
        v.push(Value::Frame(f.clone()));
        v.push(Value::Str(name));
    }
    for id in i.buffers.list() {
        let Some(b) = i.buffers.get(id) else {
            continue;
        };
        let (name, ro, modified) = {
            let bb = b.borrow();
            let ro = bb
                .locals
                .get(&i.q("buffer-read-only"))
                .cloned()
                .unwrap_or(Value::Nil);
            (bb.name.clone(), ro, bb.is_modified())
        };
        if name.starts_with(' ') {
            continue;
        }
        v.push(i.buffer_value(id).unwrap_or(Value::Nil));
        v.push(ro);
        v.push(Value::from_bool(modified));
    }
    v
}

pub(super) fn f_frame_or_buffer_changed_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU: VARIABLE is a symbol naming a state vector.
    match a.first() {
        None | Some(Value::Nil) | Some(Value::Sym(_)) => {}
        Some(other) => return Err(i.wrong_type_mut("symbolp", other)),
    }
    let cur = frame_buffer_state(i);
    let (old, var) = match a.first() {
        Some(Value::Sym(id)) => {
            let id = *id;
            if id != sym::NIL {
                // GNU Fsymbol_value: unbound VARIABLE is void-variable.
                if !i.bound_p(id) {
                    return Err(i.signal_data(sym::VOID_VARIABLE, vec![Value::Sym(id)]));
                }
                let old = match i.symbol_value(id) {
                    Value::Vec(v) => Some(v.borrow().clone()),
                    _ => None,
                };
                (old, Some(id))
            } else {
                (i.frame_state_seen.clone(), None)
            }
        }
        _ => (i.frame_state_seen.clone(), None),
    };
    let changed = match &old {
        Some(o) => o.len() != cur.len() || !o.iter().zip(cur.iter()).all(|(x, y)| eq_values(x, y)),
        None => true,
    };
    if changed {
        if let Some(id) = var {
            i.set_symbol(id, Value::vector(cur))?;
        } else {
            i.frame_state_seen = Some(cur);
        }
    }
    Ok(Value::from_bool(changed))
}

pub(super) fn f_set_buffer_redisplay(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU xdisp.c: marks the current buffer for redisplay and returns
    // nil — the (SYMBOL NEWVAL OPERATION WHERE) args are unused, never
    // type-checked.
    let _ = (i, a);
    Ok(Value::Nil)
}

pub(super) fn f_tab_bar_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_any(i, &arg(&a, 0))?;
    let height = crate::frontend::native_tab_bar_height(i, &frame, arg(&a, 1).truthy())?;
    Ok(Value::Int(height as i128))
}

/// `window-at-side-p' — GNU's plain "N is not a valid window" error
/// for a bad window, then SIDE nil/left/top/right/bottom selects the
/// edge; anything else fails GNU's side decode with
/// `wrong-type-argument integerp nil'.
pub(super) fn f_window_at_side_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = crate::editor::win_err_valid(i, &arg(&a, 0))?;
    let side = match arg(&a, 1) {
        Value::Nil => 3,
        Value::Sym(s) => match i.symbol_name(s).as_str() {
            "left" => 0,
            "top" => 1,
            "right" => 2,
            "bottom" => 3,
            _ => return Err(i.wrong_type_mut("integerp", &Value::Nil)),
        },
        _ => return Err(i.wrong_type_mut("integerp", &Value::Nil)),
    };
    let Some(frame) = crate::editor::frame_of_window(i, &window) else {
        return Ok(Value::Nil);
    };
    let Some(root) = frame.borrow().root.clone() else {
        return Ok(Value::Nil);
    };
    let pixel_edges = Value::Sym(i.q("window-pixel-edges"));
    let edge = |i: &mut Interp, window| -> Result<i128, Flow> {
        let edges = i.apply(&pixel_edges, vec![Value::Window(window)])?;
        let edges = edges.list_to_vec().unwrap_or_default();
        want_int(i, edges.get(side).unwrap_or(&Value::Nil))
    };
    Ok(Value::from_bool(edge(i, window)? == edge(i, root)?))
}

/// Report the cursor selected by the frame renderer.
pub(super) fn f_window_cursor_info(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    use crate::frontend::{FrameVisibility, GridCursorShape, render_frame_grid_with_input_cached};

    let window = crate::editor::win_live(i, &arg(&a, 0))?;
    let Some(frame) = crate::editor::frame_of_window(i, &window) else {
        return Ok(Value::Nil);
    };
    if i.noninteractive || !crate::editor::frame_is_graphical(i, &frame)
        || crate::editor::frame_visibility(i, &frame) != FrameVisibility::Visible
    {
        return Ok(Value::Nil);
    }
    let (width, height) = {
        let frame = frame.borrow();
        (frame.width, frame.height)
    };
    let grid = render_frame_grid_with_input_cached(i, &frame, width, height, None);
    let window_id = window.borrow().id;
    let Some(cursor) = grid.cursors.iter().find(|cursor| cursor.window_id == window_id) else {
        return Ok(Value::Nil);
    };
    let shape = match cursor.shape {
        GridCursorShape::Block => "box",
        GridCursorShape::Hollow => "hollow",
        GridCursorShape::Bar => "bar",
        GridCursorShape::HBar => "hbar",
    };
    let thickness = cursor.thickness.max(1) as i128;
    let unavailable = -1;
    let line_height = grid.default_line_height as i128;
    let y = grid.window_row_heights.iter()
        .find(|metrics| metrics.window_id == window_id)
        .and_then(|metrics| {
            let row = cursor.row.checked_sub(metrics.top)?;
            let heights = metrics.heights.get(..row)?;
            let offset = metrics.text_offsets.get(row).copied().unwrap_or(0) as i128;
            let scroll = grid.vscrolls.iter()
                .find(|scroll| scroll.window_id == window_id)
                .map_or(0, |scroll| scroll.pixels) as i128;
            let y = heights.iter().map(|height| *height as i128).sum::<i128>() + offset - scroll;
            let bar_offset = if cursor.shape == GridCursorShape::HBar {
                line_height - thickness
            } else {
                0
            };
            Some(y + bar_offset)
        })
        .unwrap_or(unavailable);
    let point = crate::lisp::builtins::call_canonical_builtin(
        i, "window-point", vec![Value::Window(window.clone())],
    )?;
    let position = crate::lisp::builtins::call_canonical_builtin(
        i,
        "pos-visible-in-window-p",
        vec![point.clone(), Value::Window(window.clone()), Value::t()],
    )?;
    let x = match position {
        Value::Cons(fields) => fields.borrow().car.int().unwrap_or(unavailable),
        _ => unavailable,
    };
    let width = if cursor.shape == GridCursorShape::Bar {
        thickness
    } else if cursor.after_index.is_some() {
        let point = point.int().and_then(|point| usize::try_from(point - 1).ok());
        let glyph = point.and_then(|point| {
            let geometry = crate::frontend::window_text_geometry(i, &window, true)?;
            let row = grid.window_text_areas.iter().find(|area| area.window_id == window_id)?;
            let row = cursor.row.checked_sub(row.top)?;
            geometry.glyph_positions.iter().find(|metrics| metrics.row == row)?
                .glyph_at_position(point)
        });
        glyph.map_or(unavailable, |glyph| glyph.width as i128)
    } else {
        crate::editor::frame_char_width(i, &frame) as i128
    };
    let ascent = crate::frontend::native_cursor_ascent(i, &frame, line_height)
        .map_or(unavailable, |ascent| if cursor.shape == GridCursorShape::HBar {
            (ascent - (line_height - thickness)).max(0)
        } else {
            ascent
        });
    Ok(Value::vector(vec![
        Value::Sym(i.q(shape)),
        Value::Int(x),
        Value::Int(y),
        Value::Int(width),
        Value::Int(if cursor.shape == GridCursorShape::HBar { thickness } else { line_height }),
        Value::Int(ascent),
    ]))
}

/// `window--display-buffer' — GNU's Lisp defun (nativecomp build:
/// `subrp' t), replayed in Rust.  `(when (and (buffer-live-p BUFFER)
/// (window-live-p WINDOW)) ...)': a dead buffer or a dead/minibuffer
/// window quietly returns nil — NO type check on either arg (a number
/// `buffer' arg is nil-live too).  On success: when the window isn't
/// already showing BUFFER, `dedicated' clears and the buffer slot is
/// set (the shown buffer remembered in `old_buffer'); a non-nil ALIST
/// `bump-use-time' bumps use time; the dedicated-entry policy applies
/// only when not already dedicated and TYPE isn't plain `reuse' on a
/// non-side window; TYPE ∈ (window frame tab) drops prev-buffers.
pub(super) fn f_window_display_buffer(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let bid = match &a[0] {
        Value::Buffer(b) => {
            let id = b.borrow().id;
            if i.buffer_live(id) { Some(id) } else { None }
        }
        // GNU's `(and (buffer-live-p buffer) (window-live-p window))':
        // `buffer-live-p' is `(bufferp x) && live' — a name STRING is
        // not a buffer object, so `"a" → nil, no lookup.  (`display-buffer'
        // callers normalize names via `window-normalize-buffer' first.)
        _ => None, // (buffer-live-p 42)/"a" → nil, no signal
    };
    let Some(bid) = bid else {
        return Ok(Value::Nil);
    };
    let w = match &a[1] {
        Value::Window(w) => w.clone(),
        _ => return Ok(Value::Nil), // (window-live-p x) → nil
    };
    {
        let wb = w.borrow();
        if wb.dead || wb.minibuffer {
            return Ok(Value::Nil);
        }
    }
    let record = Value::Sym(i.q("display-buffer-record-window"));
    i.apply(&record, vec![arg(&a, 2), Value::Window(w.clone()), a[0].clone()])?;
    if w.borrow().buffer != bid {
        w.borrow_mut().dedicated = Value::Nil;
        crate::editor::f_set_window_buffer(
            i,
            vec![Value::Window(w.clone()), a[0].clone()].into(),
        )?;
    }
    let alist = arg(&a, 3);
    let action_entry = |i: &mut Interp, name: &str| -> Result<Option<Value>, Flow> {
        let assq = Value::Sym(i.q("assq"));
        let key = Value::Sym(i.q(name));
        Ok(match i.apply(&assq, vec![key, alist.clone()])? {
            Value::Cons(entry) => Some(entry.borrow().cdr.clone()),
            _ => None,
        })
    };
    // (window-bump-use-time WINDOW) when ALIST has `bump-use-time'.
    {
        if action_entry(i, "bump-use-time")?.is_some_and(|value| value.truthy()) {
            let bump = Value::Sym(i.q("window-bump-use-time"));
            i.apply(&bump, vec![Value::Window(w.clone())])?;
        }
        // Dedicated policy: skip if already dedicated, or TYPE is `reuse'
        // on a non-side window; else ALIST's `dedicated' wins, else
        // `display-buffer-mark-dedicated'.
        let ty = i.sym_id(&arg(&a, 2));
        let reuse_type = i.q_soft("reuse");
        let window_type = i.q_soft("window");
        let frame_type = i.q_soft("frame");
        let tab_type = i.q_soft("tab");
        let win_side = {
            let side_sym = i.q("window-side");
            let wb = w.borrow();
            crate::lisp::eval::plist_get(&wb.params, side_sym).truthy()
        };
        let dedicated = w.borrow().dedicated.truthy();
        if dedicated || (ty == reuse_type && !win_side) {
            // leave alone
        } else if let Some(v) = action_entry(i, "dedicated")? {
            w.borrow_mut().dedicated = v;
        } else {
            let flag = i
                .q_soft("display-buffer-mark-dedicated")
                .map(|id| i.symbol_value(id))
                .unwrap_or(Value::Nil);
            w.borrow_mut().dedicated = flag;
        }
        // (memq type '(window frame tab)) → (set-window-prev-buffers w nil)
        if ty == window_type || ty == frame_type || ty == tab_type {
            w.borrow_mut().prev_buffers = Value::Nil;
        }
    }
    if alist.is_nil() {
        return Ok(Value::Window(w));
    }
    let apply_options = Value::Sym(i.q("remacs--window-apply-display-options"));
    i.apply(&apply_options, vec![Value::Window(w), arg(&a, 2), alist])
}

/// `x-display-*'/`x-server-*'/`xw-*' on a non-Nextstep display: GNU
/// checks the arg (frame-live-p), then signals the NS error — with a
/// terminal object the message names the terminal.
pub(super) fn f_ns_server_max_request_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    ns_display_frame(i, &a)?;
    Ok(Value::Nil)
}

pub(super) fn f_ns_server_vendor(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    ns_display_frame(i, &a)?;
    Ok(Value::string("Apple"))
}

pub(super) fn f_ns_server_version(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    ns_display_frame(i, &a)?;
    let version = crate::lisp::builtins::nsgui::ns_appkit_version();
    Ok(Value::list(vec![Value::Int(10), Value::Int(3), Value::Int(version)]))
}

/// Check a native display argument. The NS connection can exist before
/// its first frame, so native display queries can succeed in that state.
fn ns_display_frame(i: &mut Interp, a: &crate::lisp::Argv) -> Result<Option<FrameRef>, Flow> {
    let display = arg(a, 0);
    if matches!(display, Value::Frame(_)) {
        let frame = crate::editor::frame_live(i, &display)?;
        crate::editor::ns_frame::check_terminal(i, &display)?;
        return Ok(Some(frame));
    }
    let frame = crate::editor::ns_frame::live_frame(i);
    if display.is_nil() && frame.is_some() {
        return Ok(frame);
    }
    crate::editor::ns_frame::check_terminal(i, &display)?;
    Ok(frame)
}

fn appkit_display_metrics(i: &mut Interp) -> Result<Option<crate::frontend::DisplayMetrics>, Flow> {
    let Some(backend) = i.frame_window_backend.clone() else {
        return Ok(None);
    };
    backend.display_metrics().map_err(|error| i.error(error))
}

/// GNU nsfns.m reports one NS display, whose windows use buffered backing.
pub(super) fn f_ns_display_screens(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _frame = ns_display_frame(i, &a)?;
    Ok(Value::Int(1))
}

pub(super) fn f_ns_display_backing_store(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _frame = ns_display_frame(i, &a)?;
    Ok(Value::Sym(i.q("buffered")))
}

pub(super) fn f_ns_display_save_under(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _frame = ns_display_frame(i, &a)?;
    Ok(Value::t())
}

pub(super) fn f_ns_display_visual_class(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _frame = ns_display_frame(i, &a)?;
    Ok(Value::Sym(i.q("direct-color")))
}

pub(super) fn f_ns_display_grayscale_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _frame = ns_display_frame(i, &a)?;
    Ok(Value::from_bool(appkit_display_planes(i)? > 1))
}

pub(super) fn f_ns_display_planes(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _frame = ns_display_frame(i, &a)?;
    Ok(Value::Int(appkit_display_planes(i)? as i128))
}

pub(super) fn f_ns_display_color_cells(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _frame = ns_display_frame(i, &a)?;
    Ok(Value::Int(1_i128 << appkit_display_planes(i)?.min(24)))
}

fn appkit_display_planes(i: &mut Interp) -> Result<usize, Flow> {
    // Frame face setup can query this before the AppKit thread starts
    // serving display requests. Use the provisional depth until then.
    Ok(appkit_display_metrics(i)?.map_or(32, |metrics| metrics.planes))
}

pub(super) fn f_ns_display_mm_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_ns_display_mm_size(i, a, 1)
}

pub(super) fn f_ns_display_mm_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_ns_display_mm_size(i, a, 2)
}

fn f_ns_display_mm_size(i: &mut Interp, a: crate::lisp::Argv, component: usize) -> EvalResult {
    let frame = ns_display_frame(i, &a)?;
    if let Some(metrics) = appkit_display_metrics(i)? {
        let mm = if component == 1 { metrics.mm_width } else { metrics.mm_height };
        return Ok(mm.map_or(Value::Nil, Value::Int));
    }
    let Some(frame) = frame else {
        return Ok(Value::Nil);
    };

    let mm_size = i.q("mm-size");
    let value = monitor_attributes(i, &frame)
        .list_to_vec()
        .ok()
        .and_then(|entries| {
            entries.into_iter().find_map(|entry| {
                let fields = entry.list_to_vec().ok()?;
                if matches!(fields.first(), Some(Value::Sym(symbol)) if *symbol == mm_size) {
                    fields.get(component).and_then(Value::int).map(Value::Int)
                } else {
                    None
                }
            })
        })
        .unwrap_or(Value::Nil);
    Ok(value)
}

pub(super) fn f_ns_display_pixel_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    ns_display_pixel_extent(i, &a, true)
}

pub(super) fn f_ns_display_pixel_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    ns_display_pixel_extent(i, &a, false)
}

fn ns_display_pixel_extent(i: &mut Interp, a: &crate::lisp::Argv, horizontal: bool) -> EvalResult {
    let frame = ns_display_frame(i, a)?;
    let extent = if let Some(metrics) = appkit_display_metrics(i)? {
        Some((metrics.pixel_width, metrics.pixel_height))
    } else {
        frame.and_then(|frame| monitor_pixel_size(i, &frame))
    };
    Ok(extent.map_or(Value::Nil, |(width, height)| {
        Value::Int(if horizontal { width } else { height })
    }))
}

/// GPUI's graphical frames expose the usual color display predicate
/// through their `display-type' frame parameter.
#[cfg(target_os = "macos")]
pub(super) fn f_xw_display_color_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    ns_display_frame(i, &a)?;
    Ok(Value::from_bool(appkit_display_metrics(i)?.is_none_or(|metrics| metrics.color)))
}

#[cfg(not(target_os = "macos"))]
pub(super) fn f_xw_display_color_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = a.first().cloned().unwrap_or(Value::Nil);
    let frame = decode_display(i, &display)?;
    Ok(Value::from_bool(crate::editor::frame_is_graphical(
        i, &frame,
    )))
}

/// `scroll-bar-scale' — first arg is a cons (LISTP check), returns 0
/// when there are no scroll bars.
pub(super) fn f_scroll_bar_scale(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Cons(_) | Value::Nil => Ok(Value::Int(0)),
        other => Err(i.wrong_type_mut("listp", other)),
    }
}

pub(super) fn f_get_display_property(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = match arg(&a, 3) {
        Value::Nil => {
            let key = Value::Sym(i.q("display"));
            crate::buffer::primitives::f_get_text_property(
                i, vec![a[0].clone(), key, arg(&a, 2)].into(),
            )?
        }
        list @ Value::Cons(_) => list,
        other => return Err(i.wrong_type_mut("listp", &other)),
    };
    let matching = |candidate: &Value| {
        let Value::Cons(entry) = candidate else { return None };
        let entry = entry.borrow();
        let Value::Cons(args) = &entry.cdr else { return None };
        if !eq_values(&entry.car, &a[1]) {
            return None;
        }
        let args = args.borrow();
        Some(if args.cdr.is_nil() { args.car.clone() } else { entry.cdr.clone() })
    };
    match &display {
        Value::Vec(specs) => Ok(specs.borrow().iter().find_map(matching).unwrap_or(Value::Nil)),
        Value::Cons(head) if matches!(head.borrow().car, Value::Cons(_)) => {
            let mut cycle = crate::lisp::builtins::listfn::ListCycle::new(&display);
            let mut tail = display;
            while let Value::Cons(cell) = tail {
                let cell = cell.borrow();
                if let Some(value) = matching(&cell.car) {
                    return Ok(value);
                }
                tail = cell.cdr.clone();
                if cycle.advance(i, &tail)? {
                    break;
                }
            }
            Ok(Value::Nil)
        }
        _ => Ok(matching(&display).unwrap_or(Value::Nil)),
    }
}

pub(crate) fn mouse_coordinate(i: &mut Interp, value: &Value) -> Result<i128, Flow> {
    let coordinate = want_int(i, value)?;
    if coordinate < i32::MIN as i128 || coordinate > i32::MAX as i128 {
        let condition = i.q("args-out-of-range");
        return Err(i.signal_data(
            condition,
            vec![
                value.clone(),
                Value::Int(i32::MIN as i128),
                Value::Int(i32::MAX as i128),
            ],
        ));
    }
    Ok(coordinate)
}

pub(crate) fn warp_mouse_absolute(
    i: &mut Interp,
    frame: &FrameRef,
    x: i128,
    y: i128,
) -> Result<(), Flow> {
    if !crate::editor::frame_is_graphical(i, frame) {
        return Ok(());
    }
    let backend = i
        .frame_window_backend
        .clone()
        .ok_or_else(|| i.error("GUI pointer backend is unavailable"))?;
    let frame_id = frame.borrow().id;
    backend
        .prepare_frame(i, frame_id)
        .map_err(|message| i.error(message))?;
    i.gui_mouse_absolute_position = backend
        .warp_pointer_absolute(frame_id, x, y)
        .map_err(|message| i.error(message))?;
    let frame_order = backend.frame_list_z_order().unwrap_or_else(|_| vec![frame_id]);
    let target = frame_order.into_iter().find_map(|id| {
        let candidate = i.frames.iter().find(|frame| {
            let frame = frame.borrow();
            frame.id == id && !frame.dead
        })?;
        let position = backend.current_mouse_frame_pixel_position(id).ok().flatten()?;
        pointer_in_frame(i, candidate, position)
            .then(|| (candidate.clone(), position))
    });
    if let Some((target, position)) = target {
        remember_warped_pointer(i, &target, Some(position));
    } else {
        remember_warped_pointer(i, frame, None);
    }
    Ok(())
}

fn warp_mouse_in_frame(
    i: &mut Interp,
    frame: &FrameRef,
    coordinates: impl FnOnce(&Interp, &FrameRef) -> (i128, i128),
) -> EvalResult {
    if !crate::editor::frame_is_graphical(i, frame) {
        return Ok(Value::Nil);
    }
    let backend = i
        .frame_window_backend
        .clone()
        .ok_or_else(|| i.error("GUI pointer backend is unavailable"))?;
    let frame_id = frame.borrow().id;
    backend
        .prepare_frame(i, frame_id)
        .map_err(|message| i.error(message))?;
    let (x, y) = coordinates(i, frame);
    i.gui_mouse_absolute_position = backend
        .warp_pointer_in_frame(frame_id, x, y)
        .map_err(|message| i.error(message))?;
    remember_warped_pointer(i, frame, Some((x, y)));
    Ok(Value::Nil)
}

fn pointer_in_frame(i: &Interp, frame: &FrameRef, (x, y): (i128, i128)) -> bool {
    x >= 0 && y >= 0
        && x < crate::editor::frame_pixel_width(i, frame) as i128
        && y < crate::editor::frame_pixel_height(i, frame) as i128
}

fn remember_warped_pointer(i: &mut Interp, frame: &FrameRef, position: Option<(i128, i128)>) {
    // A native pointer warp need not generate a mouse-motion event.
    // Keep Lisp's frame-relative positions current after a successful warp.
    let frame_id = frame.borrow().id;
    let position = position.filter(|&position| pointer_in_frame(i, frame, position));
    i.gui_mouse_frame_pixel_position = position.map(|(x, y)| (frame_id, x, y));
    i.gui_mouse_frame_position = position.map(|(x, y)| {
        let width = crate::editor::frame_char_width(i, frame).max(1) as i128;
        let height = crate::editor::frame_char_height(i, frame).max(1) as i128;
        (frame_id, x / width, y / height)
    });
}

pub(super) fn f_set_mouse_position(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live(i, &arg(&a, 0))?;
    let x = mouse_coordinate(i, &a[1])?;
    let y = mouse_coordinate(i, &a[2])?;
    warp_mouse_in_frame(i, &frame, |i, frame| {
        let char_width = crate::editor::frame_char_width(i, frame) as i128;
        let char_height = crate::editor::frame_char_height(i, frame) as i128;
        let border = crate::editor::frame_internal_border_width(i, frame) as i128;
        let top_margin = frame.borrow().text_margin as i128;
        let pixel_x = border
            .saturating_add(x.saturating_mul(char_width))
            .saturating_add(char_width / 2)
            .clamp(0, crate::editor::frame_pixel_width(i, frame) as i128);
        let pixel_y = border
            .saturating_add(top_margin.saturating_mul(char_height))
            .saturating_add(y.saturating_mul(char_height))
            .saturating_add(char_height / 2)
            .clamp(0, crate::editor::frame_pixel_height(i, frame) as i128);
        (pixel_x, pixel_y)
    })
}

pub(super) fn f_set_mouse_pixel_position(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live(i, &arg(&a, 0))?;
    let x = mouse_coordinate(i, &a[1])?;
    let y = mouse_coordinate(i, &a[2])?;
    warp_mouse_in_frame(i, &frame, |_, _| (x, y))
}

pub(super) fn f_set_mouse_absolute_pixel_position(
    i: &mut Interp,
    a: crate::lisp::Argv,
) -> EvalResult {
    let frame = crate::editor::frame_live(i, &Value::Nil)?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::Nil);
    }
    let x = mouse_coordinate(i, &a[0])?;
    let y = mouse_coordinate(i, &a[1])?;
    warp_mouse_absolute(i, &frame, x, y)?;
    Ok(Value::Nil)
}

/// Record the preserved body dimensions for the window's current buffer.
pub(super) fn f_window_preserve_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let normalize = Value::Sym(i.q("window-normalize-window"));
    let window = i.apply(&normalize, vec![arg(&a, 0), Value::t()])?;
    let key = Value::Sym(i.q("window-preserved-size"));
    let get = Value::Sym(i.q("window-parameter"));
    let previous = i.apply(&get, vec![window.clone(), key.clone()])?;
    let nth = Value::Sym(i.q("nth"));
    let horizontal = arg(&a, 1).truthy();
    let retained_axis = if horizontal { 2 } else { 1 };
    let retained = i.apply(&nth, vec![Value::Int(retained_axis), previous])?;
    let size = if arg(&a, 2).truthy() {
        let measure = Value::Sym(i.q(if horizontal {
            "window-body-width"
        } else {
            "window-body-height"
        }));
        i.apply(&measure, vec![window.clone(), Value::t()])?
    } else {
        Value::Nil
    };
    let (width, height) = if horizontal {
        (size, retained)
    } else {
        (retained, size)
    };
    let window_buffer = Value::Sym(i.q("window-buffer"));
    let buffer = i.apply(&window_buffer, vec![window.clone()])?;
    let set = Value::Sym(i.q("set-window-parameter"));
    i.apply(&set, vec![window, key, Value::list(vec![buffer, width, height])])
}

pub(super) fn f_frame_configuration_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let fc = i.q("frame-configuration");
    Ok(Value::from_bool(match &a[0] {
        Value::Cons(c) => i.sym_is(&c.borrow().car, fc),
        _ => false,
    }))
}

/// `current-frame-configuration' — GNU returns a list headed
/// `frame-configuration' of (FRAME PARAMS WINDOW-CONFIG) triples.
pub(super) fn f_current_frame_configuration(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let frame_list = Value::Sym(i.q("frame-list"));
    let frames = i.apply(&frame_list, Vec::new())?;
    let frames = i.proper_list_to_vec_with_error_datum(&frames, Some(&frames))?;
    let mut configuration = Vec::with_capacity(frames.len() + 1);
    configuration.push(Value::Sym(i.q("frame-configuration")));
    for frame in frames {
        let parameters = crate::editor::f_frame_parameters(i, vec![frame.clone()].into())?;
        let windows = crate::editor::f_current_window_configuration(i, vec![frame.clone()].into())?;
        configuration.push(Value::list(vec![frame, parameters, windows]));
    }
    Ok(Value::list(configuration))
}

pub(super) fn f_display_pixel_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    display_pixel_extent(i, &a, true)
}

pub(super) fn f_display_pixel_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    display_pixel_extent(i, &a, false)
}

fn display_pixel_extent(i: &mut Interp, a: &crate::lisp::Argv, horizontal: bool) -> EvalResult {
    let frame = decode_display(i, &arg(a, 0))?;
    if crate::editor::frame_is_nextstep(i, &frame)
        && let Some(metrics) = appkit_display_metrics(i)?
    {
        return Ok(Value::Int(if horizontal { metrics.pixel_width } else { metrics.pixel_height }));
    }
    if let Some((width, height)) = crate::editor::winxtra::tty_frame_display_size(i, &frame) {
        return Ok(Value::Int(if horizontal { width } else { height } as i128));
    }
    let (width, height) = monitor_pixel_size(i, &frame).unwrap_or_else(|| {
        (
            crate::editor::frame_pixel_width(i, &frame) as i128,
            crate::editor::frame_pixel_height(i, &frame) as i128,
        )
    });
    Ok(Value::Int(if horizontal { width } else { height }))
}

pub(super) fn f_display_selections_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let v = a.get(0).cloned().unwrap_or(Value::Nil);
    let frame = decode_display(i, &v)?;
    Ok(Value::from_bool(
        i.clipboard_backend.is_some() && crate::editor::frame_is_graphical(i, &frame),
    ))
}

/// Resolve the selected frame, an explicit frame, or a frame on a live terminal.
pub(crate) fn decode_display(i: &mut Interp, v: &Value) -> Result<crate::editor::FrameRef, Flow> {
    if crate::editor::ns_frame::registered_display(i, v)
        && let Some(frame) = crate::editor::ns_frame::live_frame(i)
    {
        return Ok(frame);
    }
    if matches!(v, Value::Record(_))
        && crate::editor::is_terminal(i, v)
        && !crate::editor::is_ns_terminal(i, v)
    {
        let terminal = crate::editor::attached_tty::index(i, v);
        if let Some(frame) = i.selected_frame.iter().chain(i.frames.iter()).find(|frame| {
            !frame.borrow().dead && !crate::editor::frame_is_nextstep(i, frame)
                && crate::editor::attached_tty::frame_index(i, frame) == terminal
        }) {
            return Ok(frame.clone());
        }
    }
    match v {
        // GNU get-device-terminal: nil → selected frame's terminal;
        // live frame → its terminal.
        Value::Nil | Value::Frame(_) => crate::editor::frame_live(i, v),
        Value::Str(s) => Err(i.error(format!("Display {} does not exist", s.borrow()))),
        other => Err(i.error_q(
            "Invalid argument %s in `get-device-terminal'",
            &[i.princ_to_string(other).as_str()],
        )),
    }
}

pub(super) fn f_display_mm_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = decode_display(i, &arg(&a, 0))?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        return f_ns_display_mm_width(i, a);
    }
    Ok(Value::Nil)
}

pub(super) fn f_display_mm_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = decode_display(i, &arg(&a, 0))?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        return f_ns_display_mm_height(i, a);
    }
    Ok(Value::Nil)
}

pub(super) fn f_display_visual_class(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = arg(&a, 0);
    let frame = decode_display(i, &display)?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        return f_ns_display_visual_class(i, a);
    }
    Ok(Value::Sym(i.q("static-gray")))
}

pub(super) fn f_display_planes(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = arg(&a, 0);
    let frame = decode_display(i, &display)?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        return f_ns_display_planes(i, a);
    }
    Ok(Value::Int(3))
}

pub(super) fn f_display_backing_store(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = arg(&a, 0);
    let frame = decode_display(i, &display)?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        return f_ns_display_backing_store(i, a);
    }
    Ok(Value::Sym(i.q("not-useful")))
}

pub(super) fn f_display_save_under(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = arg(&a, 0);
    let frame = decode_display(i, &display)?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        return f_ns_display_save_under(i, a);
    }
    Ok(Value::Sym(i.q("not-useful")))
}

pub(super) fn f_display_color_cells(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = arg(&a, 0);
    let frame = decode_display(i, &display)?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        return f_ns_display_color_cells(i, a);
    }
    Ok(Value::Int(
        crate::editor::winxtra::tty_color_cells(i, &Value::Frame(frame)) as i128,
    ))
}

pub(crate) fn f_display_grayscale_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let display = arg(&a, 0);
    let frame = decode_display(i, &display)?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        return f_ns_display_grayscale_p(i, a);
    }
    Ok(Value::Nil)
}

pub(crate) fn window_is_size_fixed(
    i: &mut Interp,
    window: &Value,
    horizontal: bool,
    ignore: &Value,
) -> Result<bool, Flow> {
    let function = Value::Sym(i.q("window-size-fixed-p"));
    Ok(i.apply(
        &function,
        vec![window.clone(), Value::from_bool(horizontal), ignore.clone()],
    )?
    .truthy())
}

pub(super) fn f_window_max_chars(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = crate::editor::win_err_live(i, &arg(&a, 0))?;
    let window = Value::Window(w.clone());
    let body_width = Value::Sym(i.q("window-body-width"));
    let width = i.apply(&body_width, vec![window.clone(), Value::t()])?;
    let width = want_int(i, &width)?;
    let font_width = Value::Sym(i.q("window-font-width"));
    let metric = i.apply(&font_width, vec![window.clone(), arg(&a, 1)])?;
    let metric = want_int(i, &metric)?.max(1);
    let (_, gutter) = reported_line_number_width(i, &w);
    let columns = width / metric - gutter as i128;
    let buffer = w.borrow().buffer;
    let overflow = i.q("overflow-newline-into-fringe");
    if i.symbol_value_in_buffer(overflow, buffer).truthy()
        && crate::editor::frame_of_window(i, &w)
            .is_some_and(|frame| crate::editor::frame_is_graphical(i, &frame))
    {
        let fringes = Value::Sym(i.q("window-fringes"));
        let values = i.apply(&fringes, vec![window])?.list_to_vec().unwrap_or_default();
        if arg(&values, 0).int() != Some(0) && arg(&values, 1).int() != Some(0) {
            return Ok(Value::Int(columns));
        }
    }
    Ok(Value::Int(columns - 1))
}

/// `window-left-column' — GNU decodes a VALID window (returns `left').
pub(super) fn f_window_left_column(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = crate::editor::win_valid(i, &arg(&a, 0))?;
    Ok(Value::Int(w.borrow().left as i128))
}

pub(super) fn f_pos_visible(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Fpos_visible_in_window_group_p: POS is
    // CHECK_NUMBER_COERCE_MARKER, WINDOW is CHECK_LIVE_WINDOW.
    // POS omitted/nil → point in WINDOW (the Lisp wrapper defaults it).
    let w = match arg(&a, 1) {
        Value::Nil => sel_window(i),
        Value::Window(w) => Some(w),
        other => return Err(i.wrong_type_mut("window-live-p", &other)),
    };
    // POS omitted/nil → point in WINDOW.
    let pos = match arg(&a, 0) {
        Value::Nil => w.as_ref().map(|w| w.borrow().point()).unwrap_or(1),
        Value::Int(n) => n as usize,
        Value::Marker(m) => m.borrow().position,
        ref other => return Err(i.wrong_type_mut("integer-or-marker-p", other)),
    };
    let ok = match w {
        Some(w) => {
            // GNU computes visibility from the window's glyph
            // matrix — in batch there is no display, so positions
            // are never visible.
            if i.noninteractive {
                false
            } else {
                let w = w.borrow();
                pos >= w.start()
            }
        }
        None => true,
    };
    Ok(Value::from_bool(ok))
}

/// `window-line' — display-line index of point in WINDOW (0-based
/// line count from window-start to point).
pub(super) fn f_window_line(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = match arg(&a, 0) {
        Value::Window(w) => w,
        _ => match sel_window(i) {
            Some(w) => w,
            None => return Ok(Value::Nil),
        },
    };
    let (start, bid) = {
        let b = w.borrow();
        (b.start(), b.buffer)
    };
    let buf = match i.buffers.get(bid) {
        Some(b) => b,
        None => return Ok(Value::Nil),
    };
    let bb = buf.borrow();
    let point = bb.point();
    let s0 = start.min(bb.text.len());
    let e0 = point.min(bb.text.len());
    let (lo, hi) = if s0 <= e0 { (s0, e0) } else { (e0, s0) };
    let mut n = 0i128;
    for k in lo..hi {
        if bb.text.char_at(k) == '\n' {
            n += 1;
        }
    }
    Ok(Value::Int(if s0 <= e0 { n } else { -n }))
}

pub(super) fn f_selected_window(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    match sel_window(i) {
        Some(w) => Ok(Value::Window(w)),
        None => Ok(Value::Nil),
    }
}

/// Return the window selected before the active minibuffer window, if any,
/// matching GNU `Fminibuffer_selected_window'.
pub(super) fn f_minibuffer_selected_window(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    if i.minibuf_level <= 0 || !i.selected_window_is_minibuffer() {
        return Ok(Value::Nil);
    }
    match &i.minibuf_selected_window {
        Some(window) if !window.borrow().dead => Ok(Value::Window(window.clone())),
        _ => Ok(Value::Nil),
    }
}

fn reported_line_number_width(i: &Interp, window: &WindowRef) -> (usize, usize) {
    let buffer = window.borrow().buffer;
    if i.noninteractive {
        let enabled = crate::frontend::buffer_setting(i, "display-line-numbers", buffer);
        if enabled.is_nil() {
            return (0, 0);
        }
        // With no glyph matrix, GNU reports the configured width, or
        // two digits by default, plus a space on both sides.
        let width = crate::frontend::buffer_setting(i, "display-line-numbers-width", buffer);
        let digits = width.int().and_then(|width| usize::try_from(width).ok()).unwrap_or(2).max(2);
        return (digits, digits.saturating_add(2));
    }
    let numbering = crate::frontend::line_number_display_settings(
        i, buffer, crate::editor::win_body_width(i, window),
    );
    (numbering.digits, numbering.gutter)
}

pub(super) fn f_line_number_display_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let (digits, gutter, character_width) = sel_window(i).map_or((0, 0, 1), |window| {
        let (digits, gutter) = reported_line_number_width(i, &window);
        let character_width = crate::editor::frame_of_window(i, &window)
            .or_else(|| sel_frame(i))
            .map_or(1, |frame| crate::editor::frame_char_width(i, &frame));
        (digits, gutter, character_width)
    });
    let columns_symbol = i.q("columns");
    let pixelwise = arg(&a, 0);
    if matches!(pixelwise, Value::Sym(symbol) if symbol == columns_symbol) {
        Ok(Value::float(gutter as f64))
    } else if pixelwise.truthy() {
        Ok(Value::Int(gutter.saturating_mul(character_width) as i128))
    } else {
        Ok(Value::Int(digits as i128))
    }
}

pub(super) fn f_window_in_direction(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU window.el
    // `window-in-direction': `(window-normalize-window window t)' runs
    // FIRST — the plain "N is not a live window" check precedes the
    // `Wrong direction' error.
    enum Dir {
        Above,
        Below,
        Left,
        Right,
    }
    let window = match arg(&a, 1) {
        Value::Nil => crate::editor::sel_window(i).ok_or_else(|| i.error("no selected window"))?,
        Value::Window(w) if !w.borrow().dead => w.clone(),
        other => {
            return Err(i.error(format!(
                "{} is not a live window",
                i.princ_to_string(&other)
            )));
        }
    };
    let dir = match i.sym_id(&a[0]).map(|s| i.symbol_name(s)).as_deref() {
        Some("up") | Some("above") => Dir::Above,
        Some("down") | Some("below") => Dir::Below,
        Some("left") => Dir::Left,
        Some("right") => Dir::Right,
        _ => return Err(i.error(format!("Wrong direction {}", i.princ_to_string(&a[0])))),
    };
    let ignore = arg(&a, 2).truthy();
    let sign = arg(&a, 3).int().unwrap_or(0);
    let wrap = arg(&a, 4).truthy();
    let minibuf = arg(&a, 5);

    let wid = window.borrow().id;
    let frame = i
        .frames
        .iter()
        .find(|f| {
            f.borrow().windows.iter().any(|w| w.borrow().id == wid)
                || f.borrow()
                    .minibuffer
                    .as_ref()
                    .map(|m| m.borrow().id == wid)
                    .unwrap_or(false)
        })
        .cloned();
    let Some(frame) = frame else {
        return Ok(Value::Nil);
    };

    let (wtop, wleft, wwid, whgt, wpt) = {
        let w = window.borrow();
        (
            w.top as i128,
            w.left as i128,
            w.width as i128,
            w.height as i128,
            w.point(),
        )
    };
    let hor = matches!(dir, Dir::Left | Dir::Right);
    let first = if hor { wleft } else { wtop };
    let last = first + if hor { wwid } else { whgt };
    let posn = if sign < 0 {
        if hor {
            wtop + whgt - 1
        } else {
            wleft + wwid - 1
        }
    } else if sign > 0 {
        if hor { wtop } else { wleft }
    } else {
        // GNU takes (nth 2 (posn-at-point ...)) = (COL . ROW); nil in
        // batch → the (or .. 1) fallbacks.
        let pap_sym = i.q("posn-at-point");
        let pap = i.apply(
            &Value::Sym(pap_sym),
            vec![Value::Int(wpt as i128 + 1), Value::Window(window.clone())],
        )?;
        let posn_cons = pap
            .list_to_vec()
            .ok()
            .and_then(|v| v.get(2).cloned())
            .unwrap_or(Value::Nil);
        let (pcar, pcdr) = match &posn_cons {
            Value::Cons(c) => {
                let b = c.borrow();
                (b.car.int(), b.cdr.int())
            }
            _ => (None, None),
        };
        if hor {
            pcdr.unwrap_or(1) + wtop
        } else {
            pcar.unwrap_or(1) + wleft
        }
    };

    let (fwidth, frame_bot, root_top, mini_top) = {
        let f = frame.borrow();
        let (mini_t, mini_b) = f
            .minibuffer
            .as_ref()
            .map(|m| {
                let b = m.borrow();
                (b.top as i128, (b.top + b.height) as i128)
            })
            .unwrap_or((f.height as i128, f.height as i128));
        // `frame-pixel-height' = frame bottom including the echo
        // area; `root_top' = topmost content edge (0 unsplit, 1
        // once the menu-bar row materialized).
        (
            f.width as i128,
            mini_b,
            f.windows
                .iter()
                .map(|w| w.borrow().top as i128)
                .min()
                .unwrap_or(0),
            mini_t,
        )
    };
    let mut best_edge = match dir {
        Dir::Below => frame_bot,
        Dir::Right => fwidth,
        _ => -1,
    };
    let mut best_edge_2 = best_edge;
    let mut best_diff_2 = if hor { frame_bot } else { fwidth };
    let mut best: Option<WindowRef> = None;
    let mut best_2: Option<WindowRef> = None;

    // walk-window-tree's minibuf arg: t → always include FRAME's
    // minibuffer window; nil → only when active; other → never.
    let mut cands: Vec<WindowRef> = frame.borrow().windows.clone();
    if let Some(mini) = frame.borrow().minibuffer.clone() {
        let include = match &minibuf {
            Value::Sym(s) if *s == sym::T => true,
            Value::Nil => i.minibuf_level > 0,
            _ => false,
        };
        if include && !mini.borrow().dead {
            cands.push(mini);
        }
    }
    let iwp = i
        .symbol_value(i.q_soft("ignore-window-parameters").unwrap_or(0))
        .truthy();
    let no_ow = i.q("no-other-window");
    let active_mini = i.minibuf_level > 0;

    // window-at-side-p against the root extent (0,root_top,fwidth,
    // mini_top).
    let at_side = |w: &WindowRef, s: usize| -> bool {
        let b = w.borrow();
        let (l, t, r, bt) = (
            b.left as i128,
            b.top as i128,
            (b.left + b.width) as i128,
            (b.top + b.height) as i128,
        );
        match s {
            0 => l == 0,
            1 => t == root_top,
            2 => r == fwidth,
            _ => bt == mini_top,
        }
    };

    for w in cands {
        if w.borrow().id == wid || w.borrow().dead {
            continue;
        }
        if !ignore && !iwp {
            let no_other = crate::lisp::eval::plist_get(&w.borrow().params, no_ow);
            if no_other.truthy() {
                continue;
            }
        }
        let (wt, wl, ww, wh) = {
            let b = w.borrow();
            (
                b.top as i128,
                b.left as i128,
                b.width as i128,
                b.height as i128,
            )
        };
        if hor {
            if wt <= posn && posn < wt + wh {
                // W covers the reference row.
                let ok = match dir {
                    Dir::Left => {
                        (wl <= first && wl > best_edge)
                            || (wrap && at_side(&window, 0) && at_side(&w, 2))
                    }
                    Dir::Right => {
                        (wl >= last && wl < best_edge)
                            || (wrap && at_side(&window, 2) && at_side(&w, 0))
                    }
                    _ => false,
                };
                if ok {
                    best_edge = wl;
                    best = Some(w.clone());
                }
            } else if (matches!(dir, Dir::Left) && wl + ww <= first)
                || (matches!(dir, Dir::Right) && last <= wl)
            {
                // W is on the right side axis but doesn't cover posn.
                let diff = if wt > posn { wt - posn } else { posn - wt - wh };
                if diff < best_diff_2
                    || (diff == best_diff_2
                        && match dir {
                            Dir::Left => wl > best_edge_2,
                            _ => wl < best_edge_2,
                        })
                {
                    best_edge_2 = wl;
                    best_diff_2 = diff;
                    best_2 = Some(w.clone());
                }
            }
        } else {
            if wl <= posn && posn < wl + ww {
                // W covers the reference column.
                let ok = match dir {
                    Dir::Above => {
                        (wt <= first && wt > best_edge)
                            || (wrap
                                && at_side(&window, 1)
                                && if active_mini {
                                    w.borrow().minibuffer && i.minibuf_level > 0
                                } else {
                                    at_side(&w, 3)
                                })
                    }
                    Dir::Below => {
                        (wt >= first && wt < best_edge)
                            || (wrap
                                && if active_mini {
                                    window.borrow().minibuffer && i.minibuf_level > 0
                                } else {
                                    at_side(&window, 3)
                                }
                                && at_side(&w, 1))
                    }
                    _ => false,
                };
                if ok {
                    best_edge = wt;
                    best = Some(w.clone());
                }
            } else if (matches!(dir, Dir::Above) && wt + wh <= first)
                || (matches!(dir, Dir::Below) && last <= wt)
            {
                let diff = if wl > posn { wl - posn } else { posn - wl - ww };
                if diff < best_diff_2
                    || (diff == best_diff_2
                        && match dir {
                            Dir::Above => wt > best_edge_2,
                            _ => wt < best_edge_2,
                        })
                {
                    best_edge_2 = wt;
                    best_diff_2 = diff;
                    best_2 = Some(w.clone());
                }
            }
        }
    }
    Ok(best.or(best_2).map(Value::Window).unwrap_or(Value::Nil))
}

pub(super) fn f_window_normalize(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU window.el defun: nil → selected-window; LIVE-ONLY →
    // `window-live-p' gate; otherwise `window-valid-p' (a *dead* window
    // object is invalid, internal windows are fine).  The prelude defun
    // matches GNU textually; this subr shadows it for GNU's nativecomp
    // `subrp' surface, so it must carry the same 1+1 arity.
    match &a[0] {
        Value::Nil => f_selected_window(i, vec![].into()),
        Value::Window(w) => {
            let w = w.borrow();
            let live_only = arg(&a, 1).truthy();
            let ok = if live_only {
                !w.dead && w.horiz.is_none()
            } else {
                !w.dead
            };
            if ok {
                drop(w);
                Ok(a[0].clone())
            } else {
                Err(i.error(if live_only {
                    format!("{} is not a live window", i.princ_to_string(&a[0]))
                } else {
                    format!("{} is not a valid window", i.princ_to_string(&a[0]))
                }))
            }
        }
        other => {
            let shown = i.princ_to_string(other);
            Err(i.error(if arg(&a, 1).truthy() {
                format!("{shown} is not a live window")
            } else {
                format!("{shown} is not a valid window")
            }))
        }
    }
}

pub(super) fn f_window_norm_buffer(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU window.el `window-normalize-buffer': nil →
    // current buffer; a live buffer object returns it; a string must name
    // a live buffer — anything else is `(error "No such live buffer %s")';
    // non-string atoms pass through for the caller's bufferp check.
    match &a[0] {
        Value::Nil => Ok(i
            .current_buffer_ref()
            .map(Value::Buffer)
            .unwrap_or(Value::Nil)),
        Value::Buffer(b) => {
            if i.buffer_live(b.borrow().id) {
                Ok(a[0].clone())
            } else {
                Err(i.error(format!("No such live buffer {}", i.princ_to_string(&a[0]))))
            }
        }
        Value::Str(s) => {
            let name = s.borrow().clone();
            match i.buffers.by_name(&name) {
                Some(id) if i.buffer_live(id) => match i.buffers.get(id) {
                    Some(b) => Ok(Value::Buffer(b)),
                    None => Err(i.error(format!("No such live buffer {name}"))),
                },
                _ => Err(i.error(format!("No such live buffer {name}"))),
            }
        }
        // Non-buffer non-string atoms: GNU falls to "No such buffer %s".
        other => Err(i.error(format!("No such buffer {}", i.princ_to_string(other)))),
    }
}

pub(super) fn f_window_norm_frame(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU window.el defun: nil -> selected frame; non-frame and
    // dead frames signal `(error "X is not a live frame")'.
    match &a[0] {
        Value::Frame(f) if !f.borrow().dead => Ok(Value::Frame(f.clone())),
        Value::Nil => match sel_frame(i) {
            Some(f) => Ok(Value::Frame(f)),
            None => Ok(Value::Nil),
        },
        other => {
            let shown = i.princ_to_string(other);
            Err(i.error(format!("{shown} is not a live frame")))
        }
    }
}

pub(super) fn f_get_window_pred(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let pred = a[0].clone();
    if let Some(f) = sel_frame(i) {
        let wins: Vec<WindowRef> = f.borrow().windows.clone();
        for w in wins {
            let wv = Value::Window(w.clone());
            // GNU funcall semantics: a special-form name signals
            // `invalid-function' (call_function would *call* it).
            let r = i.apply(&pred, vec![wv.clone()])?;
            if !r.is_nil() {
                return Ok(wv);
            }
        }
    }
    Ok(Value::Nil)
}

/// Monitor attributes are captured by the GUI front-end alongside frame
/// geometry. Text-only interpreters retain the single synthetic monitor.
pub(crate) fn monitor_attributes_list(i: &mut Interp, frame: &FrameRef) -> Value {
    let monitor_list = i.q("display-monitor-attributes-list");
    let stored = crate::lisp::eval::plist_get_v(&frame.borrow().params, &Value::Sym(monitor_list));
    if !stored.is_nil() {
        return stored;
    }

    let width = crate::editor::frame_pixel_width(i, frame) as i128;
    let height = crate::editor::frame_pixel_height(i, frame) as i128;
    let geometry = i.q("geometry");
    let workarea = i.q("workarea");
    let mm_size = i.q("mm-size");
    let frames = i.q("frames");
    let rect = |key, width, height| {
        Value::list(vec![
            Value::Sym(key),
            Value::Int(0),
            Value::Int(0),
            Value::Int(width),
            Value::Int(height),
        ])
    };
    let attributes = Value::list(vec![
        rect(geometry, width, height),
        rect(workarea, width, height),
        Value::list(vec![Value::Sym(mm_size), Value::Nil, Value::Nil]),
        Value::cons(
            Value::Sym(frames),
            Value::list(vec![Value::Frame(frame.clone())]),
        ),
    ]);
    Value::list(vec![attributes])
}

pub(crate) fn appkit_monitor_attributes(i: &mut Interp) -> Result<Option<Value>, Flow> {
    let Some(backend) = i.frame_window_backend.clone() else {
        return Ok(None);
    };
    let Some(display) = backend.display_monitors().map_err(|error| i.error(error))? else {
        return Ok(None);
    };
    let keys = crate::frontend::MonitorAttributeSymbols::intern(i);
    let mut monitors = Vec::new();
    for monitor in display.monitors.iter().take(1).chain(display.monitors.iter().skip(1).rev()) {
        if monitor.geometry[2] == 0 {
            continue;
        }
        let frames = display.frames.iter().filter_map(|(frame_id, display_id)| {
            if *display_id != monitor.display_id {
                return None;
            }
            i.frames.iter().find(|frame| {
                let frame = frame.borrow();
                frame.id == *frame_id && !frame.dead
            }).map(|frame| Value::Frame(frame.clone()))
        }).collect();
        monitors.push(keys.record(monitor, Value::list(frames), Some("NS")));
    }
    Ok(Some(Value::list(monitors)))
}

/// Return the attributes for the monitor that currently contains FRAME.
/// GNU's NS backend keeps the primary monitor first, so use that as the
/// fallback if the frame has not yet been assigned to a native display.
pub(super) fn monitor_attributes(i: &mut Interp, frame: &FrameRef) -> Value {
    let attributes = monitor_attributes_list(i, frame);
    monitor_attributes_for_frame(i, frame, attributes)
}

fn monitor_attributes_for_frame(i: &mut Interp, frame: &FrameRef, attributes: Value) -> Value {
    let attributes = attributes.list_to_vec().unwrap_or_default();
    let frames_key = i.q("frames");
    let frame_value = Value::Frame(frame.clone());
    for attribute in &attributes {
        let Ok(entries) = attribute.list_to_vec() else {
            continue;
        };
        let monitor_frames = entries.iter().find_map(|entry| {
            let Value::Cons(entry) = entry else { return None; };
            let entry = entry.borrow();
            matches!(&entry.car, Value::Sym(symbol) if *symbol == frames_key)
                .then(|| entry.cdr.clone())
        });
        if monitor_frames
            .and_then(|frames| frames.list_to_vec().ok())
            .is_some_and(|frames| {
                let matches = |items: &[Value]| items.iter()
                    .any(|candidate| eq_values(candidate, &frame_value));
                matches(&frames) || matches!(
                    frames.as_slice(), [Value::Cons(_)]
                ) && frames[0].list_to_vec().is_ok_and(|nested| matches(&nested))
            })
        {
            return attribute.clone();
        }
    }
    attributes.into_iter().next().unwrap_or(Value::Nil)
}

fn monitor_pixel_size(i: &mut Interp, frame: &FrameRef) -> Option<(i128, i128)> {
    let geometry = i.q("geometry");
    let attributes = monitor_attributes_list(i, frame).list_to_vec().ok()?;
    let mut bounds: Option<(i128, i128, i128, i128)> = None;
    for attribute in attributes {
        let entries = attribute.list_to_vec().ok()?;
        let rectangle = entries.iter().find_map(|entry| {
            let fields = entry.list_to_vec().ok()?;
            if !matches!(fields.first(), Some(Value::Sym(symbol)) if *symbol == geometry) {
                return None;
            }
            let x = fields.get(1)?.int()?;
            let y = fields.get(2)?.int()?;
            let width = fields.get(3)?.int()?;
            let height = fields.get(4)?.int()?;
            (width >= 0 && height >= 0).then_some((
                x,
                y,
                x.saturating_add(width),
                y.saturating_add(height),
            ))
        });
        if let Some((left, top, right, bottom)) = rectangle {
            bounds = Some(match bounds {
                Some((min_x, min_y, max_x, max_y)) => (
                    min_x.min(left),
                    min_y.min(top),
                    max_x.max(right),
                    max_y.max(bottom),
                ),
                None => (left, top, right, bottom),
            });
        }
    }
    let (left, top, right, bottom) = bounds?;
    Some((right.saturating_sub(left), bottom.saturating_sub(top)))
}

/// `frame-inner-width'/`frame-inner-height' — GNU's decode errors
/// plainly (`"X is not a live frame"') for non-frames, then the tty
/// text geometry is the frame's own width/height.
/// `frame-geometry' — GNU frame.el: `window-normalize-frame' gates
/// with the plain "X is not a live frame" error, then tty → nil.
pub(super) fn f_frame_geometry(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live_plain(i, &arg(&a, 0))?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        let geometry = i.q("ns-frame-geometry");
        return i.apply(&Value::Sym(geometry), vec![Value::Frame(frame)]);
    }
    Ok(Value::Nil)
}

pub(super) fn f_frame_width_val(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live_plain(i, &arg(&a, 0))?;
    let width = crate::editor::ns_frame::dimensions(i, &frame)
        .map_or_else(|| crate::editor::frame_pixel_width(i, &frame), |size| {
            size.native.0.saturating_sub(crate::editor::frame_internal_border_width(i, &frame) * 2)
        });
    Ok(Value::Int(width as i128))
}

pub(super) fn f_frame_height_val(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live_plain(i, &arg(&a, 0))?;
    let Some(size) = crate::editor::ns_frame::dimensions(i, &frame) else {
        return Ok(Value::Int(crate::editor::frame_pixel_height(i, &frame) as i128));
    };
    let border = crate::editor::frame_internal_border_width(i, &frame) as i128 * 2;
    let tab_bar = if let Some(function) = i.q_soft("tab-bar-height").filter(|id| i.fbound_p(*id)) {
        let height = i.apply(&Value::Sym(function), vec![Value::Frame(frame), Value::t()])?;
        crate::lisp::builtins::want_int(i, &height)?
    } else {
        0
    };
    Ok(Value::Int(size.native.1 as i128 - tab_bar - border))
}

/// GNU's outer dimension helpers compute from `frame-edges' and signal a
/// `number-or-marker-p' error when a tty has no recorded geometry.
pub(super) fn f_frame_outer_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_frame_outer_dimension(i, a, false)
}

pub(super) fn f_frame_outer_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_frame_outer_dimension(i, a, true)
}

fn f_frame_outer_dimension(i: &mut Interp, a: crate::lisp::Argv, vertical: bool) -> EvalResult {
    let frame = crate::editor::frame_live_plain(i, &arg(&a, 0))?;
    if crate::editor::frame_is_nextstep(i, &frame) {
        let frame_edges = i.q("frame-edges");
        let outer_edges = i.q("outer-edges");
        let edges = i.apply(
            &Value::Sym(frame_edges),
            vec![Value::Frame(frame), Value::Sym(outer_edges)],
        )?;
        let values = edges
            .list_to_vec()
            .map_err(|_| i.wrong_type_mut("number-or-marker-p", &edges))?;
        let (start, end) = if vertical { (1, 3) } else { (0, 2) };
        let start = values
            .get(start)
            .and_then(Value::int)
            .ok_or_else(|| i.wrong_type_mut("number-or-marker-p", &Value::Nil))?;
        let end = values
            .get(end)
            .and_then(Value::int)
            .ok_or_else(|| i.wrong_type_mut("number-or-marker-p", &Value::Nil))?;
        return Ok(Value::Int(end - start));
    }
    Err(i.wrong_type_mut("number-or-marker-p", &Value::Nil))
}

/// Parse coordinate fields with guaranteed progress, rejecting malformed tails.
pub(super) fn geometry_offsets(
    pos: &crate::lisp::text::EmacsStr,
) -> Option<[Option<(i32, bool)>; 2]> {
    let chars: Vec<_> = pos.chars().collect();
    let mut result = [None, None];
    let mut at = 0;
    let mut field = 0;
    while at < chars.len() {
        if field == result.len() {
            return None;
        }
        let negative = match chars[at].code() {
            43 => false,
            45 => true,
            _ => return None,
        };
        at += 1;
        let start = at;
        let limit = if negative {
            i32::MAX as u64 + 1
        } else {
            i32::MAX as u64
        };
        let mut magnitude = 0u64;
        while at < chars.len() && chars[at].is_ascii_digit() {
            magnitude = (magnitude * 10 + (chars[at].code() - 48) as u64).min(limit);
            at += 1;
        }
        if at == start {
            return None;
        }
        let value = if negative {
            -(magnitude as i64) as i32
        } else {
            magnitude as i32
        };
        // XParseGeometry carries the X/Y negative flags separately from
        // their numeric offsets, so `-0' differs from `+0'.
        result[field] = Some((value, negative && magnitude == 0));
        field += 1;
    }
    Some(result)
}

pub(super) fn f_move_to_window_line(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let Some(window) = sel_window(i).filter(|w| w.borrow().buffer == i.current_buffer) else {
        return Err(i.error("move-to-window-line called from unrelated buffer"));
    };
    let buffer = crate::editor::cur(i);
    let start = window.borrow().start();
    let start_accessible = {
        let buffer = buffer.borrow();
        (buffer.begv..=buffer.zv).contains(&start)
    };
    if start_accessible {
        crate::buffer::primitives::goto_char_set_point(i, &buffer, start)?;
    } else {
        // Narrowing can leave the old window start outside the buffer's
        // accessible region. Rebuild the viewport around its current point.
        let height = crate::editor::f_window_body_height(i, vec![].into())?
            .int()
            .unwrap_or(0);
        crate::buffer::extra::f_vertical_motion(
            i,
            vec![Value::Int(-(height / 2)), Value::Window(window.clone())].into(),
        )?;
        let mut window = window.borrow_mut();
        window.set_start(buffer.borrow().point());
        window.start_request = Some(crate::editor::WindowStartRequest::Forced);
        window.preserve_vscroll = false;
        window.redisplay_end = None;
    }
    let argument = &a[0];
    let line = crate::editor::prefix_numeric_value(i, argument);
    let target = if argument.is_nil() || line < 0 {
        let height = match crate::editor::frame_of_window(i, &window) {
            Some(frame) if crate::editor::ns_frame::has_native_layout(&frame) && !i.noninteractive => {
                crate::editor::winxtra::native_fully_visible_text_rows(i, &frame, &window)?
            }
            _ => crate::editor::f_window_body_height(i, vec![].into())?
                .int()
                .unwrap_or(0),
        };
        if argument.is_nil() {
            height / 2
        } else {
            height + line
        }
    } else {
        line
    };
    let target = target + i128::from(window.borrow().vscroll > 0);
    if target == 0 {
        return Ok(Value::Int(0));
    }
    crate::buffer::extra::f_vertical_motion(
        i,
        vec![Value::Int(target), Value::Window(window)].into(),
    )
}

/// `window-child' — first child of an internal window; nil on leaves.
pub(super) fn f_window_child(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = crate::editor::win_valid(i, &arg(&a, 0))?;
    Ok(window
        .borrow()
        .children
        .first()
        .map(|child| Value::Window(child.clone()))
        .unwrap_or(Value::Nil))
}

/// `window-child-count' — GNU window.el: `(and (windowp window)
/// (window-child window))' walk — non-window args yield 0, not an
/// error.  Children only exist on internal windows.
pub(super) fn f_window_child_count(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match arg(&a, 0) {
        Value::Window(_) => {
            let window = crate::editor::win_valid(i, &arg(&a, 0))?;
            Ok(Value::Int(window.borrow().children.len() as i128))
        }
        _ => Ok(Value::Int(0)),
    }
}

/// `window-combined-p` — WINDOW is part of a combination in direction
/// HORIZONTAL (nil = vertical): returns the parent's first child (the
/// top/left window of the combination), which for the first child is
/// WINDOW itself; nil when the parent splits the other axis.
/// GNU signals a plain `error' for non-windows.
pub(super) fn f_window_combined_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = match arg(&a, 0) {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        Value::Window(w) if !w.borrow().dead => w.clone(),
        other => {
            let shown = i.princ_to_string(&other);
            return Err(i.error(format!("{shown} is not a valid window")));
        }
    };
    let horiz = arg(&a, 1).truthy();
    let Some(p) = w_parent(&w) else {
        return Ok(Value::Nil);
    };
    let pb = p.borrow();
    if pb.horiz != Some(horiz) {
        return Ok(Value::Nil);
    }
    Ok(pb
        .children
        .first()
        .map(|k| Value::Window(k.clone()))
        .unwrap_or(Value::Nil))
}

/// `window-main-window` — locate the ordinary subtree beside any side windows.
pub(super) fn f_window_main_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = match arg(&a, 0) {
        Value::Nil => sel_frame(i),
        Value::Frame(fr) if !fr.borrow().dead => Some(fr),
        other => {
            let shown = i.princ_to_string(&other);
            return Err(i.error(format!("{shown} is not a live frame")));
        }
    };
    let Some(f) = f else {
        return f_selected_window(i, vec![].into());
    };
    let Some(root) = f.borrow().root.clone() else {
        return Ok(Value::Nil);
    };
    let side = i.q("window-side");
    let is_side = |window: &crate::editor::WindowRef| {
        crate::lisp::eval::plist_get(&window.borrow().params, side).truthy()
    };
    let mut main = root.clone();
    let mut pending = vec![root];
    while let Some(window) = pending.pop() {
        if !is_side(&window) {
            let (siblings, position) = crate::editor::w_siblings(&f.borrow(), &window);
            let previous = position.checked_sub(1).and_then(|index| siblings.get(index));
            let next = siblings.get(position.saturating_add(1));
            if previous.is_some_and(is_side) || next.is_some_and(is_side) {
                main = window.clone();
            }
        }
        pending.extend(window.borrow().children.iter().rev().cloned());
    }
    Ok(Value::Window(main))
}

/// `window-fixed-size-p` — GNU windowp-checks WINDOW; nil (nothing
/// fixed in our model).
pub(super) fn f_windowp_nil(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match arg(&a, 0) {
        Value::Nil | Value::Window(_) => Ok(Value::Nil),
        other => Err(i.wrong_type_mut("windowp", &other)),
    }
}
