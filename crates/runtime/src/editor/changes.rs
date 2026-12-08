//! Redisplay change notifications and the old-buffer snapshots they publish.

use super::*;

pub(crate) fn frame_windows(frame: &FrameRef) -> Vec<WindowRef> {
    let frame = frame.borrow();
    frame
        .windows
        .iter()
        .chain(frame.separate_minibuffer())
        .filter(|w| !w.borrow().dead)
        .cloned()
        .collect()
}

fn frame_pixel_size(i: &Interp, frame: &FrameRef) -> (usize, usize) {
    let frame = frame.borrow();
    let pixel = |name: &str| {
        i.q_soft(name)
            .map(|key| crate::lisp::eval::plist_get(&frame.params, key))
            .and_then(|value| value.int())
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(0)
    };
    (pixel("pixel-width"), pixel("pixel-height"))
}

fn window_size(i: &Interp, window: &WindowRef) -> [usize; 5] {
    let body = win_body_width(i, window);
    let window = window.borrow();
    [
        window.width,
        window.height,
        body,
        window.margins.0,
        window.margins.1,
    ]
}

fn call_list(i: &mut Interp, mut list: Value, args: &[Value], muted: bool) -> Result<(), Flow> {
    let mut seen = std::collections::HashSet::new();
    while let Value::Cons(cell) = list {
        if !seen.insert(Rc::as_ptr(&cell) as usize) {
            break;
        }
        let function = cell.borrow().car.clone();
        if !matches!(function, Value::Sym(sym::T)) {
            match i.apply(&function, args.to_vec()) {
                Ok(_) => (),
                Err(Flow::Signal(signal)) if muted => {
                    let error = signal.condition;
                    let call = Value::cons(function, Value::list(args.to_vec()));
                    let message = format!(
                        "Error muted by safe_call: {} signaled {}",
                        i.prin1_to_string(&call),
                        i.prin1_to_string(&error)
                    );
                    i.message_log(&message);
                }
                Err(flow) if muted && flow.is_quit() => (),
                Err(flow) => return Err(flow),
            }
        }
        list = cell.borrow().cdr.clone();
    }
    Ok(())
}

fn local(i: &mut Interp, hook: &str, buffer: usize, window: &WindowRef) -> Result<(), Flow> {
    if !i.buffer_live(buffer) {
        return Ok(());
    }
    let symbol = i.q(hook);
    let functions = i
        .buffers
        .get(buffer)
        .and_then(|b| b.borrow().locals.get(&symbol).cloned());
    if let Some(functions) = functions {
        let previous = i.current_buffer;
        i.set_current_buffer(buffer);
        let result = call_list(i, functions, &[Value::Window(window.clone())], true);
        if i.buffer_live(previous) {
            i.set_current_buffer(previous);
        }
        result?;
    }
    Ok(())
}

fn global(i: &mut Interp, hook: &str, frame: &FrameRef) -> Result<(), Flow> {
    let symbol = i.q(hook);
    let functions = i.obarray.symbol(symbol).value.clone();
    call_list(i, functions, &[Value::Frame(frame.clone())], true)
}

pub(super) fn configuration_hook(i: &mut Interp, frame: &FrameRef) -> Result<(), Flow> {
    let symbol = i.q("window-configuration-change-hook");
    let default = i.obarray.symbol(symbol).value.clone();
    let original_frame = i.selected_frame.clone();
    let original_buffer = i.current_buffer;
    let original_window = sel_window(i);
    let restore_buffer = original_window
        .as_ref()
        .is_some_and(|w| w.borrow().buffer != original_buffer);
    if let Some(window) = &original_window {
        i.set_current_buffer(window.borrow().buffer);
    }
    let switched_frame = original_frame
        .as_ref()
        .is_none_or(|old| !Rc::ptr_eq(old, frame));
    let result = (|| {
        if switched_frame {
            let window = frame.borrow().selected.clone();
            f_select_window(i, vec![Value::Window(window), Value::t()].into())?;
        }
        let mut windows = frame.borrow().windows.clone();
        let selected = frame.borrow().selected.clone();
        if let Some(start) = windows.iter().position(|window| Rc::ptr_eq(window, &selected)) {
            windows.rotate_left(start);
        }
        for window in windows {
            if window.borrow().dead {
                continue;
            }
            let buffer = window.borrow().buffer;
            let functions = i
                .buffers
                .get(buffer)
                .and_then(|b| b.borrow().locals.get(&symbol).cloned());
            if let Some(functions) = functions {
                let previous = sel_window(i);
                f_select_window(i, vec![Value::Window(window), Value::t()].into())?;
                let result = call_list(i, functions, &[], false);
                if let Some(previous) = previous.filter(|w| !w.borrow().dead) {
                    let _ = f_select_window(i, vec![Value::Window(previous), Value::t()].into());
                }
                result?;
            }
        }
        call_list(i, default, &[], false)
    })();
    if switched_frame {
        if let Some(frame) = original_frame.filter(|f| !f.borrow().dead) {
            let window = frame.borrow().selected.clone();
            if !window.borrow().dead {
                let _ = f_select_window(i, vec![Value::Window(window), Value::t()].into());
            }
        }
    }
    if restore_buffer && i.buffer_live(original_buffer) {
        i.set_current_buffer(original_buffer);
    }
    result
}

fn record(i: &mut Interp) {
    i.old_selected_frame = i.selected_frame.clone();
    let frames = i.frames.clone();
    for frame in frames.iter().filter(|f| !f.borrow().dead) {
        let windows = frame_windows(frame);
        let pixel_size = frame_pixel_size(i, frame);
        let (stamp, id, clock) = {
            let mut data = frame.borrow_mut();
            let selected = data.selected.clone();
            let selected_id = selected.borrow().id;
            let stamp = data.change_stamp.get().wrapping_add(1).max(1);
            data.change_stamp.set(stamp);
            data.change_window_count = windows.len();
            data.change_selected = Some(selected_id);
            data.change_frame_selected = i
                .selected_frame
                .as_ref()
                .is_some_and(|f| Rc::ptr_eq(f, frame));
            data.change_size = Some((data.width, data.height));
            data.change_pixel_size = Some(pixel_size);
            data.window_state_change = false;
            data.old_selected = Some(selected);
            (stamp, data.id, data.change_stamp.clone())
        };
        for window in windows {
            let size = window_size(i, &window);
            let pixel_size = winxtra::window_pixel_sizes(i, &window).ok();
            let mut data = window.borrow_mut();
            data.old_buffer = i.buffer_value(data.buffer).unwrap_or(Value::Nil);
            data.change_stamp = stamp;
            data.change_frame = Some(id);
            data.change_clock = Some(clock.clone());
            data.change_size = Some(size);
            data.old_pixel_size = pixel_size;
            data.change_start = Some(data.start());
        }
    }
}

/// Called from a mutable, non-recursive redisplay boundary. Batch evaluation
/// does not call this, just as GNU's batch frames do not run change functions.
pub fn run(i: &mut Interp) -> Result<bool, Flow> {
    let inhibit = i.q("inhibit-redisplay");
    if i.symbol_value(inhibit).truthy() {
        return Ok(false);
    }
    let mark = i.specbind_depth();
    if let Err(error) = i.specbind(inhibit, Value::t()) {
        i.unbind_to(mark)?;
        return Err(error);
    }
    let mut changed = false;
    let result = (|| {
        for frame in i.frames.clone() {
            if frame.borrow().dead {
                continue;
            }
            let windows = frame_windows(&frame);
            let pixel_size = frame_pixel_size(i, &frame);
            let (
                stamp,
                old_selected,
                selected,
                frame_selected,
                frame_size,
                frame_pixel_size_changed,
                flag,
                previous_count,
            ) = {
                let data = frame.borrow();
                (
                    data.change_stamp.get(),
                    data.change_selected,
                    data.selected.borrow().id,
                    data.change_frame_selected
                        != i.selected_frame
                            .as_ref()
                            .is_some_and(|f| Rc::ptr_eq(f, &frame)),
                    data.change_size != Some((data.width, data.height)),
                    data.change_pixel_size != Some(pixel_size),
                    data.window_state_change,
                    data.change_window_count,
                )
            };
            let selection = old_selected != Some(selected);
            let mut buffers = false;
            let mut sizes = frame_size || frame_pixel_size_changed;
            for window in &windows {
                if window.borrow().dead {
                    continue;
                }
                let size = window_size(i, window);
                let pixel_size = winxtra::window_pixel_sizes(i, window).ok();
                let (buffer, old, buffer_change, size_change, selection_change, scroll_change) = {
                    let data = window.borrow();
                    let same_buffer = matches!(&data.old_buffer, Value::Buffer(b) if b.borrow().id == data.buffer);
                    let buffer_change = !same_buffer || data.change_stamp != stamp;
                    (
                        data.buffer,
                        data.old_buffer.clone(),
                        buffer_change,
                        buffer_change
                            || data.change_size != Some(size)
                            || data.old_pixel_size != pixel_size
                            || frame_pixel_size_changed,
                        (selection || frame_selected)
                            && (old_selected == Some(data.id) || selected == data.id),
                        data.change_start.is_some_and(|start| start != data.start()),
                    )
                };
                buffers |= buffer_change;
                sizes |= size_change;
                changed |=
                    buffer_change || size_change || selection_change || scroll_change || flag;
                if scroll_change && window.borrow().start_request.is_none() {
                    winxtra::f_run_window_scroll_functions(
                        i,
                        vec![Value::Window(window.clone())].into(),
                    )?;
                }
                if buffer_change {
                    if let Value::Buffer(old) = old {
                        let old = old.borrow().id;
                        local(i, "window-buffer-change-functions", old, window)?;
                    }
                    local(i, "window-buffer-change-functions", buffer, window)?;
                }
                if !window.borrow().dead && size_change {
                    local(i, "window-size-change-functions", buffer, window)?;
                }
                if !window.borrow().dead && selection_change {
                    local(i, "window-selection-change-functions", buffer, window)?;
                }
                if !window.borrow().dead
                    && (buffer_change || size_change || selection_change || scroll_change)
                {
                    local(i, "window-state-change-functions", buffer, window)?;
                }
            }
            let deleted = windows.len() < previous_count;
            if frame.borrow().dead {
                continue;
            }
            if buffers || deleted {
                global(i, "window-buffer-change-functions", &frame)?;
            }
            if sizes {
                global(i, "window-size-change-functions", &frame)?;
            }
            if selection || frame_selected {
                global(i, "window-selection-change-functions", &frame)?;
            }
            if buffers || sizes || deleted || selection || frame_selected || flag {
                changed = true;
                global(i, "window-state-change-functions", &frame)?;
            }
            if sizes || deleted {
                configuration_hook(i, &frame)?;
            }
        }
        if changed {
            crate::lisp::builtins::evalfn::safe_call_hook(i, "window-state-change-hook")?;
        }
        Ok(())
    })();
    if changed {
        record(i);
    }
    i.unbind_to(mark)?;
    result.map(|()| changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark_global_hook(i: &mut Interp, _args: crate::lisp::Argv) -> crate::lisp::EvalResult {
        let marker = i.q("qa-static-window-hook-fired");
        i.obarray.symbol_mut(marker).value = Value::t();
        Ok(Value::Nil)
    }

    static MARK_GLOBAL_HOOK: crate::lisp::value::Subr = crate::lisp::builtins::S!(
        "qa-static-window-hook",
        1,
        1,
        mark_global_hook,
        ""
    );

    #[test]
    fn global_window_hook_keeps_its_original_symbol_after_unintern() {
        let mut i = Interp::vacant();
        i.obarray = crate::lisp::obarray::Obarray::new();
        let name = "window-size-change-functions";
        let hook = i.q(name);
        i.obarray.symbol_mut(hook).value = Value::list(vec![Value::Subr(&MARK_GLOBAL_HOOK)]);
        assert!(i.obarray.unintern_symbol(hook));
        let replacement = i.intern(name);
        i.obarray.symbol_mut(replacement).value = Value::Nil;

        let frame = crate::editor::Frame::new_tty(0, 0, 80, 24);
        global(&mut i, name, &frame).unwrap();

        assert_ne!(hook, replacement);
        let marker = i.q("qa-static-window-hook-fired");
        assert!(i.symbol_value(marker).truthy());
    }

    fn notify(i: &mut Interp, _args: crate::lisp::Argv) -> crate::lisp::EvalResult {
        run(i)?;
        Ok(Value::Nil)
    }

    static NOTIFY: Subr = crate::lisp::builtins::S!("qa289-notify", 0, 0, notify, "");

    #[test]
    fn notifications_match_gnu_terminal_results() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let mut i = Interp::new();
                let name = i.q("qa289-notify");
                i.fset(name, Value::Subr(&NOTIFY));
                let path = concat!(
                    env!("REMACS_SOURCE_ROOT"),
                    "/tests/window_change_notifications.el"
                );
                i.eval_str(&format!("(load {:?} nil t)", path)).unwrap();
                let probes = [
                    "qa289-basic",
                    "qa289-dead",
                    "qa289-hooks",
                    "qa289-mutating",
                    "qa289-throw",
                ];
                let expected: Vec<_> =
                    include_str!("../../../../tests/window_change_notifications.expected")
                        .lines()
                        .collect();
                assert_eq!(probes.len(), expected.len());
                for (probe, expected) in probes.iter().zip(expected) {
                    let result = i.eval_str(&format!("({probe})")).unwrap();
                    assert_eq!(i.prin1_to_string(&result), expected, "{probe}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn pixel_only_frame_resize_runs_window_size_change_functions() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let mut i = Interp::new();
                i.eval_str(
                    "(set-frame-parameter nil 'window-system 'ns) \
                     (set-frame-parameter nil 'pixel-width 800) \
                     (set-frame-parameter nil 'pixel-height 600)",
                )
                .unwrap();
                run(&mut i).unwrap();
                i.eval_str(
                    "(setq qa-pixel-size-hook-count 0) \
                     (add-hook 'window-size-change-functions \
                       (lambda (_frame) \
                         (setq qa-pixel-size-hook-count \
                               (1+ qa-pixel-size-hook-count))))",
                )
                .unwrap();
                let cell_size = {
                    let frame = i.selected_frame.as_ref().unwrap().borrow();
                    (frame.width, frame.height)
                };

                i.eval_str("(set-frame-parameter nil 'pixel-width 801)")
                    .unwrap();
                assert!(run(&mut i).unwrap());
                let count = i.eval_str("qa-pixel-size-hook-count").unwrap();
                assert_eq!(i.prin1_to_string(&count), "1");

                i.eval_str(
                    "(setq qa-pixel-size-hook-count 0) \
                     (set-frame-parameter nil 'pixel-height 601)",
                )
                .unwrap();
                assert!(run(&mut i).unwrap());
                let count = i.eval_str("qa-pixel-size-hook-count").unwrap();
                assert_eq!(i.prin1_to_string(&count), "1");

                let frame = i.selected_frame.as_ref().unwrap().borrow();
                assert_eq!((frame.width, frame.height), cell_size);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn old_window_pixel_sizes_follow_window_change_passes() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let mut i = Interp::new();
                i.eval_str(
                    "(progn \
                     (require 'frame) \
                     (set-frame-parameter nil 'window-system 'gpui) \
                     (set-frame-parameter nil 'menu-bar-lines 0) \
                     (set-frame-parameter nil 'tool-bar-lines 0) \
                     (set-frame-parameter nil 'tab-bar-lines 0) \
                     (set-frame-parameter nil 'vertical-scroll-bars nil) \
                     (set-frame-size nil 80 24) \
                     (setq-local header-line-format \"Header\" \
                                 mode-line-format \"Mode\"))",
                )
                .unwrap();

                assert_eq!(
                    i.eval_str("(window-old-pixel-width (selected-window))")
                        .unwrap()
                        .int(),
                    Some(0),
                    "a window has no old pixel size before the first change pass"
                );
                run(&mut i).unwrap();

                let old_sizes_match_current = "(let* ((window (selected-window)) \
                     (edges (window-pixel-edges window)) \
                     (body (window-body-pixel-edges window))) \
                   (and (= (window-old-pixel-width window) \
                           (- (nth 2 edges) (nth 0 edges))) \
                        (= (window-old-pixel-height window) \
                           (- (nth 3 edges) (nth 1 edges))) \
                        (= (window-old-body-pixel-width window) \
                           (- (nth 2 body) (nth 0 body))) \
                        (= (window-old-body-pixel-height window) \
                           (- (nth 3 body) (nth 1 body)))) )";
                assert!(i.eval_str(old_sizes_match_current).unwrap().truthy());
                assert!(!i.eval_str("(frame-size-changed-p)").unwrap().truthy());

                let previous_width = i
                    .eval_str("(window-old-pixel-width (selected-window))")
                    .unwrap()
                    .int();
                i.eval_str("(set-frame-size nil 90 24)").unwrap();
                assert_eq!(
                    i.eval_str("(window-old-pixel-width (selected-window))")
                        .unwrap()
                        .int(),
                    previous_width,
                    "the old width remains the last published size before change hooks"
                );
                assert!(i.eval_str("(frame-size-changed-p)").unwrap().truthy());

                run(&mut i).unwrap();
                assert!(i.eval_str(old_sizes_match_current).unwrap().truthy());
                assert!(!i.eval_str("(frame-size-changed-p)").unwrap().truthy());
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
