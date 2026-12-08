//! Small platform/process compatibility adapters and unsupported-operation surfaces.

use super::err_sym;

use super::display::geometry_offsets;

use crate::lisp::builtins::{arg, want_list, want_string};
use crate::lisp::{Interp, error::EvalResult, value::Value};

pub(super) fn f_send_string_to_terminal(i: &mut Interp, args: crate::lisp::Argv) -> EvalResult {
    let Value::Str(text) = &args[0] else {
        return Err(i.wrong_type_mut("stringp", &args[0]));
    };
    let bytes = crate::lisp::builtins::strfn::try_gnu_sbytes(i, text)?;
    let terminal = arg(&args, 1);
    if let Some(result) = crate::editor::attached_tty::write(i, &terminal, &bytes) {
        return result;
    }
    crate::stdio::write(&bytes);
    crate::stdio::flush();
    Ok(Value::Nil)
}

pub(super) fn f_flush_stdout(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    crate::stdio::flush();
    Ok(Value::Nil)
}

pub(super) fn f_command_line(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    // GNU recurses into the top-level loop; in batch that ends in
    // excessive-lisp-nesting. Signal a plain error instead.
    Err(i.error("command-line is for interactive use"))
}

pub(super) fn f_set_input_interrupt_mode(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    set_input_interrupt_mode(i, a[0].truthy())?;
    Ok(Value::Nil)
}

fn set_input_interrupt_mode(i: &mut Interp, enabled: bool) -> Result<(), crate::lisp::Flow> {
    let local = i.local_terminal.as_ref()
        .and_then(|terminal| terminal.set_input_interrupt_mode.as_ref());
    if let Some(set_mode) = local {
        set_mode(enabled)
            .map_err(|error| i.error(format!("Cannot set terminal input interrupts: {error}")))?;
    }
    if let Some(backend) = &i.attached_terminal_backend
        && let Err(error) = backend.set_input_interrupt_mode(enabled)
    {
        if let Some(set_mode) = local {
            let _ = set_mode(i.input_interrupt_mode);
        }
        return Err(i.error(format!("Cannot set attached terminal input interrupts: {error}")));
    }
    i.input_interrupt_mode = enabled;
    Ok(())
}

pub(super) fn f_set_input_mode(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = Value::Nil;
    set_input_interrupt_mode(i, a[0].truthy())?;
    set_output_flow_control(i, &terminal, a[1].truthy())?;
    super::coding::set_input_meta_mode(i, &terminal, &a[2]);
    let quit = arg(&a, 3);
    if !quit.is_nil() {
        set_quit_char(i, &quit)?;
    }
    Ok(Value::Nil)
}

pub(super) fn f_set_quit_char(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    set_quit_char(i, &a[0])?;
    Ok(Value::Nil)
}

fn set_quit_char(i: &mut Interp, value: &Value) -> Result<(), crate::lisp::Flow> {
    if !crate::editor::winxtra::local_terminal(i, &Value::Nil).is_some_and(|tty| tty.controlling) {
        return Ok(());
    }
    // GNU validates through 256 inclusive and stores the low eight bits.
    let Some(code) = value.int().filter(|code| (0..=256).contains(code)) else {
        return Err(i.error("QUIT must be an ASCII character"));
    };
    let tty = i.local_terminal.as_mut().unwrap();
    (tty.set_quit_char)(code as u8);
    tty.quit_char = code as u8;
    Ok(())
}

pub(super) fn f_set_output_flow_control(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 1);
    crate::editor::winxtra::want_terminal_live(i, &terminal)?;
    set_output_flow_control(i, &terminal, a[0].truthy())
}

fn set_output_flow_control(i: &mut Interp, terminal: &Value, enabled: bool) -> EvalResult {
    if let Some(index) = crate::editor::attached_tty::index(i, terminal) {
        let tty = &i.attached_terminals[index];
        if let Some(backend) = &i.attached_terminal_backend {
            backend.set_output_flow_control(&tty.name, enabled)
                .map_err(|error| i.error(format!("Cannot set terminal flow control: {error}")))?;
        }
        i.attached_terminals[index].output_flow_control = enabled;
    } else if crate::editor::winxtra::local_terminal(i, terminal).is_some() {
        let tty = i.local_terminal.as_ref().unwrap();
        if let Some(set_flow) = &tty.set_output_flow_control {
            set_flow(enabled)
                .map_err(|error| i.error(format!("Cannot set terminal flow control: {error}")))?;
        }
        i.local_terminal.as_mut().unwrap().output_flow_control = enabled;
    }
    Ok(Value::Nil)
}

pub(super) fn f_format_mode_line(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    crate::frontend::format_mode_line(i, a)
}

pub(super) fn f_byte_to_string(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let n = crate::lisp::builtins::want_fixnum(i, &a[0])?;
    if !(0..=255).contains(&n) {
        return Err(i.error("Invalid byte"));
    }
    crate::lisp::builtins::call_canonical_builtin(i, "unibyte-string", vec![a[0].clone()])
}

pub(super) fn f_get_load_suffixes(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::list(crate::lisp::load::load_suffixes(i, true, false)?))
}

pub(super) fn f_daemonp(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Ok(match crate::lifecycle::daemon::name() {
        Some(Some(name)) => Value::string(name),
        Some(None) => Value::t(),
        None => Value::Nil,
    })
}

pub(super) fn f_daemon_initialized(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    use crate::lifecycle::daemon::{ReadyError, mark_ready};
    let after_init = i.q("after-init-time");
    mark_ready(i.symbol_value(after_init).truthy())
        .map(|()| Value::t())
        .map_err(|error| {
            i.error(match error {
                ReadyError::NotDaemon => "This function can only be called if emacs is run as a daemon",
                ReadyError::AlreadyReady => "The daemon has already been initialized",
                ReadyError::BeforeInit => "This function can only be called after loading the init files",
                ReadyError::Io => "I/O error during daemon initialization",
            })
        })
}

pub(super) fn f_signal_names(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    // POSIX names in reverse signal-number order, as GNU's `signal-names'.
    const NAMES: &[&str] = &[
        "USR2", "USR1", "INFO", "WINCH", "PROF", "VTALRM", "XFSZ", "XCPU", "IO", "TTOU", "TTIN",
        "CHLD", "CONT", "TSTP", "STOP", "URG", "TERM", "ALRM", "PIPE", "SYS", "SEGV", "BUS",
        "KILL", "FPE", "EMT", "ABRT", "TRAP", "ILL", "QUIT", "INT", "HUP", "EXIT",
    ];
    Ok(Value::list(
        NAMES.iter().map(|s| Value::string(*s)).collect(),
    ))
}

/// `gui-get-selection' — GNU's Lisp definition calls
/// `gui-selection-exists-p', which is void in batch; the
/// void-function error propagates.
pub(super) fn f_gui_get_selection(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let f = Value::Sym(i.q("gui-selection-exists-p"));
    i.call_function(&f, &Value::Nil, None)
}

/// `x-open-connection' — initialize the attached AppKit frontend.
pub(super) fn f_x_open_connection(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU xfns.c Fx_open_connection: CHECK_STRING(DISPLAY) runs before
    // the connection attempt — a bad arg does NOT count as "attempted"
    // for the xw-* color functions.
    if !matches!(&a[0], Value::Str(_)) {
        return Err(i.wrong_type_mut("stringp", &a[0]));
    }
    if cfg!(target_os = "macos") && let Some(backend) = i.frame_window_backend.clone() {
        backend.open_display().map_err(|error| i.error(error))?;
        crate::editor::ns_frame::ensure_terminal(i, Some(a[0].clone()))?;
    }
    i.x_display_attempted = true;
    Ok(Value::Nil)
}

pub(super) fn f_x_display_list(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Ok(crate::editor::ns_terminal_name(i).map_or(Value::Nil, |name| Value::list(vec![name])))
}

pub(super) fn f_x_close_connection(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    crate::editor::ns_frame::check_terminal(i, &a[0])?;
    if i.frame_window_backend.is_some() {
        // NSApp's terminate: override queues KEY_NS_POWER_OFF on the
        // selected frame. The text startup terminal exposes its raw name.
        let event = if i.selected_frame.as_ref()
            .is_some_and(|frame| crate::editor::frame_is_nextstep(i, frame))
        {
            "ns-power-off"
        } else {
            "268435457"
        };
        let key = crate::editor::event_code_for(event);
        i.pending_frontend_input.push_back(crate::frontend::InputEvent::Key(key));
    }
    Ok(Value::Nil)
}

/// `x-show-tip' — GNU xfns.c Fx_show_tip: CHECK_STRING(STRING),
/// then decode_live_frame(FRAME), only then the window-system check
/// ("Window system frame should be used" on a tty frame).
pub(super) fn f_x_show_tip(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !matches!(&a[0], Value::Str(_)) {
        return Err(i.wrong_type_mut("stringp", &a[0]));
    }
    let frame = crate::editor::frame_live(i, &arg(&a, 1))?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(i.error("Window system frame should be used"));
    }
    let timeout = a
        .get(3)
        .filter(|value| !value.is_nil())
        .cloned()
        .or_else(|| {
            i.q_soft("x-show-tooltip-timeout")
                .and_then(|symbol| i.default_toplevel_value(symbol))
        })
        .unwrap_or(Value::Int(5));
    match &timeout {
        Value::Int(value) if *value >= 0 => {}
        Value::Float(value) if value.is_finite() && **value >= 0.0 => {}
        _ => return Err(i.wrong_type_mut("numberp", &timeout)),
    }
    let dx = match a.get(4) {
        None | Some(Value::Nil) => 5,
        Some(Value::Int(value)) => *value,
        Some(value) => return Err(i.wrong_type_mut("fixnump", value)),
    };
    let dy = match a.get(5) {
        None | Some(Value::Nil) => -10,
        Some(Value::Int(value)) => *value,
        Some(value) => return Err(i.wrong_type_mut("fixnump", value)),
    };
    let parameters = a.get(2).cloned().unwrap_or(Value::Nil);
    let tooltip_position = crate::frontend::GridTooltipPosition {
        left: tooltip_parameter(i, &parameters, "left"),
        right: tooltip_parameter(i, &parameters, "right"),
        top: tooltip_parameter(i, &parameters, "top"),
        bottom: tooltip_parameter(i, &parameters, "bottom"),
        pointer: i.gui_mouse_absolute_position,
        dx,
        dy,
    };
    clear_gui_tip(i)?;
    let run_at_time = Value::Sym(i.q("run-at-time"));
    let hide_tip = Value::Sym(i.q("x-hide-tip"));
    let timer = i.apply(&run_at_time, vec![timeout, Value::Nil, hide_tip])?;
    let Value::Str(text) = &a[0] else {
        unreachable!();
    };
    i.gui_tip = Some(crate::frontend::grid_tooltip_from_string(i, text, &frame));
    i.gui_tip_frame_id = Some(frame.borrow().id);
    i.gui_tip_position = Some(tooltip_position);
    i.gui_tip_timer = Some(timer);
    Ok(Value::Nil)
}

fn tooltip_parameter(i: &mut Interp, parameters: &Value, name: &str) -> Option<i128> {
    let key = i.q_soft(name)?;
    parameters
        .list_to_vec()
        .ok()?
        .into_iter()
        .find_map(|entry| {
            let Value::Cons(cell) = entry else {
                return None;
            };
            let cell = cell.borrow();
            (matches!(cell.car, Value::Sym(symbol) if symbol == key))
                .then(|| cell.cdr.int())
                .flatten()
        })
}

pub(crate) fn clear_gui_tip(i: &mut Interp) -> EvalResult {
    if let Some(timer) = i.gui_tip_timer.clone() {
        let cancel_timer = Value::Sym(i.q("cancel-timer"));
        i.apply(&cancel_timer, vec![timer])?;
    }
    let was_visible = i.gui_tip.take().is_some();
    i.gui_tip_frame_id = None;
    i.gui_tip_position = None;
    i.gui_tip_timer = None;
    Ok(Value::from_bool(was_visible))
}

pub(super) fn f_x_hide_tip(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    clear_gui_tip(i)
}

/// `x-get-resource' — query the selected GUI terminal's resource database.
pub(super) fn f_x_get_resource(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let Some(frame) = i
        .selected_frame
        .clone()
        .filter(|frame| !frame.borrow().dead)
    else {
        return Err(i.error("Window system is not in use or not initialized"));
    };
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(i.error("Window system is not in use or not initialized"));
    }
    let attribute = want_string(i, &a[0])?.to_unicode_lossy();
    let class = want_string(i, &a[1])?.to_unicode_lossy();
    let component = match a.get(2).filter(|value| !value.is_nil()) {
        Some(value) => Some(want_string(i, value)?.to_unicode_lossy()),
        None => None,
    };
    let subclass = match a.get(3).filter(|value| !value.is_nil()) {
        Some(value) => Some(want_string(i, value)?.to_unicode_lossy()),
        None => None,
    };
    if component.is_some() != subclass.is_some() {
        return Err(i.error("x-get-resource: must specify both COMPONENT and SUBCLASS or neither"));
    }
    if i.q_soft("inhibit-x-resources")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy())
    {
        return Ok(Value::Nil);
    }
    let app = i
        .q_soft("invocation-name")
        .and_then(|symbol| match i.symbol_value(symbol) {
            Value::Str(name) => Some(name.borrow().to_unicode_lossy()),
            _ => None,
        })
        .unwrap_or_else(|| "remacs".to_owned());
    let name = match component {
        Some(component) => format!("{app}.{component}.{attribute}"),
        None => format!("{app}.{attribute}"),
    };
    let class = match subclass {
        Some(subclass) => format!("Emacs.{class}.{subclass}"),
        None => format!("Emacs.{class}"),
    };
    let window_system = i
        .q_soft("window-system")
        .map(|symbol| crate::lisp::eval::plist_get(&frame.borrow().params, symbol))
        .unwrap_or(Value::Nil);
    #[cfg(target_os = "macos")]
    if matches!(&window_system, Value::Sym(symbol) if i.symbol_name(*symbol) == "ns") {
        let resource = class.strip_prefix("Emacs.").unwrap_or(&class);
        let value = crate::lisp::builtins::nsgui::f_ns_get_resource(
            i,
            crate::lisp::Argv::new(vec![Value::Nil, Value::string(resource)]),
        )?;
        return Ok(match value {
            Value::Str(value) => {
                let value = value.borrow().to_unicode_lossy();
                if value
                    .get(..3)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("YES"))
                {
                    Value::string("true")
                } else if value
                    .get(..2)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("NO"))
                {
                    Value::string("false")
                } else if value.is_empty() {
                    Value::Nil
                } else {
                    Value::string(value)
                }
            }
            value => value,
        });
    }
    let _ = window_system;
    let Some(backend) = i.x_resource_backend.clone() else {
        return Ok(Value::Nil);
    };
    let value = backend
        .get_string_resource(&name, &class)
        .map_err(|error| i.error(error))?;
    Ok(value
        .filter(|value| !value.is_empty())
        .map(Value::string)
        .unwrap_or(Value::Nil))
}

/// The three ints in (cddr (tty-color-desc …)), or None.
pub(super) fn desc_rgb3(desc: &Value) -> Option<(i128, i128, i128)> {
    let tail = crate::lisp::builtins::listfn::nthcdr_of(desc, 2);
    let v = tail.list_to_vec().ok()?;
    match v.as_slice() {
        [Value::Int(r), Value::Int(g), Value::Int(b), ..] => Some((*r, *g, *b)),
        _ => None,
    }
}

pub(super) fn f_version_list_not_zero(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU: listp arg, first non-zero elt or 0.
    let items = match &a[0] {
        Value::Nil => Vec::new(),
        Value::Cons(_) => want_list(i, &a[0])?,
        other => return Err(i.wrong_type_mut("listp", other)),
    };
    Ok(items
        .into_iter()
        .find(|v| !matches!(v, Value::Int(0)))
        .unwrap_or(Value::Int(0)))
}

pub(super) fn f_message_box(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    crate::lisp::builtins::evalfn::f_message(i, a)
}

fn parse_geometry_size(text: &crate::lisp::text::EmacsStr) -> Option<u32> {
    if text.is_empty() {
        return None;
    }
    let mut size = 0u32;
    for c in text.chars() {
        if !c.is_ascii_digit() {
            return None;
        }
        // GNU parses through strtoul and clips the result to UINT_MAX.
        size = size
            .saturating_mul(10)
            .saturating_add(c.code() - b'0' as u32);
    }
    Some(size)
}

pub(super) fn f_x_parse_geometry(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU returns an alist ((height . H) (width . W) (top . Y) (left . X)).
    let s = match &a[0] {
        Value::Str(s) => s.borrow().clone(),
        other => return Err(i.wrong_type_mut("stringp", other)),
    };
    // The native parser reads a C string. On NS a space before its
    // terminator selects the Lisp parser, which receives the original string.
    let s = s.split('\0').next().unwrap_or_default();
    #[cfg(target_os = "macos")]
    if s.contains(' ') {
        let parser = Value::Sym(i.q("ns-parse-geometry"));
        return i.apply(&parser, vec![a[0].clone()]);
    }
    let mut w = None;
    let mut h = None;
    // The first sign starts the position part; sizes are digits separated
    // by either case of `x'.  XParseGeometry also ignores a leading `='.
    let split_at = s
        .chars()
        .position(|c| c == '+' || c == '-')
        .unwrap_or(s.len());
    let (size, pos) = s.split_at(split_at);
    let size = size.strip_prefix("=").unwrap_or(size);
    if !size.is_empty() {
        if let Some((width, height)) = size.split_once('x').or_else(|| size.split_once('X')) {
            if !width.is_empty() {
                let Some(width) = parse_geometry_size(width) else {
                    return Ok(Value::Nil);
                };
                w = Some(width);
            }
            let Some(height) = parse_geometry_size(height) else {
                return Ok(Value::Nil);
            };
            h = Some(height);
        } else {
            let Some(width) = parse_geometry_size(size) else {
                return Ok(Value::Nil);
            };
            w = Some(width);
        }
    }
    let Some([parsed_left, parsed_top]) = geometry_offsets(pos) else {
        return Ok(Value::Nil);
    };
    let left = parsed_left;
    let top = parsed_top;
    let mut items: Vec<Value> = Vec::new();
    for (name, v) in [("height", h), ("width", w)] {
        if let Some(n) = v {
            items.push(Value::cons(
                Value::Sym(i.q(name)),
                Value::Int(i128::from(n)),
            ));
        }
    }
    for (name, v) in [("top", top), ("left", left)] {
        if let Some((n, negative_zero)) = v {
            let value = if negative_zero {
                Value::list(vec![Value::Sym(i.q("-")), Value::Int(0)])
            } else {
                Value::Int(i128::from(n))
            };
            items.push(Value::cons(Value::Sym(i.q(name)), value));
        }
    }
    Ok(Value::list(items))
}

pub(super) fn f_current_bidi_paragraph_direction(
    i: &mut Interp,
    a: crate::lisp::Argv,
) -> EvalResult {
    // GNU Fcurrent_bidi_paragraph_direction: nil →
    // current buffer; a non-buffer arg is `bufferp'.
    match a.first() {
        None | Some(Value::Nil) | Some(Value::Buffer(_)) => {}
        Some(other) => return Err(i.wrong_type_mut("bufferp", other)),
    }
    let buffer = match a.first() {
        Some(Value::Buffer(buffer)) => buffer.clone(),
        _ => match i.current_buffer_ref() {
            Some(buffer) => buffer,
            None => return Ok(Value::Sym(i.q("left-to-right"))),
        },
    };
    let buffer_id = buffer.borrow().id;
    if !crate::frontend::buffer_setting(i, "bidi-display-reordering", buffer_id).truthy()
        || !crate::frontend::buffer_setting(i, "enable-multibyte-characters", buffer_id).truthy()
    {
        return Ok(Value::Sym(i.q("left-to-right")));
    }
    let configured_direction =
        crate::frontend::buffer_setting(i, "bidi-paragraph-direction", buffer_id);
    if !configured_direction.is_nil() {
        return Ok(configured_direction);
    }

    let case_fold_search =
        crate::frontend::buffer_setting(i, "case-fold-search", buffer_id).truthy();
    let start_re = match crate::frontend::buffer_setting(i, "bidi-paragraph-start-re", buffer_id) {
        Value::Str(pattern) => Some(
            crate::lisp::regexp::compile_case(&pattern.borrow(), case_fold_search)
                .map_err(|error| err_sym(i, "invalid-regexp", vec![Value::string(error.0)]))?,
        ),
        _ => None,
    };
    let separate_re =
        match crate::frontend::buffer_setting(i, "bidi-paragraph-separate-re", buffer_id) {
            Value::Str(pattern) => Some(
                crate::lisp::regexp::compile_case(&pattern.borrow(), case_fold_search)
                    .map_err(|error| {
                        err_sym(i, "invalid-regexp", vec![Value::string(error.0)])
                    })?,
            ),
            _ => None,
        };
    let syntax = crate::editor::re_syntax(i);
    let category = crate::editor::re_category(i);
    let paragraph_text = {
        let bb = buffer.borrow();
        let point = bb.point().clamp(bb.begv, bb.zv);
        let first_line = bb.text.line_of_pos(bb.begv);
        let last_line = bb.text.line_of_pos(bb.zv);
        let mut point_line = bb.text.line_of_pos(point);
        let lines: Vec<String> = (first_line..=last_line)
            .map(|line| {
                let start = bb.text.line_start(line).max(bb.begv);
                let end = bb.text.line_end(start).min(bb.zv);
                bb.text.substring(start, end).to_unicode_lossy()
            })
            .collect();
        let line_text = |line: usize| lines[line.saturating_sub(first_line)].as_str();
        let line_is_blank = |line: usize| line_text(line).chars().all(char::is_whitespace);
        let regex_matches_line = |line: usize, regex: &crate::lisp::regexp::Regex| {
            let chars: Vec<crate::lisp::value::EmacsChar> =
                line_text(line).chars().map(Into::into).collect();
            crate::lisp::regexp::match_at(
                regex,
                &chars,
                0,
                &syntax,
                &category,
                crate::lisp::regexp::NO_POINT,
            )
            .is_some()
        };
        let is_start_line = |line: usize| {
            start_re
                .as_ref()
                .map_or_else(|| line_is_blank(line), |regex| regex_matches_line(line, regex))
        };
        let is_separate_line = |line: usize| {
            separate_re
                .as_ref()
                .map_or_else(|| line_is_blank(line), |regex| regex_matches_line(line, regex))
        };
        if start_re.is_none() && separate_re.is_none() && line_is_blank(point_line) {
            let mut previous = point_line;
            while previous > first_line && line_is_blank(previous) {
                previous -= 1;
            }
            if !line_is_blank(previous) {
                point_line = previous;
            } else if let Some(next) =
                (point_line.saturating_add(1)..=last_line).find(|line| !line_is_blank(*line))
            {
                point_line = next;
            }
        } else if is_separate_line(point_line) && !is_start_line(point_line) {
            while point_line > first_line {
                point_line -= 1;
                if !is_separate_line(point_line) {
                    break;
                }
            }
        }
        let mut start_line = point_line;
        while start_line > first_line && !is_start_line(start_line) {
            start_line -= 1;
        }
        let mut end_line = point_line;
        while end_line < last_line
            && !is_start_line(end_line + 1)
            && !is_separate_line(end_line + 1)
        {
            end_line += 1;
        }
        let mut text = String::new();
        for line in start_line..=end_line {
            if line != start_line {
                text.push(' ');
            }
            text.push_str(&line_text(line));
        }
        text
    };
    let is_rtl = unicode_bidi::BidiInfo::new(&paragraph_text, None)
        .paragraphs
        .first()
        .is_some_and(|paragraph| paragraph.level.is_rtl());
    let direction = if is_rtl {
        i.q("right-to-left")
    } else {
        i.q("left-to-right")
    };
    Ok(Value::Sym(direction))
}

pub(super) fn f_bidi_string_mark_left_to_right(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let s = want_string(i, &a[0])?;
    // GNU's bidi.c: if STR contains a character of strong R or AL
    // bidi type, return STR followed by U+200E LEFT-TO-RIGHT MARK so
    // subsequent text resolves LTR; otherwise return STR unchanged.
    let rtl = s.chars().any(|ch| {
        let u = (ch).code() as u32;
        crate::lisp::builtins::bidi_table::BIDI_CLASS_TABLE
            .binary_search_by(|&(lo, hi, _)| {
                if u < lo {
                    std::cmp::Ordering::Greater
                } else if u > hi {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .map(|idx| {
                matches!(
                    crate::lisp::builtins::bidi_table::BIDI_CLASS_TABLE[idx].2,
                    "R" | "AL"
                )
            })
            .unwrap_or(false)
    });
    Ok(if rtl {
        let mut marked = s;
        marked.push('\u{200e}');
        Value::string(marked)
    } else {
        a[0].clone()
    })
}

/// `glyph-char`/`glyph-face` — GNU Lisp accessors over glyph codes:
/// a plain char maps to itself / no face.
pub(super) fn f_glyph_char(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        v @ Value::Int(_) => Ok(v.clone()),
        Value::Cons(c) => Ok(c.borrow().car.clone()),
        other => Err(i.wrong_type_mut("numberp", other)),
    }
}

/// `make-glyph-code` — GNU returns CHAR alone for no face, else a
/// (CHAR . FACE-ID) cons where FACE-ID is the face's index in the
/// face table (GNU's `lookup_named_face' result).
pub(super) fn f_make_glyph_code(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Int(_) => {}
        other => return Err(i.wrong_type_mut("characterp", other)),
    }
    match a.get(1) {
        None | Some(Value::Nil) => Ok(a[0].clone()),
        Some(face) => {
            let name = match face {
                Value::Sym(s) => *s,
                _ => return Err(i.wrong_type_mut("symbolp", face)),
            };
            match i.face_table.iter().position(|(n, _)| *n == name) {
                Some(id) => Ok(Value::cons(a[0].clone(), Value::Int(id as i128))),
                // Unknown face: GNU falls back to the bare char.
                None => Ok(a[0].clone()),
            }
        }
    }
}

pub(super) fn f_internal_handle_focus_in(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU validates EVENT is a (focus-in/out LIVE-FRAME) cons.
    let ok = match &a[0] {
        Value::Cons(c) => {
            let (car, cadr) = {
                let cc = c.borrow();
                let cadr = match &cc.cdr {
                    Value::Cons(d) => d.borrow().car.clone(),
                    _ => Value::Nil,
                };
                (cc.car.clone(), cadr)
            };
            let head_ok = match &car {
                Value::Sym(s) => {
                    let n = i.symbol_name(*s);
                    n == "focus-in" || n == "focus-out"
                }
                _ => false,
            };
            head_ok && matches!(cadr, Value::Frame(_))
        }
        _ => false,
    };
    if ok {
        Ok(Value::Nil)
    } else {
        Err(i.error("Invalid focus-in event"))
    }
}

pub(super) fn f_re_describe_compiled(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Str(_) | Value::Nil => Ok(Value::Nil),
        other => Err(i.wrong_type_mut("stringp", other)),
    }
}

/// `network-lookup-address-info` — real getaddrinfo; GNU shape:
/// IPv4 → [A B C D 0], IPv6 → [S0..S7 0]; nil on lookup failure.
pub(super) fn f_network_lookup_address_info(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let host = want_string(i, &a[0])?;
    let mut want4 = true;
    let mut want6 = true;
    if let Some(fam) = a.get(1) {
        if !fam.is_nil() {
            match i
                .sym_id(fam)
                .map(|s| i.symbol_name(s).to_string())
                .as_deref()
            {
                Some("ipv4") => want6 = false,
                Some("ipv6") => want4 = false,
                _ => {
                    let e = i.q("error");
                    return Err(i.signal_data(e, vec![Value::string("Unsupported family")]));
                }
            }
        }
    }
    let hint = arg(&a, 2);
    let numeric_symbol = i.q("numeric");
    let numeric = i.sym_id(&hint) == Some(numeric_symbol);
    if hint.truthy() && !numeric {
        return Err(i.error("Unsupported hints value"));
    }
    crate::lisp::process::validate_hostname(i, &a[0])?;
    let resolved = if numeric {
        crate::lisp::process::address::numeric(&host, 0)
    } else {
        crate::lisp::process::address::resolve(&host, 0)
    };
    let addrs: Vec<std::net::SocketAddr> = resolved.map(Iterator::collect).unwrap_or_default();
    // GNU dedupes; keep first occurrences in order.
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for sa in addrs {
        if !seen.insert(sa) {
            continue;
        }
        match sa {
            std::net::SocketAddr::V4(v4) if want4 => {
                let o = v4.ip().octets();
                out.push(Value::vector(vec![
                    Value::Int(o[0] as i128),
                    Value::Int(o[1] as i128),
                    Value::Int(o[2] as i128),
                    Value::Int(o[3] as i128),
                    Value::Int(0),
                ]));
            }
            std::net::SocketAddr::V6(v6) if want6 => {
                let mut elts: Vec<Value> = v6
                    .ip()
                    .segments()
                    .iter()
                    .map(|s| Value::Int(*s as i128))
                    .collect();
                elts.push(Value::Int(0));
                out.push(Value::vector(elts));
            }
            _ => {}
        }
    }
    Ok(Value::list(out))
}

/// `bidi-find-overridden-directionality` (FROM TO OBJECT &optional BASE-DIR):
/// GNU decodes OBJECT first — buffer/window accepted, anything else
/// non-nil is CHECK_STRING — then validate_interval_range/s u b a r r a y
/// bounds-checks FROM/TO as positions.  No bidi → nil.
pub(super) fn f_bidi_find_overridden(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let object_is_str = match &a[2] {
        Value::Nil | Value::Buffer(_) | Value::Window(_) => false,
        Value::Str(_) => true,
        other => return Err(i.wrong_type_mut("stringp", other)),
    };
    if object_is_str {
        let Value::Str(s) = &a[2] else { unreachable!() };
        // GNU bidi.c: unibyte strings are always strong LTR — nil is
        // returned BEFORE validate_subarray, so bad FROM/TO never
        // get type-checked on a unibyte object.
        if !i.is_multibyte_str(s) {
            return Ok(Value::Nil);
        }
        // validate_subarray: FROM/TO 0-based positions in the string.
        let len = s.borrow().chars().count() as i128;
        let from = crate::lisp::builtins::want_int_or_mark(i, &a[0])?;
        let to = crate::lisp::builtins::want_int_or_mark(i, &a[1])?;
        if from < 0 || to < from || to > len {
            return Err(err_sym(
                i,
                "args-out-of-range",
                vec![a[0].clone(), a[1].clone()],
            ));
        }
        return Ok(Value::Nil);
    }
    // Buffer path: FROM/TO are 1-based integer-or-marker positions.
    let from = crate::lisp::builtins::want_int_or_mark(i, &a[0])?;
    let to = crate::lisp::builtins::want_int_or_mark(i, &a[1])?;
    let (begv, zv) = {
        let b = match &a[2] {
            Value::Buffer(buf) => buf.clone(),
            _ => crate::buffer::primitives::cur(i),
        };
        let bb = b.borrow();
        (bb.begv as i128, bb.zv as i128)
    };
    if from < begv + 1 || from > zv + 1 || to < from || to > zv + 1 {
        return Err(err_sym(
            i,
            "args-out-of-range",
            vec![a[0].clone(), a[1].clone()],
        ));
    }
    Ok(Value::Nil)
}

/// `bidi-resolved-levels` — GNU fixnump-checks its arg; nil without bidi.
pub(super) fn f_bidi_resolved_levels(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if let Some(v) = a.first() {
        if !v.is_nil() && !matches!(v, Value::Int(_)) {
            return Err(i.wrong_type_mut("fixnump", v));
        }
    }
    Ok(Value::Nil)
}

pub(super) fn f_module_load(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    crate::lisp::module::load(i, &a[0])
}

/// `completion--flex-cost-gotoh` — GNU's affine-gap flex cost:
/// (COST POS1 POS2 ...) or nil when NEEDLE isn't a subsequence of
/// STRING. Empirical model: 5 if the match doesn't start at 0, plus
/// 9 + gap-len per interior gap; trailing text is free.
pub(super) fn f_flex_cost_gotoh(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let needle = want_string(i, &a[0])?;
    let hay = want_string(i, &a[1])?;
    if needle.is_empty() || hay.is_empty() {
        return Ok(Value::Nil);
    }
    let hc: Vec<crate::lisp::value::EmacsChar> = hay.chars().collect();
    let mut pos: Vec<usize> = Vec::new();
    let mut from = 0usize;
    for nc in needle.chars() {
        match hc[from..].iter().position(|c| *c == nc) {
            Some(off) => {
                pos.push(from + off);
                from += off + 1;
            }
            None => return Ok(Value::Nil),
        }
    }
    let mut cost: i128 = if pos[0] > 0 { 5 } else { 0 };
    for w in pos.windows(2) {
        let gap = w[1] - w[0] - 1;
        if gap > 0 {
            cost += 9 + gap as i128;
        }
    }
    let mut out = vec![Value::Int(cost)];
    out.extend(pos.iter().map(|p| Value::Int(*p as i128)));
    Ok(Value::list(out))
}

pub(super) fn f_profiler_cpu_running_p(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Ok(if i.cpu_profiler {
        Value::t()
    } else {
        Value::Nil
    })
}

#[cfg(test)]
mod geometry_symbol_identity_tests {
    use super::*;
    use crate::lisp::obarray::Obarray;

    #[test]
    fn tooltip_parameter_keeps_its_original_key_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let key = interp.q("top");
        let parameters = Value::list(vec![Value::cons(Value::Sym(key), Value::Int(7))]);
        assert!(interp.obarray.unintern_symbol(key));
        let replacement = interp.intern("top");

        assert_ne!(key, replacement);
        assert_eq!(tooltip_parameter(&mut interp, &parameters, "top"), Some(7));
    }

    #[test]
    fn parsed_geometry_uses_the_original_keyword_symbols_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let originals: Vec<_> = ["height", "width", "top", "left"]
            .into_iter()
            .map(|name| interp.q(name))
            .collect();
        for (name, original) in ["height", "width", "top", "left"]
            .into_iter()
            .zip(&originals)
        {
            assert!(interp.obarray.unintern_symbol(*original));
            let _ = interp.intern(name);
        }

        let geometry =
            f_x_parse_geometry(&mut interp, vec![Value::string("80x24+3+5")].into()).unwrap();
        let keys: Vec<_> = geometry
            .list_to_vec()
            .unwrap()
            .into_iter()
            .filter_map(|entry| match entry {
                Value::Cons(cell) => match cell.borrow().car.clone() {
                    Value::Sym(symbol) => Some(symbol),
                    _ => None,
                },
                _ => None,
            })
            .collect();

        assert!(originals.iter().all(|symbol| keys.contains(symbol)));
    }
}
