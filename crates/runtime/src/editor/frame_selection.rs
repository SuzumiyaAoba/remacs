//! Lisp frame enumeration, traversal, and selection after deletion.

use std::cmp::Reverse;
use std::rc::Rc;

use super::{
    FrameRef, frame_any, frame_is_nextstep, frame_live, frame_minibuffer, frame_of_window,
    frame_parameter_value, frame_terminal, frame_visibility, subtree_leaves,
};
use crate::frontend::FrameVisibility;
use crate::lisp::builtins::{arg, eq_values};
use crate::lisp::{Argv, EvalResult, Interp, Value};

pub(super) fn live_frames(i: &Interp) -> Vec<FrameRef> {
    // GNU exposes new frames first. Keep layout and frontend storage order
    // independent, since the frontend uses the initial frame as its primary.
    let mut frames: Vec<_> = i
        .frames
        .iter()
        .filter(|frame| !frame.borrow().dead)
        .cloned()
        .collect();
    frames.sort_by_key(|frame| Reverse(frame.borrow().id));
    frames
}

pub(super) fn f_frame_list(i: &mut Interp, _: Argv) -> EvalResult {
    Ok(Value::list(
        live_frames(i).into_iter().map(Value::Frame).collect(),
    ))
}

pub(super) fn f_visible_frame_list(i: &mut Interp, _: Argv) -> EvalResult {
    Ok(Value::list(
        live_frames(i)
            .into_iter()
            .rev()
            .filter(|frame| frame_visibility(i, frame) == FrameVisibility::Visible)
            .map(Value::Frame)
            .collect(),
    ))
}

pub(super) fn f_next_frame(i: &mut Interp, a: Argv) -> EvalResult {
    adjacent_frame(i, a, false)
}

pub(super) fn f_previous_frame(i: &mut Interp, a: Argv) -> EvalResult {
    adjacent_frame(i, a, true)
}

pub(super) fn f_frame_focus(i: &mut Interp, a: Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    Ok(focus_redirect(i, &frame).map_or(Value::Nil, Value::Frame))
}

pub(super) fn f_redirect_frame_focus(i: &mut Interp, a: Argv) -> EvalResult {
    let frame = frame_any(i, &a[0])?;
    let target = arg(&a, 1);
    let id = frame.borrow().id;
    if target.is_nil() {
        i.frame_focus_redirects.remove(&id);
    } else {
        let target = frame_live(i, &target)?;
        if !frame.borrow().dead {
            i.frame_focus_redirects.insert(id, target);
        }
    }
    Ok(Value::Nil)
}

pub(crate) fn focus_redirect(i: &Interp, frame: &FrameRef) -> Option<FrameRef> {
    i.frame_focus_redirects.get(&frame.borrow().id).cloned()
}

pub(super) fn f_old_selected_frame(i: &mut Interp, _: Argv) -> EvalResult {
    Ok(i.old_selected_frame
        .clone()
        .map_or(Value::Nil, Value::Frame))
}

pub(super) fn f_last_nonminibuffer_frame(i: &mut Interp, _: Argv) -> EvalResult {
    let frame = i
        .selected_frame
        .as_ref()
        .filter(|frame| !frame.borrow().minibuffer_only())
        .or(i.last_nonminibuffer_frame.as_ref());
    Ok(frame.cloned().map_or(Value::Nil, Value::Frame))
}

pub(super) fn track_frame_switch(i: &mut Interp, frame: &FrameRef) {
    if let (Some(source), Some(selected)) = (i.native_focused_frame_id, i.selected_frame.as_ref())
        && frame_is_nextstep(i, frame)
        && i.frame_focus_redirects
            .get(&source)
            .is_some_and(|target| Rc::ptr_eq(target, selected))
    {
        i.frame_focus_redirects.insert(source, frame.clone());
    }
    let last = if frame.borrow().minibuffer_only() {
        i.selected_frame
            .as_ref()
            .filter(|previous| !previous.borrow().minibuffer_only())
    } else {
        Some(frame)
    };
    if let Some(last) = last {
        i.last_nonminibuffer_frame = Some(last.clone());
    }
}

pub(super) fn remove_frame_selection_state(i: &mut Interp, frame: &FrameRef) {
    let id = frame.borrow().id;
    i.frame_focus_redirects.remove(&id);
    if i.native_focused_frame_id == Some(id) {
        i.native_focused_frame_id = None;
    }
    if i.last_nonminibuffer_frame
        .as_ref()
        .is_some_and(|last| Rc::ptr_eq(last, frame))
    {
        i.last_nonminibuffer_frame = live_frames(i)
            .into_iter()
            .find(|frame| !frame.borrow().minibuffer_only());
    }
}

fn adjacent_frame(i: &mut Interp, a: Argv, previous: bool) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    let option = arg(&a, 1);
    let terminal = frame_terminal(i, &frame);
    let mut frames = live_frames(i);
    if previous {
        frames.reverse();
    }
    if let Some(index) = frames
        .iter()
        .position(|candidate| Rc::ptr_eq(candidate, &frame))
    {
        frames.rotate_left(index + 1);
    }
    for candidate in frames {
        if !Rc::ptr_eq(&candidate, &frame)
            && eq_values(&frame_terminal(i, &candidate), &terminal)
            && traversal_candidate(i, &candidate, &option)
        {
            return Ok(Value::Frame(candidate));
        }
    }
    Ok(Value::Frame(frame))
}

fn traversal_candidate(i: &Interp, frame: &FrameRef, option: &Value) -> bool {
    if frame_parameter_value(i, frame, "no-other-frame").truthy() {
        return false;
    }
    match option {
        Value::Nil => !frame.borrow().minibuffer_only(),
        Value::Sym(symbol) if Some(*symbol) == i.q_soft("visible") => {
            frame_visibility(i, frame) == FrameVisibility::Visible
        }
        Value::Int(0) => frame_visibility(i, frame) != FrameVisibility::Hidden,
        Value::Window(window) => {
            frame_minibuffer(i, frame).is_some_and(|mini| Rc::ptr_eq(&mini, window))
                || frame_of_window(i, window).is_some_and(|owner| {
                    Rc::ptr_eq(&owner, frame)
                        || focus_redirect(i, frame)
                            .is_some_and(|target| Rc::ptr_eq(&target, &owner))
                })
        }
        _ => true,
    }
}

pub(super) fn has_replacement_frame(i: &Interp, removed: &FrameRef, force: bool) -> bool {
    i.frames.iter().any(|frame| {
        !Rc::ptr_eq(frame, removed)
            && !frame.borrow().dead
            && super::frame_hierarchy::parent_frame(i, frame).is_none()
            && frame_parameter_value(i, frame, "delete-before").is_nil()
            && (force || frame_visibility(i, frame) != FrameVisibility::Hidden)
    })
}

pub(super) fn replacement_frame(i: &mut Interp, removed: &FrameRef) -> Option<FrameRef> {
    let frames: Vec<_> = live_frames(i)
        .into_iter()
        .filter(|frame| !Rc::ptr_eq(frame, removed))
        .collect();
    let terminal = frame_terminal(i, removed);
    let visible: Vec<_> = frames
        .iter()
        .filter(|frame| {
            frame_visibility(i, frame) == FrameVisibility::Visible
                && eq_values(&frame_terminal(i, frame), &terminal)
        })
        .collect();
    let preference = i.q("delete-frame-choose-selected");
    let mru = i.q("mru");
    if eq_values(&i.symbol_value(preference), &Value::Sym(mru))
        && let Some(frame) = visible
            .iter()
            .copied()
            .rev()
            .filter(|frame| !frame.borrow().minibuffer_only())
            .max_by_key(|frame| frame_use_time(frame))
    {
        return Some(frame.clone());
    }
    visible.first().copied().or_else(|| frames.first()).cloned()
}

fn frame_use_time(frame: &FrameRef) -> u64 {
    let mut leaves = Vec::new();
    if let Some(root) = &frame.borrow().root {
        subtree_leaves(root, &mut leaves);
    }
    leaves
        .iter()
        .map(|window| window.borrow().use_time)
        .max()
        .unwrap_or(0)
}
