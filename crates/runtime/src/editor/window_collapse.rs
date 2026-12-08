use std::rc::Rc;

use crate::lisp::Argv;
use crate::lisp::eval::plist_get;

use super::{
    EvalResult, Flow, FrameRef, Interp, Value, WindowRef, arg, atomic_window_root,
    f_set_frame_selected_window, frame_of_window, mark_tree_dead,
    batch_frame_bar_rows, position_batch_frame_windows, relay_children, subtree_leaves, sym, w_parent,
    win_err_valid, win_valid, window_parameters_ignored,
};

pub(super) fn f_delete_other_windows(i: &mut Interp, a: Argv) -> EvalResult {
    let window = win_err_valid(i, &arg(&a, 0))?;
    let frame = frame_of_window(i, &window).ok_or_else(|| i.error("No frame"))?;
    let root = frame
        .borrow()
        .root
        .clone()
        .ok_or_else(|| i.error("No root window"))?;
    let ignore = window_parameters_ignored(i);
    let parameter = i.q("delete-other-windows");
    let handler = plist_get(&window.borrow().params, parameter);
    let side = i.q("window-side");
    let is_side = |w: &WindowRef| plist_get(&w.borrow().params, side).truthy();
    let mut keep_atom = false;
    if !ignore && !i.sym_is(&handler, sym::T) {
        if i.function_p(&handler) {
            return i.apply(&handler, vec![Value::Window(window)]);
        }
        let atomic = atomic_window_root(i, &window);
        if !Rc::ptr_eq(&atomic, &window) {
            if Rc::ptr_eq(&atomic, &root) {
                return Err(i.error("Root of atomic window is root window of its frame"));
            }
            return f_delete_other_windows(i, vec![Value::Window(atomic)].into());
        }
        if is_side(&window) {
            return Err(i.error("Cannot make side window the only window"));
        }
        if window.borrow().minibuffer && !Rc::ptr_eq(&window, &root) {
            return Err(i.error("Can't expand minibuffer to full frame"));
        }
        let atom = i.q("window-atom");
        keep_atom = plist_get(&window.borrow().params, atom).truthy();
    }

    let protected = i.q("no-delete-other-windows");
    let is_protected = |w: &WindowRef| plist_get(&w.borrow().params, protected).truthy();
    let windows = frame.borrow().windows.clone();
    let main = if ignore || !windows.iter().any(is_protected) {
        root
    } else if windows.iter().all(|w| is_side(w) == is_protected(w)) {
        let main = Value::Sym(i.q("window-main-window"));
        let main = i.apply(&main, vec![Value::Frame(frame.clone())])?;
        win_valid(i, &main)?
    } else {
        // With protected ordinary windows or unprotected side windows,
        // use the normal deletion rules for each candidate in window order.
        let selected = frame.borrow().selected.clone();
        let first = windows
            .iter()
            .position(|w| Rc::ptr_eq(w, &selected))
            .unwrap_or(0);
        let handlers = Value::list(vec![Value::Sym(sym::ERROR)]);
        let delete = Value::Sym(i.q("delete-window"));
        for w in windows[first..].iter().chain(&windows[..first]) {
            if w.borrow().dead
                || is_protected(w)
                || Rc::ptr_eq(w, &window)
                || (keep_atom && Rc::ptr_eq(&window, &atomic_window_root(i, w)))
            {
                continue;
            }
            match i.apply(&delete, vec![Value::Window(w.clone())]) {
                Ok(_) => {}
                Err(Flow::Signal(signal)) if i.signal_matches(&signal.condition, &handlers) => {}
                Err(flow) => return Err(flow),
            }
        }
        return Ok(Value::Nil);
    };

    if Rc::ptr_eq(&window, &main) {
        let executing_macro = i.q("executing-kbd-macro");
        if a.get(1).is_some_and(Value::truthy)
            && !i.noninteractive
            && !i.symbol_value(executing_macro).truthy()
        {
            let message = Value::Sym(i.q("message"));
            i.apply(&message, vec![Value::string("No other windows to delete")])?;
        }
        return Ok(Value::Nil);
    }
    collapse(i, &frame, &window, &main)
}

pub(crate) fn f_delete_other_windows_internal(i: &mut Interp, a: Argv) -> EvalResult {
    let window = win_valid(i, &arg(&a, 0))?;
    let frame = frame_of_window(i, &window).ok_or_else(|| i.error("No frame"))?;
    let root = if let Some(value) = a.get(1).filter(|value| !value.is_nil()) {
        let root = win_valid(i, value)?;
        if Rc::ptr_eq(&window, &root) || !within(&window, &root) {
            return Err(i.error("Specified root is not an ancestor of specified window"));
        }
        root
    } else {
        frame
            .borrow()
            .root
            .clone()
            .ok_or_else(|| i.error("No root window"))?
    };
    collapse(i, &frame, &window, &root)
}

fn within(window: &WindowRef, root: &WindowRef) -> bool {
    let mut ancestor = Some(window.clone());
    while let Some(node) = ancestor {
        if Rc::ptr_eq(&node, root) {
            return true;
        }
        ancestor = w_parent(&node);
    }
    false
}

fn collapse(i: &mut Interp, frame: &FrameRef, window: &WindowRef, root: &WindowRef) -> EvalResult {
    if Rc::ptr_eq(window, root) {
        return Ok(Value::Nil);
    }
    if window.borrow().minibuffer {
        return Err(i.error("Can't expand minibuffer to full frame"));
    }
    let parent = w_parent(window)
        .filter(|parent| within(parent, root))
        .ok_or_else(|| i.error("Specified root is not an ancestor of specified window"))?;
    let root_parent = w_parent(root);
    let previous_top = window.borrow().top;
    let frame_top = frame
        .borrow()
        .root
        .as_ref()
        .map_or(0, |root| root.borrow().top);
    let selected = frame.borrow().selected.clone();
    if !within(&selected, window) {
        let replacement = {
            let frame = frame.borrow();
            let windows = &frame.windows;
            let start = windows
                .iter()
                .position(|w| Rc::ptr_eq(w, &selected))
                .unwrap_or(windows.len());
            windows[..start]
                .iter()
                .rev()
                .chain(windows[start..].iter().rev())
                .find(|w| within(w, window))
                .cloned()
        };
        if let Some(replacement) = replacement {
            f_set_frame_selected_window(
                i,
                vec![Value::Frame(frame.clone()), Value::Window(replacement)].into(),
            )?;
        }
    }

    parent
        .borrow_mut()
        .children
        .retain(|w| !Rc::ptr_eq(w, window));
    {
        let old = root.borrow();
        let mut new = window.borrow_mut();
        (new.left, new.top, new.width, new.height) = (old.left, old.top, old.width, old.height);
        new.normal_size = old.normal_size;
        new.pixelwise_width_adjustment = old.pixelwise_width_adjustment;
        new.pixelwise_height_adjustment = old.pixelwise_height_adjustment;
        new.parent = root_parent.as_ref().map(Rc::downgrade);
        new.vscroll = 0;
        new.suspend_vscroll = false;
        new.redisplay_end = None;
    }
    if let Some(parent) = root_parent {
        for sibling in &mut parent.borrow_mut().children {
            if Rc::ptr_eq(sibling, root) {
                *sibling = window.clone();
                break;
            }
        }
    } else {
        let rows = batch_frame_bar_rows(i, frame);
        let mut frame = frame.borrow_mut();
        frame.root = Some(window.clone());
        if window.borrow().horiz.is_none() && let Some(rows) = rows {
            position_batch_frame_windows(&mut frame, rows, true);
        }
    }
    relay_children(window);
    root.borrow_mut().parent = None;
    mark_tree_dead(i, root);
    {
        let mut frame = frame.borrow_mut();
        if let Some(root) = &frame.root {
            let mut leaves = Vec::new();
            subtree_leaves(root, &mut leaves);
            frame.windows = leaves;
        }
    }

    if window.borrow().horiz.is_none() && window.borrow().top != previous_top {
        let offset = previous_top.saturating_sub(frame_top);
        let start = crate::buffer::extra::window_start_after_expansion(i, window, offset);
        if let Some(start) = start {
            window.borrow_mut().set_start(start);
        }
    }
    Ok(Value::Nil)
}
