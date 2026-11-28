//! Parent relationships and deletion dependencies between frames.

use std::collections::HashSet;
use std::rc::Rc;

use super::{FrameRef, frame_is_nextstep, frame_live, frame_parameter_value};
use crate::lisp::builtins::arg;
use crate::lisp::{Argv, EvalResult, Interp, Value};

pub(super) fn parent_frame(i: &Interp, frame: &FrameRef) -> Option<FrameRef> {
    match frame_parameter_value(i, frame, "parent-frame") {
        Value::Frame(parent) if !parent.borrow().dead => Some(parent),
        _ => None,
    }
}

fn ancestors(i: &Interp, frame: &FrameRef) -> Vec<FrameRef> {
    let mut seen = HashSet::from([frame.borrow().id]);
    let mut ancestors = Vec::new();
    let mut next = parent_frame(i, frame);
    while let Some(parent) = next {
        if !seen.insert(parent.borrow().id) {
            break;
        }
        next = parent_frame(i, &parent);
        ancestors.push(parent);
    }
    ancestors
}

pub(super) fn f_frame_parent(i: &mut Interp, a: Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    Ok(parent_frame(i, &frame).map_or(Value::Nil, Value::Frame))
}

pub(super) fn f_frame_root(i: &mut Interp, a: Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    Ok(Value::Frame(ancestors(i, &frame).pop().unwrap_or(frame)))
}

pub(super) fn f_frame_ancestor_p(i: &mut Interp, a: Argv) -> EvalResult {
    let ancestor = frame_live(i, &a[0])?;
    let descendant = frame_live(i, &a[1])?;
    Ok(Value::from_bool(
        ancestors(i, &descendant)
            .iter()
            .any(|frame| Rc::ptr_eq(frame, &ancestor)),
    ))
}

pub(super) fn validate_parent(i: &mut Interp, frame: &FrameRef, value: Value) -> EvalResult {
    if value.is_nil()
        || matches!(&value, Value::Frame(parent) if !parent.borrow().dead
            && frame_is_nextstep(i, parent)
            && !Rc::ptr_eq(parent, frame)
            && !ancestors(i, parent).iter().any(|ancestor| Rc::ptr_eq(ancestor, frame)))
    {
        return Ok(value);
    }
    // The creation path disregards an invalid initial parent. A live
    // frame keeps its previous parent and reports the invalid request.
    if i.frames.iter().any(|live| Rc::ptr_eq(live, frame)) {
        Err(i.error_q::<str>("Invalid `parent-frame' frame parameter", &[]))
    } else {
        Ok(Value::Nil)
    }
}
