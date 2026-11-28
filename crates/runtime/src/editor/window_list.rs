//! Canonical window order and frame scopes for Lisp window traversal.

use std::rc::Rc;

use super::{
    WindowRef, frame_minibuffer, frame_of_window, frame_selection, frame_terminal,
    frame_visibility, sel_frame, win_live,
};
use crate::frontend::FrameVisibility;
use crate::lisp::builtins::{arg, eq_values};
use crate::lisp::{Argv, EvalResult, Interp, Value, sym};

pub(super) fn ordered_candidates(
    i: &mut Interp,
    from: &WindowRef,
    minibuf: &Value,
    all_frames: &Value,
) -> Vec<(WindowRef, bool)> {
    let Some(origin) = frame_of_window(i, from) else {
        return Vec::new();
    };
    let origin_minibuffer = frame_minibuffer(i, &origin);
    let all_minibuffers = i.sym_is(minibuf, sym::T);
    let active_minibuffer = if minibuf.is_nil() {
        i.active_minibuffer()
            .filter(|active| {
                origin_minibuffer
                    .as_ref()
                    .is_some_and(|mini| Rc::ptr_eq(active, mini))
            })
            .cloned()
    } else {
        None
    };
    let shared_minibuffer =
        if all_frames.is_nil() && (all_minibuffers || active_minibuffer.is_some()) {
            origin_minibuffer.and_then(|mini| frame_of_window(i, &mini).map(|owner| (mini, owner)))
        } else {
            None
        };
    let visible = i.q("visible");
    let only_visible = i.sym_is(all_frames, visible);
    let include_iconified = matches!(all_frames, Value::Int(0));
    let selected_terminal = if only_visible || include_iconified {
        sel_frame(i).map(|frame| frame_terminal(i, &frame))
    } else {
        None
    };

    let mut windows = Vec::new();
    for frame in frame_selection::live_frames(i) {
        let in_scope = match all_frames {
            Value::Sym(symbol) if *symbol == sym::T => true,
            Value::Frame(requested) => Rc::ptr_eq(&frame, requested),
            _ if only_visible || include_iconified => {
                let visibility = frame_visibility(i, &frame);
                (visibility == FrameVisibility::Visible
                    || (include_iconified && visibility == FrameVisibility::Iconified))
                    && selected_terminal
                        .as_ref()
                        .is_some_and(|selected| eq_values(&frame_terminal(i, &frame), selected))
            }
            _ => match &shared_minibuffer {
                Some((mini, owner)) => {
                    Rc::ptr_eq(&frame, owner)
                        || (frame_minibuffer(i, &frame)
                            .is_some_and(|window| Rc::ptr_eq(&window, mini))
                            && frame_selection::focus_redirect(i, &frame)
                                .is_some_and(|target| Rc::ptr_eq(&target, owner)))
                }
                None => Rc::ptr_eq(&frame, &origin),
            },
        };
        let frame = frame.borrow();
        for window in frame.windows.iter().chain(frame.separate_minibuffer()) {
            let data = window.borrow();
            if !data.dead && data.horiz.is_none() {
                let candidate = in_scope
                    && (!data.minibuffer
                        || all_minibuffers
                        || active_minibuffer
                            .as_ref()
                            .is_some_and(|active| Rc::ptr_eq(active, window)));
                windows.push((window.clone(), candidate));
            }
        }
    }
    windows
}

pub(super) fn windows(
    i: &mut Interp,
    from: &WindowRef,
    minibuf: &Value,
    all_frames: &Value,
) -> Vec<WindowRef> {
    let mut windows: Vec<_> = ordered_candidates(i, from, minibuf, all_frames)
        .into_iter()
        .filter_map(|(window, candidate)| candidate.then_some(window))
        .collect();
    if let Some(start) = windows.iter().position(|window| Rc::ptr_eq(window, from)) {
        windows.rotate_left(start);
    }
    windows
}

pub(super) fn f_window_list1(i: &mut Interp, a: Argv) -> EvalResult {
    let from = win_live(i, &arg(&a, 0))?;
    let windows = windows(i, &from, &arg(&a, 1), &arg(&a, 2));
    Ok(Value::list(
        windows.into_iter().map(Value::Window).collect(),
    ))
}
