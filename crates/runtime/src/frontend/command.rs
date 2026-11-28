//! Shared editor command dispatch and nested minibuffer input loops.
#[cfg(test)]
use super::render_grid;
use super::{
    FrameVisibility, GridScrollBarOrientation, InputEvent, KeyIo, MouseArea, MouseButton,
    MouseInput, MousePosition, MouseWheelDirection, RedisplayRequest,
};
use crate::lisp::Flow;
use crate::lisp::text::{EmacsChar, EmacsStr, EmacsText};
use crate::{
    editor::{CHAR_ALT, CHAR_CTL, CHAR_HYPER, CHAR_META, CHAR_SHIFT, CHAR_SUPER},
    lisp::{Interp, Value},
};
use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};
mod isearch;
use isearch::*;

/// Macro replay has no physical device, but isearch still needs the shared
/// loop to consume the macro's remaining keys. Redisplay is inert here.
struct MacroReplayKeyIo;

impl KeyIo for MacroReplayKeyIo {
    fn poll_key(&mut self, _dur: Duration) -> io::Result<Option<i128>> {
        Ok(None)
    }

    fn unread(&mut self, _key: i128) {}

    fn render(&mut self, _interp: &Interp) -> io::Result<()> {
        Ok(())
    }

    fn draw_echo(&mut self, _text: &str) -> io::Result<()> {
        Ok(())
    }

    fn size(&self) -> (usize, usize) {
        (0, 0)
    }
}

pub(super) fn sync_mouse_absolute_pixel_position<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
) {
    if let Some(position) = term.borrow().mouse_absolute_pixel_position(i) {
        i.gui_mouse_absolute_position = Some(position);
    }
}

pub(super) fn sync_nested_frame_geometry<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
) -> Result<(), crate::lisp::Flow> {
    sync_frontend_window_sizes(i, term.borrow().size());
    run_frontend_changes(term, i)?;
    Ok(())
}

fn sync_frontend_window_sizes(i: &Interp, (width, height): (usize, usize)) {
    if let Some(frame) = i.selected_frame.as_ref()
        && !crate::editor::attached_tty::has_frame(i, frame)
        && crate::editor::ns_frame::requested_viewport(frame).is_none()
    {
        crate::editor::tty_layout::sync_physical_size(frame, (width, height));
    }
}

fn sync_frame_pixel_geometry<T: KeyIo>(term: &std::rc::Rc<std::cell::RefCell<T>>, i: &mut Interp) {
    let geometry = term.borrow().frame_pixel_geometry();
    if geometry.is_empty() {
        return;
    }
    let pixel_width = i.q("pixel-width");
    let pixel_height = i.q("pixel-height");
    for (frame_id, width, height) in geometry {
        let Some(frame) = i
            .frames
            .iter()
            .find(|frame| frame.borrow().id == frame_id)
            .cloned()
        else {
            continue;
        };
        let mut frame = frame.borrow_mut();
        let width_changed =
            crate::lisp::eval::plist_get(&frame.params, pixel_width).int() != Some(width);
        let height_changed =
            crate::lisp::eval::plist_get(&frame.params, pixel_height).int() != Some(height);
        if !width_changed && !height_changed {
            continue;
        }
        let mut params = frame.params.clone();
        params = crate::lisp::eval::plist_put_front(
            &params,
            &Value::Sym(pixel_width),
            Value::Int(width),
        );
        params = crate::lisp::eval::plist_put_front(
            &params,
            &Value::Sym(pixel_height),
            Value::Int(height),
        );
        frame.params = params;
    }
}

fn run_frontend_changes<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
) -> Result<bool, crate::lisp::Flow> {
    crate::editor::attached_tty::sync_sizes(i);
    sync_frame_pixel_geometry(term, i);
    crate::editor::changes::run(i)
}

/// A batch startup can reach the command loop when a replacement for
/// `kill-emacs' returns.  The threaded GNU event loop waits for queued
/// events and timers here; it neither enters terminal mode nor consumes
/// redirected stdin as editor commands.
pub fn run_batch_editor(i: &mut Interp) -> Result<(), crate::lisp::Flow> {
    use crate::lisp::{Flow, Value};
    let top_level = Value::Sym(i.q("top-level"));
    match run_headless_commands(i, &top_level, false) {
        Err(Flow::Throw(tag, _)) if crate::lisp::builtins::eq_values(&tag, &top_level) => {
            // keyboard.c exits batch mode directly after the command-loop
            // catch returns, even when the public function cell was replaced.
            i.finish_quit_unwind();
            let result = crate::lisp::builtins::evalfn::f_kill_emacs(i, vec![Value::t()].into());
            i.offer_flow(result).map(|_| ())
        }
        other => other,
    }
}

/// Service connections and timers before a daemon has a client frontend.
pub fn run_daemon_editor(i: &mut Interp) -> Result<(), crate::lisp::Flow> {
    use crate::lisp::{Flow, Value};
    crate::lifecycle::daemon::install_shutdown_signals()
        .map_err(|error| i.error(&format!("Cannot handle daemon shutdown: {error}")))?;
    let top_level = Value::Sym(i.q("top-level"));
    loop {
        match run_headless_commands(i, &top_level, true) {
            Err(Flow::Throw(tag, _)) if crate::lisp::builtins::eq_values(&tag, &top_level) => {
                i.finish_quit_unwind();
            }
            other => return other,
        }
    }
}

fn run_headless_commands(
    i: &mut Interp,
    top_level: &Value,
    daemon: bool,
) -> Result<(), crate::lisp::Flow> {
    use crate::lisp::{Flow, Value};
    i.catch_tags.push(top_level.clone());
    let result = (|| {
        let mut keys = Vec::new();
        let mut arg_mode = false;
        crate::lisp::builtins::evalfn::safe_call_hook(i, "post-command-hook")?;
        loop {
            if daemon {
                check_daemon_shutdown(i)?;
            }
            crate::lisp::eval::threads::yield_now(i)?;
            crate::lisp::builtins::evalfn::thread_wait_events(i)?;
            if let Some(code) = i.exit_status {
                return Err(Flow::Exit(code));
            }
            let Some(event) = crate::editor::pop_unread_command_event(i) else {
                crate::lisp::eval::threads::pause(i, Duration::from_millis(20))?;
                continue;
            };
            let mut flow = None;
            let codes = crate::editor::key_seq(i, &Value::vector(vec![event]))?;
            for key in codes {
                dispatch_key_core_inner(
                    i,
                    key,
                    &mut keys,
                    &mut arg_mode,
                    None,
                    Some(&mut flow),
                    None,
                )
                .map_err(|error| i.error(&error.to_string()))?;
                if flow.is_some() {
                    break;
                }
            }
            if let Some(flow) = flow {
                let condition = match flow {
                    Flow::Signal(signal) => signal.condition,
                    Flow::Quit => Value::list(vec![Value::Sym(i.q("quit"))]),
                    Flow::Throw(tag, value)
                        if crate::lisp::builtins::eq_values(&tag, top_level) =>
                    {
                        return Err(Flow::Throw(tag, value));
                    }
                    Flow::Throw(tag, value) => {
                        Value::list(vec![Value::Sym(i.q("no-catch")), tag, value])
                    }
                    Flow::Exit(code) => return Err(Flow::Exit(code)),
                };
                i.finish_quit_unwind();
                batch_command_error(i, condition)?;
                crate::lisp::builtins::evalfn::safe_call_hook(i, "post-command-hook")?;
            }
        }
    })();
    i.catch_tags.pop();
    result
}

fn check_daemon_shutdown(i: &mut Interp) -> Result<(), crate::lisp::Flow> {
    if let Some(signal) = crate::lifecycle::daemon::take_shutdown_signal() {
        crate::lisp::builtins::evalfn::f_kill_emacs(i, vec![Value::Int(signal.into())].into())?;
    }
    Ok(())
}

/// keyboard.c's cmd_error adds these scopes around cmd_error_internal.
/// Process callback reporters intentionally use only the latter protocol.
pub fn batch_command_error(i: &mut Interp, condition: Value) -> crate::lisp::EvalResult {
    let mark = i.specbind_depth();
    let result = (|| {
        for name in ["standard-output", "standard-input"] {
            let id = i.intern(name);
            i.specbind(id, Value::t())?;
        }
        for name in ["prefix-arg", "last-prefix-arg"] {
            let id = i.intern(name);
            i.obarray.symbol_mut(id).value = Value::Nil;
        }
        let print_level = i.q("print-level");
        let print_length = i.q("print-length");
        let old_level = i.symbol_value(print_level);
        let old_length = i.symbol_value(print_length);
        i.obarray.symbol_mut(print_level).value = Value::Int(10);
        i.obarray.symbol_mut(print_length).value = Value::Int(10);
        crate::lisp::builtins::evalfn::command_error(i, condition, "")?;
        i.obarray.symbol_mut(print_level).value = old_level;
        i.obarray.symbol_mut(print_length).value = old_length;
        i.clear_quit_flag();
        let inhibit = i.q("inhibit-quit");
        i.obarray.symbol_mut(inhibit).value = Value::Nil;
        Ok(Value::Nil)
    })();
    let result = i.offer_flow(result);
    i.unbind_to(mark).and(result)
}

/// The editor command loop, parameterized over a front-end. Also
/// used by the gpui front-end, which supplies a channel-backed KeyIo
/// and runs this on a dedicated logic thread (Interp is !Send).
pub fn run_editor_with<T: KeyIo + 'static>(frontend: T, i: &mut Interp) -> io::Result<()> {
    let term = std::rc::Rc::new(std::cell::RefCell::new(frontend));
    install_minibuf_reader(&term, i);
    run_editor_with_shared(term, i)
}

/// Install minibuffer input before startup Lisp runs, so startup actions can
/// prompt through the same front-end input loop as later commands.
pub fn install_minibuf_reader<T: KeyIo + 'static>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
) {
    let popup_io = term.clone();
    i.popup_menu_reader = Some(std::rc::Rc::new(move |interp, menu| {
        let previous = interp.gui_popup_menu.replace(menu.clone());
        let result = interp.with_local_terminal_quit_poll(false, |i| {
            popup_loop(&popup_io, i, &menu)
        });
        interp.gui_popup_menu = previous;
        let redraw = popup_io.borrow_mut().render_mut(interp);
        match result {
            Err(flow) => Err(flow),
            Ok(selection) => redraw
                .map(|_| selection)
                .map_err(|error| interp.error(format!("popup menu: {error}"))),
        }
    }));
    let t = term.clone();
    i.minibuf_reader = Some(std::rc::Rc::new(move |interp, prompt, single| {
        // The recursive minibuffer has its own key sequence while it
        // runs. Preserve the outer command's sequence after the read.
        let saved_command_keys = interp.command_key_events.clone();
        let saved_raw_keys = interp.command_raw_key_events.clone();
        let saved_key_start = interp.command_key_start;
        let saved_capture = interp.command_key_capture_active;
        let result = interp.with_local_terminal_quit_poll(false, |i| {
            minibuf_loop(&t, i, prompt, single)
        });
        interp.command_key_events = saved_command_keys;
        interp.command_raw_key_events = saved_raw_keys;
        interp.command_key_start = saved_key_start;
        interp.command_key_capture_active = saved_capture;
        result
    }));

    let t = term.clone();
    i.sit_for_waiter = Some(std::rc::Rc::new(move |interp, duration, options| {
        let deadline = Instant::now() + duration;
        let mut render_needed = options.redisplay;
        loop {
            let thread_activity = crate::lisp::eval::threads::yield_now(interp)?;
            let event_activity = if options.process_timers {
                crate::lisp::builtins::evalfn::thread_wait_events(interp)?
            } else {
                crate::lisp::builtins::evalfn::thread_wait_events_without_timers(interp)?
            };
            let window_activity = run_frontend_changes(&t, interp)?;
            let render_requested = options.redisplay && t.borrow_mut().take_render_request();
            render_needed |= options.redisplay
                && (thread_activity || event_activity || window_activity || render_requested);
            if render_needed {
                if let Err(flow) = t.borrow_mut().run_pre_redisplay_functions(interp) {
                    return Err(flow);
                }
                run_frontend_changes(&t, interp)?;
                super::prepare_native_menus(interp)?;
                t.borrow_mut()
                    .render_mut(interp)
                    .map_err(|error| interp.error(format!("sit-for redisplay: {error}")))?;
                render_needed = false;
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = remaining.min(Duration::from_millis(20));
            let polled = t
                .borrow_mut()
                .poll_input(timeout)
                .map_err(|error| interp.error(format!("sit-for input: {error}")))?;
            apply_frame_selection(&t, interp);
            sync_mouse_absolute_pixel_position(&t, interp);
            if let Some((frame_id, left, top)) = t.borrow_mut().take_frame_moved()
                && let Err(flow) = dispatch_frame_moved(interp, frame_id, left, top)
            {
                return Err(flow);
            }
            if let Some(input) = polled {
                interp.pending_frontend_input.push_back(input);
                return Ok(true);
            }
            if options.redisplay && t.borrow_mut().take_render_request() {
                render_needed = true;
            }
            if remaining.is_zero() {
                return Ok(false);
            }
        }
    }));

    let t = term.clone();
    i.frontend_input_pending_reader = Some(std::rc::Rc::new(move |interp| {
        let input = {
            let Ok(mut frontend) = t.try_borrow_mut() else {
                return Ok(false);
            };
            frontend
                .poll_input(Duration::ZERO)
                .map_err(|error| interp.error(format!("input-pending-p input: {error}")))?
        };
        apply_frame_selection(&t, interp);
        sync_mouse_absolute_pixel_position(&t, interp);
        if let Some((frame_id, left, top)) = t.borrow_mut().take_frame_moved()
            && let Err(flow) = dispatch_frame_moved(interp, frame_id, left, top)
        {
            return Err(flow);
        }
        if let Some(input) = input {
            interp.pending_frontend_input.push_back(input);
            Ok(true)
        } else {
            Ok(false)
        }
    }));

    let t = term.clone();
    let redisplaying = std::cell::Cell::new(false);
    i.frontend_redisplay = Some(std::rc::Rc::new(move |interp, request| {
        let inhibit = interp.q("inhibit-redisplay");
        if interp.symbol_value(inhibit).truthy() {
            return Ok(());
        }
        // A Lisp redisplay callback can request another redraw directly or
        // through subprocess output. The active redraw will pick up changes.
        let Ok(mut frontend) = t.try_borrow_mut() else {
            return Ok(());
        };
        if redisplaying.replace(true) {
            return Ok(());
        }
        let result = (|| {
            frontend.run_pre_redisplay_functions(interp)?;
            drop(frontend);
            let explicit = matches!(request, RedisplayRequest::Explicit);
            if explicit {
                super::prepare_native_menus(interp)?;
                run_frontend_changes(&t, interp)?;
            }
            let mut frontend = t.borrow_mut();
            let rendered = frontend.render_mut(interp);
            let rendered = if explicit {
                rendered.and_then(|()| frontend.finish_redisplay())
            } else {
                rendered
            };
            rendered.map_err(|error| interp.error(format!("redisplay: {error}")))
        })();
        redisplaying.set(false);
        result
    }));

    let t = term.clone();
    i.frontend_input_discarder = Some(std::rc::Rc::new(move |interp| {
        t.borrow_mut()
            .discard_input()
            .map_err(|error| interp.error(format!("discard-input: {error}")))?;
        Ok(())
    }));
}

fn scroll_popup(
    menu: &super::PopupMenu,
    remainders: &mut std::collections::HashMap<Option<usize>, f32>,
    parent: Option<usize>,
    delta: f32,
) -> bool {
    if !delta.is_finite() {
        return false;
    }
    let limit = menu.level_entries(parent).len() as f32;
    let remainder = remainders.entry(parent).or_default();
    *remainder += delta.clamp(-limit, limit);
    let rows = remainder.trunc() as isize;
    *remainder -= rows as f32;
    menu.scroll_column(parent, rows)
}

fn terminal_popup_binding(
    i: &mut Interp,
    keys: &mut Vec<i128>,
    code: i128,
) -> Result<Option<&'static str>, Flow> {
    keys.push(crate::editor::translate_keyboard_input_code(i, code));
    let binding = match translate_command_sequence(i, keys, &Value::Nil)? {
        KeyTranslation::Prefix(_) => return Ok(None),
        KeyTranslation::Command(command) => Some(command),
        KeyTranslation::Sequence(sequence) => {
            let map = i.q("tty-menu-navigation-map");
            let map = i.symbol_value(map);
            let binding = crate::editor::lookup_keymap_sequence(i, &map, &sequence)?;
            if binding.as_ref().is_some_and(|binding| crate::editor::is_keymap(i, binding)) {
                return Ok(None);
            }
            binding
        }
    };
    keys.clear();
    let Some(Value::Sym(symbol)) = binding else {
        return Ok(None);
    };
    Ok(match i.symbol_name(symbol).as_str() {
        "tty-menu-exit" => Some("escape"),
        "tty-menu-next-menu" => Some("right"),
        "tty-menu-prev-menu" => Some("left"),
        "tty-menu-next-item" => Some("down"),
        "tty-menu-prev-item" => Some("up"),
        "tty-menu-select" => Some("enter"),
        _ => None,
    })
}

fn popup_loop<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    menu: &super::PopupMenu,
) -> Result<Option<super::PopupSelection>, Flow> {
    if menu.entries.is_empty() {
        return Ok(None);
    }
    let frame = i.frames.iter().find(|frame| frame.borrow().id == menu.position.frame_id).cloned();
    let tty = frame.as_ref().is_some_and(|frame| frame.borrow().tty_layout.is_some());
    let mut tty_keys = Vec::new();
    let mut render_needed = true;
    let mut scroll_remainders = std::collections::HashMap::<Option<usize>, f32>::new();
    loop {
        i.maybe_quit()?;
        render_needed |= crate::lisp::eval::threads::yield_now(i)?;
        render_needed |= crate::lisp::builtins::evalfn::thread_wait_events(i)?;
        if term.borrow().popup_should_cancel()
            || !i.frames.iter().any(|frame| {
                let frame = frame.borrow();
                frame.id == menu.position.frame_id && !frame.dead
            })
        {
            return Ok(None);
        }
        render_needed |= term.borrow_mut().take_render_request();
        if render_needed {
            term.borrow_mut()
                .render_mut(i)
                .map_err(|error| i.error(format!("popup menu: {error}")))?;
            render_needed = false;
        }
        let input = term
            .borrow_mut()
            .poll_key_or_mouse(Duration::from_millis(50))
            .map_err(|error| i.error(format!("popup menu input: {error}")))?;
        i.maybe_quit()?;
        match input {
            Some(InputEvent::PopupMenuSelection { menu_id, index }) if menu_id == menu.id => {
                let Some(index) = index else {
                    return Ok(None);
                };
                match menu.select(index) {
                    super::popup::PopupMenuAction::Select(index) => {
                        return Ok(Some(super::PopupSelection::Item(index)));
                    }
                    super::popup::PopupMenuAction::Redraw => render_needed = true,
                    super::popup::PopupMenuAction::None => {}
                }
            }
            Some(InputEvent::PopupMenuHover {
                menu_id,
                parent,
                index,
            }) if menu_id == menu.id => {
                render_needed |= menu.hover(parent, index);
            }
            Some(InputEvent::PopupMenuScroll {
                menu_id,
                delta_lines,
            }) if menu_id == menu.id => {
                render_needed |= scroll_popup(menu, &mut scroll_remainders, None, delta_lines);
            }
            Some(InputEvent::PopupMenuScrollAt {
                menu_id,
                parent,
                delta_lines,
            }) if menu_id == menu.id => {
                render_needed |= scroll_popup(menu, &mut scroll_remainders, parent, delta_lines);
            }
            Some(
                InputEvent::PopupMenuSelection { .. }
                | InputEvent::PopupMenuScroll { .. }
                | InputEvent::PopupMenuHover { .. }
                | InputEvent::PopupMenuScrollAt { .. },
            )
            | None => {}
            Some(InputEvent::Key(7)) if tty => return Ok(None),
            Some(InputEvent::Key(7)) => return Err(Flow::Quit),
            Some(InputEvent::Key(code)) => {
                let name = if tty {
                    terminal_popup_binding(i, &mut tty_keys, code)?.map(str::to_owned)
                } else {
                    match code {
                        13 | 10 => Some("enter".to_owned()),
                        27 => Some("escape".to_owned()),
                        _ => crate::editor::key_name_for(code),
                    }
                };
                let Some(name) = name.filter(|name| {
                    matches!(
                        name.as_str(),
                        "escape" | "up" | "down"
                            | "home"
                            | "end"
                            | "prior"
                            | "next"
                            | "left"
                            | "right"
                            | "enter"
                    )
                }) else {
                    if tty {
                        continue;
                    }
                    return Ok(None);
                };
                if name == "escape" {
                    if tty {
                        return Ok(None);
                    }
                    if let Some(parent) = menu.opened_submenus().last().copied() {
                        render_needed |= menu.close_submenu(parent);
                    } else {
                        return Ok(None);
                    }
                    continue;
                }
                if menu.position.anchor == super::PopupMenuAnchor::TerminalMenuBar
                    && matches!(name.as_str(), "left" | "right")
                    && menu.opened_submenus().is_empty()
                    && (name == "left"
                        || !menu.highlighted().is_some_and(|index| menu.entries[index].submenu))
                    && let Some(frame) = frame.as_ref()
                    && let Some(column) = crate::editor::tty_layout::adjacent_menu_column(
                        &frame.borrow(), menu.position.x, name == "right",
                    )
                {
                    return Ok(Some(super::PopupSelection::MenuBarColumn(column)));
                }
                match menu.key(&name) {
                    super::popup::PopupMenuAction::Select(index) => {
                        return Ok(Some(super::PopupSelection::Item(index)));
                    }
                    super::popup::PopupMenuAction::Redraw => render_needed = true,
                    super::popup::PopupMenuAction::None => {}
                }
            }
            Some(InputEvent::MouseMoved {
                frame_id,
                frame_position,
                frame_pixel_position,
                ..
            }) => {
                remember_gui_mouse_position(i, frame_id, frame_position, frame_pixel_position);
            }
            Some(InputEvent::FrameMoved {
                frame_id,
                left,
                top,
            }) => {
                dispatch_frame_moved(i, frame_id, left, top)?;
                render_needed = true;
            }
            Some(InputEvent::FrameFontMetrics { frame_id, metrics }) => {
                super::update_frame_font_metrics(i, frame_id, metrics);
                render_needed = true;
            }
            Some(InputEvent::MouseMovement { .. }) => {}
            Some(_) => return Ok(None),
        }
    }
}

pub fn run_editor_with_shared<T: KeyIo + 'static>(
    term: std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
) -> io::Result<()> {
    i.with_local_terminal_quit_poll(false, |i| run_editor_input_loop(term, i))
}

fn run_editor_input_loop<T: KeyIo + 'static>(
    term: std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
) -> io::Result<()> {
    // Install the interactive input hook so read-from-minibuffer,
    // M-x, y-or-n-p, read-char, and `interactive' spec codes can read
    // input from inside the evaluator. Startup may already have installed
    // this callback on the shared front-end before evaluating arguments.
    if i.minibuf_reader.is_none() {
        install_minibuf_reader(&term, i);
    }
    // Sync initial frame/window geometry, then watch for front-end resizes.
    let mut frontend_size = term.borrow().size();
    sync_frontend_window_sizes(i, frontend_size);
    let mut frontend_frame_id = i.selected_frame.as_ref().map(|frame| frame.borrow().id);
    let mut keys: Vec<i128> = Vec::new();
    // Set while a universal/digit-argument sequence is being entered:
    // digits, `-', and further C-u keep building `prefix-arg' (Emacs's
    // `universal-argument' continuation behavior).
    let mut arg_mode = false;
    let mut keyboard_queues = KeyboardQueues::default();
    let mut render_needed = true;
    loop {
        if let Err(flow) = check_daemon_shutdown(i) {
            report_flow(i, flow);
            if i.quit_editor {
                break;
            }
        }
        let current_size = term.borrow().size();
        let current_frame_id = i.selected_frame.as_ref().map(|frame| frame.borrow().id);
        if current_size != frontend_size || current_frame_id != frontend_frame_id {
            frontend_size = current_size;
            frontend_frame_id = current_frame_id;
            sync_frontend_window_sizes(i, frontend_size);
        }
        let event_activity = match crate::lisp::eval::threads::yield_now(i).and_then(|ran_thread| {
            crate::lisp::builtins::evalfn::thread_wait_events(i)
                .map(|ran_events| ran_thread || ran_events)
        }) {
            Ok(activity) => activity,
            Err(flow) => {
                report_flow(i, flow);
                true
            }
        };
        if i.quit_editor {
            break;
        }
        let window_activity = match run_frontend_changes(&term, i) {
            Ok(activity) => activity,
            Err(flow) => {
                report_flow(i, flow);
                true
            }
        };
        let render_on_idle = term.borrow().render_on_idle();
        let render_requested = term.borrow_mut().take_render_request();
        let mut idle_animation_only = render_on_idle
            && !render_needed
            && !event_activity
            && !window_activity
            && !render_requested;
        render_needed |= event_activity || window_activity || render_on_idle || render_requested;
        if render_needed {
            if let Err(flow) = term.borrow_mut().run_pre_redisplay_functions(i) {
                report_flow(i, flow);
                idle_animation_only = false;
            }
            match run_frontend_changes(&term, i) {
                Ok(activity) => idle_animation_only &= !activity,
                Err(flow) => {
                    report_flow(i, flow);
                    idle_animation_only = false;
                }
            }
            if let Err(flow) = super::prepare_native_menus(i) {
                report_flow(i, flow);
                idle_animation_only = false;
            }
            idle_animation_only &= !term.borrow_mut().take_render_request();
            if idle_animation_only {
                term.borrow_mut().render_idle_animation(i)?;
            } else {
                term.borrow_mut().render_mut(i)?;
            }
            render_needed = false;
        }
        if let Some((key, event)) = pop_unread_key_event(i) {
            restore_command_buffer(i);
            keyboard_queues.activate(i, &mut keys);
            dispatch_unread_event(&term, i, key, &event, &mut keys, &mut arg_mode)?;
            render_needed = true;
            i.macro_replaying = false;
            if let Some(f) = i.macro_pending_flow.take() {
                report_flow(i, f);
            }
            continue;
        }
        // Replayed macro events take priority over real input;
        // `executing-kbd-macro` clears once the queue drains.
        let input = match i.macro_replay.pop_front() {
            Some(k) => {
                i.macro_replaying = true;
                InputEvent::Key(k)
            }
            None => {
                let ek = i.q("executing-kbd-macro");
                if i.symbol_value(ek).truthy() {
                    i.store_internal_value(ek, Value::Nil);
                }
                if let Some(input) = i.pending_frontend_input.pop_front() {
                    input
                } else {
                    // Poll input. Sleep deadlines keep the UI responsive.
                    let timeout = Duration::from_millis(50);
                    let polled = term.borrow_mut().poll_input(timeout)?;
                    apply_frame_selection(&term, i);
                    sync_mouse_absolute_pixel_position(&term, i);
                    if let Some((frame_id, left, top)) = term.borrow_mut().take_frame_moved()
                        && let Err(flow) = dispatch_frame_moved(i, frame_id, left, top)
                    {
                        report_flow(i, flow);
                    }
                    match polled {
                        Some(input) => input,
                        None => continue,
                    }
                }
            }
        };
        if let InputEvent::TerminalPaste { frame_id: Some(frame_id), .. } = &input
            && !select_input_frame(i, *frame_id)
        {
            continue;
        }
        // A process filter can leave the current buffer different from
        // the selected window while the command loop waits for input.
        restore_command_buffer(i);
        keyboard_queues.activate(i, &mut keys);
        match input {
            InputEvent::Key(key) => dispatch_key(&term, i, key, &mut keys, &mut arg_mode)?,
            InputEvent::Text(text) => dispatch_text(&term, i, &text, &mut keys, &mut arg_mode)?,
            InputEvent::TerminalPaste { bytes, .. } => {
                match terminal_paste_event(i, bytes) {
                    Ok(event) => {
                        let key = crate::editor::event_code_for("xterm-paste");
                        dispatch_unread_event(&term, i, key, &event, &mut keys, &mut arg_mode)?;
                    }
                    Err(flow) => report_flow(i, flow),
                }
            }
            InputEvent::PopupMenuSelection { .. }
            | InputEvent::PopupMenuScroll { .. }
            | InputEvent::PopupMenuHover { .. }
            | InputEvent::PopupMenuScrollAt { .. } => {}
            InputEvent::Command(command) => {
                dispatch_frontend_command(i, &command, &mut keys, &mut arg_mode)
            }
            InputEvent::NativeMenuCommand(command) => {
                dispatch_native_menu_command(i, &command, &mut keys, &mut arg_mode)
            }
            InputEvent::NativeToolBarCommand { command, modifiers } => {
                dispatch_tool_bar_command(&term, i, &command, modifiers, &mut keys, &mut arg_mode)?;
            }
            InputEvent::CommandArgs { command, args } => {
                dispatch_frontend_command_with_args(i, &command, &args, &mut keys, &mut arg_mode)
            }
            InputEvent::Drop {
                position,
                urls,
                action,
            } => {
                if let Err(flow) =
                    dispatch_drop(i, position, &urls, &action, &mut keys, &mut arg_mode)
                {
                    report_flow(i, flow);
                }
            }
            InputEvent::OpenFiles(files) => {
                dispatch_ns_open_files(i, files, &mut keys, &mut arg_mode);
            }
            InputEvent::NativeService { name, argument } => {
                dispatch_ns_service(i, &name, &argument, &mut keys, &mut arg_mode);
            }
            InputEvent::SystemSleep { sleeping } => {
                if let Err(flow) = dispatch_system_sleep_event(i, sleeping) {
                    report_flow(i, flow);
                }
            }
            InputEvent::Xwidget(notice) => {
                if let Err(flow) = crate::lisp::builtins::xwidget::dispatch(i, notice) {
                    report_flow(i, flow);
                }
            }
            InputEvent::ColorDrop {
                position,
                color,
                background,
            } => {
                if let Err(flow) = dispatch_color_drop_command(
                    i,
                    position,
                    &color,
                    background,
                    &mut keys,
                    &mut arg_mode,
                ) {
                    report_flow(i, flow);
                }
            }
            InputEvent::ReplaceText { range, text } => {
                dispatch_text_range(i, &range, &text, &mut keys, &mut arg_mode)
            }
            InputEvent::MouseDown(mouse) => {
                dispatch_mouse_down(i, mouse, &mut keys, &mut arg_mode)?
            }
            InputEvent::Mouse(mouse) => dispatch_mouse(&term, i, mouse, &mut keys, &mut arg_mode)?,
            InputEvent::MouseMovement {
                position,
                modifiers,
            } => {
                // GUI drag motion is also reported as MouseMoved. When
                // track-mouse is enabled, that path already dispatched the
                // event with the full GUI position; don't dispatch the drag
                // notification a second time.
                if !mouse_movement_tracking_enabled(i) {
                    dispatch_mouse_movement(i, position, modifiers, &mut keys, &mut arg_mode)?;
                }
            }
            InputEvent::MouseMoved {
                frame_id,
                text_window_id,
                frame_position,
                frame_pixel_position,
                position,
                modifiers,
            } => dispatch_gui_mouse_move(
                i,
                frame_id,
                text_window_id,
                frame_position,
                frame_pixel_position,
                position,
                modifiers,
                &mut keys,
                &mut arg_mode,
            )?,
            InputEvent::MouseWheel {
                direction,
                modifiers,
                position,
                line_count,
                pixel_delta,
            } => dispatch_mouse_wheel(
                &term,
                i,
                direction,
                modifiers,
                position,
                line_count,
                pixel_delta,
                &mut keys,
                &mut arg_mode,
            )?,
            InputEvent::TouchEnd {
                modifiers,
                position,
            } => dispatch_touch_end(&term, i, modifiers, position, &mut keys, &mut arg_mode)?,
            InputEvent::ScrollBar {
                window_id,
                orientation,
                offset,
                max_offset,
                text_width,
                mouse,
            } => dispatch_scroll_bar_input(
                &term,
                i,
                window_id,
                orientation,
                offset,
                max_offset,
                text_width,
                mouse,
                &mut keys,
                &mut arg_mode,
            )?,
            InputEvent::FrameMoved {
                frame_id,
                left,
                top,
            } => {
                if let Err(flow) = dispatch_frame_moved(i, frame_id, left, top) {
                    report_flow(i, flow);
                }
            }
            InputEvent::FrameOuterWindowId {
                frame_id,
                outer_window_id,
            } => dispatch_frame_outer_window_id(i, frame_id, outer_window_id),
            InputEvent::FrameFontMetrics { frame_id, metrics } => {
                super::update_frame_font_metrics(i, frame_id, metrics);
            }
        }
        render_needed = true;
        i.macro_replaying = false;
        // A command error while replaying a macro aborts the rest of
        // the replay; the queue was already cleared.
        if let Some(f) = i.macro_pending_flow.take() {
            report_flow(i, f);
        }
    }
    Ok(())
}

fn restore_command_buffer(i: &mut Interp) {
    let buffer = i
        .selected_frame
        .as_ref()
        .map(|frame| frame.borrow().selected.borrow().buffer);
    if let Some(buffer) = buffer.filter(|buffer| *buffer != i.current_buffer) {
        i.set_current_buffer(buffer);
    }
}

/// Resume an attached keyboard's unfinished sequence after another
/// terminal has run a command. The command loop's universal argument
/// still applies to the next command, including after a frame switch.
#[derive(Default)]
struct KeyboardQueues {
    active: Option<usize>,
    waiting: HashMap<Option<usize>, (Vec<i128>, Vec<Value>)>,
}

impl KeyboardQueues {
    fn activate(&mut self, i: &mut Interp, keys: &mut Vec<i128>) {
        use crate::editor::attached_tty;
        let terminal = attached_tty::selected_id(i);
        if terminal == self.active {
            return;
        }
        if !keys.is_empty() {
            self.waiting.insert(self.active, (
                std::mem::take(keys), std::mem::take(&mut i.command_raw_key_events),
            ));
        }
        self.waiting
            .retain(|id, _| id.is_none_or(|id| attached_tty::is_live(i, id)));
        (*keys, i.command_raw_key_events) = self.waiting.remove(&terminal).unwrap_or_default();
        self.active = terminal;
    }
}

fn select_input_frame(i: &mut Interp, frame_id: usize) -> bool {
    let Some(frame) = i.frames.iter().find(|frame| {
        let frame = frame.borrow();
        !frame.dead && frame.id == frame_id
    }).cloned() else {
        return false;
    };
    let frame = if let Some(target) = crate::editor::frame_selection::focus_redirect(i, &frame)
        .filter(|target| !target.borrow().dead)
    {
        target
    // AppKit can deliver keystrokes to the querying frame while its prompt
    // is displayed in another frame's minibuffer.
    } else if crate::editor::frame_is_nextstep(i, &frame)
        && let Some(active) = i.active_minibuffer()
        && crate::editor::frame_minibuffer(i, &frame)
            .is_some_and(|minibuffer| std::rc::Rc::ptr_eq(&minibuffer, active))
        && let Some(owner) = crate::editor::frame_of_window(i, active)
    {
        owner
    } else {
        frame
    };
    if !i.selected_frame.as_ref().is_some_and(|selected| std::rc::Rc::ptr_eq(selected, &frame)) {
        let select_frame = Value::Sym(i.q("select-frame"));
        if let Err(flow) = i.apply(&select_frame, vec![Value::Frame(frame.clone())]) {
            report_flow(i, flow);
            return false;
        }
    }
    let last_event_frame = i.q("last-event-frame");
    i.store_internal_value(last_event_frame, Value::Frame(frame));
    true
}

fn terminal_paste_text(i: &mut Interp, bytes: Vec<u8>) -> Result<Value, Flow> {
    // xterm--pasted-text converts CR to LF before decoding the terminal's
    // byte stream, without changing last-coding-system-used.
    let raw = bytes
        .into_iter()
        .map(|byte| char::from(if byte == b'\r' { b'\n' } else { byte }))
        .collect::<String>();
    let raw = Value::string(raw);
    if let Value::Str(string) = &raw {
        i.mark_unibyte(string);
    }
    let keyboard_coding = Value::Sym(i.q("keyboard-coding-system"));
    let coding = i.apply(&keyboard_coding, vec![])?;
    let decode = Value::Sym(i.q("decode-coding-string"));
    let last_coding = i.q("last-coding-system-used");
    let depth = i.specbind_depth();
    i.specbind(last_coding, Value::Nil)?;
    let text = i.apply(&decode, vec![raw, coding]);
    i.unbind_to(depth).and(text)
}

fn terminal_paste_event(i: &mut Interp, bytes: Vec<u8>) -> Result<Value, Flow> {
    let text = terminal_paste_text(i, bytes)?;
    Ok(Value::list(vec![Value::Sym(i.q("xterm-paste")), text]))
}

/// Apply the frame selected by a native window before dispatching its event.
/// The runtime stays independent of GPUI; front-ends communicate only the
/// stable frame id through `KeyIo`.
pub(super) fn apply_frame_selection<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
) {
    let focus = term.borrow_mut().take_frame_focus_update();
    if let Some((frame_id, focused)) = focus {
        if focused && i.frames.iter().any(|frame| {
            let frame = frame.borrow();
            frame.id == frame_id && !frame.dead
        }) {
            i.native_focused_frame_id = Some(frame_id);
        } else if i.native_focused_frame_id == Some(frame_id) {
            i.native_focused_frame_id = None;
        }
    }
    if let Some(frame_id) = term.borrow_mut().take_frame_selection() {
        select_input_frame(i, frame_id);
    }

    if let Some((frame_id, frame_visibility)) = term.borrow_mut().take_frame_visibility_update()
        && let Some(frame) = i
            .frames
            .iter()
            .find(|frame| frame.borrow().id == frame_id)
            .cloned()
    {
        let result = match frame_visibility {
            FrameVisibility::Visible => crate::editor::set_frame_visibility(i, &frame, true),
            FrameVisibility::Hidden => crate::editor::set_frame_invisible(i, &frame),
            FrameVisibility::Iconified => crate::editor::set_frame_visibility(i, &frame, false),
        };
        if let Err(flow) = result {
            report_flow(i, flow);
        }
    }

    if let Some((frame_id, fullscreen)) = term.borrow_mut().take_frame_fullscreen_update() {
        apply_native_fullscreen_update(i, frame_id, fullscreen);
    }

    if let Some((frame_id, focused)) = focus
        && let Some(frame) = i
            .frames
            .iter()
            .find(|frame| frame.borrow().id == frame_id)
            .cloned()
    {
        let event_name = if focused { "focus-in" } else { "focus-out" };
        let handler_name = if focused {
            "handle-focus-in"
        } else {
            "handle-focus-out"
        };
        let event = Value::list(vec![Value::Sym(i.intern(event_name)), Value::Frame(frame)]);
        let handler = Value::Sym(i.intern(handler_name));
        if let Err(flow) = i.apply(&handler, vec![event]) {
            report_flow(i, flow);
        }
    }

    if let Some(frame_id) = term.borrow_mut().take_frame_delete_request()
        && let Some(frame) = i
            .frames
            .iter()
            .find(|frame| frame.borrow().id == frame_id)
            .cloned()
    {
        let delete_frame = Value::Sym(i.q("delete-frame"));
        if let Err(flow) = i.apply(&delete_frame, vec![Value::Frame(frame)]) {
            report_flow(i, flow);
        }
    }

    if let Some((frame_id, outer_window_id)) = term.borrow_mut().take_frame_outer_window_id() {
        dispatch_frame_outer_window_id(i, frame_id, outer_window_id);
    }

    if term.borrow_mut().take_power_off_request() {
        let save_and_quit = Value::Sym(i.q("save-buffers-kill-emacs"));
        if let Err(flow) = i.apply(&save_and_quit, Vec::new()) {
            report_flow(i, flow);
        }
    }
}

fn apply_native_fullscreen_update(
    i: &mut Interp,
    frame_id: usize,
    fullscreen: Option<&'static str>,
) {
    let Some(frame) = i
        .frames
        .iter()
        .find(|frame| frame.borrow().id == frame_id)
        .cloned()
    else {
        return;
    };
    let key = Value::Sym(i.q("fullscreen"));
    let value = fullscreen.map_or(Value::Nil, |mode| Value::Sym(i.q(mode)));
    let params = crate::lisp::eval::plist_put_front(&frame.borrow().params, &key, value);
    frame.borrow_mut().params = params;
}

#[cfg(test)]
mod native_fullscreen_parameter_tests {
    use super::apply_native_fullscreen_update;
    use crate::lisp::Interp;

    #[test]
    fn native_fullscreen_modes_update_the_lisp_frame_parameter() {
        std::thread::Builder::new()
            .stack_size(512 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let frame_id = interp.selected_frame.as_ref().unwrap().borrow().id;

                for (state, expected) in [
                    (Some("fullboth"), "fullboth"),
                    (Some("maximized"), "maximized"),
                    (None, "nil"),
                ] {
                    apply_native_fullscreen_update(&mut interp, frame_id, state);
                    let actual = interp
                        .eval_str("(frame-parameter nil 'fullscreen)")
                        .unwrap();
                    assert_eq!(interp.prin1_to_string(&actual), expected);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

#[cfg(test)]
mod native_visibility_update_tests {
    use super::{apply_frame_selection, select_input_frame};
    use crate::{
        frontend::{FrameVisibility, KeyIo},
        lisp::{Interp, Value},
    };
    use std::{cell::RefCell, io, rc::Rc, time::Duration};

    struct VisibilityIo(Option<(usize, FrameVisibility)>);

    struct SelectionIo {
        selection: Option<usize>,
        delete: Option<usize>,
    }

    impl KeyIo for VisibilityIo {
        fn poll_key(&mut self, _dur: Duration) -> io::Result<Option<i128>> {
            Ok(None)
        }

        fn unread(&mut self, _key: i128) {}

        fn render(&mut self, _interp: &Interp) -> io::Result<()> {
            Ok(())
        }

        fn draw_echo(&mut self, _text: &str) -> io::Result<()> {
            Ok(())
        }

        fn size(&self) -> (usize, usize) {
            (80, 24)
        }

        fn take_frame_visibility_update(&mut self) -> Option<(usize, FrameVisibility)> {
            self.0.take()
        }
    }

    impl KeyIo for SelectionIo {
        fn poll_key(&mut self, _dur: Duration) -> io::Result<Option<i128>> {
            Ok(None)
        }

        fn unread(&mut self, _key: i128) {}

        fn render(&mut self, _interp: &Interp) -> io::Result<()> {
            Ok(())
        }

        fn draw_echo(&mut self, _text: &str) -> io::Result<()> {
            Ok(())
        }

        fn size(&self) -> (usize, usize) {
            (80, 24)
        }

        fn take_frame_selection(&mut self) -> Option<usize> {
            self.selection.take()
        }

        fn take_frame_delete_request(&mut self) -> Option<usize> {
            self.delete.take()
        }
    }

    #[test]
    fn native_visibility_updates_keep_hidden_and_iconified_distinct() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let frame_id = interp.selected_frame.as_ref().unwrap().borrow().id;
                for name in ["icon", "visibility", "remacs--visibility-known"] {
                    let symbol = interp.q(name);
                    assert!(interp.obarray.unintern_symbol(symbol));
                }
                for (native_visibility, expected) in [
                    (FrameVisibility::Hidden, "nil"),
                    (FrameVisibility::Iconified, "icon"),
                    (FrameVisibility::Visible, "t"),
                ] {
                    let term = Rc::new(RefCell::new(VisibilityIo(Some((
                        frame_id,
                        native_visibility,
                    )))));
                    apply_frame_selection(&term, &mut interp);
                    let actual = interp
                        .eval_str("(frame-visible-p (selected-frame))")
                        .unwrap();
                    assert_eq!(interp.prin1_to_string(&actual), expected);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn native_frame_selection_keeps_select_frame_identity_after_unintern() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let target = crate::editor::Frame::new_tty(0, 0, 80, 24);
                let target_id = target.borrow().id;
                interp.frames.push(target.clone());
                let select_frame = interp.q("select-frame");
                assert!(interp.obarray.unintern_symbol(select_frame));

                let term = Rc::new(RefCell::new(SelectionIo {
                    selection: Some(target_id),
                    delete: None,
                }));
                apply_frame_selection(&term, &mut interp);

                assert!(
                    Rc::ptr_eq(interp.selected_frame.as_ref().unwrap(), &target),
                    "native frame selection did not reach the requested frame"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn native_frame_input_follows_focus_redirection() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let source = interp.selected_frame.clone().unwrap();
                let source_id = source.borrow().id;
                let target = crate::editor::Frame::new_tty(0, 0, 80, 24);
                interp.frames.push(target.clone());
                let redirect = Value::Sym(interp.q("redirect-frame-focus"));
                interp.apply(&redirect, vec![Value::Frame(source.clone()), Value::Frame(target.clone())])
                    .unwrap();

                assert!(select_input_frame(&mut interp, source_id));
                assert!(Rc::ptr_eq(interp.selected_frame.as_ref().unwrap(), &target));
                let last_event_frame = interp.q("last-event-frame");
                assert!(matches!(interp.symbol_value(last_event_frame), Value::Frame(frame)
                    if Rc::ptr_eq(&frame, &target)));

                let delete = Value::Sym(interp.q("delete-frame"));
                interp.apply(&delete, vec![Value::Frame(target), Value::t()]).unwrap();
                assert!(select_input_frame(&mut interp, source_id));
                assert!(Rc::ptr_eq(interp.selected_frame.as_ref().unwrap(), &source));
                assert!(matches!(interp.symbol_value(last_event_frame), Value::Frame(frame)
                    if Rc::ptr_eq(&frame, &source)));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn native_frame_deletion_keeps_delete_frame_identity_after_unintern() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let target = crate::editor::Frame::new_tty(0, 0, 80, 24);
                let target_id = target.borrow().id;
                interp.frames.push(target.clone());
                for name in [
                    "delete-frame",
                    "run-hook-with-args",
                    "delete-frame-functions",
                    "after-delete-frame-functions",
                ] {
                    let symbol = interp.q(name);
                    assert!(interp.obarray.unintern_symbol(symbol));
                }

                let term = Rc::new(RefCell::new(SelectionIo {
                    selection: None,
                    delete: Some(target_id),
                }));
                apply_frame_selection(&term, &mut interp);

                assert!(target.borrow().dead, "native frame deletion was ignored");
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

/// Process one key event: extend the key sequence, look up the
/// binding, and execute the command (or self-insert / enter isearch).
/// Shared by every front-end via `run_editor_with`.
/// Dispatch one key event through the active keymaps — the shared
/// core for the front-end key loop and `minibuf_read`'s scripted
/// input path.  `isearch` intercepts the four incremental-search
/// commands (TUI passes a closure that re-reads keys; the canned
/// reader supplies `None` so isearch runs as an ordinary command).
pub fn dispatch_key_core(
    i: &mut Interp,
    key: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
    isearch: Option<&mut dyn FnMut(&mut Interp, bool, bool) -> io::Result<()>>,
) -> io::Result<()> {
    dispatch_key_core_inner(i, key, keys, arg_mode, isearch, None, None)
}

pub(crate) fn key_event_lisp_value(i: &mut Interp, code: i128) -> Value {
    crate::editor::key_name_for(code)
        .map(|name| {
            let event = Value::Sym(i.intern(&name));
            if name == "menu-bar" {
                Value::list(vec![event])
            } else {
                event
            }
        })
        .unwrap_or(Value::Int(code))
}

fn dispatch_key_core_inner(
    i: &mut Interp,
    key: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
    mut isearch: Option<&mut dyn FnMut(&mut Interp, bool, bool) -> io::Result<()>>,
    mut command_flow: Option<&mut Option<crate::lisp::Flow>>,
    command_event: Option<&Value>,
) -> io::Result<()> {
    // GNU read_char updates `last-input-event' for every event as it is
    // read, including prefix keys that do not execute a command yet.
    // `last-command-event' is updated later, when a command is found.
    let input_event = command_event
        .cloned()
        .unwrap_or_else(|| key_event_lisp_value(i, key));
    let last_input_event = i.q("last-input-event");
    i.store_internal_value(last_input_event, input_event.clone());
    if command_event.is_none() {
        crate::editor::record_recent_input_event(i, input_event.clone());
    }
    // Prefix-argument digits take the early path below, but still belong to
    // the recorded input, just like all other keys.
    if !i.macro_replaying {
        let defining = i.q("defining-kbd-macro");
        if i.symbol_value(defining).truthy() {
            i.kbd_macro_events.push(Value::Int(key));
        }
    }
    if keys.is_empty() {
        // GNU resets this for each command key sequence; a Shift-modified
        // event below may set it before an interactive `^' directive runs.
        let shift_translated = i.q("this-command-keys-shift-translated");
        i.store_internal_value(shift_translated, Value::Nil);
    }
    {
        if *arg_mode {
            let digit = (48..58).contains(&key);
            let minus = key == 45;
            let cu = key == 21;
            if digit || minus || cu {
                i.command_key_events = vec![input_event.clone()];
                i.command_raw_key_events = vec![input_event.clone()];
                i.command_key_start = 0;
                let lce = i.q("last-command-event");
                i.store_internal_value(lce, input_event);
                let name = if cu {
                    "universal-argument"
                } else {
                    "digit-argument"
                };
                let id = i.intern(name);
                let was_capturing = std::mem::replace(&mut i.command_key_capture_active, true);
                match i.command_execute(&Value::Sym(id)) {
                    Ok(_) => post_command_undo_boundary(i),
                    Err(flow) if flow.is_quit() => {
                        *arg_mode = false;
                        command_quit(i, flow);
                    }
                    Err(flow) if i.macro_replaying || i.macro_strict => {
                        i.macro_replay.clear();
                        i.macro_pending_flow = Some(flow);
                    }
                    Err(flow) => report_flow(i, flow),
                }
                i.command_key_capture_active = was_capturing;
                crate::editor::record_recent_command(i, Value::Sym(id));
                i.command_key_events.clear();
                i.command_raw_key_events.clear();
                i.command_key_start = 0;
                return Ok(());
            }
            *arg_mode = false;
        }
        if keys.is_empty() {
            i.command_key_events.clear();
            i.command_raw_key_events.clear();
            i.command_key_start = 0;
        }
        if key & CHAR_SHIFT != 0 {
            let shift_translated = i.q("this-command-keys-shift-translated");
            i.store_internal_value(shift_translated, Value::t());
        }
        keys.push(key);
        if i.command_raw_key_events.is_empty() && keys.len() > 1 {
            i.command_raw_key_events = keys[..keys.len() - 1]
                .iter()
                .copied()
                .map(|code| key_event_lisp_value(i, code))
                .collect();
        }
        i.command_raw_key_events.push(input_event.clone());
        let seq = Value::vector(keys.iter().map(|k| Value::Int(*k)).collect());
        // Look up the key sequence and retain the translated sequence
        // separately from the raw events used to produce it.
        let lookup = match command_event {
            Some(event) if mouse_event_position(event).is_some() => {
                Ok((lookup_command_at_event(i, &seq, event), keys.clone()))
            }
            _ => lookup_command_with_sequence(i, &seq),
        };
        let (binding, logical_keys) = match lookup {
            Ok(result) => result,
            Err(flow) => {
                if let Some(slot) = command_flow.as_mut() {
                    **slot = Some(flow);
                } else if flow.is_quit() {
                    command_quit(i, flow);
                } else {
                    report_flow(i, flow);
                }
                keys.clear();
                i.command_key_events.clear();
                i.command_raw_key_events.clear();
                i.command_key_start = 0;
                return Ok(());
            }
        };
        *keys = logical_keys;
        let logical_events = keys
            .iter()
            .copied()
            .map(|code| key_event_lisp_value(i, code))
            .collect();
        i.command_key_events = logical_events;
        if let Some(last) = i.command_key_events.last_mut()
            && command_event.is_some()
        {
            *last = input_event.clone();
        }
        i.command_key_start = 0;
        if keys.is_empty() {
            i.command_raw_key_events.clear();
            return Ok(());
        }
        match binding {
            LookupResult::Command(raw_cmd) => {
                // GNU command_loop_1: a symbol binding is checked
                // against `[remap CMD]' in the active maps first —
                // `self-insert-command' under `y-or-n-p-map' becomes
                // `y-or-n-p-insert-y'.
                let cmd = match &raw_cmd {
                    Value::Sym(_) => crate::editor::command_remapping_pub(i, &raw_cmd)
                        .ok()
                        .filter(|v| v.truthy())
                        .unwrap_or_else(|| raw_cmd.clone()),
                    _ => raw_cmd.clone(),
                };
                crate::editor::record_recent_command(i, cmd.clone());
                keys.clear();
                let lce = i.q("last-command-event");
                let command_input = i.command_key_events.last().cloned().unwrap_or(input_event);
                i.store_internal_value(lce, command_input);
                let this_cmd = i.q("this-command");
                let prev = i.symbol_value(this_cmd);
                let lc = i.q("last-command");
                i.store_internal_value(lc, prev);
                i.store_internal_value(this_cmd, cmd.clone());
                let pa = i.q("prefix-arg");
                let prefix = i.symbol_value(pa);
                let has_prefix_arg = !prefix.is_nil();
                let cpa = i.q("current-prefix-arg");
                i.store_internal_value(cpa, prefix);
                // Consume prefix-arg BEFORE executing so commands that
                // set it (C-u, digit-argument) affect the NEXT command.
                i.store_internal_value(pa, Value::Nil);
                // isearch commands enter a dedicated incremental loop
                // rather than running once through command_execute.
                let isearch_cmd = if let Value::Sym(id) = &cmd {
                    match i.symbol_name(*id).as_str() {
                        "isearch-forward" => Some((false, has_prefix_arg)),
                        "isearch-backward" => Some((true, has_prefix_arg)),
                        "isearch-forward-regexp" => Some((false, !has_prefix_arg)),
                        "isearch-backward-regexp" => Some((true, !has_prefix_arg)),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some((back, re)) = isearch_cmd {
                    if let Some(hook) = isearch.as_mut() {
                        let was_capturing =
                            std::mem::replace(&mut i.command_key_capture_active, true);
                        let result = hook(i, back, re);
                        i.command_key_capture_active = was_capturing;
                        result?;
                        post_command_undo_boundary(i);
                        i.command_key_events.clear();
                        i.command_raw_key_events.clear();
                        i.command_key_start = 0;
                        return Ok(());
                    } else if i.macro_replaying {
                        // GNU keyboard macros feed their remaining events to
                        // the nested isearch loop. Running the Lisp
                        // interactive fallback here would instead prompt
                        // for a search string and hit EOF in batch mode.
                        let term = std::rc::Rc::new(std::cell::RefCell::new(MacroReplayKeyIo));
                        let was_capturing =
                            std::mem::replace(&mut i.command_key_capture_active, true);
                        let result = isearch_loop(&term, i, back, re);
                        i.command_key_capture_active = was_capturing;
                        result?;
                        post_command_undo_boundary(i);
                        i.command_key_events.clear();
                        i.command_raw_key_events.clear();
                        i.command_key_start = 0;
                        return Ok(());
                    }
                }
                // GNU command_loop_1: `pre-command-hook' runs before
                // the command, `post-command-hook' after it — even on
                // error (both via safe_run_hooks).
                let was_capturing = std::mem::replace(&mut i.command_key_capture_active, true);
                let _ = crate::lisp::builtins::evalfn::safe_call_hook(i, "pre-command-hook");
                let ignore_command = i.q("ignore");
                let skip_command =
                    matches!(i.symbol_value(this_cmd), Value::Sym(id) if id == ignore_command);
                let mut boundary = false;
                let result = if skip_command {
                    Ok(Value::Nil)
                } else if let Some(event) = command_event {
                    i.command_execute_with_keys(&cmd, &Value::vector(vec![event.clone()]))
                } else {
                    i.command_execute(&cmd)
                };
                let command_succeeded = result.is_ok();
                match result {
                    Ok(_) => {
                        boundary = !skip_command;
                        if matches!(&cmd, Value::Sym(id) if i.symbol_name(*id) == "self-insert-command")
                        {
                            hide_pointer_after_self_insert(i);
                        }
                    }
                    Err(flow) if command_flow.is_some() => {
                        **command_flow.as_mut().unwrap() = Some(flow);
                    }
                    Err(flow @ crate::lisp::error::Flow::Quit) => command_quit(i, flow),
                    Err(flow @ crate::lisp::error::Flow::Signal(..)) if flow.is_quit() => {
                        command_quit(i, flow);
                    }
                    Err(e @ crate::lisp::error::Flow::Signal(..)) => {
                        if i.macro_replaying || i.macro_strict {
                            // GNU `command_loop_2': an error during a
                            // macro iteration terminates the macro and
                            // propagates out of `execute-kbd-macro'.
                            i.macro_replay.clear();
                            i.macro_pending_flow = Some(e);
                        } else {
                            let crate::lisp::error::Flow::Signal(signal) = e else {
                                unreachable!()
                            };
                            let sym = signal.symbol();
                            let data = signal.data();
                            let msg = signal_text(i, &sym, &data);
                            i.message(&msg);
                        }
                    }
                    Err(crate::lisp::error::Flow::Throw(tag, v)) => {
                        let is_exit = matches!(&tag, Value::Sym(s) if i.symbol_name(*s) == "exit");
                        if i.minibuf_catching_exit && is_exit {
                            // `exit' reached read_minibuf's catch —
                            // GNU recursive_edit_1's value protocol:
                            // nil → contents, t → quit, string →
                            // `error' signal, function → called after
                            // unwinding (minibuffer-quit-recursive-edit).
                            match &v {
                                Value::Nil => i.minibuf_exited = true,
                                Value::Str(s) => {
                                    let msg = Value::string(s.borrow().clone());
                                    let es = Value::Sym(i.q("error"));
                                    i.minibuf_pending_flow =
                                        Some(crate::lisp::error::Flow::signal(
                                            es,
                                            Value::list(vec![msg]),
                                        ));
                                }
                                Value::Sym(_) if v.truthy() => {
                                    i.minibuf_pending_flow = Some(crate::lisp::error::Flow::Quit);
                                }
                                _ => {
                                    // Functionp values are called after
                                    // the read unwinds.
                                    i.minibuf_exit_fn = Some(v.clone());
                                    i.minibuf_exited = true;
                                }
                            }
                        } else if i.minibuf_catching_exit {
                            // A throw for another tag unwinds past the
                            // `exit' catch — abort the read with it.
                            i.minibuf_pending_flow = Some(crate::lisp::error::Flow::Throw(tag, v));
                        } else if i.macro_replaying || i.macro_strict {
                            // Uncaught throw aborts the macro (GNU
                            // command_loop_2 → `no-catch' signal).
                            i.macro_replay.clear();
                            i.macro_pending_flow = Some(crate::lisp::error::Flow::Throw(tag, v));
                        } else {
                            let mut message = EmacsText::from("No catch for tag: ");
                            message.append(&i.princ_to_string(&tag));
                            i.message(&message);
                        }
                    }
                    Err(crate::lisp::error::Flow::Exit(_)) => {
                        // `kill-emacs' requested termination; the flag is
                        // already set, so the loop exits at the top.
                        i.quit_editor = true;
                    }
                }
                if boundary {
                    post_command_undo_boundary(i);
                }
                if !command_flow.as_ref().is_some_and(|flow| flow.is_some()) {
                    let _ = crate::lisp::builtins::evalfn::safe_call_hook(i, "post-command-hook");
                }
                i.command_key_capture_active = was_capturing;
                // Continue arg entry after C-u / M-digit / M--.
                if let Value::Sym(id) = &cmd {
                    let n = i.symbol_name(*id);
                    *arg_mode = command_succeeded && matches!(
                        n.as_str(),
                        "universal-argument" | "digit-argument" | "negative-argument"
                    );
                }
                // Command boundary: `cancel-kbd-macro-events` truncates
                // back to this mark.
                i.kbd_macro_mark = i.kbd_macro_events.len();
                i.command_key_events.clear();
                i.command_raw_key_events.clear();
                i.command_key_start = 0;
            }
            LookupResult::Prefix => {
                // keep reading keys
            }
            LookupResult::None => {
                // Plain char → self-insert.  GNU treats these as
                // `self-insert-command'/`newline'/`delete-backward-char'
                // commands: this-command is set and the command hooks run.
                if keys.len() == 1 {
                    if let Some(&k) = keys.first() {
                        let name = if k < CHAR_CTL && k >= 32 && k != 127 {
                            Some("self-insert-command")
                        } else if k == b'\r' as i128 {
                            Some("newline")
                        } else if k == 127 {
                            Some("delete-backward-char")
                        } else {
                            None
                        };
                        if let Some(n) = name {
                            let cmd_sym = Value::Sym(i.intern(n));
                            crate::editor::record_recent_command(i, cmd_sym.clone());
                            let this_cmd = i.q("this-command");
                            let prev = i.symbol_value(this_cmd);
                            let lc = i.q("last-command");
                            i.store_internal_value(lc, prev);
                            i.store_internal_value(this_cmd, cmd_sym);
                            let was_capturing =
                                std::mem::replace(&mut i.command_key_capture_active, true);
                            let _ = crate::lisp::builtins::evalfn::safe_call_hook(
                                i,
                                "pre-command-hook",
                            );
                            let ignore_command = i.q("ignore");
                            let skip_command = matches!(
                                i.symbol_value(this_cmd),
                                Value::Sym(id) if id == ignore_command
                            );
                            if !skip_command {
                                if k == 127 {
                                    if let Some(b) = i.current_buffer_ref() {
                                        let p = b.borrow().point();
                                        if p > 0 {
                                            let _ =
                                                crate::buffer::primitives::chg_delete(i, p - 1, p);
                                        }
                                    }
                                } else if i.current_buffer_ref().is_some() {
                                    let s = if k == b'\r' as i128 {
                                        "\n".to_string()
                                    } else {
                                        char::from_u32(k as u32).unwrap_or('?').to_string()
                                    };
                                    let _ = crate::buffer::primitives::chg_insert_pt(i, &s, false);
                                    if n == "self-insert-command" {
                                        hide_pointer_after_self_insert(i);
                                    }
                                }
                                post_command_undo_boundary(i);
                            }
                            keys.clear();
                            let _ = crate::lisp::builtins::evalfn::safe_call_hook(
                                i,
                                "post-command-hook",
                            );
                            i.command_key_capture_active = was_capturing;
                            i.command_key_events.clear();
                            i.command_raw_key_events.clear();
                            i.command_key_start = 0;
                            return Ok(());
                        }
                    }
                }
                i.message(&format!(
                    "{} is undefined",
                    keys.iter()
                        .map(|k| crate::editor::describe_key_pub(*k))
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
                keys.clear();
                i.command_key_events.clear();
                i.command_raw_key_events.clear();
                i.command_key_start = 0;
            }
        }
    }
    Ok(())
}

/// Drain the replay queue synchronously, dispatching each queued event
/// through `dispatch_key_core` — the batch/nested path of
/// `execute-kbd-macro` (GNU `command_loop_2' inside `Fexecute_kbd_macro').
/// `stop` is the queue length at which to stop: a nested
/// `execute-kbd-macro' call passes the length it found on entry so the
/// outer call's still-queued events are left for the outer drain.
/// Stops early when a command error set `macro_pending_flow'.
pub fn replay_macro_events(i: &mut Interp, stop: usize) {
    let mut keys: Vec<i128> = Vec::new();
    let mut arg_mode = false;
    // Events consumed in this drain — GNU's executing_kbd_macro_index,
    // the number already read from the current iteration.
    let mut idx: i128 = 0;
    while i.macro_replay.len() > stop {
        let Some(k) = i.macro_replay.pop_front() else {
            break;
        };
        let eki = i.q("executing-kbd-macro-index");
        i.store_internal_value(eki, Value::Int(idx));
        idx += 1;
        i.macro_replaying = true;
        if dispatch_key_core(i, k, &mut keys, &mut arg_mode, None).is_err() {
            i.macro_replaying = false;
            return;
        }
        i.macro_replaying = false;
        if i.macro_pending_flow.is_some() || i.quit_editor {
            return;
        }
    }
}

fn command_quit(i: &mut Interp, flow: crate::lisp::error::Flow) {
    let prefix = i.q("prefix-arg");
    i.store_internal_value(prefix, Value::Nil);
    if i.minibuf_catching_exit {
        i.minibuf_pending_flow = Some(flow);
    } else if i.macro_replaying || i.macro_strict {
        i.macro_replay.clear();
        i.macro_pending_flow = Some(flow);
    } else {
        i.message("Quit");
    }
}

/// Echo a deferred command flow the same way the command dispatcher does.
fn report_flow(i: &mut Interp, f: crate::lisp::error::Flow) {
    match f {
        crate::lisp::error::Flow::Quit => i.message("Quit"),
        crate::lisp::error::Flow::Signal(signal) => {
            if signal.is_symbol(crate::lisp::obarray::sym::QUIT) {
                i.message("Quit");
                return;
            }
            let sym = signal.symbol();
            let data = signal.data();
            let msg = signal_text(i, &sym, &data);
            i.message(&msg);
        }
        crate::lisp::error::Flow::Throw(tag, _) => {
            let mut message = EmacsText::from("No catch for tag: ");
            message.append(&i.princ_to_string(&tag));
            i.message(&message);
        }
        crate::lisp::error::Flow::Exit(_) => i.quit_editor = true,
    }
}

fn dispatch_frontend_command(
    i: &mut Interp,
    command: &str,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) {
    dispatch_frontend_command_with_args(i, command, &[], keys, arg_mode);
}

fn dispatch_native_menu_command(
    i: &mut Interp,
    token: &super::NativeMenuCommandId,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) {
    if let Some(binding) = i.native_menu_commands.resolve(token) {
        if matches!(&binding.command, Value::Sym(symbol)
            if i.symbol_name(*symbol).starts_with("tool-bar-event-apply-")
                && i.symbol_name(*symbol).ends_with("-modifier"))
        {
            // Modifier-bar buttons are input decoders, not commands. Their
            // wrapper reads the next event and returns the translated event
            // vector, which GNU's input-decode-map would put back on the
            // command queue.
            match i.apply(&binding.command, vec![Value::Nil]) {
                Ok(Value::Vec(events)) => {
                    let unread_symbol = i.q("unread-command-events");
                    let mut unread = i.symbol_value(unread_symbol);
                    for event in events.borrow().iter().rev() {
                        unread = Value::cons(event.clone(), unread);
                    }
                    if let Err(flow) = i.set_symbol(unread_symbol, unread) {
                        report_flow(i, flow);
                    }
                }
                Ok(_) => {}
                Err(flow) => report_flow(i, flow),
            }
            return;
        }
        let mut events = binding.keys;
        if events.len() == 3
            && matches!(events.first(), Some(Value::Sym(symbol)) if i.symbol_name(*symbol) == "tool-bar")
            && matches!(events.last(), Some(Value::Frame(_)))
        {
            let frame = events.pop().unwrap();
            let key = events.pop().unwrap();
            // read-key-sequence inserts tool-bar and marks the consumed area
            // as (tool-bar) before recording the parameterized clicked event.
            let area = Value::list(vec![events[0].clone()]);
            events.push(Value::list(vec![key, Value::list(vec![frame, area])]));
        } else if let Some(prefix) = events.first_mut()
            && matches!(prefix, Value::Sym(symbol) if i.symbol_name(*symbol) == "menu-bar")
        {
            *prefix = Value::list(vec![prefix.clone()]);
        }
        dispatch_frontend_command_value(i, binding.command, &[], keys, arg_mode, &events);
    }
}

fn tool_bar_event(
    i: &mut Interp,
    token: &super::NativeMenuCommandId,
    modifiers: i128,
) -> Option<(Value, Value)> {
    let binding = i.native_menu_commands.resolve(token)?;
    let [area, key, frame @ Value::Frame(_)] = binding.keys.as_slice() else {
        return None;
    };
    let key = if modifiers != 0 && i.sym_id(key).is_some() {
        crate::lisp::builtins::misc::apply_event_modifiers(i, modifiers, key.clone()).ok()?
    } else {
        key.clone()
    };
    let position = Value::list(vec![frame.clone(), Value::list(vec![area.clone()])]);
    Some((area.clone(), Value::list(vec![key, position])))
}

pub(crate) fn queue_tool_bar_event(
    i: &mut Interp,
    token: &super::NativeMenuCommandId,
    modifiers: i128,
    timed: bool,
) -> Option<Value> {
    let (prefix, event) = tool_bar_event(i, token, modifiers)?;
    let unread = i.q("unread-command-events");
    let queued = if timed { Value::cons(Value::t(), event) } else { event };
    i.store_internal_value(unread, Value::cons(queued, i.symbol_value(unread)));
    Some(prefix)
}

fn dispatch_tool_bar_command<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    command: &super::NativeMenuCommandId,
    modifiers: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    if modifiers == 0 {
        dispatch_native_menu_command(i, command, keys, arg_mode);
    } else if let Some((prefix, event)) = tool_bar_event(i, command, modifiers)
        && let Some(key) = event_key_code(i, &event)
    {
        // The command loop sees the prefix first, then rereads the click
        // with its area marked as consumed.
        crate::editor::record_recent_input_event(i, prefix);
        crate::editor::record_recent_input_event(i, event.clone());
        keys.push(crate::editor::event_code_for("tool-bar"));
        dispatch_unread_event(term, i, key, &event, keys, arg_mode)?;
    }
    Ok(())
}

fn dispatch_ns_open_files(
    i: &mut Interp,
    files: Vec<(String, Option<usize>)>,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) {
    let ns_input_file = i.q("ns-input-file");
    let ns_input_line = i.q("ns-input-line");
    for (path, line) in files {
        let command = if line.is_some() {
            "ns-open-file-select-line"
        } else {
            "ns-find-file"
        };
        // GNU's AppKit event bridge writes these forwarded NS input cells
        // directly before dispatching the corresponding Lisp command.
        i.store_internal_value(ns_input_file, Value::list(vec![Value::string(path)]));
        i.store_internal_value(
            ns_input_line,
            line.map(|line| Value::Int(line as i128))
                .unwrap_or(Value::Nil),
        );
        dispatch_frontend_command(i, command, keys, arg_mode);
    }
}

fn dispatch_ns_service(
    i: &mut Interp,
    name: &str,
    argument: &str,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) {
    let service_name = i.q("ns-input-spi-name");
    let service_argument = i.q("ns-input-spi-arg");
    // Match the direct C writes made by GNU's NS service callback.
    i.store_internal_value(service_name, Value::string(name));
    i.store_internal_value(service_argument, Value::string(argument));
    dispatch_frontend_command(i, "ns-spi-service-call", keys, arg_mode);
}

fn dispatch_system_sleep_event(i: &mut Interp, sleeping: bool) -> Result<(), Flow> {
    let Some(backend) = i
        .q_soft("system-sleep--back-end")
        .filter(|symbol| i.bound_p(*symbol))
    else {
        return Ok(());
    };
    if !matches!(
        i.symbol_value(backend),
        Value::Sym(symbol) if i.symbol_name(symbol) == "ns"
    ) {
        return Ok(());
    }
    let Some(make_event) = i
        .q_soft("make-sleep-event")
        .filter(|symbol| i.fbound_p(*symbol))
    else {
        return Ok(());
    };
    let Some(handler) = i
        .q_soft("system-sleep--sleep-event-handler")
        .filter(|symbol| i.fbound_p(*symbol))
    else {
        return Ok(());
    };
    let state = Value::Sym(i.intern(if sleeping { "pre-sleep" } else { "post-wake" }));
    let event = i.apply(&Value::Sym(make_event), vec![state])?;
    i.apply(&Value::Sym(handler), vec![event])?;
    Ok(())
}

fn reveal_pointer_after_mouse_move(i: &mut Interp, frame_id: Option<usize>) {
    let frame = frame_id
        .and_then(|frame_id| {
            i.frames
                .iter()
                .find(|frame| frame.borrow().id == frame_id && !frame.borrow().dead)
                .cloned()
        })
        .or_else(|| i.selected_frame.clone());
    if let Some(frame) = frame
        && crate::editor::frame_is_graphical(i, &frame)
    {
        frame.borrow_mut().pointer_visible = true;
    }
}

fn mouse_movement_event(i: &mut Interp, position: Option<MousePosition>, modifiers: i128) -> Value {
    let position = position
        .and_then(|position| mouse_position_value(i, position))
        .unwrap_or(Value::Nil);
    mouse_movement_event_with_position(i, position, modifiers)
}

fn gui_mouse_movement_event(
    i: &mut Interp,
    position: Option<MousePosition>,
    modifiers: i128,
) -> Value {
    let position = position
        .and_then(|position| mouse_position_value(i, position))
        .or_else(|| {
            let (frame_id, x, y) = i.gui_mouse_frame_pixel_position?;
            let frame = i
                .frames
                .iter()
                .find(|frame| frame.borrow().id == frame_id && !frame.borrow().dead)
                .cloned()?;
            let (column, row) = i
                .gui_mouse_frame_position
                .filter(|(id, _, _)| *id == frame_id)
                .map(|(_, column, row)| (column, row))
                .unwrap_or((0, 0));
            Some(Value::list(vec![
                Value::Frame(frame),
                Value::Nil,
                Value::cons(Value::Int(x), Value::Int(y)),
                Value::Int(0),
                Value::Nil,
                Value::Nil,
                Value::cons(Value::Int(column), Value::Int(row)),
            ]))
        })
        .unwrap_or(Value::Nil);
    mouse_movement_event_with_position(i, position, modifiers)
}

fn mouse_movement_event_with_position(i: &mut Interp, position: Value, modifiers: i128) -> Value {
    let name = mouse_event_name("mouse-movement", modifiers);
    Value::list(vec![Value::Sym(i.intern(&name)), position])
}

fn dispatch_mouse_movement(
    i: &mut Interp,
    position: Option<MousePosition>,
    modifiers: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let event = mouse_movement_event(i, position, modifiers);
    dispatch_mouse_movement_event(i, event, modifiers, keys, arg_mode)
}

fn dispatch_gui_mouse_movement(
    i: &mut Interp,
    position: Option<MousePosition>,
    modifiers: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let event = gui_mouse_movement_event(i, position, modifiers);
    dispatch_mouse_movement_event(i, event, modifiers, keys, arg_mode)
}

fn dispatch_mouse_movement_event(
    i: &mut Interp,
    event: Value,
    modifiers: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let name = mouse_event_name("mouse-movement", modifiers);
    crate::editor::record_recent_input_event(i, event.clone());
    let key = crate::editor::event_code_for(&name);
    let sequence = Value::vector(vec![Value::Int(key)]);
    if matches!(
        lookup_command_at_event(i, &sequence, &event),
        LookupResult::None
    ) {
        return Ok(());
    }
    let last_input = i.q("last-input-event");
    i.store_internal_value(last_input, event.clone());
    dispatch_key_core_inner(i, key, keys, arg_mode, None, None, Some(&event))
}

fn remember_gui_mouse_position(
    i: &mut Interp,
    frame_id: Option<usize>,
    frame_position: Option<(i128, i128)>,
    frame_pixel_position: Option<(i128, i128)>,
) -> Option<usize> {
    let frame_id = frame_id.or_else(|| i.selected_frame.as_ref().map(|frame| frame.borrow().id));
    i.gui_mouse_frame_position = frame_id
        .zip(frame_position)
        .map(|(frame_id, (x, y))| (frame_id, x, y));
    i.gui_mouse_frame_pixel_position = frame_id
        .zip(frame_pixel_position)
        .map(|(frame_id, (x, y))| (frame_id, x, y));
    frame_id
}

fn dispatch_gui_window_autoselect(
    i: &mut Interp,
    frame_id: Option<usize>,
    text_window_id: Option<usize>,
    frame_position: Option<(i128, i128)>,
    frame_pixel_position: Option<(i128, i128)>,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    if i.gui_popup_menu.is_some() {
        let cancel = Value::Sym(i.q("mouse-autoselect-window-cancel"));
        let _ = i.apply(&cancel, vec![Value::t()]);
        return Ok(());
    }
    let Some(mouse_autoselect_window) = i.q_soft("mouse-autoselect-window") else {
        return Ok(());
    };
    let autoselect = i.symbol_value(mouse_autoselect_window);
    if !autoselect.truthy() {
        return Ok(());
    }
    let (Some(frame_id), Some((x, y))) = (frame_id, frame_position) else {
        return Ok(());
    };
    let Some(frame) = i
        .frames
        .iter()
        .find(|frame| frame.borrow().id == frame_id && !frame.borrow().dead)
        .cloned()
    else {
        return Ok(());
    };
    let window = text_window_id.and_then(|id| {
        let frame = frame.borrow();
        frame
            .windows
            .iter()
            .chain(frame.minibuffer.iter())
            .find(|window| {
                let window = window.borrow();
                window.id == id && !window.dead
            })
            .cloned()
    });
    let Some(window) = window else {
        let cancel = Value::Sym(i.q("mouse-autoselect-window-cancel"));
        let _ = i.apply(&cancel, vec![Value::t()]);
        return Ok(());
    };

    let selected = crate::editor::sel_window(i);
    let active_minibuffer = if i.minibuf_level > 0 {
        i.selected_frame
            .as_ref()
            .and_then(|frame| frame.borrow().minibuffer.clone())
    } else {
        None
    };
    if let (Some(selected), Some(minibuffer)) = (selected.as_ref(), active_minibuffer.as_ref()) {
        if std::rc::Rc::ptr_eq(selected, minibuffer) && !std::rc::Rc::ptr_eq(minibuffer, &window) {
            let cancel = Value::Sym(i.q("mouse-autoselect-window-cancel"));
            let _ = i.apply(&cancel, vec![Value::t()]);
            return Ok(());
        }
    }
    if selected.is_some_and(|selected| std::rc::Rc::ptr_eq(&selected, &window)) {
        let cancel = Value::Sym(i.q("mouse-autoselect-window-cancel"));
        let _ = i.apply(&cancel, vec![Value::t()]);
        return Ok(());
    }
    let delayed = matches!(
        autoselect,
        Value::Int(_) | Value::Float(_) | Value::BigInt(_)
    );
    if delayed {
        let pending_window = i
            .q_soft("mouse-autoselect-window-window")
            .map(|symbol| i.symbol_value(symbol));
        let pending_position = i
            .q_soft("mouse-autoselect-window-position-1")
            .map(|symbol| i.symbol_value(symbol))
            .is_some_and(|value| value.truthy());
        if pending_position
            && matches!(pending_window, Some(Value::Window(pending)) if std::rc::Rc::ptr_eq(&pending, &window))
        {
            return Ok(());
        }
    }

    let point = window.borrow().point.saturating_add(1) as i128;
    let (pixel_x, pixel_y) = frame_pixel_position.unwrap_or((x, y));
    let position = Value::list(vec![
        Value::Window(window),
        Value::Int(point),
        Value::cons(Value::Int(pixel_x), Value::Int(pixel_y)),
        Value::Int(0),
    ]);
    let event = Value::list(vec![Value::Sym(i.q("select-window")), position]);
    crate::editor::record_recent_input_event(i, event.clone());
    dispatch_key_core_inner(
        i,
        crate::editor::event_code_for("select-window"),
        keys,
        arg_mode,
        None,
        None,
        Some(&event),
    )
}

fn mouse_movement_tracking_enabled(i: &Interp) -> bool {
    i.q_soft("track-mouse")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy())
}

fn dispatch_gui_mouse_move(
    i: &mut Interp,
    frame_id: Option<usize>,
    text_window_id: Option<usize>,
    frame_position: Option<(i128, i128)>,
    frame_pixel_position: Option<(i128, i128)>,
    position: Option<MousePosition>,
    modifiers: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    reveal_pointer_after_mouse_move(i, frame_id);
    let frame_id = remember_gui_mouse_position(i, frame_id, frame_position, frame_pixel_position);
    let same_glyph = match (i.gui_mouse_glyph_position, position) {
        (Some((previous_frame, previous)), Some(current)) => {
            previous_frame == frame_id
                && previous.buffer_position != crate::frontend::MOUSE_POSITION_NO_BUFFER
                && previous.buffer_id == current.buffer_id
                && previous.buffer_position == current.buffer_position
                && previous.window_id == current.window_id
                && previous.area == current.area
                && previous.object == current.object
                && previous.mode_line_buffer_name == current.mode_line_buffer_name
        }
        _ => false,
    };
    i.gui_mouse_glyph_position = position.map(|position| (frame_id, position));

    // Lisp consumers such as mouse tracking modes observe ordinary pointer
    // motion through the same event used for a drag.
    let fine_grained = i
        .q_soft("mouse-fine-grained-tracking")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy());
    if mouse_movement_tracking_enabled(i) && (fine_grained || !same_glyph) {
        dispatch_gui_mouse_movement(i, position, modifiers, keys, arg_mode)?;
    }
    dispatch_gui_window_autoselect(
        i,
        frame_id,
        text_window_id,
        frame_position,
        frame_pixel_position,
        keys,
        arg_mode,
    )
}

fn dispatch_frontend_command_with_args(
    i: &mut Interp,
    command: &str,
    args: &[i128],
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) {
    let command = Value::Sym(i.intern(command));
    dispatch_frontend_command_value(i, command, args, keys, arg_mode, &[]);
}

fn dispatch_frontend_command_value(
    i: &mut Interp,
    command: Value,
    args: &[i128],
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
    events: &[Value],
) {
    let command_to_execute = command.clone();
    let events_to_execute = events.to_vec();
    let command_args = args.iter().copied().map(Value::Int).collect();
    if let Err(flow) = dispatch_frontend_command_action(
        i,
        command,
        command_args,
        keys,
        arg_mode,
        events,
        true,
        move |i| {
            if events_to_execute.is_empty() {
                i.command_execute(&command_to_execute)
            } else {
                i.command_execute_with_keys(
                    &command_to_execute,
                    &Value::vector(events_to_execute),
                )
            }
        },
    ) {
        report_flow(i, flow);
    }
}

fn dispatch_frontend_command_action(
    i: &mut Interp,
    command: Value,
    command_args: Vec<Value>,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
    events: &[Value],
    report_errors: bool,
    execute: impl FnOnce(&mut Interp) -> Result<Value, Flow>,
) -> Result<(), Flow> {
    keys.clear();
    *arg_mode = false;
    i.gui_popup_menu = None;
    i.command_key_events = events.to_vec();
    i.command_raw_key_events = events.to_vec();
    i.command_key_start = 0;
    for event in events {
        crate::editor::record_recent_input_event(i, event.clone());
    }
    if let Some(last) = events.last() {
        let input = i.q("last-input-event");
        i.store_internal_value(input, last.clone());
    }
    if !i.macro_replaying {
        let defining = i.q("defining-kbd-macro");
        if i.symbol_value(defining).truthy() {
            i.kbd_macro_events.extend_from_slice(events);
        }
    }
    crate::editor::record_recent_command(i, command.clone());
    let saved_args = std::mem::replace(&mut i.command_args, command_args);
    let this_command = i.q("this-command");
    let previous = i.symbol_value(this_command);
    let last_command = i.q("last-command");
    i.store_internal_value(last_command, previous);
    i.store_internal_value(this_command, command.clone());
    let last_event = i.q("last-command-event");
    i.store_internal_value(last_event, events.last().unwrap_or(&command).clone());
    let prefix = i.q("prefix-arg");
    let current_prefix = i.q("current-prefix-arg");
    let prefix_value = i.symbol_value(prefix);
    i.store_internal_value(current_prefix, prefix_value);
    i.store_internal_value(prefix, Value::Nil);

    let was_capturing = std::mem::replace(&mut i.command_key_capture_active, true);
    let _ = crate::lisp::builtins::evalfn::safe_call_hook(i, "pre-command-hook");
    let flow = match execute(i) {
        Ok(_) => {
            post_command_undo_boundary(i);
            None
        }
        Err(flow) if report_errors => {
            report_flow(i, flow);
            None
        }
        Err(flow) => Some(flow),
    };
    let _ = crate::lisp::builtins::evalfn::safe_call_hook(i, "post-command-hook");
    i.command_key_capture_active = was_capturing;
    i.kbd_macro_mark = i.kbd_macro_events.len();
    i.command_args = saved_args;
    i.command_key_events.clear();
    i.command_raw_key_events.clear();
    i.command_key_start = 0;
    if let Some(flow) = flow {
        Err(flow)
    } else {
        Ok(())
    }
}

pub(super) fn dispatch_key<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    key: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let key = if i.macro_replaying {
        key
    } else {
        crate::editor::translate_keyboard_input_code(i, key)
    };
    dispatch_key_pretranslated(term, i, key, keys, arg_mode)
}

fn dispatch_key_pretranslated<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    key: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let mut hook = |i: &mut Interp, back: bool, re: bool| isearch_loop(term, i, back, re);
    dispatch_key_core(i, key, keys, arg_mode, Some(&mut hook))
}

fn dispatch_unread_event<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    key: i128,
    event: &Value,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    if matches!(event, Value::Int(_) | Value::Sym(_)) {
        return dispatch_key_pretranslated(term, i, key, keys, arg_mode);
    }
    crate::editor::record_recent_input_event(i, event.clone());
    let mut hook = |i: &mut Interp, back: bool, re: bool| isearch_loop(term, i, back, re);
    dispatch_key_core_inner(i, key, keys, arg_mode, Some(&mut hook), None, Some(event))
}

fn dispatch_mouse<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    mouse: MouseInput,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let Some((mut key, mut event)) = mouse_event(i, mouse) else {
        return Ok(());
    };
    crate::editor::record_recent_input_event(i, event.clone());
    let last_input = i.q("last-input-event");
    i.store_internal_value(last_input, event.clone());
    i.gui_popup_menu = None;
    let old_mouse_position = i.gui_mouse_position.replace((mouse.end.x, mouse.end.y));

    let drag = mouse_input_dragged(mouse);
    let context_menu_mode = i
        .q_soft("context-menu-mode")
        .map(|symbol| i.symbol_value(symbol).truthy())
        .unwrap_or(false);
    if mouse.button == MouseButton::Right && !drag && context_menu_mode {
        let command = i.q("context-menu-open");
        if i.fbound_p(command) {
            dispatch_frontend_command(i, "context-menu-open", keys, arg_mode);
            i.gui_mouse_position = old_mouse_position;
            return Ok(());
        }
    }
    let click_count = mouse.click_count.max(1);
    if mouse.button == MouseButton::Left
        && !drag
        && !matches!(
            mouse.end.area,
            Some(super::MouseArea::VerticalScrollBar | super::MouseArea::HorizontalScrollBar)
        )
    {
        if let Some(translated) = translate_mouse_click(i) {
            event = translated;
            if let Some(translated_key) = event_key_code(i, &event) {
                key = translated_key;
            }
        }
    }
    match mouse.end.area {
        Some(super::MouseArea::ImageMap(area)) => {
            keys.push(crate::editor::event_code_for(&i.symbol_name(area)));
        }
        Some(super::MouseArea::LeftMargin) => {
            keys.push(crate::editor::event_code_for("left-margin"));
        }
        Some(super::MouseArea::RightMargin) => {
            keys.push(crate::editor::event_code_for("right-margin"));
        }
        Some(super::MouseArea::LeftFringe) => {
            keys.push(crate::editor::event_code_for("left-fringe"));
        }
        Some(super::MouseArea::RightFringe) => {
            keys.push(crate::editor::event_code_for("right-fringe"));
        }
        Some(super::MouseArea::RightDivider) => {
            keys.push(crate::editor::event_code_for("right-divider"));
        }
        Some(super::MouseArea::BottomDivider) => {
            keys.push(crate::editor::event_code_for("bottom-divider"));
        }
        Some(super::MouseArea::VerticalLine) => {
            keys.push(crate::editor::event_code_for("vertical-line"));
        }
        Some(super::MouseArea::VerticalScrollBar) => {
            keys.push(crate::editor::event_code_for("vertical-scroll-bar"));
        }
        Some(super::MouseArea::HorizontalScrollBar) => {
            keys.push(crate::editor::event_code_for("horizontal-scroll-bar"));
        }
        _ => {}
    }

    // The normal mouse-1 command moves point.  For an otherwise-unbound
    // double/triple click, preserve that binding and supply its existing
    // PROMOTE-TO-REGION interactive argument so mouse-set-point delegates
    // the selection to mouse-set-region / mouse-start-end.
    let mut promote_click = false;
    if mouse.button == MouseButton::Left && !drag && click_count > 1 {
        let specific = lookup_command_at_event(i, &Value::vector(vec![Value::Int(key)]), &event);
        if matches!(specific, LookupResult::None) {
            let base_name = mouse_event_name("mouse-1", mouse.modifiers);
            let base_key = crate::editor::event_code_for(&base_name);
            let base =
                lookup_command_at_event(i, &Value::vector(vec![Value::Int(base_key)]), &event);
            if matches!(&base, LookupResult::Command(Value::Sym(id))
                if i.symbol_name(*id) == "mouse-set-point")
            {
                key = base_key;
                promote_click = true;
            }
        }
    }
    if promote_click && keys.is_empty() && !*arg_mode {
        let prefix_arg = i.q("prefix-arg");
        i.store_internal_value(prefix_arg, Value::Int(1));
    }

    let mut hook = |i: &mut Interp, back: bool, re: bool| isearch_loop(term, i, back, re);
    let result =
        dispatch_key_core_inner(i, key, keys, arg_mode, Some(&mut hook), None, Some(&event));
    i.gui_mouse_position = old_mouse_position;
    result
}

fn mouse_wheel_event(
    i: &mut Interp,
    direction: MouseWheelDirection,
    modifiers: i128,
    position: MousePosition,
    line_count: Option<usize>,
    pixel_delta: Option<(i128, i128)>,
) -> (i128, Value) {
    let base = match direction {
        MouseWheelDirection::Up => "wheel-up",
        MouseWheelDirection::Down => "wheel-down",
        MouseWheelDirection::Left => "wheel-left",
        MouseWheelDirection::Right => "wheel-right",
    };
    let name = mouse_event_name(base, modifiers);
    let key = crate::editor::event_code_for(&name);
    let mut event_fields = vec![
        Value::Sym(i.intern(&name)),
        mouse_position_value(i, position).unwrap_or(Value::Nil),
        Value::Nil,
        line_count
            .map(|count| Value::Int(count as i128))
            .unwrap_or(Value::Nil),
    ];
    if let Some((x, y)) = pixel_delta {
        event_fields.push(Value::cons(Value::Int(x), Value::Int(y)));
    }
    (key, Value::list(event_fields))
}

fn touch_end_event(i: &mut Interp, modifiers: i128, position: MousePosition) -> (i128, Value) {
    let name = mouse_event_name("touch-end", modifiers);
    let key = crate::editor::event_code_for(&name);
    let event = Value::list(vec![
        Value::Sym(i.intern(&name)),
        mouse_position_value(i, position).unwrap_or(Value::Nil),
    ]);
    (key, event)
}

fn dispatch_touch_end<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    modifiers: i128,
    position: MousePosition,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let (key, event) = touch_end_event(i, modifiers, position);
    crate::editor::record_recent_input_event(i, event.clone());
    let last_input = i.q("last-input-event");
    i.store_internal_value(last_input, event.clone());
    let mut hook = |i: &mut Interp, back: bool, re: bool| isearch_loop(term, i, back, re);
    if keys.is_empty() {
        match position.area {
            Some(super::MouseArea::ModeLine) => {
                keys.push(crate::editor::event_code_for("mode-line"));
            }
            Some(super::MouseArea::HeaderLine) => {
                keys.push(crate::editor::event_code_for("header-line"));
            }
            Some(super::MouseArea::TabBar) => {
                keys.push(crate::editor::event_code_for("tab-bar"));
            }
            Some(super::MouseArea::TabLine) => {
                keys.push(crate::editor::event_code_for("tab-line"));
            }
            Some(super::MouseArea::LeftMargin) => {
                keys.push(crate::editor::event_code_for("left-margin"));
            }
            Some(super::MouseArea::RightMargin) => {
                keys.push(crate::editor::event_code_for("right-margin"));
            }
            Some(super::MouseArea::LeftFringe) => {
                keys.push(crate::editor::event_code_for("left-fringe"));
            }
            Some(super::MouseArea::RightFringe) => {
                keys.push(crate::editor::event_code_for("right-fringe"));
            }
            Some(super::MouseArea::RightDivider) => {
                keys.push(crate::editor::event_code_for("right-divider"));
            }
            Some(super::MouseArea::BottomDivider) => {
                keys.push(crate::editor::event_code_for("bottom-divider"));
            }
            Some(super::MouseArea::VerticalLine) => {
                keys.push(crate::editor::event_code_for("vertical-line"));
            }
            Some(
                super::MouseArea::VerticalScrollBar
                | super::MouseArea::HorizontalScrollBar
                | super::MouseArea::ImageMap(_),
            ) => {}
            None => {}
        }
    }
    dispatch_key_core_inner(i, key, keys, arg_mode, Some(&mut hook), None, Some(&event))
}

fn dispatch_mouse_wheel<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    direction: MouseWheelDirection,
    modifiers: i128,
    position: MousePosition,
    line_count: Option<usize>,
    pixel_delta: Option<(i128, i128)>,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    if line_count.is_none() {
        let pixel_scroll_mode = i.q("pixel-scroll-precision-mode");
        if pixel_delta.is_none()
            || !i.bound_p(pixel_scroll_mode)
            || !i.symbol_value(pixel_scroll_mode).truthy()
        {
            return Ok(());
        }
    }
    let (key, event) =
        mouse_wheel_event(i, direction, modifiers, position, line_count, pixel_delta);
    crate::editor::record_recent_input_event(i, event.clone());
    let last_input = i.q("last-input-event");
    i.store_internal_value(last_input, event.clone());
    let mut hook = |i: &mut Interp, back: bool, re: bool| isearch_loop(term, i, back, re);
    if keys.is_empty() {
        match position.area {
            Some(super::MouseArea::ModeLine) => {
                keys.push(crate::editor::event_code_for("mode-line"));
            }
            Some(super::MouseArea::HeaderLine) => {
                keys.push(crate::editor::event_code_for("header-line"));
            }
            Some(super::MouseArea::TabBar) => {
                keys.push(crate::editor::event_code_for("tab-bar"));
            }
            Some(super::MouseArea::TabLine) => {
                keys.push(crate::editor::event_code_for("tab-line"));
            }
            Some(super::MouseArea::LeftMargin) => {
                keys.push(crate::editor::event_code_for("left-margin"));
            }
            Some(super::MouseArea::RightMargin) => {
                keys.push(crate::editor::event_code_for("right-margin"));
            }
            Some(super::MouseArea::LeftFringe) => {
                keys.push(crate::editor::event_code_for("left-fringe"));
            }
            Some(super::MouseArea::RightFringe) => {
                keys.push(crate::editor::event_code_for("right-fringe"));
            }
            Some(super::MouseArea::RightDivider) => {
                keys.push(crate::editor::event_code_for("right-divider"));
            }
            Some(super::MouseArea::BottomDivider) => {
                keys.push(crate::editor::event_code_for("bottom-divider"));
            }
            Some(super::MouseArea::VerticalLine) => {
                keys.push(crate::editor::event_code_for("vertical-line"));
            }
            Some(super::MouseArea::VerticalScrollBar) => {
                keys.push(crate::editor::event_code_for("vertical-scroll-bar"));
            }
            Some(super::MouseArea::HorizontalScrollBar) => {
                keys.push(crate::editor::event_code_for("horizontal-scroll-bar"));
            }
            Some(super::MouseArea::ImageMap(_)) => {}
            None => {}
        }
    }
    dispatch_key_core_inner(i, key, keys, arg_mode, Some(&mut hook), None, Some(&event))
}

fn dispatch_mouse_down(
    i: &mut Interp,
    mouse: MouseInput,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let number = mouse.button.number();
    let base = match mouse.click_count {
        2 => format!("double-down-mouse-{number}"),
        3 => format!("triple-down-mouse-{number}"),
        _ => format!("down-mouse-{number}"),
    };
    let name = mouse_event_name(&base, mouse.modifiers);
    let event = Value::list(vec![
        Value::Sym(i.intern(&name)),
        mouse_position_value(i, mouse.end).unwrap_or(Value::Nil),
        Value::Int(mouse.click_count.max(1) as i128),
    ]);
    crate::editor::record_recent_input_event(i, event.clone());
    let last_input = i.q("last-input-event");
    i.store_internal_value(last_input, event.clone());

    if mouse.button == MouseButton::Left {
        let helper = i.q("mouse--down-1-maybe-follows-link");
        if i.fbound_p(helper)
            && let Err(flow) = i.apply(&Value::Sym(helper), vec![])
        {
            report_flow(i, flow);
        }
    }
    let key = crate::editor::event_code_for(&name);
    let area = mouse.end.area.map(|area| mouse_area_key(i, area));
    let sequence = Value::vector(area.into_iter().chain([key]).map(Value::Int).collect());
    let binding = lookup_command_at_event(i, &sequence, &event);
    if !matches!(binding, LookupResult::None) {
        keys.extend(area);
        dispatch_key_core_inner(i, key, keys, arg_mode, None, None, Some(&event))?;
    }
    Ok(())
}

fn mouse_area_key(i: &Interp, area: MouseArea) -> i128 {
    let name = match area {
        MouseArea::ModeLine => "mode-line",
        MouseArea::HeaderLine => "header-line",
        MouseArea::TabBar => "tab-bar",
        MouseArea::TabLine => "tab-line",
        MouseArea::LeftMargin => "left-margin",
        MouseArea::RightMargin => "right-margin",
        MouseArea::LeftFringe => "left-fringe",
        MouseArea::RightFringe => "right-fringe",
        MouseArea::RightDivider => "right-divider",
        MouseArea::BottomDivider => "bottom-divider",
        MouseArea::VerticalLine => "vertical-line",
        MouseArea::VerticalScrollBar => "vertical-scroll-bar",
        MouseArea::HorizontalScrollBar => "horizontal-scroll-bar",
        MouseArea::ImageMap(area) => return crate::editor::event_code_for(&i.symbol_name(area)),
    };
    crate::editor::event_code_for(name)
}

fn dispatch_scroll_bar(
    i: &mut Interp,
    window_id: usize,
    orientation: GridScrollBarOrientation,
    offset: usize,
    max_offset: usize,
    text_width: usize,
) {
    let Some(frame) = i.selected_frame.clone() else {
        return;
    };
    let windows = {
        let fb = frame.borrow();
        fb.windows
            .iter()
            .chain(fb.minibuffer.iter())
            .cloned()
            .collect::<Vec<_>>()
    };
    let Some(window) = windows
        .into_iter()
        .find(|window| window.borrow().id == window_id && !window.borrow().dead)
    else {
        return;
    };
    let buffer_id = window.borrow().buffer;
    let Some(buffer) = i.buffers.get(buffer_id) else {
        return;
    };
    match orientation {
        GridScrollBarOrientation::Vertical => {
            let (begv, zv, target) = {
                let bb = buffer.borrow();
                let target = crate::frontend::position_at_vertical_scrollbar_row(
                    i,
                    buffer_id,
                    &window,
                    &bb.text,
                    bb.begv,
                    bb.zv,
                    offset.min(max_offset),
                    text_width,
                );
                (bb.begv, bb.zv, target)
            };
            let mut wb = window.borrow_mut();
            wb.start = target.clamp(begv, zv);
            wb.suspend_vscroll = true;
            wb.redisplay_end = None;
        }
        GridScrollBarOrientation::Horizontal => {
            let mut wb = window.borrow_mut();
            wb.hscroll = offset.min(max_offset);
            wb.suspend_hscroll = true;
            wb.redisplay_end = None;
        }
    }
}

fn scrollbar_mouse_binding(i: &mut Interp, mouse: MouseInput, prefix_keys: &[i128]) -> bool {
    let Some((key, event)) = mouse_event(i, mouse) else {
        return false;
    };
    let Some(area) = mouse.end.area else {
        return false;
    };
    let area_key = match area {
        super::MouseArea::VerticalScrollBar => "vertical-scroll-bar",
        super::MouseArea::HorizontalScrollBar => "horizontal-scroll-bar",
        _ => return false,
    };
    let mut sequence = prefix_keys.iter().copied().map(Value::Int).collect::<Vec<_>>();
    sequence.push(Value::Int(crate::editor::event_code_for(area_key)));
    sequence.push(Value::Int(key));
    let sequence = Value::vector(sequence);
    !matches!(lookup_command_at_event(i, &sequence, &event), LookupResult::None)
}

fn dispatch_scroll_bar_input<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    window_id: usize,
    orientation: GridScrollBarOrientation,
    offset: usize,
    max_offset: usize,
    text_width: usize,
    mouse: Option<MouseInput>,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    let has_mouse_binding = mouse
        .as_ref()
        .is_some_and(|mouse| scrollbar_mouse_binding(i, *mouse, keys));
    if !has_mouse_binding {
        dispatch_scroll_bar(i, window_id, orientation, offset, max_offset, text_width);
    }
    if let Some(mouse) = mouse {
        dispatch_mouse(term, i, mouse, keys, arg_mode)?;
    }
    Ok(())
}

fn dispatch_drop(
    i: &mut Interp,
    position: Option<MousePosition>,
    urls: &[String],
    action: &str,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> Result<(), crate::lisp::Flow> {
    if urls.is_empty() {
        return Ok(());
    }
    let Some(frame) = i.selected_frame.clone() else {
        return Ok(());
    };
    let window = position
        .and_then(|position| position.window_id)
        .and_then(|window_id| {
            frame
                .borrow()
                .windows
                .iter()
                .find(|window| window.borrow().id == window_id)
                .cloned()
        })
        .unwrap_or_else(|| frame.borrow().selected.clone());
    let buffer_id = window.borrow().buffer;
    let dropped_position = position.filter(|position| position.buffer_id == buffer_id);
    let require = Value::Sym(i.q("require"));
    let feature = Value::Sym(i.q("dnd"));
    let handler = Value::Sym(i.q("dnd-handle-multiple-urls"));
    let urls = Value::list(urls.iter().cloned().map(Value::string).collect());
    let action = Value::Sym(i.intern(action));
    let command_name = if cfg!(target_os = "macos") {
        "ns-drag-n-drop"
    } else {
        "dnd-handle-multiple-urls"
    };
    let command = Value::Sym(i.intern(command_name));
    let events = [Value::Sym(i.q("drag-n-drop"))];
    dispatch_frontend_command_action(
        i,
        command,
        Vec::new(),
        keys,
        arg_mode,
        &events,
        false,
        move |i| {
            i.apply(&require, vec![feature])?;
            if let Some(position) = dropped_position
                && let Some(buffer) = i.buffers.get(buffer_id)
            {
                let point = {
                    let mut buffer = buffer.borrow_mut();
                    buffer.set_point(position.buffer_position);
                    buffer.point()
                };
                let mut window = window.borrow_mut();
                window.point = point;
                crate::editor::set_window_old_point(i, &mut window, point);
            }
            i.apply(&handler, vec![Value::Window(window), urls, action])
        },
    )
}

#[cfg(test)]
mod drop_target_tests {
    use super::{MousePosition, dispatch_drop};
    use crate::lisp::{Interp, Value};

    #[test]
    fn drop_handler_receives_the_window_under_the_drop_position() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(setq qa-drop-first-window (selected-window))\
                         (setq qa-drop-target-window (split-window-below 6))\
                         (set-window-buffer qa-drop-target-window\
                                            (get-buffer-create \" *drop-target*\"))\
                         (select-window qa-drop-first-window)\
                         (setq qa-drop-window nil)\
                         (provide 'dnd)\
                         (fset 'dnd-handle-multiple-urls\
                               (lambda (window _urls _action)\
                                 (setq qa-drop-window window)))",
                    )
                    .unwrap();
                let Value::Window(target_window) = interp
                    .eval_str("qa-drop-target-window")
                    .unwrap()
                else {
                    panic!("split-window-below did not return a window");
                };
                let (window_id, buffer_id) = {
                    let window = target_window.borrow();
                    (window.id, window.buffer)
                };
                let position = MousePosition {
                    buffer_id,
                    buffer_position: 0,
                    utf16_offset: 0,
                    x: 0,
                    y: 0,
                    row: 0,
                    column: 0,
                    window_id: Some(window_id),
                    area: None,
                    object: None,
                    timestamp: 0,
                    mode_line_buffer_name: false,
                };
                let mut keys = Vec::new();
                let mut arg_mode = false;
                dispatch_drop(
                    &mut interp,
                    Some(position),
                    &["file:///tmp/drop-target.txt".to_owned()],
                    "copy",
                    &mut keys,
                    &mut arg_mode,
                )
                .unwrap();

                let target_received = interp
                    .eval_str("(eq qa-drop-window qa-drop-target-window)")
                    .unwrap();
                assert_eq!(interp.prin1_to_string(&target_received), "t");
                let selected_unchanged = interp
                    .eval_str("(eq (selected-window) qa-drop-first-window)")
                    .unwrap();
                assert_eq!(interp.prin1_to_string(&selected_unchanged), "t");
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

fn dispatch_color_drop(
    i: &mut Interp,
    position: Option<MousePosition>,
    color: &str,
    background: bool,
) -> Result<(), crate::lisp::Flow> {
    if color.len() != 6 || !color.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(());
    }
    let Some(frame) = i.selected_frame.clone() else {
        return Ok(());
    };
    let color = Value::string(format!("#{color}"));
    let Some(position) = position else {
        let parameter = Value::Sym(i.intern(if background {
            "background-color"
        } else {
            "foreground-color"
        }));
            let set_frame_parameter = Value::Sym(i.q("set-frame-parameter"));
        i.apply(
            &set_frame_parameter,
            vec![Value::Frame(frame), parameter, color],
        )?;
        return Ok(());
    };
    let cursor_window = position
        .window_id
        .and_then(|window_id| {
            frame
                .borrow()
                .windows
                .iter()
                .find(|window| window.borrow().id == window_id)
                .cloned()
        })
        .or_else(|| {
            position
                .window_id
                .is_none()
                .then(|| frame.borrow().selected.clone())
        });
    let cursor_window_point = cursor_window.as_ref().and_then(|window| {
            let window = window.borrow();
            (window.buffer == position.buffer_id).then_some(window.point)
        });
    let cursor_position =
        position.area.is_none() && cursor_window_point == Some(position.buffer_position);
    if cursor_position {
        let parameter = Value::Sym(i.q("cursor-color"));
        let set_frame_parameter = Value::Sym(i.q("set-frame-parameter"));
        i.apply(
            &set_frame_parameter,
            vec![Value::Frame(frame), parameter, color],
        )?;
        return Ok(());
    }
    let face = if position.area == Some(MouseArea::ModeLine) {
                    Value::Sym(i.q("mode-line"))
    } else {
        let Some(buffer) = i.buffer_value(position.buffer_id) else {
            return Ok(());
        };
        let active_region = if let Value::Buffer(buffer_ref) = &buffer
            && position.area.is_none()
        {
            let mark_active = i.q_soft("mark-active").unwrap_or(0);
            let buffer = buffer_ref.borrow();
            let mark_active = buffer
                .locals
                .get(&mark_active)
                .is_some_and(|value| value.truthy());
            let mark = buffer
                .mark
                .as_ref()
                .map(|marker| marker.borrow().position);
            let point = cursor_window_point.unwrap_or(buffer.point);
            mark.is_some_and(|mark| {
                mark_active
                    && position.buffer_position > mark.min(point)
                    && position.buffer_position < mark.max(point)
            })
        } else {
            false
        };
        if active_region {
                Value::Sym(i.q("region"))
        } else {
                let face_property = Value::Sym(i.q("face"));
                let get_char_property = Value::Sym(i.q("get-char-property"));
            let face_value = i.apply(
                &get_char_property,
                vec![
                    Value::Int(position.buffer_position as i128 + 1),
                    face_property,
                    buffer,
                ],
            )?;
                let default_face = Value::Sym(i.q("default"));
            match face_value {
                Value::Sym(_) => face_value,
                Value::Cons(cons) => {
                    let face = cons.borrow().car.clone();
                    if matches!(face, Value::Sym(_)) {
                        face
                    } else {
                        default_face
                    }
                }
                _ => default_face,
            }
        }
    };
    let attribute = Value::Sym(i.intern(if background {
        ":background"
    } else {
        ":foreground"
    }));
                let set_face_attribute = Value::Sym(i.q("set-face-attribute"));
    i.apply(
        &set_face_attribute,
        vec![
            face,
            Value::Frame(frame),
            attribute,
            color,
        ],
    )?;
    Ok(())
}

fn dispatch_color_drop_command(
    i: &mut Interp,
    position: Option<MousePosition>,
    color: &str,
    background: bool,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> Result<(), Flow> {
                let command = Value::Sym(i.q("ns-drag-color"));
                let events = [Value::Sym(i.q("ns-drag-color"))];
    let color = color.to_owned();
    dispatch_frontend_command_action(
        i,
        command,
        Vec::new(),
        keys,
        arg_mode,
        &events,
        false,
        move |i| dispatch_color_drop(i, position, &color, background).map(|()| Value::Nil),
    )
}

#[cfg(test)]
mod color_drop_tests {
    use super::{MouseArea, MousePosition, dispatch_color_drop, dispatch_color_drop_command};
    use crate::lisp::Interp;

    #[test]
    fn mode_line_and_empty_frame_color_drops_have_targets() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let mode_line = MousePosition {
                    buffer_id: usize::MAX,
                    buffer_position: 0,
                    utf16_offset: 0,
                    x: 0,
                    y: 0,
                    row: 0,
                    column: 0,
                    window_id: None,
                    area: Some(MouseArea::ModeLine),
                    object: None,
                    timestamp: 0,
                    mode_line_buffer_name: false,
                };
                dispatch_color_drop(&mut interp, Some(mode_line), "112233", false).unwrap();
                let foreground = interp
                    .eval_str("(face-attribute 'mode-line :foreground (selected-frame))")
                    .unwrap();
                assert_eq!(interp.prin1_to_string(&foreground), "\"#112233\"");

                dispatch_color_drop(&mut interp, None, "445566", true).unwrap();
                let background = interp
                    .eval_str("(frame-parameter nil 'background-color)")
                    .unwrap();
                assert_eq!(interp.prin1_to_string(&background), "\"#445566\"");
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn color_drop_at_the_caret_updates_cursor_color() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let frame = interp.selected_frame.as_ref().unwrap().clone();
                let window = frame.borrow().selected.clone();
                let (window_id, buffer_id, point) = {
                    let window = window.borrow();
                    (window.id, window.buffer, window.point)
                };
                let cursor = MousePosition {
                    buffer_id,
                    buffer_position: point,
                    utf16_offset: point,
                    x: 0,
                    y: 0,
                    row: 0,
                    column: 0,
                    window_id: Some(window_id),
                    area: None,
                    object: None,
                    timestamp: 0,
                    mode_line_buffer_name: false,
                };

                dispatch_color_drop(&mut interp, Some(cursor), "778899", false).unwrap();
                let color = interp
                    .eval_str("(frame-parameter nil 'cursor-color)")
                    .unwrap();
                assert_eq!(interp.prin1_to_string(&color), "\"#778899\"");
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn color_drop_runs_command_lifecycle_hooks() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(progn (setq color-drop-pre-command nil \
                                      color-drop-post-command nil) \
                         (add-hook 'pre-command-hook \
                           (lambda () (setq color-drop-pre-command this-command))) \
                         (add-hook 'post-command-hook \
                           (lambda () (setq color-drop-post-command this-command))))",
                    )
                    .unwrap();
                let mut keys = Vec::new();
                let mut arg_mode = false;

                dispatch_color_drop_command(
                    &mut interp,
                    None,
                    "123456",
                    false,
                    &mut keys,
                    &mut arg_mode,
                )
                .unwrap();

                for variable in [
                    "color-drop-pre-command",
                    "color-drop-post-command",
                    "this-command",
                    "last-input-event",
                ] {
                    let actual = interp.eval_str(variable).unwrap();
                    assert_eq!(interp.prin1_to_string(&actual), "ns-drag-color");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn color_drop_in_active_region_updates_region_face() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(progn (erase-buffer) \
                         (make-face 'color-drop-test-face) \
                         (set-face-attribute 'color-drop-test-face nil :foreground \"red\") \
                         (insert (propertize \"abc\" 'face 'color-drop-test-face)) \
                         (set-mark 1) (goto-char 4) (setq mark-active t))",
                    )
                    .unwrap();

                let frame = interp.selected_frame.as_ref().unwrap().clone();
                let window = frame.borrow().selected.clone();
                let (window_id, buffer_id) = {
                    let window = window.borrow();
                    (window.id, window.buffer)
                };
                let crate::lisp::Value::Buffer(buffer) = interp.buffer_value(buffer_id).unwrap()
                else {
                    panic!("selected window buffer was not a buffer value");
                };
                window.borrow_mut().point = buffer.borrow().point;
                let original_face = interp
                    .eval_str(
                        "(face-attribute 'color-drop-test-face :foreground (selected-frame))",
                    )
                    .unwrap();
                let original_face = interp.prin1_to_string(&original_face).to_string();
                let position = MousePosition {
                    buffer_id,
                    buffer_position: 1,
                    utf16_offset: 1,
                    x: 0,
                    y: 0,
                    row: 0,
                    column: 1,
                    window_id: Some(window_id),
                    area: None,
                    object: None,
                    timestamp: 0,
                    mode_line_buffer_name: false,
                };

                dispatch_color_drop(&mut interp, Some(position), "334455", false).unwrap();
                let region_face = interp
                    .eval_str("(face-attribute 'region :foreground (selected-frame))")
                    .unwrap();
                assert_eq!(interp.prin1_to_string(&region_face), "\"#334455\"");
                let text_face = interp
                    .eval_str(
                        "(face-attribute 'color-drop-test-face :foreground (selected-frame))",
                    )
                    .unwrap();
                assert_eq!(
                    interp.prin1_to_string(&text_face).to_string(),
                    original_face
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

fn mouse_input_dragged(mouse: MouseInput) -> bool {
    mouse.dragged
        || mouse.start.buffer_id != mouse.end.buffer_id
        || mouse.start.buffer_position != mouse.end.buffer_position
        || mouse.start.x != mouse.end.x
        || mouse.start.y != mouse.end.y
        || mouse.start.window_id != mouse.end.window_id
        || mouse.start.area != mouse.end.area
}

fn mouse_event(i: &mut Interp, mouse: MouseInput) -> Option<(i128, Value)> {
    let drag = mouse_input_dragged(mouse);
    let base = format!(
        "{}mouse-{}",
        if drag { "drag-" } else { "" },
        mouse.button.number()
    );
    let base = if !drag {
        match mouse.click_count {
            2 => format!("double-{base}"),
            3 => format!("triple-{base}"),
            _ => base,
        }
    } else {
        base
    };
    let name = mouse_event_name(&base, mouse.modifiers);
    let event_symbol = Value::Sym(i.intern(&name));
    let key = crate::editor::event_code_for(&name);
    let event = if drag {
        Value::list(vec![
            event_symbol,
            mouse_position_value(i, mouse.start)?,
            mouse_position_value(i, mouse.end)?,
        ])
    } else {
        Value::list(vec![
            event_symbol,
            mouse_position_value(i, mouse.end)?,
            Value::Int(mouse.click_count.max(1) as i128),
        ])
    };
    Some((key, event))
}

fn mouse_event_name(base: &str, modifiers: i128) -> String {
    let mut name = String::new();
    for (bit, prefix) in [
        (CHAR_ALT, "A-"),
        (CHAR_CTL, "C-"),
        (CHAR_HYPER, "H-"),
        (CHAR_META, "M-"),
        (CHAR_SHIFT, "S-"),
        (CHAR_SUPER, "s-"),
    ] {
        if modifiers & bit != 0 {
            name.push_str(prefix);
        }
    }
    name.push_str(base);
    name
}

fn translate_mouse_click(i: &mut Interp) -> Option<Value> {
        let helper = i.q("mouse--click-1-maybe-follows-link");
    if !i.fbound_p(helper) {
        return None;
    }
    match i.apply(&Value::Sym(helper), vec![]) {
        Ok(Value::Vec(events)) => events.borrow().first().cloned(),
        Ok(_) => None,
        Err(flow) => {
            report_flow(i, flow);
            None
        }
    }
}

fn event_key_code(i: &mut Interp, event: &Value) -> Option<i128> {
    let event_type = match event {
        Value::Cons(cell) => cell.borrow().car.clone(),
        _ => event.clone(),
    };
    crate::editor::key_seq_elt(i, &event_type).ok().flatten()
}

fn lookup_command_at_event(i: &mut Interp, seq: &Value, event: &Value) -> LookupResult {
    let Some(position) = mouse_event_position(event) else {
        return lookup_command(i, seq);
    };
    let key_binding = Value::Sym(i.q("key-binding"));
    let binding = i
        .apply(
            &key_binding,
            vec![seq.clone(), Value::Nil, Value::Nil, position],
        )
        .unwrap_or(Value::Nil);
    if binding.is_nil() {
        LookupResult::None
    } else if let Value::Cons(cell) = &binding
        && i.sym_is(&cell.borrow().car, i.q_soft("keymap").unwrap_or(u32::MAX))
    {
        LookupResult::Prefix
    } else {
        LookupResult::Command(binding)
    }
}

fn mouse_event_position(event: &Value) -> Option<Value> {
    let fields = event.list_to_vec().ok()?;
    let position = fields.get(1)?.clone();
    let posn = position.list_to_vec().ok()?;
    match posn.get(1) {
        Some(Value::Int(point)) => Some(Value::Int(*point)),
        Some(_) if posn.len() >= 4 => Some(position),
        _ => None,
    }
}

fn mouse_position_value(i: &mut Interp, position: MousePosition) -> Option<Value> {
    let frame = i.selected_frame.as_ref()?;
    let no_buffer_position =
        position.buffer_position == super::MOUSE_POSITION_NO_BUFFER;
    let window = {
        let frame = frame.borrow();
        let selected = frame.selected.clone();
        position
            .window_id
            .and_then(|window_id| {
                frame
                    .windows
                    .iter()
                    .chain(frame.minibuffer.iter())
                    .find(|window| window.borrow().id == window_id)
                    .cloned()
            })
            .or_else(|| {
                if no_buffer_position {
                    return Some(selected.clone());
                }
                // Prefer the selected window when several windows show the
                // same buffer and the front-end did not supply a window id.
                let same_buffer = selected.borrow().buffer == position.buffer_id;
                same_buffer.then(|| selected.clone())
            })
            .or_else(|| {
                frame
                    .windows
                    .iter()
                    .chain(frame.minibuffer.iter())
                    .find(|window| window.borrow().buffer == position.buffer_id)
                    .cloned()
            })
    };
    let window = window?;
    let coordinates = Value::cons(Value::Int(position.x), Value::Int(position.y));
    let actual_col_row = Value::cons(
        Value::Int(position.column as i128),
        Value::Int(position.row as i128),
    );
    let point = if no_buffer_position {
        Value::Nil
    } else {
        Value::Int(position.buffer_position.saturating_add(1) as i128)
    };
    let object = position
        .object
        .and_then(|object| mouse_object_value(i, position.buffer_id, object));
    if let Some(area) = position.area {
        let buffer_id = window.borrow().buffer;
        let area_symbol = area.symbol(i);
        let mode_line_string = (position.mode_line_buffer_name
            && area == super::MouseArea::ModeLine)
            .then(|| i.q_soft("mode-line-buffer-identification"))
            .flatten()
            .and_then(|id| {
                i.buffer_local_toplevel_value(id, buffer_id)
                    .or_else(|| i.default_toplevel_value(id))
            })
            .and_then(|value| match value {
                Value::Cons(cell) => Some(cell.borrow().car.clone()),
                Value::Str(_) => Some(value),
                _ => None,
            })
            .and_then(|string| {
                let position = match &string {
                    Value::Str(text) => position
                        .buffer_position
                        .min(text.borrow().len().saturating_sub(1)),
                    _ => position.buffer_position,
                };
                Some(Value::cons(string, Value::Int(position as i128)))
            })
            .unwrap_or(Value::Nil);
        let mut fields = vec![
            Value::Window(window),
            area_symbol,
            coordinates,
            Value::Int(position.timestamp),
            mode_line_string,
            if matches!(
                area,
                super::MouseArea::ImageMap(_)
                    | super::MouseArea::LeftMargin
                    | super::MouseArea::RightMargin
            ) {
                point.clone()
            } else {
                Value::Nil
            },
            actual_col_row.clone(),
        ];
        if matches!(position.object, Some(super::MouseObject::Image { .. })) {
            fields.push(object.unwrap_or(Value::Nil));
        }
        Some(Value::list(fields))
    } else if let Some(super::MouseObject::String { .. }) = position.object {
        let object = object?;
        Some(Value::list(vec![
            Value::Window(window),
            Value::Int(position.buffer_position.saturating_add(1) as i128),
            coordinates,
            Value::Int(position.timestamp),
            object,
            Value::Nil,
            actual_col_row.clone(),
        ]))
    } else if matches!(position.object, Some(super::MouseObject::Image { .. })) {
        Some(Value::list(vec![
            Value::Window(window),
            Value::Int(position.buffer_position.saturating_add(1) as i128),
            coordinates,
            Value::Int(position.timestamp),
            Value::Nil,
            Value::Nil,
            actual_col_row.clone(),
            object.unwrap_or(Value::Nil),
        ]))
    } else {
        Some(Value::list(vec![
            Value::Window(window),
            point,
            coordinates,
            Value::Int(position.timestamp),
            Value::Nil,
            Value::Nil,
            actual_col_row,
        ]))
    }
}

fn mouse_object_value(i: &Interp, buffer_id: usize, object: super::MouseObject) -> Option<Value> {
    fn source_value(
        i: &Interp,
        buffer_id: usize,
        source: super::MouseObjectSource,
    ) -> Option<Value> {
        let buffer = i.buffers.get(buffer_id)?;
        match source {
            super::MouseObjectSource::TextProperty { position, property } => buffer
                .borrow()
                .text
                .props
                .borrow()
                .iter()
                .rev()
                .find(|text_property| {
                    text_property.prop == property
                        && position >= text_property.start
                        && position < text_property.end
                })
                .map(|text_property| text_property.value.clone()),
            super::MouseObjectSource::OverlayProperty { index, property } => {
                let overlay = buffer.borrow().overlays.get(index)?.clone();
                (overlay.buffer == Some(buffer_id))
                    .then(|| overlay.property(i, &Value::Sym(property)))
            }
        }
    }

    match object {
        super::MouseObject::String { source, position } => {
            match source_value(i, buffer_id, source)? {
                value @ Value::Str(_) => Some(Value::cons(value, Value::Int(position as i128))),
                _ => None,
            }
        }
        super::MouseObject::Image { source } => {
            let value = source_value(i, buffer_id, source)?;
            let Value::Cons(cell) = &value else {
                return None;
            };
            let head = cell.borrow().car.clone();
            matches!(head, Value::Sym(symbol) if i.symbol_name(symbol) == "image").then_some(value)
        }
    }
}

fn dispatch_frame_moved(
    i: &mut Interp,
    frame_id: usize,
    left: i128,
    top: i128,
) -> Result<(), crate::lisp::error::Flow> {
    let Some(frame) = i
        .frames
        .iter()
        .find(|frame| frame.borrow().id == frame_id && !frame.borrow().dead)
        .cloned()
    else {
        return Ok(());
    };
    let left_symbol = i.q("left");
    let top_symbol = i.q("top");
    let mut parameters = frame.borrow().params.clone();
    let old_left = crate::lisp::eval::plist_get(&parameters, left_symbol)
        .int()
        .unwrap_or(0);
    let old_top = crate::lisp::eval::plist_get(&parameters, top_symbol)
        .int()
        .unwrap_or(0);
    parameters = crate::lisp::eval::plist_put_front(
        &parameters,
        &Value::Sym(left_symbol),
        Value::Int(left),
    );
    parameters = crate::lisp::eval::plist_put_front(
        &parameters,
        &Value::Sym(top_symbol),
        Value::Int(top),
    );
    frame.borrow_mut().params = parameters;

    if let Some((cached_frame_id, pixel_x, pixel_y)) = i.gui_mouse_frame_pixel_position
        && cached_frame_id == frame_id
    {
        let pixel_x = pixel_x.saturating_sub(left.saturating_sub(old_left));
        let pixel_y = pixel_y.saturating_sub(top.saturating_sub(old_top));
        let char_width = crate::editor::frame_char_width(i, &frame).max(1) as i128;
        let char_height = crate::editor::frame_char_height(i, &frame).max(1) as i128;
        i.gui_mouse_frame_pixel_position = Some((frame_id, pixel_x, pixel_y));
        i.gui_mouse_frame_position = Some((
            frame_id,
            pixel_x.div_euclid(char_width),
            pixel_y.div_euclid(char_height),
        ));
    }

    let hook = Value::Sym(i.q("move-frame-functions"));
    let runner = Value::Sym(i.q("run-hook-with-args"));
    i.apply(&runner, vec![hook, Value::Frame(frame)])?;
    Ok(())
}

fn dispatch_frame_outer_window_id(i: &mut Interp, frame_id: usize, outer_window_id: u32) {
    let Some(frame) = i
        .frames
        .iter()
        .find(|frame| frame.borrow().id == frame_id && !frame.borrow().dead)
        .cloned()
    else {
        return;
    };
    let parameter = i.q("outer-window-id");
    let mut parameters = frame.borrow().params.clone();
    if crate::lisp::eval::plist_get(&parameters, parameter).int()
        == Some(i128::from(outer_window_id))
    {
        return;
    }
    parameters = crate::lisp::eval::plist_put_front(
        &parameters,
        &Value::Sym(parameter),
        Value::Int(i128::from(outer_window_id)),
    );
    frame.borrow_mut().params = parameters;
}

/// Insert text committed by the operating system without interpreting
/// control characters such as newline and TAB as key bindings.
fn hide_pointer_after_self_insert(i: &mut Interp) {
    let make_pointer_invisible = i
        .q_soft("make-pointer-invisible")
        .is_some_and(|symbol| i.symbol_value(symbol).truthy());
    if !make_pointer_invisible {
        return;
    }
    if let Some(frame) = i.selected_frame.clone()
        && crate::editor::frame_is_graphical(i, &frame)
    {
        frame.borrow_mut().pointer_visible = false;
    }
}

pub(super) fn dispatch_text<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    text: &str,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    if text.is_empty() {
        return Ok(());
    }

    let has_input_method = i
        .q_soft("current-input-method")
        .is_some_and(|symbol| i.bound_p(symbol) && i.symbol_value(symbol).truthy());
    let mut chars = text.chars();
    if let Some(ch) = chars.next()
        && chars.next().is_none()
        && !ch.is_control()
    {
        let key = crate::editor::translate_keyboard_input_code(i, ch as i128);
        if !has_input_method || key != ch as i128 {
            // A single printable GUI text event is still a keyboard event.
            // Send it through normal key lookup so key-translation-map can
            // affect printable characters, then self-insert when unbound.
            return dispatch_key_pretranslated(term, i, key, keys, arg_mode);
        }
    }
    if has_input_method
        && text.chars().all(|character| !character.is_control())
        && let Some(function) = i
            .q_soft("input-method-function")
            .map(|symbol| i.symbol_value(symbol))
        && !function.is_nil()
    {
        return dispatch_text_through_input_method(i, text, &function, keys, arg_mode);
    }

    // The OS text path bypasses `dispatch_key_core_inner', so record its
    // characters explicitly while a keyboard macro is being defined.
    let text_events = text
        .chars()
        .map(|character| Value::Int(character as i128))
        .collect::<Vec<_>>();
    for event in &text_events {
        crate::editor::record_recent_input_event(i, event.clone());
    }
    i.command_key_events = text_events.clone();
    i.command_raw_key_events = text_events;
    i.command_key_start = 0;
    if !i.macro_replaying {
        let defining = i.q("defining-kbd-macro");
        if i.symbol_value(defining).truthy() {
            i.kbd_macro_events
                .extend(text.chars().map(|ch| Value::Int(ch as i128)));
        }
    }

    // A committed-text event breaks an unfinished key sequence and has
    // no numeric-prefix interpretation.
    keys.clear();
    *arg_mode = false;
    let prefix_arg = i.q("prefix-arg");
    let prefix = i.symbol_value(prefix_arg);
    let current_prefix_arg = i.q("current-prefix-arg");
    i.store_internal_value(current_prefix_arg, prefix);
    i.store_internal_value(prefix_arg, Value::Nil);

    let this_command = i.q("this-command");
    let previous = i.symbol_value(this_command);
    let last_command = i.q("last-command");
    i.store_internal_value(last_command, previous);
    let self_insert = i.q("self-insert-command");
    i.store_internal_value(this_command, Value::Sym(self_insert));
    if let Some(ch) = text.chars().last() {
        let last_event = i.q("last-command-event");
        let event = Value::Int(ch as i128);
        i.store_internal_value(last_event, event.clone());
        let last_input = i.q("last-input-event");
        i.store_internal_value(last_input, event);
    }
    let was_capturing = std::mem::replace(&mut i.command_key_capture_active, true);
    let _ = crate::lisp::builtins::evalfn::safe_call_hook(i, "pre-command-hook");

    if i.current_buffer_ref().is_some() {
        match crate::buffer::primitives::chg_insert_pt(i, text, false) {
            Ok(_) => {
                post_command_undo_boundary(i);
                hide_pointer_after_self_insert(i);
            }
            Err(flow) => report_flow(i, flow),
        }
    }
    let _ = crate::lisp::builtins::evalfn::safe_call_hook(i, "post-command-hook");
    i.command_key_capture_active = was_capturing;
    i.command_key_events.clear();
    i.command_raw_key_events.clear();
    i.command_key_start = 0;
    Ok(())
}

fn dispatch_text_through_input_method(
    i: &mut Interp,
    text: &str,
    function: &Value,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> io::Result<()> {
    keys.clear();
    *arg_mode = false;
    let prefix_arg = i.q("prefix-arg");
    let prefix = i.symbol_value(prefix_arg);
    let current_prefix_arg = i.q("current-prefix-arg");
    i.store_internal_value(current_prefix_arg, prefix);
    i.store_internal_value(prefix_arg, Value::Nil);
    i.command_key_events.clear();
    i.command_raw_key_events.clear();
    i.command_key_start = 0;

    for character in text.chars() {
        // Record the GUI input character before the input method expands it
        // into events.  Those events go through
        // `dispatch_key_core_inner` with COMMAND_EVENT set and are not
        // recorded there.
        crate::editor::record_recent_input_event(i, Value::Int(character as i128));
        let result = i.apply(function, vec![Value::Int(character as i128)]);
        let output = match result {
            Ok(output) => output,
            Err(flow) => {
                report_flow(i, flow);
                return Ok(());
            }
        };
        let events = match output.list_to_vec() {
            Ok(events) => events,
            Err(_) => {
                let flow = i.wrong_type_mut("listp", &output);
                report_flow(i, flow);
                return Ok(());
            }
        };
        for event in events {
            let codes = match crate::editor::key_seq(i, &Value::vector(vec![event.clone()])) {
                Ok(codes) => codes,
                Err(flow) => {
                    report_flow(i, flow);
                    return Ok(());
                }
            };
            for code in codes {
                dispatch_key_core_inner(i, code, keys, arg_mode, None, None, Some(&event))?;
            }
        }
    }
    if keys.is_empty() {
        i.command_key_events.clear();
        i.command_raw_key_events.clear();
        i.command_key_start = 0;
    }
    Ok(())
}

/// Replace the UTF-16 range used by the GUI text-input client. The event
/// offsets refer to Unicode text in the current buffer, not to the visible
/// composition string.
fn dispatch_text_range(
    i: &mut Interp,
    range: &std::ops::Range<usize>,
    text: &str,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) {
    if range.is_empty() && text.is_empty() {
        return;
    }

    keys.clear();
    *arg_mode = false;
    let prefix_arg = i.q("prefix-arg");
    let prefix = i.symbol_value(prefix_arg);
    let current_prefix_arg = i.q("current-prefix-arg");
    i.store_internal_value(current_prefix_arg, prefix);
    i.store_internal_value(prefix_arg, Value::Nil);

    let this_command = i.q("this-command");
    let previous = i.symbol_value(this_command);
    let last_command = i.q("last-command");
    i.store_internal_value(last_command, previous);
    let self_insert = i.q("self-insert-command");
    i.store_internal_value(this_command, Value::Sym(self_insert));
    if let Some(ch) = text.chars().last() {
        let last_event = i.q("last-command-event");
        i.store_internal_value(last_event, Value::Int(ch as i128));
    }
    if !i.macro_replaying {
        let defining = i.q("defining-kbd-macro");
        if i.symbol_value(defining).truthy() {
            i.kbd_macro_events
                .extend(text.chars().map(|ch| Value::Int(ch as i128)));
        }
    }
    let _ = crate::lisp::builtins::evalfn::safe_call_hook(i, "pre-command-hook");

    let mut changed = false;
    let mut inserted = false;
    if let Some(buffer) = i.current_buffer_ref() {
        let (start, end) = {
            let bb = buffer.borrow();
            let contents = bb.text.text();
            let start = utf16_to_char_offset(&contents, range.start, false).clamp(bb.begv, bb.zv);
            let end = utf16_to_char_offset(&contents, range.end.max(range.start), true)
                .clamp(start, bb.zv);
            (start, end)
        };
        buffer.borrow_mut().set_point(start);
        if start < end {
            match crate::buffer::primitives::chg_delete(i, start, end) {
                Ok(_) => changed = true,
                Err(flow) => report_flow(i, flow),
            }
        }
        if (start == end || changed) && !text.is_empty() {
            if let Some(buffer) = i.current_buffer_ref() {
                buffer.borrow_mut().set_point(start);
            }
            match crate::buffer::primitives::chg_insert_pt(i, text, false) {
                Ok(_) => {
                    changed = true;
                    inserted = true;
                }
                Err(flow) => report_flow(i, flow),
            }
        }
    }
    if inserted {
        hide_pointer_after_self_insert(i);
    }
    if changed {
        post_command_undo_boundary(i);
    }
    let _ = crate::lisp::builtins::evalfn::safe_call_hook(i, "post-command-hook");
}

fn utf16_to_char_offset(text: &EmacsText, requested: usize, round_up: bool) -> usize {
    let mut units = 0usize;
    for (index, ch) in text.chars().enumerate() {
        let end = units + ch.unicode().unwrap_or('\u{fffd}').len_utf16();
        if requested < end {
            return if round_up && requested > units {
                index + 1
            } else {
                index
            };
        }
        units = end;
    }
    text.chars().count()
}

/// The front-end-independent half of `minibuf_loop' for a canned/
/// scripted input source: dispatch one `MinibufInput::Key' through
/// the minibuffer's real keymaps.  `minibuf_read' owns `keys'/
/// `arg_mode' across calls, then does minibuf_loop's post-dispatch
/// checks (minibuf_exit_fn / minibuf_exited / minibuf_pending_flow).
pub(crate) fn minibuf_dispatch_key(
    i: &mut Interp,
    key: i128,
    keys: &mut Vec<i128>,
    arg_mode: &mut bool,
) -> Result<(), crate::lisp::error::Flow> {
    dispatch_key_core(i, key, keys, arg_mode, None)
        .map_err(|e| i.error(format!("minibuffer input: {e}")))
}

/// GNU `command_loop_1' calls `undo-boundary' after each successfully
/// executed command; this pushes a nil boundary into the current
/// buffer's `buffer-undo-list' unless one is already there.
fn post_command_undo_boundary(i: &mut Interp) {
    if let Some(b) = i.current_buffer_ref() {
        b.borrow_mut().undo_boundary();
    }
}

enum LookupResult {
    Command(Value),
    Prefix,
    None,
}

pub(crate) enum KeyTranslation {
    Sequence(Vec<i128>),
    Prefix(Vec<i128>),
    Command(Value),
}

fn pop_unread_key_event(i: &mut Interp) -> Option<(i128, Value)> {
    let event = crate::editor::pop_unread_input_event(i)?;
    let key = event_key_code(i, &event)?;
    Some((key, event))
}

fn translation_map_binding(
    i: &mut Interp,
    map_name: &str,
    keys: &[i128],
    allow_commands: bool,
    prompt: &Value,
) -> Result<Option<KeyTranslation>, crate::lisp::Flow> {
    let Some(symbol) = i.q_soft(map_name).filter(|symbol| i.bound_p(*symbol)) else {
        return Ok(None);
    };
    let map = i.symbol_value(symbol);
    if !crate::editor::is_keymap(i, &map) {
        return Ok(None);
    }

    let mut translated = Vec::with_capacity(keys.len());
    let mut cursor = 0;
    let mut changed = false;
    while cursor < keys.len() {
        let mut replacement = None;
        for end in (cursor + 1..=keys.len()).rev() {
            let Some(binding) = crate::editor::lookup_keymap_sequence(i, &map, &keys[cursor..end])?
            else {
                continue;
            };
            if crate::editor::is_keymap(i, &binding) {
                if end == keys.len() {
                    translated.extend_from_slice(&keys[cursor..]);
                    return Ok(Some(KeyTranslation::Prefix(translated)));
                }
                continue;
            }
            if allow_commands {
                let commandp = Value::Sym(i.q("commandp"));
                if i.apply(&commandp, vec![binding.clone()])
                    .is_ok_and(|command| command.truthy())
                {
                    return Ok(Some(KeyTranslation::Command(binding)));
                }
            }
            if crate::lisp::builtins::data::functionp_checked(i, &binding)? {
                let events = keys[cursor..end].iter().copied()
                    .map(|code| key_event_lisp_value(i, code)).collect();
                let symbol = i.q("current-key-remap-sequence");
                let depth = i.specbind_depth();
                i.specbind(symbol, Value::vector(events))?;
                let translated = i.apply(&binding, vec![prompt.clone()]);
                let result = i.unbind_to(depth).and(translated)?;
                match result {
                    Value::Nil => continue,
                    Value::Vec(_) | Value::Str(_) => {
                        replacement = Some((crate::editor::key_seq(i, &result)?, end));
                        break;
                    }
                    _ => return Err(i.signal_data(
                        crate::lisp::sym::ERROR,
                        vec![Value::string("Function returns invalid key sequence"), binding],
                    )),
                }
            }
            if matches!(
                &binding,
                Value::Str(_) | Value::Vec(_) | Value::Int(_) | Value::Cons(_)
            ) {
                replacement = Some((crate::editor::key_seq(i, &binding)?, end));
                break;
            }
        }
        if let Some((sequence, end)) = replacement {
            translated.extend(sequence);
            cursor = end;
            changed = true;
        } else {
            translated.push(keys[cursor]);
            cursor += 1;
        }
    }
    Ok(changed.then_some(KeyTranslation::Sequence(translated)))
}

pub(crate) fn translate_command_sequence(
    i: &mut Interp,
    keys: &[i128],
    prompt: &Value,
) -> Result<KeyTranslation, Flow> {
    let mut translated = keys.to_vec();
    match translation_map_binding(i, "input-decode-map", &translated, false, prompt)? {
        Some(prefix @ KeyTranslation::Prefix(_)) => return Ok(prefix),
        Some(KeyTranslation::Sequence(sequence)) => {
            translated = sequence;
        }
        Some(command @ KeyTranslation::Command(_)) => return Ok(command),
        None => {}
    }

    let active = lookup_command_raw(
        i,
        &Value::vector(translated.iter().copied().map(Value::Int).collect()),
    );
    let function_translation_allowed = match active {
        LookupResult::None => true,
        LookupResult::Prefix => false,
        LookupResult::Command(Value::Sym(symbol)) => i.symbol_name(symbol) == "undefined",
        LookupResult::Command(_) => false,
    };
    if function_translation_allowed {
        match translation_map_binding(i, "local-function-key-map", &translated, true, prompt)? {
            Some(prefix @ KeyTranslation::Prefix(_)) => return Ok(prefix),
            Some(KeyTranslation::Sequence(sequence)) => translated = sequence,
            Some(command @ KeyTranslation::Command(_)) => return Ok(command),
            None => {}
        }
    }

    Ok(translation_map_binding(i, "key-translation-map", &translated, false, prompt)?
        .unwrap_or(KeyTranslation::Sequence(translated)))
}

fn lookup_command_with_sequence(i: &mut Interp, seq: &Value) -> Result<(LookupResult, Vec<i128>), Flow> {
    let keys = match seq {
        Value::Vec(_) | Value::Str(_) => crate::editor::key_seq(i, seq).unwrap_or_default(),
        _ => return Ok((LookupResult::None, Vec::new())),
    };
    Ok(match translate_command_sequence(i, &keys, &Value::Nil)? {
        KeyTranslation::Prefix(sequence) => (LookupResult::Prefix, sequence),
        KeyTranslation::Command(command) => (LookupResult::Command(command), keys),
        KeyTranslation::Sequence(translated) => (
            lookup_command_raw(
                i,
                &Value::vector(translated.iter().copied().map(Value::Int).collect()),
            ),
            translated,
        ),
    })
}

fn lookup_command(i: &mut Interp, seq: &Value) -> LookupResult {
    match lookup_command_with_sequence(i, seq) {
        Ok((binding, _)) => binding,
        Err(flow) => {
            report_flow(i, flow);
            LookupResult::None
        }
    }
}

fn lookup_command_raw(i: &mut Interp, seq: &Value) -> LookupResult {
    let keys = match seq {
        Value::Vec(v) => v.borrow().clone(),
        _ => return LookupResult::None,
    };
    if keys.is_empty() {
        return LookupResult::None;
    }
    // Convert key vector to string for keymap lookup if all plain chars.
    // Our define-key accepts vectors directly.
    let binding = match crate::editor::lookup_command_in_maps(i, &keys) {
        Ok(b) => b,
        // A `:filter' (or other keyelt evaluation) error counts as no
        // binding — GNU treats an unfound command the same.
        Err(_) => None,
    };
    match binding {
        Some(v) => {
            // is it a keymap (prefix)?
            if let Value::Cons(c) = &v {
                if i.sym_is(&c.borrow().car, i.q_soft("keymap").unwrap_or(u32::MAX)) {
                    return LookupResult::Prefix;
                }
            }
            if v.truthy() {
                LookupResult::Command(v)
            } else {
                LookupResult::None
            }
        }
        None => {
            // If no binding and the last key extends a prefix → undefined.
            LookupResult::None
        }
    }
}

/// Blocking `sleep-for` replacement at the loop level: repaint during the wait.
pub fn nonblocking_sleep(i: &mut Interp, dur: Duration) -> io::Result<()> {
    let _ = i;
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// Nested input loop for minibuffer reads. Runs while the outer
/// command loop is suspended inside `command_execute`.
fn minibuf_loop<T: KeyIo>(
    term: &std::rc::Rc<std::cell::RefCell<T>>,
    i: &mut Interp,
    prompt: &EmacsStr,
    single: bool,
) -> Result<crate::lisp::eval::MinibufInput, crate::lisp::error::Flow> {
    use crate::lisp::eval::MinibufInput;
    // GNU's `read_minibuf' runs the ordinary command loop inside the
    // `exit' catch: keys dispatch through the minibuffer's keymaps,
    // `self-insert-command'/`delete-backward-char' edit the real
    // buffer (the prompt's `read-only'/`field' props protect it),
    // `pre-command-hook'/`post-command-hook' run per command (what
    // icomplete & friends hang on), and `exit-minibuffer' throws
    // `exit' to end the read.
    let mut keys: Vec<i128> = Vec::new();
    let mut arg_mode = false;
    let mut render_needed = true;
    loop {
        let thread_activity = crate::lisp::eval::threads::yield_now(i)?;
        let event_activity = crate::lisp::builtins::evalfn::thread_wait_events(i)?;
        let window_activity = run_frontend_changes(term, i)?;
        let render_on_idle = term.borrow().render_on_idle();
        let render_requested = term.borrow_mut().take_render_request();
        render_needed |= thread_activity
            || event_activity
            || window_activity
            || render_on_idle
            || render_requested;
        if render_needed {
            let shown = if single {
                prompt.to_string()
            } else {
                minibuf_echo_text(i, prompt)
            };
            if single {
                let _ = term.borrow_mut().draw_echo(&shown.to_unicode_lossy());
            } else {
                if let Err(flow) = term.borrow_mut().run_pre_redisplay_functions(i) {
                    report_flow(i, flow);
                }
                if let Err(flow) = run_frontend_changes(term, i) {
                    report_flow(i, flow);
                }
                if let Err(flow) = super::prepare_native_menus(i) {
                    report_flow(i, flow);
                }
                let _ = term
                    .borrow_mut()
                    .draw_echo_with_state(i, &shown.to_unicode_lossy());
            }
            render_needed = false;
        }
        if !single && let Some((key, event)) = pop_unread_key_event(i) {
            if let Err(e) = dispatch_unread_event(term, i, key, &event, &mut keys, &mut arg_mode) {
                return Err(i.error(format!("minibuffer input: {e}")));
            }
            if let Some(f) = i.minibuf_exit_fn.take() {
                return Ok(MinibufInput::Call(f));
            }
            if i.minibuf_exited {
                return Ok(MinibufInput::Text(i.minibuf_contents()));
            }
            if let Some(f) = i.minibuf_pending_flow.take() {
                return Err(f);
            }
            render_needed = true;
            continue;
        }
        // Propagate io errors — swallowing them as None spins an
        // infinite poll loop on a dead input source.
        let polled = if i.macro_replaying && !i.macro_replay.is_empty() {
            Ok(i.macro_replay.pop_front().map(InputEvent::Key))
        } else if let Some(input) = i.pending_frontend_input.pop_front() {
            Ok(Some(input))
        } else {
            term.borrow_mut().poll_input(Duration::from_millis(50))
        };
        apply_frame_selection(term, i);
        sync_mouse_absolute_pixel_position(term, i);
        if let Some((frame_id, left, top)) = term.borrow_mut().take_frame_moved() {
            dispatch_frame_moved(i, frame_id, left, top)?;
        }
        sync_nested_frame_geometry(term, i)?;
        let input = match polled {
            Ok(Some(input)) => input,
            Ok(None) => continue,
            Err(e) => return Err(i.error(format!("minibuffer input: {e}"))),
        };
        match input {
            InputEvent::Key(code) if single => return Ok(MinibufInput::Key(code)),
            InputEvent::Text(text) | InputEvent::ReplaceText { text, .. } if single => {
                let mut chars = text.chars();
                let Some(first) = chars.next() else {
                    continue;
                };
                for character in chars.rev() {
                    term.borrow_mut().unread(character as i128);
                }
                return Ok(MinibufInput::Key(first as i128));
            }
            InputEvent::MouseMoved {
                frame_id,
                text_window_id,
                frame_position,
                frame_pixel_position,
                position,
                modifiers,
            } => {
                reveal_pointer_after_mouse_move(i, frame_id);
                let frame_id =
                    remember_gui_mouse_position(i, frame_id, frame_position, frame_pixel_position);
                if single {
                    if let Err(error) = dispatch_gui_window_autoselect(
                        i,
                        frame_id,
                        text_window_id,
                        frame_position,
                        frame_pixel_position,
                        &mut keys,
                        &mut arg_mode,
                    ) {
                        return Err(i.error(format!("minibuffer input: {error}")));
                    }
                    if mouse_movement_tracking_enabled(i) {
                        return Ok(MinibufInput::Event(gui_mouse_movement_event(
                            i, position, modifiers,
                        )));
                    }
                } else {
                    if mouse_movement_tracking_enabled(i)
                        && let Err(error) = dispatch_gui_mouse_movement(
                            i,
                            position,
                            modifiers,
                            &mut keys,
                            &mut arg_mode,
                        )
                    {
                        return Err(i.error(format!("minibuffer input: {error}")));
                    }
                    if let Err(error) = dispatch_gui_window_autoselect(
                        i,
                        frame_id,
                        text_window_id,
                        frame_position,
                        frame_pixel_position,
                        &mut keys,
                        &mut arg_mode,
                    ) {
                        return Err(i.error(format!("minibuffer input: {error}")));
                    }
                }
            }
            InputEvent::MouseMovement {
                position,
                modifiers,
            } if single && !mouse_movement_tracking_enabled(i) => {
                return Ok(MinibufInput::Event(mouse_movement_event(
                    i, position, modifiers,
                )));
            }
            InputEvent::Mouse(mouse) if single => {
                if let Some((_, event)) = mouse_event(i, mouse) {
                    return Ok(MinibufInput::Event(event));
                }
            }
            InputEvent::Key(code) => {
                if let Err(e) = dispatch_key(term, i, code, &mut keys, &mut arg_mode) {
                    return Err(i.error(format!("minibuffer input: {e}")));
                }
            }
            InputEvent::Text(text) => {
                if let Err(e) = dispatch_text(term, i, &text, &mut keys, &mut arg_mode) {
                    return Err(i.error(format!("minibuffer input: {e}")));
                }
            }
            InputEvent::TerminalPaste { frame_id, bytes } => {
                if frame_id.is_some_and(|frame_id| !select_input_frame(i, frame_id)) {
                    continue;
                }
                let event = terminal_paste_event(i, bytes)?;
                if single {
                    return Ok(MinibufInput::Event(event));
                }
                let key = crate::editor::event_code_for("xterm-paste");
                dispatch_unread_event(term, i, key, &event, &mut keys, &mut arg_mode)
                    .map_err(|error| i.error(format!("minibuffer input: {error}")))?;
            }
            InputEvent::PopupMenuSelection { .. }
            | InputEvent::PopupMenuScroll { .. }
            | InputEvent::PopupMenuHover { .. }
            | InputEvent::PopupMenuScrollAt { .. } => {}
            InputEvent::Command(command) => {
                dispatch_frontend_command(i, &command, &mut keys, &mut arg_mode)
            }
            InputEvent::NativeMenuCommand(command) => {
                dispatch_native_menu_command(i, &command, &mut keys, &mut arg_mode)
            }
            InputEvent::NativeToolBarCommand { command, modifiers } => {
                if single {
                    if let Some(prefix) = queue_tool_bar_event(i, &command, modifiers, false) {
                        return Ok(MinibufInput::Event(prefix));
                    }
                } else {
                    dispatch_tool_bar_command(term, i, &command, modifiers, &mut keys, &mut arg_mode)
                        .map_err(|error| i.error(format!("minibuffer input: {error}")))?;
                }
            }
            InputEvent::CommandArgs { command, args } => {
                dispatch_frontend_command_with_args(i, &command, &args, &mut keys, &mut arg_mode)
            }
            InputEvent::Drop {
                position,
                urls,
                action,
            } => {
                if let Err(flow) =
                    dispatch_drop(i, position, &urls, &action, &mut keys, &mut arg_mode)
                {
                    return Err(flow);
                }
            }
            InputEvent::OpenFiles(files) => {
                dispatch_ns_open_files(i, files, &mut keys, &mut arg_mode);
            }
            InputEvent::NativeService { name, argument } => {
                dispatch_ns_service(i, &name, &argument, &mut keys, &mut arg_mode);
            }
            InputEvent::SystemSleep { sleeping } => {
                dispatch_system_sleep_event(i, sleeping)?;
            }
            InputEvent::Xwidget(notice) => {
                crate::lisp::builtins::xwidget::dispatch(i, notice)?;
            }
            InputEvent::ColorDrop {
                position,
                color,
                background,
            } => {
                if let Err(flow) = dispatch_color_drop_command(
                    i,
                    position,
                    &color,
                    background,
                    &mut keys,
                    &mut arg_mode,
                ) {
                    return Err(flow);
                }
            }
            InputEvent::ReplaceText { range, text } => {
                dispatch_text_range(i, &range, &text, &mut keys, &mut arg_mode)
            }
            InputEvent::MouseDown(mouse) => {
                if let Err(error) = dispatch_mouse_down(i, mouse, &mut keys, &mut arg_mode) {
                    return Err(i.error(format!("minibuffer input: {error}")));
                }
            }
            InputEvent::MouseMovement { .. } => {}
            InputEvent::Mouse(mouse) if !single => {
                if let Err(e) = dispatch_mouse(term, i, mouse, &mut keys, &mut arg_mode) {
                    return Err(i.error(format!("minibuffer input: {e}")));
                }
            }
            InputEvent::Mouse(_) => {}
            InputEvent::MouseWheel {
                direction,
                modifiers,
                position,
                line_count,
                pixel_delta,
            } if single => {
                let (_, event) =
                    mouse_wheel_event(i, direction, modifiers, position, line_count, pixel_delta);
                return Ok(MinibufInput::Event(event));
            }
            InputEvent::MouseWheel {
                direction,
                modifiers,
                position,
                line_count,
                pixel_delta,
            } if !single => {
                if let Err(e) = dispatch_mouse_wheel(
                    term,
                    i,
                    direction,
                    modifiers,
                    position,
                    line_count,
                    pixel_delta,
                    &mut keys,
                    &mut arg_mode,
                ) {
                    return Err(i.error(format!("minibuffer input: {e}")));
                }
            }
            InputEvent::MouseWheel { .. } => {}
            InputEvent::TouchEnd {
                modifiers,
                position,
            } if single => {
                let (_, event) = touch_end_event(i, modifiers, position);
                return Ok(MinibufInput::Event(event));
            }
            InputEvent::TouchEnd {
                modifiers,
                position,
            } => {
                if let Err(e) =
                    dispatch_touch_end(term, i, modifiers, position, &mut keys, &mut arg_mode)
                {
                    return Err(i.error(format!("minibuffer input: {e}")));
                }
            }
            InputEvent::ScrollBar {
                window_id,
                orientation,
                offset,
                max_offset,
                text_width,
                mouse,
            } => {
                if let Err(error) = dispatch_scroll_bar_input(
                    term,
                    i,
                    window_id,
                    orientation,
                    offset,
                    max_offset,
                    text_width,
                    mouse,
                    &mut keys,
                    &mut arg_mode,
                ) {
                    return Err(i.error(format!("minibuffer input: {error}")));
                }
            }
            InputEvent::FrameMoved {
                frame_id,
                left,
                top,
            } => dispatch_frame_moved(i, frame_id, left, top)?,
            InputEvent::FrameOuterWindowId {
                frame_id,
                outer_window_id,
            } => dispatch_frame_outer_window_id(i, frame_id, outer_window_id),
            InputEvent::FrameFontMetrics { frame_id, metrics } => {
                super::update_frame_font_metrics(i, frame_id, metrics);
            }
        }
        render_needed = true;
        if let Some(f) = i.minibuf_exit_fn.take() {
            return Ok(MinibufInput::Call(f));
        }
        if i.minibuf_exited {
            return Ok(MinibufInput::Text(i.minibuf_contents()));
        }
        if let Some(f) = i.minibuf_pending_flow.take() {
            return Err(f);
        }
    }
}

#[cfg(test)]
mod wrapped_vertical_scrollbar_tests {
    use super::dispatch_scroll_bar;
    use crate::frontend::{GridScrollBarOrientation, render_grid};
    use crate::lisp::Interp;

    #[test]
    fn vertical_scrollbar_counts_and_dispatches_wrapped_rows() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(progn \
                         (set-frame-parameter nil 'window-system 'gpui) \
                         (set-frame-parameter nil 'vertical-scroll-bars 'right) \
                         (set-frame-parameter nil 'menu-bar-lines 0) \
                         (set-frame-parameter nil 'tool-bar-lines 0) \
                         (set-frame-parameter nil 'tab-bar-lines 0) \
                         (set-frame-size nil 80 12) \
                         (setq-local truncate-lines nil) \
                         (erase-buffer) \
                         (insert (make-string 5000 ?x)) \
                         (goto-char (point-min)))",
                    )
                    .unwrap();
                let window = interp
                    .selected_frame
                    .as_ref()
                    .unwrap()
                    .borrow()
                    .selected
                    .clone();
                let window_id = window.borrow().id;
                let grid = render_grid(&interp, 80, 12);
                let (offset, max_offset, text_width) = grid
                    .scroll_bars
                    .iter()
                    .find(|bar| bar.orientation == GridScrollBarOrientation::Vertical)
                    .map(|bar| (bar.max_offset, bar.max_offset, bar.text_width))
                    .expect("vertical scrollbar");
                assert!(max_offset > 0, "wrapped rows should extend the scroll range");

                dispatch_scroll_bar(
                    &mut interp,
                    window_id,
                    GridScrollBarOrientation::Vertical,
                    offset,
                    max_offset,
                    text_width,
                );
                let start = window.borrow().start;
                assert!(start > 0, "dragging to later wrapped rows should move start");
                assert!(start < 5000, "start should remain inside the long logical line");
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

/// The minibuffer's display text for the echo area: buffer text plus
/// overlay `before-string'/`after-string' contributions, like GNU's
/// redisplay (icomplete shows its prospects through an `after-string'
/// on `icomplete-overlay').
fn signal_text(i: &Interp, symbol: &Value, data: &Value) -> EmacsText {
    let mut text = match symbol {
        Value::Sym(id) => i.symbol_name_text(*id),
        _ => EmacsText::from("error"),
    };
    text.push_str(": ");
    let parts: Vec<_> = data
        .list_to_vec()
        .unwrap_or_default()
        .iter()
        .map(|value| i.princ_to_string(value))
        .collect();
    text.append(&EmacsText::join(&parts, " "));
    text
}

fn minibuf_echo_text(i: &mut Interp, prompt: &EmacsStr) -> EmacsText {
    let Some(b) = i.buffers.get(i.current_buffer) else {
        return prompt.to_string();
    };
    let bb = b.borrow();
    let text = bb.text.text();
    // Collect (pos, string) splices; after-string goes at the
    // overlay's end, before-string at its start.
    let before_sym = i.q("before-string");
    let after_sym = i.q("after-string");
    let mut overlay_strings: Vec<(&crate::buffer::Overlay, Value, Value)> = Vec::new();
    for ov in &bb.overlays {
        if ov.buffer.is_none() || !ov.matches_window(i, &Value::Nil) {
            continue;
        }
        let bs = crate::lisp::eval::plist_get(&ov.plist, before_sym);
        let as_ = crate::lisp::eval::plist_get(&ov.plist, after_sym);
        if matches!(bs, Value::Str(_)) || matches!(as_, Value::Str(_)) {
            overlay_strings.push((ov, bs, as_));
        }
    }

    let mut overlay_order: Vec<_> = overlay_strings
        .iter()
        .enumerate()
        .map(|(index, (overlay, _, _))| (*overlay, index))
        .collect();
    crate::buffer::sort_overlays_by_priority(i, &mut overlay_order);

    let mut splices: Vec<(usize, usize, EmacsText)> = Vec::new();
    for (_, index) in overlay_order {
        let (ov, bs, as_) = &overlay_strings[index];
        for (value, at_start) in [(bs, true), (as_, false)] {
            if let Value::Str(string) = value {
                let pos = if at_start { ov.start } else { ov.end };
                splices.push((pos, usize::from(!at_start), string.borrow().clone()));
            }
        }
    }
    splice_echo_text(text, splices)
}

fn splice_echo_text(text: EmacsText, mut splices: Vec<(usize, usize, EmacsText)>) -> EmacsText {
    if splices.is_empty() {
        return text;
    }
    // Splice right-to-left so positions stay valid; later-positioned
    // strings at the same spot come after earlier ones.
    splices.sort_by_key(|&(pos, is_after, ref _s)| (pos, is_after));
    let mut chars: Vec<EmacsChar> = text.chars().collect();
    for (pos, _, s) in splices.into_iter().rev() {
        let p = pos.min(chars.len());
        let tail: Vec<EmacsChar> = chars.split_off(p);
        chars.extend(s.chars());
        chars.extend(tail);
    }
    chars.into_iter().collect()
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
mod wide_echo_text_tests {
    use super::*;
    #[test]
    fn overlay_splices_use_character_offsets_and_preserve_order() {
        let text = EmacsText::from_codes([0xf0080, 0x110000]).unwrap();
        let before = EmacsText::from_codes([0xd800]).unwrap();
        let after = EmacsText::from_codes([0x3fff80]).unwrap();
        let rendered = splice_echo_text(text, vec![(1, 1, after), (1, 0, before)]);
        assert_eq!(
            rendered.codes().collect::<Vec<_>>(),
            [0xf0080, 0xd800, 0x3fff80, 0x110000]
        );
    }
    #[test]
    fn presentation_conversion_does_not_change_logical_echo_text() {
        let text = EmacsText::from_codes([0xf0100, 0x110000]).unwrap();
        let logical = splice_echo_text(text.clone(), Vec::new());
        assert_eq!(logical.to_unicode_lossy(), "\u{f0100}\u{fffd}");
        assert_eq!(logical, text);
    }
}

#[cfg(test)]
mod image_map_mouse_tests {
    use super::*;

    struct NoopKeyIo;

    impl KeyIo for NoopKeyIo {
        fn poll_key(&mut self, _dur: Duration) -> io::Result<Option<i128>> {
            Ok(None)
        }

        fn unread(&mut self, _key: i128) {}

        fn render(&mut self, _interp: &Interp) -> io::Result<()> {
            Ok(())
        }

        fn draw_echo(&mut self, _text: &str) -> io::Result<()> {
            Ok(())
        }

        fn size(&self) -> (usize, usize) {
            (80, 25)
        }
    }

    fn interp_with_mouse_object_buffer() -> (Interp, usize, usize) {
        let mut interp = Interp::new();
        let buffer_id = interp.create_buffer("*mouse-object-test*");
        let minibuffer_id = interp.create_buffer(" *Minibuf-0*");
        let frame = crate::editor::Frame::new_tty(buffer_id, minibuffer_id, 80, 25);
        let window_id = frame.borrow().selected.borrow().id;
        interp.selected_frame = Some(frame.clone());
        interp.frames.push(frame);
        interp.set_current_buffer(buffer_id);
        (interp, buffer_id, window_id)
    }

    fn mouse_position_with_object(
        buffer_id: usize,
        window_id: usize,
        object: super::super::MouseObject,
    ) -> MousePosition {
        MousePosition {
            buffer_id,
            buffer_position: 0,
            utf16_offset: 0,
            x: 0,
            y: 0,
            row: 0,
            column: 0,
            window_id: Some(window_id),
            area: None,
            object: Some(object),
            mode_line_buffer_name: false,
            timestamp: 0,
        }
    }

    #[test]
    fn position_value_retains_display_string_and_character_index() {
        let (mut interp, buffer_id, window_id) = interp_with_mouse_object_buffer();
        interp
            .eval_str("(insert \"X\") (put-text-property 1 2 'display \"AB\")")
            .unwrap();
        let display = interp.q("display");
        let expected = interp.eval_str("(get-text-property 1 'display)").unwrap();
        let position = mouse_position_with_object(
            buffer_id,
            window_id,
            super::super::MouseObject::String {
                source: super::super::MouseObjectSource::TextProperty {
                    position: 0,
                    property: display,
                },
                position: 1,
            },
        );

        let position = mouse_position_value(&mut interp, position).unwrap();
        let fields = position.list_to_vec().unwrap();
        let Value::Cons(object) = &fields[4] else {
            panic!("string object pair")
        };
        let object = object.borrow();
        assert!(crate::lisp::builtins::eq_values(&object.car, &expected));
        assert!(matches!(object.cdr, Value::Int(1)));
    }

    #[test]
    fn position_value_places_image_descriptor_in_image_slot() {
        let (mut interp, buffer_id, window_id) = interp_with_mouse_object_buffer();
        interp
            .eval_str(
                "(insert \"X\")\
                 (put-text-property 1 2 'display\
                   (create-image\
                     \"<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'/>\"\
                     'svg t))",
            )
            .unwrap();
        let display = interp.q("display");
        let expected = interp.eval_str("(get-text-property 1 'display)").unwrap();
        let position = mouse_position_with_object(
            buffer_id,
            window_id,
            super::super::MouseObject::Image {
                source: super::super::MouseObjectSource::TextProperty {
                    position: 0,
                    property: display,
                },
            },
        );

        let position = mouse_position_value(&mut interp, position).unwrap();
        let fields = position.list_to_vec().unwrap();
        assert!(crate::lisp::builtins::eq_values(&fields[7], &expected));
    }

    #[test]
    fn position_value_includes_actual_display_column_and_row() {
        let (mut interp, buffer_id, window_id) = interp_with_mouse_object_buffer();
        let position = MousePosition {
            buffer_id,
            buffer_position: 0,
            utf16_offset: 0,
            x: 0,
            y: 0,
            row: 3,
            column: 7,
            window_id: Some(window_id),
            area: None,
            object: None,
            mode_line_buffer_name: false,
            timestamp: 0,
        };

        let position = mouse_position_value(&mut interp, position).unwrap();
        let fields = position.list_to_vec().unwrap();
        let Value::Cons(actual_col_row) = &fields[6] else {
            panic!("actual column and row pair")
        };
        let actual_col_row = actual_col_row.borrow();
        assert!(matches!(actual_col_row.car, Value::Int(7)));
        assert!(matches!(actual_col_row.cdr, Value::Int(3)));
    }

    #[test]
    fn position_value_preserves_mouse_event_timestamp() {
        let (mut interp, buffer_id, window_id) = interp_with_mouse_object_buffer();
        let position = MousePosition {
            buffer_id,
            buffer_position: 0,
            utf16_offset: 0,
            x: 0,
            y: 0,
            row: 3,
            column: 7,
            window_id: Some(window_id),
            area: None,
            object: None,
            timestamp: 12_345,
            mode_line_buffer_name: false,
        };

        let position = mouse_position_value(&mut interp, position).unwrap();
        let fields = position.list_to_vec().unwrap();
        assert!(matches!(fields[3], Value::Int(12_345)));
    }

    #[test]
    fn image_map_click_dispatches_the_hotspot_prefix_and_position() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(image_map_click_dispatches_the_hotspot_prefix_and_position_inner)
            .expect("spawn image map dispatch test thread")
            .join()
            .expect("image map dispatch test thread");
    }

    fn image_map_click_dispatches_the_hotspot_prefix_and_position_inner() {
        let mut interp = Interp::new();
        let buffer_id = interp.create_buffer("image-map-test");
        let minibuffer_id = interp.create_buffer(" *Minibuf-0*");
        let frame = crate::editor::Frame::new_tty(buffer_id, minibuffer_id, 80, 25);
        let window_id = frame.borrow().selected.borrow().id;
        interp.selected_frame = Some(frame.clone());
        interp.frames.push(frame);
        interp.set_current_buffer(buffer_id);
        interp
            .eval_str(
                "(defvar qa-image-map-area nil)\
                 (defun qa-image-map-command ()\
                   (interactive)\
                   (setq qa-image-map-area (posn-area (event-start last-input-event))))\
                 (global-set-key [area1 mouse-1] #'qa-image-map-command)",
            )
            .unwrap();

        let area1 = interp.intern("area1");
        let position = MousePosition {
            buffer_id,
            buffer_position: 0,
            utf16_offset: 0,
            x: 10,
            y: 10,
            row: 0,
            column: 0,
            window_id: Some(window_id),
            area: Some(super::super::MouseArea::ImageMap(area1)),
            mode_line_buffer_name: false,
            object: None,
            timestamp: 0,
        };
        let mouse = MouseInput {
            dragged: false,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: 0,
            start: position,
            end: position,
        };
        let term = std::rc::Rc::new(std::cell::RefCell::new(NoopKeyIo));
        dispatch_mouse(&term, &mut interp, mouse, &mut Vec::new(), &mut false).unwrap();

        let area_variable = interp.intern("qa-image-map-area");
        assert!(matches!(interp.symbol_value(area_variable), Value::Sym(id) if id == area1));
    }

    #[test]
    fn margin_click_dispatches_area_and_buffer_position() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(margin_click_dispatches_area_and_buffer_position_inner)
            .expect("spawn margin click test thread")
            .join()
            .expect("margin click test thread");
    }

    fn margin_click_dispatches_area_and_buffer_position_inner() {
        let mut interp = Interp::new();
        let buffer_id = interp.create_buffer("margin-click-test");
        let minibuffer_id = interp.create_buffer(" *Minibuf-0*");
        let frame = crate::editor::Frame::new_tty(buffer_id, minibuffer_id, 80, 25);
        let window_id = frame.borrow().selected.borrow().id;
        interp.selected_frame = Some(frame.clone());
        interp.frames.push(frame);
        interp.set_current_buffer(buffer_id);
        interp
            .eval_str(
                "(defvar qa-margin-position nil)\
                 (defun qa-margin-command () (interactive)\
                   (let ((position (event-start last-input-event)))\
                     (setq qa-margin-position\
                           (list (posn-area position) (posn-point position)))))\
                 (global-set-key [left-margin mouse-1] #'qa-margin-command)\
                 (global-set-key [right-margin mouse-1] #'qa-margin-command)",
            )
            .unwrap();

        let term = std::rc::Rc::new(std::cell::RefCell::new(NoopKeyIo));
        for (area, expected_area) in [
            (super::super::MouseArea::LeftMargin, "left-margin"),
            (super::super::MouseArea::RightMargin, "right-margin"),
        ] {
            let position = MousePosition {
                buffer_id,
                buffer_position: 5,
                utf16_offset: 5,
                x: 0,
                y: 0,
                row: 0,
                column: 0,
                window_id: Some(window_id),
                area: Some(area),
                object: None,
                mode_line_buffer_name: false,
                timestamp: 0,
            };
            let mouse = MouseInput {
                dragged: false,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: 0,
                start: position,
                end: position,
            };
            dispatch_mouse(&term, &mut interp, mouse, &mut Vec::new(), &mut false).unwrap();

            let values = interp
                .eval_str("qa-margin-position")
                .unwrap()
                .list_to_vec()
                .unwrap();
            assert!(matches!(values[0], Value::Sym(id) if interp.symbol_name(id) == expected_area));
            assert!(matches!(values[1], Value::Int(6)));
        }
    }
}
