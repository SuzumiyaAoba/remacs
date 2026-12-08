//! Frame styles shared by initial AppKit windows and later NS frames.

use super::{
    FrameMinibuffer, FrameRef, WindowRef, frame_is_nextstep, frame_of_window, frame_parameter_value,
    is_ns_terminal, is_terminal, ns_terminal_name, state_assq, store_frame_parameter,
};
use crate::lisp::{EvalResult, Flow, Interp, Value};
use num_traits::Signed;
use std::rc::Rc;

mod geometry;
pub use geometry::{
    ViewportRequest, has_native_layout, mark_viewport_realized, requested_viewport, viewport_request,
};
pub(crate) use geometry::{
    Layout, TabBarSize, change_font_metrics, decoration_changed, dimensions, initialize_layout,
    minibuffer_pixel_edges, redisplay_tab_bar, reported_size, resize, resize_parameter, root_window_cells,
    root_window_pixels, set_minibuffer_pixel_height, set_tab_bar_lines, tab_bar_size,
};

const DEFAULT_FRINGE_WIDTH: i128 = 8;
const DEFAULT_SCROLL_BAR_SIZE: i128 = 15;

pub fn tool_bar_enabled(i: &Interp, frame: &FrameRef) -> bool {
    !frame.borrow().minibuffer_only()
        && positive_tool_bar_lines(&frame_parameter_value(i, frame, "tool-bar-lines"))
}

fn positive_tool_bar_lines(value: &Value) -> bool {
    value.int().is_some_and(|lines| (1..=i128::from(i32::MAX)).contains(&lines))
}

pub fn native_tool_bar_requested(i: &Interp, frame: &FrameRef) -> bool {
    has_native_layout(frame)
        && tool_bar_enabled(i, frame)
        && !frame_parameter_value(i, frame, "undecorated").truthy()
        && !matches!(frame_parameter_value(i, frame, "parent-frame"),
            Value::Frame(parent) if !parent.borrow().dead)
}

pub(super) fn change_tool_bar_lines(i: &mut Interp, frame: &FrameRef, value: &Value) {
    if positive_tool_bar_lines(value) || !native_tool_bar_requested(i, frame) {
        return;
    }
    let Value::Sym(mode) = frame_parameter_value(i, frame, "fullscreen") else {
        return;
    };
    let fullscreen = match i.symbol_name(mode).as_str() {
        "fullheight" => Value::Nil,
        "maximized" => Value::Sym(i.q("fullwidth")),
        _ => return,
    };
    let key = Value::Sym(i.q("fullscreen"));
    let params = crate::lisp::eval::plist_put_front(&frame.borrow().params, &key, fullscreen);
    frame.borrow_mut().params = params;
}

pub(super) const FRAME_DECORATION_DEFAULTS: [(&str, i128); 5] = [
    ("internal-border-width", 2),
    ("left-fringe", DEFAULT_FRINGE_WIDTH),
    ("right-fringe", DEFAULT_FRINGE_WIDTH),
    ("scroll-bar-width", DEFAULT_SCROLL_BAR_SIZE),
    ("scroll-bar-height", DEFAULT_SCROLL_BAR_SIZE),
];

/// Normalize the dimensions reported by the native NS frame and used to resize it.
pub(super) fn decoration_parameter(
    i: &mut Interp,
    parameter: crate::lisp::SymId,
    value: Value,
) -> EvalResult {
    let is_parameter = |name| i.q_soft(name) == Some(parameter);
    let maximum = i128::from(i32::MAX);
    if is_parameter("internal-border-width") {
        if !value.integerp() {
            return Err(i.wrong_type_mut("integerp", &value));
        }
        if matches!(&value, Value::BigInt(width) if width.is_negative()) {
            return Ok(Value::Int(0));
        }
        let width = value.int().filter(|&width| width <= maximum).ok_or_else(|| {
            i.signal_data(
                crate::lisp::sym::ARGS_OUT_OF_RANGE,
                vec![value.clone(), Value::Int(0), Value::Int(maximum)],
            )
        })?;
        Ok(Value::Int(width.max(0)))
    } else if is_parameter("left-fringe") || is_parameter("right-fringe") {
        let width = value.int().filter(|width| (-maximum..=maximum).contains(width));
        Ok(Value::Int(width.map_or(DEFAULT_FRINGE_WIDTH, i128::abs)))
    } else if is_parameter("scroll-bar-width") || is_parameter("scroll-bar-height") {
        let size = value.int().filter(|size| (1..=maximum).contains(size));
        Ok(Value::Int(size.unwrap_or(DEFAULT_SCROLL_BAR_SIZE)))
    } else {
        Ok(value)
    }
}

pub(super) fn resolve_minibuffer(
    i: &mut Interp,
    request: Option<Value>,
) -> Result<FrameMinibuffer, Flow> {
    let only = i.q("only");
    match request {
        Some(value) if i.sym_is(&value, only) => Ok(FrameMinibuffer::Only),
        Some(Value::Window(window)) => {
            check_shared_minibuffer(i, &window)?;
            Ok(FrameMinibuffer::Shared(window))
        }
        Some(Value::Nil) => {
            let default = i.q("default-minibuffer-frame");
            if let Value::Frame(frame) = i.symbol_value(default)
                && !frame.borrow().dead && frame_is_nextstep(i, &frame)
                && let Some(window) = super::frame_minibuffer(i, &frame)
            {
                return Ok(FrameMinibuffer::Shared(window));
            }
            let display = ns_terminal_name(i).unwrap_or(Value::Nil);
            let make = Value::Sym(i.q("make-initial-minibuffer-frame"));
            let frame = i.apply(&make, vec![display])?;
            let host = super::frame_live(i, &frame)?;
            let Some(window) = super::frame_minibuffer(i, &host) else {
                return Err(i.error("No minibuffer window on the default minibuffer frame"));
            };
            check_shared_minibuffer(i, &window)?;
            i.set_symbol_default_no_watchers(default, frame)?;
            Ok(FrameMinibuffer::Shared(window))
        }
        _ => Ok(FrameMinibuffer::Own),
    }
}

pub(super) fn attach_child_minibuffer(i: &mut Interp, parent: &FrameRef) -> EvalResult {
    let terminal = super::frame_terminal(i, parent);
    let minibuffer = Value::Sym(i.q("minibuffer"));
    let mut parameters = vec![
        Value::cons(Value::Sym(i.q("terminal")), terminal),
        Value::cons(minibuffer.clone(), Value::Sym(i.q("only"))),
        Value::cons(Value::Sym(i.q("parent-frame")), Value::Frame(parent.clone())),
    ];
    let alist = i.q("minibuffer-frame-alist");
    let defaults = i.symbol_value(alist);
    parameters.extend(crate::lisp::builtins::want_list(i, &defaults)?);
    let child = super::make_frame(i, parameters, None, false)?;
    let child = super::frame_live(i, &child)?;
    let Some(window) = super::frame_minibuffer(i, &child) else {
        return Err(i.error("No minibuffer window on the child frame"));
    };
    store_frame_parameter(i, parent, minibuffer, Value::Window(window))?;
    Ok(Value::Nil)
}

pub(super) fn replace_default_minibuffer_frame(i: &mut Interp, deleted: &FrameRef) -> Result<(), Flow> {
    let default = i.q("default-minibuffer-frame");
    if !matches!(i.symbol_value(default), Value::Frame(current) if Rc::ptr_eq(&current, deleted)) {
        return Ok(());
    }
    let replacement = i.frames.iter().filter(|frame| {
        let live_minibuffer = {
            let frame = frame.borrow();
            !frame.dead && frame.minibuffer.is_some()
        };
        live_minibuffer && frame_is_nextstep(i, frame)
    }).min_by_key(|frame| {
        let frame = frame.borrow();
        if frame.minibuffer_only() {
            (false, usize::MAX - frame.id)
        } else {
            (true, frame.id)
        }
    }).cloned().map_or(Value::Nil, Value::Frame);
    i.set_symbol_default_no_watchers(default, replacement)?;
    Ok(())
}

pub(super) fn check_shared_minibuffer(i: &mut Interp, window: &WindowRef) -> Result<(), Flow> {
    if window.borrow().dead || !window.borrow().minibuffer {
        return Err(i.error_q::<str>(
            "The `minibuffer' parameter does not specify a valid minibuffer window",
            &[],
        ));
    }
    if !frame_of_window(i, window).is_some_and(|frame| !frame.borrow().dead && frame_is_nextstep(i, &frame)) {
        return Err(i.error("Frame and minibuffer must be on the same terminal"));
    }
    Ok(())
}

pub(crate) fn registered_display(i: &Interp, display: &Value) -> bool {
    match display {
        Value::Str(requested) => matches!(
            ns_terminal_name(i), Some(Value::Str(name)) if *name.borrow() == *requested.borrow()
        ),
        terminal => is_ns_terminal(i, terminal),
    }
}

pub(crate) fn live_frame(i: &Interp) -> Option<FrameRef> {
    i.selected_frame.iter().chain(i.frames.iter())
        .find(|frame| !frame.borrow().dead && frame_is_nextstep(i, frame))
        .cloned()
}

pub(crate) fn check_terminal(i: &mut Interp, terminal: &Value) -> Result<(), Flow> {
    match terminal {
        Value::Nil if ns_terminal_name(i).is_some() => Ok(()),
        Value::Nil => Err(i.error("Nextstep windows are not in use or not initialized")),
        Value::Str(_) => {
            if registered_display(i, terminal) {
                Ok(())
            } else {
                Err(i.error("Emacs for Nextstep does not yet support multi-display"))
            }
        }
        Value::Frame(frame) if !frame.borrow().dead => {
            if frame_is_nextstep(i, frame) {
                Ok(())
            } else {
                Err(i.error("Window system frame should be used"))
            }
        }
        value if is_ns_terminal(i, value) => Ok(()),
        value if is_terminal(i, value) => Err(i.error("Terminal 0 is not a Nextstep display")),
        other => Err(i.wrong_type_mut("frame-live-p", other)),
    }
}

pub(crate) fn ensure_terminal(i: &mut Interp, name: Option<Value>) -> EvalResult {
    if let Some(name) = ns_terminal_name(i) {
        i.x_display_attempted = true;
        return Ok(name);
    }
    let name = if let Some(name) = name {
        name
    } else {
        let system_name = Value::Sym(i.q("system-name"));
        i.apply(&system_name, vec![])?
    };
    // Match the NS terminal's nominal speed so Lisp does not apply
    // slow-terminal redisplay behavior to native windows.
    let baud_rate = i.q("baud-rate");
    i.set_symbol_default_no_watchers(baud_rate, Value::Int(38400))?;
    i.ns_terminal = Some(super::terminal_object(i, 1, name.clone()));
    i.x_display_attempted = true;
    if let Some(setup) = i.q_soft("create-default-fontset").filter(|symbol| i.fbound_p(*symbol)) {
        i.apply(&Value::Sym(setup), Vec::new())?;
    }
    if let (Some(setup), Some(spec)) = (
        i.q_soft("create-fontset-from-fontset-spec").filter(|symbol| i.fbound_p(*symbol)),
        i.q_soft("ns-standard-fontset-spec"),
    ) && let spec @ Value::Str(_) = i.symbol_value(spec)
    {
        i.apply(&Value::Sym(setup), vec![spec])?;
    }
    Ok(name)
}

/// Associate a live AppKit frame with the current process's NS terminal.
pub fn initialize_terminal(i: &mut Interp, frame: &FrameRef) -> EvalResult {
    let display = ensure_terminal(i, None)?;
    let display_key = Value::Sym(i.q("display"));
    store_frame_parameter(i, frame, display_key, display)?;
    if frame.borrow().minibuffer.is_some() {
        let default = i.q("default-minibuffer-frame");
        let valid = matches!(i.symbol_value(default), Value::Frame(current)
            if !current.borrow().dead && frame_is_nextstep(i, &current));
        if !valid {
            i.set_symbol_default_no_watchers(default, Value::Frame(frame.clone()))?;
        }
    }
    Ok(Value::Nil)
}

/// Assign the native display and realize the styles of a freshly created frame.
pub fn initialize_display(i: &mut Interp, frame: &FrameRef, parameters: Value) -> EvalResult {
    initialize_styled_display(i, frame, parameters, FrameStyle::NewFrame)
}

/// Install the primary frame's defaults before startup arguments and early init.
pub fn initialize_primary_display(i: &mut Interp, frame: &FrameRef) -> EvalResult {
    i.provisional_primary_frame_id = Some(frame.borrow().id);
    initialize_styled_display(i, frame, Value::Nil, FrameStyle::ProvisionalPrimary)
}

#[derive(Clone, Copy)]
enum FrameStyle {
    ProvisionalPrimary,
    NewFrame,
    InitialOptions,
}

fn initialize_styled_display(
    i: &mut Interp,
    frame: &FrameRef,
    parameters: Value,
    style: FrameStyle,
) -> EvalResult {
    initialize_terminal(i, frame)?;
    let cursor = Value::string("black");
    initialize_palette(i, frame, cursor)?;
    for (name, value) in FRAME_DECORATION_DEFAULTS {
        set_default(i, frame, name, Value::Int(value))?;
    }
    // The resource lookup used by face realization follows the selected
    // frame. For the daemon's first graphical window, that is still a tty.
    let selected = i.selected_frame.replace(frame.clone());
    let result = apply_style(i, frame, parameters, style);
    i.selected_frame = selected;
    result
}

/// Finalize the primary fontset and size after startup options are known.
pub fn initialize_primary_layout(
    i: &mut Interp,
    frame: &FrameRef,
    parameters: &Value,
) -> EvalResult {
    if let Some(provisional) = i.provisional_primary_frame_id.take()
        && let Some(primary) = i.frames.iter().find(|frame| {
            let frame = frame.borrow();
            frame.id == provisional && !frame.dead
        }).cloned()
    {
        super::assign_new_lisp_frame_id(i, &primary);
    }
    if super::fontsets::selected_fontset_name(i, frame).is_none()
        && !super::fonts::apply_configured_default_face_font(i, frame)?
        && let Value::Str(name) = frame_parameter_value(i, frame, "font")
    {
        let inherited_size = frame_parameter_value(i, frame, "font-parameter").is_nil();
        super::fontsets::select_automatic_for_frame(
            i,
            frame,
            &name.borrow().to_unicode_lossy(),
            inherited_size,
        );
    }
    if i.loaded_dump.is_some() || frame.borrow().font_cell_size.is_none() {
        return Ok(Value::Nil);
    }
    let entries = crate::lisp::builtins::want_list(i, parameters)?;
    let width = state_assq(i, &entries, "width")
        .map_or(Value::Int(80), parameter_value);
    let height = state_assq(i, &entries, "height")
        .map_or(Value::Int(36), parameter_value);
    if let Some((cols, rows)) = geometry::initialize_primary(i, frame, width, height) {
        super::reflow_frame_windows(frame, cols, rows);
    }
    Ok(Value::Nil)
}

pub(super) fn initialize_raw_display(
    i: &mut Interp,
    frame: &FrameRef,
    parameters: Value,
) -> EvalResult {
    initialize_terminal(i, frame)?;
    initialize_palette(i, frame, Value::Nil)?;
    set_default(i, frame, "background-mode", Value::Nil)?;
    let entries = crate::lisp::builtins::want_list(i, &parameters)?;
    let face = Value::Sym(i.q("default"));
    let foreground = Value::Sym(i.q(":foreground"));
    let background = Value::Sym(i.q(":background"));
    let frame_value = Value::Frame(frame.clone());
    let fg = frame_parameter_value(i, frame, "foreground-color");
    let bg = frame_parameter_value(i, frame, "background-color");
    let set_face = Value::Sym(i.q("set-face-attribute"));
    i.apply(
        &set_face,
        vec![face, frame_value, foreground, fg, background, bg],
    )?;
    apply_font(i, frame, &entries, FrameStyle::NewFrame)
}

fn initialize_palette(i: &mut Interp, frame: &FrameRef, cursor: Value) -> Result<(), Flow> {
    set_default(i, frame, "foreground-color", Value::string("Black"))?;
    set_default(i, frame, "background-color", Value::string("White"))?;
    set_default(i, frame, "cursor-color", cursor)
}

fn set_default(i: &mut Interp, frame: &FrameRef, name: &str, value: Value) -> Result<(), Flow> {
    if frame_parameter_value(i, frame, name).is_nil() {
        let key = Value::Sym(i.q(name));
        store_frame_parameter(i, frame, key, value)?;
    }
    Ok(())
}

/// Apply initial command-line or early-init parameters to an existing window.
pub fn apply_initial_options(i: &mut Interp, frame: &FrameRef, parameters: Value) -> EvalResult {
    apply_style(i, frame, parameters, FrameStyle::InitialOptions)
}

fn apply_style(i: &mut Interp, frame: &FrameRef, parameters: Value, style: FrameStyle) -> EvalResult {
    let entries = crate::lisp::builtins::want_list(i, &parameters)?;
    let frame_value = Value::Frame(frame.clone());
    let reverse =
        state_assq(i, &entries, "reverse").is_some_and(|pair| parameter_value(pair).truthy());
    let explicit_background = state_assq(i, &entries, "background-color");
    if reverse {
        let reverse_video = Value::Sym(i.q("x-handle-reverse-video"));
        i.apply(
            &reverse_video,
            vec![frame_value.clone(), parameters.clone()],
        )?;
        // Reverse the initial colors, then restore explicit face colors as
        // x-create-frame-with-faces does.
        for (name, entry) in [
            (
                "foreground-color",
                state_assq(i, &entries, "foreground-color"),
            ),
            ("background-color", explicit_background),
        ] {
            if let Some(entry) = entry {
                let key = Value::Sym(i.q(name));
                store_frame_parameter(i, frame, key, parameter_value(entry))?;
            }
        }
    }
    let update_background =
        !matches!(style, FrameStyle::InitialOptions) || reverse || explicit_background.is_some();
    if update_background {
        let background_mode = Value::Sym(i.q("frame-set-background-mode"));
        i.apply(&background_mode, vec![frame_value.clone(), Value::t()])?;
        if state_assq(i, &entries, "cursor-color").is_none() {
            let mode = frame_parameter_value(i, frame, "background-mode");
            let dark = i.q("dark");
            let color = Value::string(if i.sym_is(&mode, dark) {
                "white"
            } else {
                "black"
            });
            let cursor = Value::Sym(i.q("cursor-color"));
            store_frame_parameter(i, frame, cursor, color)?;
        }
    }
    let mut face_parameters = parameters;
    let keys: &[&str] = if update_background {
        &["foreground-color", "background-color", "cursor-color"]
    } else {
        &["cursor-color"]
    };
    for name in keys {
        let color = frame_parameter_value(i, frame, name);
        if !color.is_nil() {
            let key = Value::Sym(i.q(name));
            face_parameters = Value::cons(Value::cons(key, color), face_parameters);
        }
    }
    let initialize_faces = Value::Sym(i.q("face-set-after-frame-default"));
    i.apply(&initialize_faces, vec![frame_value, face_parameters])?;
    apply_font(i, frame, &entries, style)
}

fn apply_font(i: &mut Interp, frame: &FrameRef, entries: &[Value], style: FrameStyle) -> EvalResult {
    let explicit_font = state_assq(i, entries, "font").map(parameter_value);
    if explicit_font.is_none()
        && matches!(style, FrameStyle::NewFrame)
        && super::fonts::apply_configured_default_face_font(i, frame)?
    {
        return Ok(Value::Nil);
    }
    let font = if let Some(font) = &explicit_font {
        font.clone()
    } else if !matches!(style, FrameStyle::InitialOptions)
        && let Some(backend) = i.font_family_list_backend.clone()
    {
        backend
            .default_fixed_pitch_font()
            .map_err(|error| i.error(error))?
            .map_or(Value::Nil, |(family, _)| Value::string(family))
    } else {
        Value::Nil
    };
    if !font.is_nil() {
        crate::lisp::builtins::misc::set_frame_font(
            i,
            vec![
                font.clone(),
                Value::Nil,
                Value::list(vec![Value::Frame(frame.clone())]),
                Value::t(),
            ].into(),
            (!matches!(style, FrameStyle::ProvisionalPrimary)).then_some(explicit_font.is_none()),
        )?;
        if explicit_font.is_some() {
            let parameter = Value::Sym(i.q("font-parameter"));
            store_frame_parameter(i, frame, parameter, font)?;
        }
    }
    Ok(Value::Nil)
}

fn parameter_value(entry: &Value) -> Value {
    match entry {
        Value::Cons(pair) => pair.borrow().cdr.clone(),
        _ => Value::Nil,
    }
}
