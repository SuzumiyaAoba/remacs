//! Additional window/frame primitives over the flat window model.
//! Many are stubs returning sensible tty defaults — the window tree
//! (internal windows, splits) is a later milestone.

use num_traits::ToPrimitive;
use std::cell::RefCell;
use std::rc::Rc;

use crate::editor::{
    FrameRef, HorizontalScrollBarType, VerticalScrollBarType, WindowRef, frame_any,
    frame_live, frame_of, frame_of_window, is_ns_terminal, is_terminal, sel_frame,
    sel_window, terminal_token, w_parent, w_siblings, win_any, win_err_live, win_err_valid, win_live, win_of,
    win_valid,
};
use crate::frontend::{GridWindowTextPixels, MouseArea};
use crate::lisp::builtins::{S, arg, want_int};
use crate::lisp::error::{EvalResult, Flow};
use crate::lisp::sym;
use crate::lisp::text::EmacsText;
use crate::lisp::value::{Subr, Value};
use crate::lisp::{Interp, SymId};
use unicode_width::UnicodeWidthChar;
use super::attached_tty;
use super::frame_hierarchy::{f_frame_ancestor_p, f_frame_parent, f_frame_root};
use super::frame_selection::{
    f_frame_focus, f_next_frame, f_old_selected_frame, f_previous_frame, f_redirect_frame_focus,
};
use super::window_list::f_window_list1;

pub(crate) static SUBRS: &[Subr] = &[
    // --- tree/shape stubs ---
    S!(
        "window-valid-p",
        1,
        1,
        f_window_valid_p,
        "t if WINDOW is a live window object."
    ),
    S!(
        "window-parent",
        0,
        1,
        f_window_parent,
        "Parent internal window."
    ),
    S!(
        "window-top-child",
        0,
        1,
        f_window_top_child,
        "First child of a vc window."
    ),
    S!("window-left-child", 0, 1, f_window_left_child, ""),
    S!(
        "window-next-sibling",
        0,
        1,
        f_next_sibling,
        "Next window in frame order."
    ),
    S!(
        "window-prev-sibling",
        0,
        1,
        f_prev_sibling,
        "Previous window in frame order."
    ),
    S!(
        "window-next-buffers",
        0,
        1,
        f_window_next_buffers,
        "List of buffers recently re-shown in WINDOW."
    ),
    S!(
        "window-prev-buffers",
        0,
        1,
        f_window_prev_buffers,
        "List of buffers previously shown in WINDOW."
    ),
    S!(
        "window-normal-size",
        0,
        2,
        f_window_normal_size,
        "Normal size (1.0)."
    ),
    S!(
        "window-new-total",
        0,
        1,
        f_window_new_total,
        "Total lines after resize."
    ),
    S!("window-new-normal", 0, 1, f_window_new_normal, ""),
    S!("window-new-pixel", 0, 1, f_window_new_pixel, ""),
    S!(
        "window-old-point",
        0,
        1,
        f_window_old_point,
        "Old point of WINDOW."
    ),
    S!(
        "window-old-buffer",
        0,
        1,
        f_window_buffer1,
        "Buffer last shown."
    ),
    // GNU's `window-old-pixel-*'/`window-old-body-pixel-*' decode a
    // LIVE window (CHECK_LIVE_WINDOW) then report the pre-redisplay
    // sizes — 0 in batch.
    S!("window-old-pixel-width", 0, 1, f_window_old_pixel_width, ""),
    S!("window-old-pixel-height", 0, 1, f_window_old_pixel_height, ""),
    S!("window-old-body-pixel-width", 0, 1, f_window_old_body_pixel_width, ""),
    S!("window-old-body-pixel-height", 0, 1, f_window_old_body_pixel_height, ""),
    S!(
        "window-combination-p",
        0,
        2,
        f_window_combination_p,
        "t if WINDOW is internal."
    ),
    S!(
        "window-has-parameters",
        0,
        1,
        f_window_has_params,
        "t if WINDOW has parameters."
    ),
    S!(
        "window-deletable-p",
        0,
        2,
        f_window_deletable_p,
        "t if WINDOW can be deleted."
    ),
    // `window-splittable-p' is Lisp (GNU window.el) — see prelude.
    S!(
        "window-min-size",
        0,
        4,
        f_win_min_size,
        "Minimum window size."
    ),
    S!("window-size", 0, 4, f_window_size, "Size of WINDOW."),
    S!(
        "window-safe-min-size",
        0,
        3,
        f_window_safe_min_size,
        "Absolute minimum window size."
    ),
    S!("window-size-fixed-p", 0, 3, f_window_size_fixed_p, ""),
    // FRAME is decoded as a live frame before applying planned sizes.
    S!("window-resize-apply", 0, 2, f_window_resize_apply, ""),
    S!(
        "window-resize-apply-total",
        0,
        2,
        f_window_resize_apply_total,
        ""
    ),
    // GNU window.c Fwindow_list_1: WINDOW is decode_live_window'd.
    S!(
        "window-list-1",
        0,
        3,
        f_window_list1,
        "Windows in cyclic order."
    ),
    S!("window-bump-use-time", 0, 1, f_window_bump_use_time, ""),
    S!(
        "window-discard-buffer-from-window",
        2,
        3,
        f_window_discard_buffer_from_window,
        ""
    ),
    S!(
        "split-window-internal",
        4,
        5,
        f_split_window_internal,
        "Split WINDOW."
    ),
    S!(
        "delete-window-internal",
        1,
        1,
        f_delete_window_internal,
        "Remove WINDOW."
    ),
    S!("uncombine-window", 1, 1, f_uncombine_window, ""),
    S!("combine-windows", 2, 2, f_combine_windows, ""),
    S!(
        "get-lru-window",
        0,
        4,
        f_get_lru_window,
        "Least recently used window."
    ),
    S!(
        "get-mru-window",
        0,
        4,
        f_get_mru_window,
        "Most recently used window."
    ),
    S!(
        "get-largest-window",
        0,
        4,
        f_get_largest_window,
        "Largest window by pixel area."
    ),
    S!(
        "other-window-for-scrolling",
        0,
        0,
        f_other_window_for_scrolling,
        "Window to scroll."
    ),
    S!(
        "coordinates-in-window-p",
        2,
        2,
        f_coordinates_in_window_p,
        ""
    ),
    S!(
        "posn-at-point",
        0,
        2,
        f_posn_at_point,
        "Position info at POINT."
    ),
    S!("posn-at-x-y", 2, 4, f_posn_at_xy, "Position info at X Y."),
    S!("display--update-for-mouse-movement", 3, 3, f_update_for_mouse_movement, ""),
    S!(
        "window-vscroll",
        0,
        2,
        f_window_vscroll,
        "Vertical scroll amount."
    ),
    S!("set-window-vscroll", 2, 4, f_set_window_vscroll, ""),
    S!(
        "scroll-left",
        0,
        2,
        f_scroll_left,
        "Scroll left COUNT columns."
    ),
    S!(
        "scroll-right",
        0,
        2,
        f_scroll_right,
        "Scroll right COUNT columns."
    ),
    S!(
        "window-fringes",
        0,
        1,
        f_window_fringes,
        "(l r w out) fringe widths."
    ),
    S!("set-window-fringes", 2, 5, f_set_window_fringes, ""),
    S!(
        "window-margins",
        0,
        1,
        f_window_margins,
        "(left . right) margin widths."
    ),
    S!("set-window-margins", 2, 3, f_set_window_margins, ""),
    S!("window-scroll-bars", 0, 1, f_window_scroll_bars, ""),
    S!(
        "window-scroll-bar-width",
        0,
        1,
        f_window_scroll_bar_width,
        ""
    ),
    S!(
        "window-scroll-bar-height",
        0,
        1,
        f_window_scroll_bar_height,
        ""
    ),
    S!("set-window-scroll-bars", 1, 6, f_set_window_scroll_bars, ""),
    S!(
        "window-current-scroll-bars",
        0,
        1,
        f_window_current_scroll_bars,
        ""
    ),
    S!(
        "window-mode-line-height",
        0,
        1,
        f_window_mode_line_height,
        ""
    ),
    S!(
        "window-header-line-height",
        0,
        1,
        f_window_header_line_height,
        ""
    ),
    S!("window-tab-line-height", 0, 1, f_window_tab_line_height, ""),
    S!(
        "window-bottom-divider-width",
        0,
        1,
        f_window_bottom_divider_width,
        ""
    ),
    S!("window-right-divider-width", 0, 1, f_window_right_divider_width, ""),
    S!("window-divider-width-valid-p", 1, 1, f_false, ""),
    S!(
        "window-lines-pixel-dimensions",
        0,
        6,
        f_window_lines_pixel_dimensions,
        "Pixel coordinates for displayed lines."
    ),
    S!("window-text-pixel-size", 0, 7, f_window_text_pixel_size, ""),
    S!("window-absolute-pixel-position", 0, 2, f_posn_pair, ""),
    S!(
        "window-screen-lines",
        0,
        0,
        f_window_screen_lines,
        "Lines visible."
    ),
    S!(
        "truncated-partial-width-window-p",
        0,
        1,
        f_truncated_partial_width,
        ""
    ),
    // --- pixel measurements (tty: 1 char = 1 col) ---
    S!(
        "window-text-height",
        0,
        2,
        f_window_text_height,
        "Height in pixels (==lines)."
    ),
    S!(
        "window-pixel-width",
        0,
        1,
        f_window_width_px,
        "Width in pixels (==cols)."
    ),
    S!("window-pixel-height", 0, 1, f_window_height_px, ""),
    S!("window-pixel-left", 0, 1, f_window_left_px, ""),
    S!("window-pixel-top", 0, 1, f_window_top_px, ""),
    S!(
        "window-pixel-edges",
        0,
        1,
        f_window_pixel_edges4,
        "(l t r b) in pixels."
    ),
    S!("window-inside-pixel-edges", 0, 1, f_window_edges4, ""),
    S!(
        "window-absolute-pixel-edges",
        0,
        1,
        f_window_absolute_edges4,
        ""
    ),
    S!(
        "window-inside-absolute-pixel-edges",
        0,
        1,
        f_window_absolute_edges4,
        ""
    ),
    S!("window-body-pixel-edges", 0, 1, f_window_body_edges4, ""),
    S!(
        "window-absolute-body-pixel-edges",
        0,
        1,
        f_window_absolute_body_edges4,
        ""
    ),
    // GNU 31.1 has no `window-inside-absolute-body-pixel-edges'
    // (unbound upstream); keep it off the registry.
    // `window-safe-min-height'/`window-safe-min-width' are GNU variables.
    // --- frames ---
    S!(
        "frame-root-window",
        0,
        1,
        f_frame_root_window,
        "Root window of FRAME."
    ),
    S!(
        "frame-selected-window",
        0,
        1,
        f_frame_sel_window,
        "Selected window of FRAME."
    ),
    S!("frame-first-window", 0, 1, f_frame_first_window, ""),
    S!(
        "minibuffer-window",
        0,
        1,
        f_minibuffer_window,
        "The minibuffer window."
    ),
    S!("frame-parent", 0, 1, f_frame_parent, ""),
    S!("frame-ancestor-p", 2, 2, f_frame_ancestor_p, ""),
    S!(
        "frame-old-selected-window",
        0,
        1,
        f_frame_sel_window_live,
        ""
    ),
    S!("frame-root-frame", 0, 1, f_frame_root, ""),
    S!(
        "frame-initial-p",
        0,
        1,
        f_frame_initial_p,
        "t if FRAME is the initial frame."
    ),
    S!(
        "frame-focus",
        0,
        1,
        f_frame_focus,
        "Frame with input focus."
    ),
    S!(
        "frame-pointer-visible-p",
        0,
        1,
        f_frame_pointer_visible_p,
        ""
    ),
    S!("frame-id", 0, 1, f_frame_id, "Opaque frame id."),
    S!("frame-native-width", 0, 1, f_frame_native_width, ""),
    S!("frame-native-height", 0, 1, f_frame_native_height, ""),
    S!(
        "frame-text-width",
        0,
        1,
        f_frame_text_width,
        "Return text area width of FRAME in pixels."
    ),
    S!(
        "frame-text-height",
        0,
        1,
        f_frame_text_height,
        "Return text area height of FRAME in pixels."
    ),
    S!("frame-total-cols", 0, 1, f_frame_width, ""),
    S!("frame-total-lines", 0, 1, f_frame_height, ""),
    S!("frame-text-cols", 0, 1, f_frame_text_cols, ""),
    S!("frame-text-lines", 0, 1, f_frame_text_lines, ""),
    S!("frame-char-width", 0, 1, f_frame_char_width, ""),
    S!("frame-char-height", 0, 1, f_frame_char_height, ""),
    S!("frame-fringe-width", 0, 1, f_frame_fringe_width, ""),
    S!(
        "frame-internal-border-width",
        0,
        1,
        f_frame_internal_border_width,
        ""
    ),
    S!("frame-right-divider-width", 0, 1, f_frame_right_divider_width, ""),
    S!(
        "frame-bottom-divider-width",
        0,
        1,
        f_frame_bottom_divider_width,
        ""
    ),
    S!("frame-scroll-bar-width", 0, 1, f_frame_scroll_bar_width, ""),
    S!(
        "frame-scroll-bar-height",
        0,
        1,
        f_frame_scroll_bar_height,
        ""
    ),
    S!("frame-child-frame-border-width", 0, 1, f_zero_framep, ""),
    S!("frame-scale-factor", 0, 1, f_frame_scale_factor, ""),
    S!(
        "set-frame-height",
        2,
        4,
        f_set_frame_height,
        "Set FRAME height."
    ),
    S!(
        "set-frame-width",
        2,
        4,
        f_set_frame_width,
        "Set FRAME width."
    ),
    S!("set-frame-size", 3, 4, f_set_frame_size, "Set FRAME size."),
    S!("set-frame-position", 3, 3, f_set_frame_position, ""),
    S!(
        "set-frame-size-and-position-pixelwise",
        5,
        6,
        f_set_frame_size_and_position_pixelwise,
        ""
    ),
    S!(
        "set-frame-window-state-change",
        0,
        2,
        f_set_frame_window_state_change,
        ""
    ),
    S!(
        "frame-window-state-change",
        0,
        1,
        f_frame_window_state_change,
        ""
    ),
    S!("frame-after-make-frame", 2, 2, f_frame_after_make_frame, ""),
    S!(
        "frame--set-was-invisible",
        2,
        2,
        f_frame_set_was_invisible,
        ""
    ),
    S!("frame--z-order-lessp", 2, 2, f_true2, ""),
    S!("frame--face-hash-table", 0, 1, f_frame_face_hash_table, ""),
    S!("frame-font-cache", 0, 1, f_nil_checked, ""),
    S!("next-frame", 0, 2, f_next_frame, "Return the next frame after FRAME."),
    S!("previous-frame", 0, 2, f_previous_frame, "Return the previous frame before FRAME."),
    S!("old-selected-frame", 0, 0, f_old_selected_frame, ""),
    S!("old-selected-window", 0, 0, f_old_selected_window, ""),
    S!("raise-frame", 0, 1, f_raise_frame, ""),
    S!("lower-frame", 0, 1, f_lower_frame, ""),
    S!("make-frame-visible", 0, 1, f_make_frame_visible, ""),
    S!("make-frame-invisible", 0, 2, f_make_frame_invisible, ""),
    S!("iconify-frame", 0, 1, f_iconify_frame, ""),
    S!("x-focus-frame", 1, 2, f_x_focus_frame, ""),
    S!("redirect-frame-focus", 1, 2, f_redirect_frame_focus, ""),
    S!("reconsider-frame-fonts", 1, 1, f_reconsider_frame_fonts, ""),
    S!("frame--list-z-order", 0, 1, f_frame_list, ""),
    S!("tty-frame-list-z-order", 0, 1, f_tty_frame_list_z_order, ""),
    S!("tty-frame-restack", 2, 3, f_tty_frame_restack, ""),
    S!("tty-frame-at", 2, 2, f_tty_frame_at, ""),
    S!("tty-frame-edges", 0, 2, f_tty_frame_edges, ""),
    S!("tty-frame-geometry", 0, 1, f_tty_frame_geometry, ""),
    S!("make-terminal-frame", 1, 1, f_make_terminal_frame, ""),
    S!(
        "redirect-debugging-output",
        1,
        2,
        f_redirect_debugging_output,
        ""
    ),
    S!("search-emacs-glossary", 0, 0, f_search_emacs_glossary, ""),
    S!("tty-display-color-p", 0, 1, f_tty_color_p, ""),
    S!(
        "tty-display-color-cells",
        0,
        1,
        f_tty_colors,
        "Number of tty colors."
    ),
    // GNU tty_display_*: no arg decoding — always pixel width/height.
    S!("tty-display-pixel-width", 0, 1, f_tty_px_width, ""),
    S!("tty-display-pixel-height", 0, 1, f_tty_px_height, ""),
    S!("tty-type", 0, 1, f_tty_type, "Terminal type name."),
    S!("tty-top-frame", 0, 1, f_tty_top_frame, ""),
    S!(
        "tty-no-underline",
        0,
        1,
        f_tty_no_underline,
        "Declare that TERMINAL does not support plain underlining."
    ),
    S!(
        "tty-suppress-bold-inverse-default-colors",
        1,
        1,
        f_tty_suppress_bold_inverse_default_colors,
        "Suppress bold for inverse default colors on text terminals."
    ),
    S!("controlling-tty-p", 0, 1, f_controlling_tty_p, ""),
    S!("terminal-live-p", 1, 1, f_terminal_live_p, ""),
    S!("terminal-list", 0, 0, f_terminal_list, ""),
    S!("terminal-name", 0, 1, f_terminal_name, ""),
    S!("terminal-parameter", 2, 2, f_terminal_parameter, ""),
    S!("terminal-parameters", 0, 1, f_terminal_parameters, ""),
    S!("set-terminal-parameter", 3, 3, f_set_terminal_parameter, ""),
    // `terminal-id' does not exist in GNU.
    S!("delete-terminal", 0, 2, f_delete_terminal, ""),
    S!("suspend-tty", 0, 1, f_suspend_tty, ""),
    S!("resume-tty", 0, 1, f_resume_tty, ""),
    S!("tty--output-buffer-size", 0, 1, f_tty_output_buffer_size, ""),
    S!(
        "tty--set-output-buffer-size",
        1,
        2,
        f_tty_set_output_buffer_size,
        ""
    ),
    S!("tty-find-type", 2, 2, f_tty_find_type, ""),
    S!(
        "innermost-minibuffer-p",
        0,
        1,
        f_innermost_minibuffer_p,
        "t if BUFFER is the most nested active minibuffer."
    ),
    S!(
        "minibuffer-innermost-command-loop-p",
        0,
        1,
        f_minibuffer_innermost_command_loop_p,
        "t if BUFFER is a minibuffer at the current command loop level."
    ),
    S!(
        "display-supports-face-attributes-p",
        1,
        2,
        f_display_supports_face_attributes_p,
        ""
    ),
    S!(
        "run-window-configuration-change-hook",
        0,
        1,
        f_run_window_configuration_change_hook,
        ""
    ),
    S!(
        "run-window-scroll-functions",
        0,
        1,
        f_run_window_scroll_functions,
        ""
    ),
    S!("set-window-new-total", 2, 3, f_set_window_new_total, ""),
    S!("set-window-new-normal", 1, 2, f_set_window_new_normal, ""),
    S!("set-window-new-pixel", 2, 3, f_set_window_new_pixel, ""),
    S!(
        "set-window-combination-limit",
        2,
        2,
        f_set_window_combination_limit,
        ""
    ),
    S!(
        "set-window-next-buffers",
        2,
        2,
        f_set_window_next_buffers,
        ""
    ),
    S!(
        "set-window-prev-buffers",
        2,
        2,
        f_set_window_prev_buffers,
        ""
    ),
    S!(
        "force-window-update",
        0,
        1,
        f_force_window_update,
        "Force all windows to be updated on next redisplay.\nIf OBJECT is a window, update that window.  If OBJECT is a buffer or\nbuffer name, update windows displaying that buffer."
    ),
    S!(
        "resize-mini-window-internal",
        1,
        1,
        f_resize_mini_window_internal,
        ""
    ),
];

fn f_nil(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::Nil)
}

fn f_display_supports_face_attributes_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let attributes = arg(&a, 0);
    // This is a predicate: malformed attributes and unresolved display
    // names mean that the requested attributes are not supported.  Check
    // the attributes before resolving DISPLAY, as GNU does, and treat an
    // unresolved display-name string as unsupported.
    let Ok(items) = attributes.list_to_vec() else {
        return Ok(Value::Nil);
    };
    let display = arg(&a, 1);
    if matches!(display, Value::Str(_)) {
        return Ok(Value::Nil);
    }
    let frame = crate::lisp::builtins::misc::decode_display(i, &display)?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        let terminal = Value::Frame(frame.clone());
        let capabilities = if let Some(index) = attached_tty::index(i, &terminal) {
            Some(i.attached_terminals[index].face_capabilities)
        } else {
            local_terminal(i, &terminal).map(|tty| tty.face_capabilities)
        };
        return Ok(Value::from_bool(capabilities.is_some_and(|capabilities| {
            crate::frontend::tty_face_attributes_supported(i, &frame, &items, capabilities)
        })));
    }
    Ok(Value::from_bool(
        crate::frontend::gui_face_attributes_supported(i, &frame, &attributes),
    ))
}

/// nil result, but the optional arg is still decode_live_frame-checked
/// like GNU (font-family-list, frame-font-cache, ...).
fn f_nil_checked(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _ = crate::editor::frame_live(i, &arg(&a, 0))?;
    Ok(Value::Nil)
}

fn f_other_window_for_scrolling(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    super::other_window_for_scrolling(i).map(Value::Window)
}

fn f_suspend_tty(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    want_terminal_live(i, &terminal)?;
    attached_tty::set_suspended(i, &terminal, true)
}

fn f_resume_tty(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    want_terminal_live(i, &terminal)?;
    attached_tty::set_suspended(i, &terminal, false)
}

fn f_delete_terminal(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    if attached_tty::index(i, &terminal).is_some() {
        return attached_tty::delete(i, &terminal);
    }
    // GNU batch: deleting the sole live terminal is an error; a
    // non-terminal arg is quietly ignored (nil).
    match a.first() {
        None | Some(Value::Nil) => {
            Err(i.error("Attempt to delete the sole active display terminal"))
        }
        Some(v) if is_terminal(i, v) => {
            Err(i.error("Attempt to delete the sole active display terminal"))
        }
        _ => Ok(Value::Nil),
    }
}

fn f_force_window_update(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let buffer = match a.first() {
        None | Some(Value::Nil) => None,
        Some(Value::Window(window)) => {
            let mut window = window.borrow_mut();
            if window.dead || window.horiz.is_some() {
                return Ok(Value::Nil);
            }
            window.redisplay_end = None;
            return Ok(Value::t());
        }
        Some(Value::Buffer(buffer)) => Some(buffer.borrow().id),
        Some(Value::Str(name)) => match i.buffers.by_name(&name.borrow()) {
            Some(id) => Some(id),
            None => return Ok(Value::Nil),
        },
        _ => return Ok(Value::Nil),
    };
    let mut updated = buffer.is_none();
    for frame in &i.frames {
        let frame = frame.borrow();
        for window in frame.windows.iter().chain(frame.minibuffer.iter()) {
            let mut window = window.borrow_mut();
            if buffer.is_none() || (!window.minibuffer && buffer == Some(window.buffer)) {
                window.redisplay_end = None;
                updated = true;
            }
        }
    }
    Ok(Value::from_bool(updated))
}

fn f_coordinates_in_window_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Fcoordinates_in_window_p:
    // CHECK_LIVE_WINDOW (window arg 1) runs BEFORE the coordinates cons
    // shape check — `wta window-live-p' on any non-live window.
    let window = win_live(i, &arg(&a, 1))?;
    let (x, y) = match &a[0] {
        Value::Cons(c) => {
            let cc = c.borrow();
            (cc.car.clone(), cc.cdr.clone())
        }
        other => return Err(i.wrong_type_mut("consp", other)),
    };
    let Some(frame) = frame_of_window(i, &window) else {
        return Ok(Value::Nil);
    };
    if super::ns_frame::has_native_layout(&frame) {
        return native_coordinates_in_window(i, &frame, &window, &x, &y);
    }
    let graphical = crate::editor::frame_is_graphical(i, &frame);
    let (minibuffer, leaf, margins, fringes) = {
        let window = window.borrow();
        (window.minibuffer, window.horiz.is_none(), window.margins, window.fringes)
    };
    let (x, y, bounds) = if graphical {
        let (Value::Int(x), Value::Int(y)) = (x, y) else {
            return Ok(Value::Nil);
        };
        let shift = crate::editor::fmenu_shift(&frame.borrow());
        let chrome = crate::frontend::frame_chrome_rows(i, &frame, frame.borrow().height);
        let window = window.borrow();
        let top = window.top.saturating_add(chrome.top_rows).saturating_sub(shift) as i128;
        (
            x,
            y,
            (window.left as i128, top, (window.left + window.width) as i128,
             top + window.height as i128),
        )
    } else {
        (coordinate_pixels(i, &x, 1)?, coordinate_pixels(i, &y, 1)?,
         window_pixel_edges_in_frame(i, &frame, &window))
    };
    if !contains_pixel(bounds, x, y) {
        return Ok(Value::Nil);
    }
    let (left, top, right, bottom) = bounds;
    let (width, height) = ((right - left) as usize, (bottom - top) as usize);
    let (x_from_window, y_from_window) = ((x - left) as usize, (y - top) as usize);

    let char_width = crate::editor::frame_char_width(i, &frame).max(1);
    let char_height = crate::editor::frame_char_height(i, &frame).max(1);
    let (scroll_width, vertical_scroll_side, scroll_height, horizontal_scroll_side, _) =
        window_scroll_bar_settings(i, &window);
    let scroll_columns = if vertical_scroll_side.is_some() {
        scroll_width.unwrap_or(0).div_ceil(char_width).min(width)
    } else {
        0
    };
    let left_scroll = if vertical_scroll_side == Some(true) {
        scroll_columns
    } else {
        0
    };
    let right_scroll = if vertical_scroll_side == Some(false) {
        scroll_columns
    } else {
        0
    };
    let (header, tab, mode) = if leaf && !minibuffer {
        (
            window_format_line_height(i, &window, "header-line-format")?,
            window_format_line_height(i, &window, "tab-line-format")?,
            window_mode_line_height(i, &window)?,
        )
    } else {
        (0, 0, 0)
    };
    if y_from_window < tab {
        return Ok(Value::Sym(i.q("tab-line")));
    }
    if y_from_window < tab.saturating_add(header) {
        return Ok(Value::Sym(i.q("header-line")));
    }
    let scroll_rows = if horizontal_scroll_side.is_some() {
        scroll_height.unwrap_or(0).div_ceil(char_height).min(height)
    } else {
        0
    };
    let bottom_divider_rows = if !minibuffer && crate::editor::frame_is_graphical(i, &frame) {
        crate::editor::frame_parameter_positive_size(i, &frame, "bottom-divider-width", 0)
            .div_ceil(char_height)
            .min(height)
    } else {
        0
    };
    let mode_line_start = height.saturating_sub(mode.saturating_add(bottom_divider_rows));
    let scroll_bar_start = mode_line_start.saturating_sub(scroll_rows);
    if bottom_divider_rows > 0 && y_from_window >= height.saturating_sub(bottom_divider_rows) {
        return Ok(Value::Sym(i.q("bottom-divider")));
    }
    if y_from_window >= scroll_bar_start && y_from_window < mode_line_start {
        return Ok(Value::Nil);
    }
    if mode > 0 && y_from_window >= mode_line_start {
        return Ok(Value::Sym(i.q("mode-line")));
    }

    if !graphical && x_from_window + 1 == width && has_window_neighbor(&window, true) {
        return Ok(Value::Sym(i.q("vertical-line")));
    }
    let parameters = frame.borrow().params.clone();
    let default_left_fringe = if graphical {
        crate::frontend::frame_fringe_pixels(i, &parameters, "left-fringe")
    } else {
        0
    };
    let default_right_fringe = if graphical {
        crate::frontend::frame_fringe_pixels(i, &parameters, "right-fringe")
    } else {
        0
    };
    let (left_fringe_pixels, right_fringe_pixels) = fringes
        .map(|(left, right, _, _)| {
            (
                left.unwrap_or(default_left_fringe),
                right.unwrap_or(default_right_fringe),
            )
        })
        .unwrap_or((default_left_fringe, default_right_fringe));
    let available_width = width.saturating_sub(left_scroll.saturating_add(right_scroll));
    let left_fringe = left_fringe_pixels
        .div_ceil(char_width)
        .min(available_width.saturating_sub(1));
    let right_fringe = right_fringe_pixels
        .div_ceil(char_width)
        .min(available_width.saturating_sub(left_fringe.saturating_add(1)));
    let after_fringes = available_width.saturating_sub(left_fringe.saturating_add(right_fringe));
    let left_margin = margins.0.min(after_fringes.saturating_sub(1));
    let right_margin = margins
        .1
        .min(after_fringes.saturating_sub(left_margin.saturating_add(1)));
    let text_left = left_scroll
        .saturating_add(left_fringe)
        .saturating_add(left_margin);
    let text_right = width
        .saturating_sub(right_scroll)
        .saturating_sub(right_fringe)
        .saturating_sub(right_margin);
    if x_from_window < left_scroll || x_from_window >= width.saturating_sub(right_scroll) {
        return Ok(Value::Nil);
    }
    if x_from_window < left_scroll.saturating_add(left_fringe) {
        return Ok(Value::Sym(i.q("left-fringe")));
    }
    if x_from_window < text_left {
        return Ok(Value::Sym(i.q("left-margin")));
    }
    if x_from_window >= text_right {
        if x_from_window < text_right.saturating_add(right_margin) {
            return Ok(Value::Sym(i.q("right-margin")));
        }
        return Ok(Value::Sym(i.q("right-fringe")));
    }
    Ok(Value::cons(
        Value::Int(x_from_window.saturating_sub(text_left) as i128),
        Value::Int(y_from_window as i128),
    ))
}

fn coordinate_pixels(i: &mut Interp, value: &Value, unit: i128) -> Result<i128, Flow> {
    match value {
        Value::Int(n) => Ok(n.saturating_mul(unit)),
        Value::Float(n) => Ok((**n * unit as f64) as i128),
        Value::BigInt(n) => Ok(n.to_i128().unwrap_or(i128::MAX).saturating_mul(unit)),
        other => Err(i.wrong_type_mut("numberp", other)),
    }
}

fn native_coordinates_in_window(
    i: &mut Interp,
    frame: &FrameRef,
    window: &WindowRef,
    x: &Value,
    y: &Value,
) -> EvalResult {
    let column = crate::editor::frame_char_width(i, frame).max(1) as i128;
    let line = crate::editor::frame_char_height(i, frame).max(1) as i128;
    let (x, y) = (coordinate_pixels(i, x, column)?, coordinate_pixels(i, y, line)?);
    let edges = window_pixel_edges_in_frame(i, frame, window);
    if !contains_pixel(edges, x, y) {
        return Ok(Value::Nil);
    }
    let geometry = NativeWindowGeometry::new(i, frame, window, edges)?;
    match geometry.area_at(x, y) {
        Some(MouseArea::VerticalScrollBar | MouseArea::HorizontalScrollBar) => Ok(Value::Nil),
        Some(area) => Ok(area.symbol(i)),
        None => {
            let cells = |pixels, unit| {
                if pixels % unit == 0 {
                    Value::Int(pixels / unit)
                } else {
                    Value::float(pixels as f64 / unit as f64)
                }
            };
            Ok(Value::cons(
                cells(x - geometry.body.text_edges.0, column),
                cells(y - edges.1, line),
            ))
        }
    }
}

fn contains_pixel((left, top, right, bottom): (i128, i128, i128, i128), x: i128, y: i128) -> bool {
    x >= left && x < right && y >= top && y < bottom
}

struct NativeWindowGeometry {
    edges: (i128, i128, i128, i128),
    body: GridWindowTextPixels,
    cell_width: i128,
    line_height: i128,
    margins: (i128, i128),
    fringes_outside_margins: bool,
    tab_bottom: i128,
    header_bottom: i128,
    mode_top: i128,
    right_divider: i128,
    bottom_divider: i128,
    vertical_scroll_side: Option<bool>,
    right_neighbor: bool,
}

impl NativeWindowGeometry {
    fn new(
        i: &mut Interp,
        frame: &FrameRef,
        window: &WindowRef,
        edges: (i128, i128, i128, i128),
    ) -> Result<Self, Flow> {
        let (left, top, right, bottom) = edges;
        let cell_width = super::frame_char_width(i, frame).max(1) as i128;
        let line_height = super::frame_char_height(i, frame).max(1) as i128;
        let (header, tab, mode) = window_line_decorations(i, window)?;
        let (right_divider, bottom_divider) = window_divider_widths(i, frame, window);
        let (scroll_width, vertical, scroll_height, horizontal, _) =
            window_scroll_bar_settings(i, window);
        let scroll_width = scroll_width.unwrap_or(0) as i128;
        let scroll_height = scroll_height.unwrap_or(0) as i128;
        let tab_bottom = top + tab as i128 * line_height;
        let header_bottom = tab_bottom + header as i128 * line_height;
        let mode_top = bottom - bottom_divider as i128 - mode as i128 * line_height;
        let data = window.borrow();
        let frame = frame.borrow();
        let (fringe_left, fringe_right, fringes_outside_margins, _) =
            data.fringes.unwrap_or((None, None, false, false));
        let fringes = (
            fringe_left.unwrap_or_else(|| {
                crate::frontend::frame_fringe_pixels(i, &frame.params, "left-fringe")
            }) as i128,
            fringe_right.unwrap_or_else(|| {
                crate::frontend::frame_fringe_pixels(i, &frame.params, "right-fringe")
            }) as i128,
        );
        let margins = (
            data.margins.0 as i128 * cell_width,
            data.margins.1 as i128 * cell_width,
        );
        let body = GridWindowTextPixels::new(
            left,
            (
                left + if vertical == Some(true) {
                    scroll_width
                } else {
                    0
                },
                header_bottom
                    + if horizontal == Some(true) {
                        scroll_height
                    } else {
                        0
                    },
                right
                    - right_divider as i128
                    - if vertical == Some(false) {
                        scroll_width
                    } else {
                        0
                    },
                mode_top
                    - if horizontal == Some(false) {
                        scroll_height
                    } else {
                        0
                    },
            ),
            fringes,
            margins,
            fringes_outside_margins,
        );
        Ok(Self {
            edges,
            body,
            cell_width,
            line_height,
            margins,
            fringes_outside_margins,
            tab_bottom,
            header_bottom,
            mode_top,
            right_divider: right_divider as i128,
            bottom_divider: bottom_divider as i128,
            vertical_scroll_side: vertical,
            right_neighbor: has_window_neighbor(window, true),
        })
    }

    /// The caller has already found the window containing the point.
    fn area_at(&self, x: i128, y: i128) -> Option<MouseArea> {
        let (left, _, right, bottom) = self.edges;
        if y >= bottom - self.bottom_divider {
            return Some(MouseArea::BottomDivider);
        }
        if x >= right - self.right_divider {
            return Some(MouseArea::RightDivider);
        }
        let decoration = if y >= self.mode_top {
            Some(MouseArea::ModeLine)
        } else if y < self.tab_bottom {
            Some(MouseArea::TabLine)
        } else if y < self.header_bottom {
            Some(MouseArea::HeaderLine)
        } else {
            None
        };
        if let Some(decoration) = decoration {
            let grabbable_edge = self.right_divider == 0
                && if self.vertical_scroll_side == Some(true) {
                    left > 0 && x - left < self.cell_width
                } else {
                    self.right_neighbor && right - x < self.cell_width
                };
            return Some(if grabbable_edge {
                MouseArea::VerticalLine
            } else {
                decoration
            });
        }
        let (body_left, body_top, body_right, body_bottom) = self.body.bounds;
        if y < body_top || y >= body_bottom {
            return Some(MouseArea::HorizontalScrollBar);
        }
        if x < body_left || x >= body_right {
            return Some(MouseArea::VerticalScrollBar);
        }
        if self.vertical_scroll_side.is_none()
            && self.right_divider == 0
            && self.right_neighbor
            && right - 1 - x < self.cell_width
        {
            return Some(MouseArea::VerticalLine);
        }
        self.body.area_at_x(x)
    }
}

pub(super) fn native_pos_visible_in_window(
    i: &mut Interp,
    frame: &FrameRef,
    window: &WindowRef,
    position: Option<usize>,
    partially: bool,
) -> EvalResult {
    let _automatic_compositions = crate::frontend::prepare_window_automatic_compositions(i, window)?;
    let edges = window_pixel_edges_in_frame(i, frame, window);
    let geometry = NativeWindowGeometry::new(i, frame, window, edges)?;
    let (_, text_top, _, text_bottom) = geometry.body.bounds;
    let text_height = text_bottom - text_top;
    if text_height <= 0 {
        return Ok(Value::Nil);
    }
    let (buffer_id, vscroll) = {
        let window = window.borrow();
        (window.buffer, window.vscroll as i128)
    };
    let text_geometry = crate::frontend::window_text_geometry(i, window, true);
    let heights = text_geometry.as_ref().map(|geometry| geometry.position_heights());
    let line_height = geometry.line_height;
    let position = if let Some(position) = position {
        position
    } else {
        let last_pixel = text_height + vscroll - 1;
        let last_row = heights
            .as_ref()
            .and_then(|heights| {
                let mut end = 0i128;
                heights.iter().position(|height| {
                    end += *height as i128;
                    end > last_pixel
                })
            })
            .unwrap_or((last_pixel / line_height) as usize);
        let Some(end) = i.buffers.get(buffer_id).map(|buffer| buffer.borrow().zv) else {
            return Ok(Value::Nil);
        };
        crate::frontend::position_at_display_cell(i, window, last_row, Some(0), false).unwrap_or(end)
    };
    let displayed_glyph = text_geometry.as_ref().and_then(|geometry| {
        let rows = &geometry.glyph_positions;
        rows.iter().find_map(|row| {
            row.visual_glyph_at_position(position).map(|glyph| (row.row, glyph))
        }).or_else(|| {
            // A skipped visual row can shift later ordinary rows away from
            // the row numbers returned by the logical display-cell lookup.
            if !rows.iter().any(|row| row.has_visual_source_positions()) {
                return None;
            }
            rows.iter().rev().find_map(|row| {
                row.glyph_at_position(position).map(|glyph| (row.row, glyph))
            })
        })
    });
    let display_cell = displayed_glyph.map(|(row, _)| (row, 0))
        .or_else(|| crate::frontend::position_display_cell(i, window, position, true));
    let Some((row, column)) = display_cell
    else {
        return Ok(Value::Nil);
    };
    let (offset, height) = heights
        .as_ref()
        .and_then(|heights| {
            let height = *heights.get(row)? as i128;
            let offset = heights[..row]
                .iter()
                .map(|height| *height as i128)
                .sum::<i128>();
            Some((offset, height))
        })
        .unwrap_or((row as i128 * line_height, line_height));
    let top = text_top + offset - vscroll;
    let bottom = top + height;
    let visible_top = top.max(text_top);
    let visible_bottom = bottom.min(text_bottom);
    if visible_bottom <= visible_top {
        return Ok(Value::Nil);
    }
    let cut_top = visible_top - top;
    let cut_bottom = bottom - visible_bottom;
    let clipped = cut_top != 0 || cut_bottom != 0;
    if !partially {
        return Ok(Value::from_bool(!clipped));
    }
    let display_width = super::win_body_width(i, window);
    let numbering = crate::frontend::line_number_display_settings(i, buffer_id, display_width);
    let text_width = geometry.body.text_edges.1 - geometry.body.text_edges.0;
    let cell_width = geometry.cell_width;
    let first_hidden_column = (text_width + cell_width - 1) / cell_width;
    let glyph = displayed_glyph.map(|(_, glyph)| glyph).or_else(|| text_geometry.as_ref().and_then(|geometry| {
        geometry.glyph_positions.iter().find(|metrics| metrics.row == row)?.glyph_at_position(position)
    }));
    let x = glyph.map_or_else(
        || (numbering.gutter as i128 + column).min(first_hidden_column) * cell_width,
        |glyph| glyph.x,
    );
    let y = glyph.map_or(visible_top, |glyph| {
        let y = top + glyph.y_offset;
        if glyph.y_offset < 0 && top >= text_top { y } else { y.max(text_top) }
    });
    let mut fields = vec![Value::Int(x), Value::Int(y - edges.1)];
    if clipped {
        fields.extend([
            Value::Int(cut_top),
            Value::Int(cut_bottom),
            Value::Int(visible_bottom - visible_top),
            Value::Int(row as i128),
        ]);
    }
    Ok(Value::list(fields))
}

fn window_point_display_row(i: &Interp, window: &WindowRef) -> Option<usize> {
    let data = window.borrow();
    let position = if sel_window(i).is_some_and(|selected| Rc::ptr_eq(&selected, window)) {
        i.buffers.get(data.buffer)?.borrow().point()
    } else {
        data.point()
    };
    drop(data);
    crate::frontend::position_display_cell(i, window, position, true).map(|(row, _)| row)
}

pub(crate) fn reveal_clipped_cursor_lines(i: &mut Interp, windows: &[WindowRef]) {
    for window in windows {
        let (buffer_id, vscroll) = {
            let data = window.borrow();
            (data.buffer, data.vscroll)
        };
        if vscroll == 0 {
            continue;
        }
        let preference =
            crate::frontend::buffer_setting(i, "make-cursor-line-fully-visible", buffer_id);
        if preference.is_nil() {
            continue;
        }
        let Some(frame) = frame_of_window(i, window).filter(super::ns_frame::has_native_layout)
        else {
            continue;
        };
        let rows = crate::frontend::window_text_pixel_rows(i, window);
        let Some(row) = window_point_display_row(i, window) else {
            continue;
        };
        let default_height = super::frame_char_height(i, &frame);
        let (offset, height) = rows
            .as_ref()
            .and_then(|(_, heights)| {
                let height = *heights.get(row)?;
                let offset = heights[..row].iter().sum();
                Some((offset, height))
            })
            .unwrap_or((row.saturating_mul(default_height), default_height));
        let Ok((_, top, _, bottom)) = super::native_window_pixel_bounds(i, &frame, window, true)
        else {
            continue;
        };
        if offset >= vscroll || height as i128 >= bottom - top {
            continue;
        }
        if crate::lisp::builtins::data::functionp_val(i, &preference)
            && !i
                .apply(&preference, vec![Value::Window(window.clone())])
                .is_ok_and(|result| result.truthy())
        {
            continue;
        }
        let mut data = window.borrow_mut();
        if data.buffer == buffer_id && data.vscroll == vscroll {
            data.vscroll = 0;
        }
    }
}

pub(crate) fn native_point_line_pixel_height(
    i: &Interp,
    frame: &FrameRef,
    window: &WindowRef,
) -> Option<usize> {
    let row = window_point_display_row(i, window)?;
    Some(
        crate::frontend::window_text_pixel_rows(i, window)
            .and_then(|(_, heights)| heights.get(row).copied())
            .unwrap_or_else(|| super::frame_char_height(i, frame)),
    )
}

pub(crate) fn native_window_line_height(
    i: &mut Interp,
    frame: &FrameRef,
    window: &WindowRef,
    line: &Value,
) -> EvalResult {
    if !window_display_is_current(i, window) {
        return Ok(Value::Nil);
    }

    let _automatic_compositions = crate::frontend::prepare_window_automatic_compositions(i, window)?;
    let edges = window_pixel_edges_in_frame(i, frame, window);
    let geometry = NativeWindowGeometry::new(i, frame, window, edges)?;
    let normal_height = geometry.line_height;
    let nominal_mode_height = edges.3 - geometry.bottom_divider - geometry.mode_top;
    let (tab_height, header_height, mode_height) =
        line_decoration_pixels(i, frame, window, &geometry);
    let top_lines_height = tab_height + header_height;
    let text_bottom = geometry.body.bounds.3 - edges.1 + nominal_mode_height - mode_height;
    let line_info = |height, row, y, off_bottom| {
        Value::list(
            [height, row, y, off_bottom]
                .into_iter()
                .map(Value::Int)
                .collect(),
        )
    };
    for (label, height, y) in [
        ("header-line", header_height, 0),
        ("tab-line", tab_height, 0),
        ("mode-line", mode_height, top_lines_height + text_bottom),
    ] {
        if i.q_soft(label).is_some_and(|symbol| i.sym_is(line, symbol)) {
            return Ok(if height > 0 {
                line_info(height, 0, y, 0)
            } else {
                Value::Nil
            });
        }
    }

    let text_top = top_lines_height + (geometry.body.bounds.1 - geometry.header_bottom)
        - window.borrow().vscroll as i128;
    let max_height = text_bottom - text_top;
    if max_height <= 0 {
        return Ok(Value::Nil);
    }
    let heights = crate::frontend::window_text_pixel_rows(i, window)
        .map(|(_, heights)| heights)
        .unwrap_or_default();
    let mut available = max_height;
    let mut complete_rows = 0usize;
    for height in &heights {
        if available <= *height as i128 {
            break;
        }
        available -= *height as i128;
        complete_rows += 1;
    }
    let last_row = complete_rows as i128
        + if complete_rows == heights.len() {
            (available - 1) / normal_height
        } else {
            0
        };
    let (row, reported_row) = if line.is_nil() {
        let Some(row) = window_point_display_row(i, window) else {
            return Ok(Value::Nil);
        };
        let decorations = i128::from(header_height != 0) + i128::from(tab_height != 0);
        (row as i128, row as i128 + decorations)
    } else {
        let line = crate::lisp::builtins::want_fixnum(i, line)?;
        let row = if line < 0 {
            last_row + line + 1
        } else {
            line.min(last_row)
        };
        (row, row)
    };
    if !(0..=last_row).contains(&row) {
        return Ok(Value::Nil);
    }
    let row = row as usize;
    let measured = row.min(heights.len());
    let y = text_top
        + heights[..measured]
            .iter()
            .map(|height| *height as i128)
            .sum::<i128>()
        + (row - measured) as i128 * normal_height;
    let height = heights
        .get(row)
        .map_or(normal_height, |height| *height as i128);
    let off_bottom = (y + height - text_bottom).max(0);
    Ok(line_info(
        height + y.min(0) - off_bottom,
        reported_row,
        y,
        off_bottom,
    ))
}

fn window_display_is_current(i: &Interp, window: &WindowRef) -> bool {
    let data = window.borrow();
    data.redisplay_end.is_some_and(|(buffer, tick, start, _)| {
        buffer == data.buffer
            && start == data.start()
            && i.buffers
                .get(buffer)
                .is_some_and(|buffer| buffer.borrow().text.mod_tick.get() == tick)
    })
}

pub(crate) fn native_fully_visible_text_rows(
    i: &mut Interp,
    frame: &FrameRef,
    window: &WindowRef,
) -> Result<i128, Flow> {
    let _automatic_compositions = crate::frontend::prepare_window_automatic_compositions(i, window)?;
    let edges = window_pixel_edges_in_frame(i, frame, window);
    let geometry = NativeWindowGeometry::new(i, frame, window, edges)?;
    let nominal_mode_height = edges.3 - geometry.bottom_divider - geometry.mode_top;
    let (tab, header, mode) = line_decoration_pixels(i, frame, window, &geometry);
    let text_top = tab + header + geometry.body.bounds.1 - geometry.header_bottom;
    let text_bottom = geometry.body.bounds.3 - edges.1 + nominal_mode_height - mode;
    let vscroll = window.borrow().vscroll as i128;
    let mut remaining = (text_bottom - text_top + vscroll).max(0);
    let heights = crate::frontend::window_text_pixel_rows(i, window)
        .map(|(_, heights)| heights)
        .unwrap_or_default();
    let mut rows = 0;
    for height in heights {
        if height as i128 > remaining {
            return Ok((rows - i128::from(vscroll > 0)).max(0));
        }
        remaining -= height as i128;
        rows += 1;
    }
    Ok((rows + remaining / geometry.line_height - i128::from(vscroll > 0)).max(0))
}

fn line_decoration_pixels(
    i: &Interp,
    frame: &FrameRef,
    window: &WindowRef,
    geometry: &NativeWindowGeometry,
) -> (i128, i128, i128) {
    let height = |face| native_line_face_height(i, frame, face).unwrap_or(geometry.line_height);
    let tab = if geometry.tab_bottom > geometry.edges.1 {
        height("tab-line")
    } else {
        0
    };
    let header = if geometry.header_bottom > geometry.tab_bottom {
        height("header-line")
    } else {
        0
    };
    let mode = if geometry.edges.3 - geometry.bottom_divider > geometry.mode_top {
        let active = sel_window(i).is_some_and(|selected| Rc::ptr_eq(&selected, window));
        height(if active {
            "mode-line-active"
        } else {
            "mode-line-inactive"
        })
    } else {
        0
    };
    (tab, header, mode)
}

/// Shared buffer-arg resolution for the minibuffer predicates: nil →
/// current buffer; a string name resolves via `get_buffer' (nil when
/// absent — both predicates return nil for it); anything else is
/// CHECK_BUFFER'd.
fn minibuf_arg_id(i: &mut Interp, a: &crate::lisp::Argv) -> Result<usize, Flow> {
    match a.get(0) {
        None | Some(Value::Nil) => Ok(i.current_buffer),
        Some(v) => match i.buffer_id_of(v) {
            Some(id) => Ok(id),
            None if matches!(v, Value::Str(_)) => Ok(usize::MAX),
            None => Err(i.wrong_type_mut("bufferp", v)),
        },
    }
}

fn f_innermost_minibuffer_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Finnermost_minibuffer_p: EQ (buffer, car (nthcdr
    // (minibuf_level, Vminibuffer_list))).
    let id = minibuf_arg_id(i, &a)?;
    let depth = i.minibuf_level.max(0) as usize;
    Ok(Value::from_bool(
        id != usize::MAX && i.minibuf_list.get(depth) == Some(&id),
    ))
}

fn f_minibuffer_innermost_command_loop_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Fminibuffer_innermost_command_loop_p: an active minibuffer
    // (depth 1..=minibuf_level) whose Vcommand_loop_level_list entry
    // equals the current command_loop_level (remacs `recursion_depth').
    let id = minibuf_arg_id(i, &a)?;
    let hi = i.minibuf_level.max(0) as usize;
    for d in 1..=hi {
        if i.minibuf_list.get(d) == Some(&id) {
            let cll = i.minibuf_cll.get(d).copied().unwrap_or(0);
            return Ok(Value::from_bool(cll == i.recursion_depth));
        }
    }
    Ok(Value::Nil)
}

fn f_false(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_nil(i, a)
}

fn f_t(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::t())
}

fn f_true2(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_t(i, a)
}

fn frame_metric_target(i: &mut Interp, value: &Value) -> Result<FrameRef, Flow> {
    match value {
        Value::Nil => sel_frame(i).ok_or_else(|| i.error("No frame")),
        Value::Frame(frame) => Ok(frame.clone()),
        other => Err(i.wrong_type_mut("framep", other)),
    }
}

fn f_frame_char_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_metric_target(i, &arg(&a, 0))?;
    Ok(Value::Int(
        crate::editor::frame_char_width(i, &frame) as i128
    ))
}

fn f_frame_char_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_metric_target(i, &arg(&a, 0))?;
    Ok(Value::Int(
        crate::editor::frame_char_height(i, &frame) as i128
    ))
}

/// `window-scroll-bars' — window-live-p check; batch GNU reports
/// (WIDTH COLS VT HEIGHT LINES HT PERSISTENT) = (nil 0 t nil 0 t nil)
/// on a tty frame with no scroll bars.
fn frame_scroll_parameter(i: &Interp, frame: &FrameRef, name: &str) -> Option<Value> {
    let property = i.q_soft(name)?;
    let params = frame.borrow().params.clone();
    let mut rest = params;
    while let Value::Cons(cell) = rest {
        let pair = cell.borrow();
        let key = pair.car.clone();
        let value = pair.cdr.clone();
        drop(pair);
        let Value::Cons(value_cell) = value else {
            break;
        };
        let value = value_cell.borrow().car.clone();
        if matches!(key, Value::Sym(id) if id == property) {
            return Some(value);
        }
        rest = value_cell.borrow().cdr.clone();
    }
    None
}

fn scroll_side(i: &Interp, value: &Value, first: &str, second: &str) -> Option<bool> {
    match value {
        Value::Sym(symbol) => match i.symbol_name(*symbol).as_str() {
            name if name == first => Some(true),
            name if name == second => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn frame_vertical_scroll_side(i: &Interp, value: &Value) -> Option<bool> {
    match value {
        Value::Nil => None,
        Value::Sym(symbol) if matches!(i.symbol_name(*symbol).as_str(), "left" | "right") => {
            scroll_side(i, value, "left", "right")
        }
        _ => i
            .q_soft("default-frame-scroll-bars")
            .and_then(|symbol| scroll_side(i, &i.symbol_value(symbol), "left", "right")),
    }
}

fn frame_horizontal_scroll_side(value: &Value) -> Option<bool> {
    match value {
        Value::Nil => None,
        _ if value.truthy() => Some(false),
        _ => None,
    }
}

fn buffer_scroll_parameter(i: &Interp, window: &WindowRef, name: &str) -> Option<Value> {
    let symbol = i.q_soft(name)?;
    let buffer_id = window.borrow().buffer;
    i.buffer_local_toplevel_value(symbol, buffer_id)
        .or_else(|| i.default_toplevel_value(symbol))
}

fn buffer_vertical_scroll_side(
    i: &Interp,
    value: Option<&Value>,
    frame_default: Option<bool>,
) -> Option<bool> {
    match value {
        Some(Value::Nil) => None,
        Some(Value::Sym(symbol)) if i.symbol_name(*symbol) == "left" => Some(true),
        Some(Value::Sym(symbol)) if i.symbol_name(*symbol) == "right" => Some(false),
        _ => frame_default,
    }
}

fn buffer_horizontal_scroll_side(
    i: &Interp,
    value: Option<&Value>,
    frame_default: Option<bool>,
) -> Option<bool> {
    match value {
        Some(Value::Nil) => None,
        Some(Value::Sym(symbol)) if i.symbol_name(*symbol) == "bottom" => Some(false),
        _ => frame_default,
    }
}

fn buffer_vertical_scroll_type(i: &Interp, value: Option<&Value>) -> VerticalScrollBarType {
    match value {
        Some(Value::Nil) => VerticalScrollBarType::Disabled,
        Some(Value::Sym(symbol)) if i.symbol_name(*symbol) == "left" => VerticalScrollBarType::Left,
        Some(Value::Sym(symbol)) if i.symbol_name(*symbol) == "right" => {
            VerticalScrollBarType::Right
        }
        _ => VerticalScrollBarType::FrameDefault,
    }
}

fn buffer_horizontal_scroll_type(i: &Interp, value: Option<&Value>) -> HorizontalScrollBarType {
    match value {
        Some(Value::Nil) => HorizontalScrollBarType::Disabled,
        Some(Value::Sym(symbol)) if i.symbol_name(*symbol) == "bottom" => {
            HorizontalScrollBarType::Bottom
        }
        _ => HorizontalScrollBarType::FrameDefault,
    }
}

fn window_vertical_scroll_type_argument(
    i: &mut Interp,
    value: &Value,
) -> Result<VerticalScrollBarType, Flow> {
    match value {
        Value::Nil => Ok(VerticalScrollBarType::Disabled),
        Value::Sym(symbol) if i.symbol_name(*symbol) == "t" => {
            Ok(VerticalScrollBarType::FrameDefault)
        }
        Value::Sym(symbol) if i.symbol_name(*symbol) == "left" => Ok(VerticalScrollBarType::Left),
        Value::Sym(symbol) if i.symbol_name(*symbol) == "right" => Ok(VerticalScrollBarType::Right),
        _ => Err(i.wrong_type_mut("scroll-bar-type-p", value)),
    }
}

fn window_horizontal_scroll_type_argument(
    i: &mut Interp,
    value: &Value,
) -> Result<HorizontalScrollBarType, Flow> {
    match value {
        Value::Nil => Ok(HorizontalScrollBarType::Disabled),
        Value::Sym(symbol) if i.symbol_name(*symbol) == "t" => {
            Ok(HorizontalScrollBarType::FrameDefault)
        }
        Value::Sym(symbol) if i.symbol_name(*symbol) == "bottom" => {
            Ok(HorizontalScrollBarType::Bottom)
        }
        _ => Err(i.wrong_type_mut("scroll-bar-type-p", value)),
    }
}

pub(crate) fn window_scroll_bar_settings(
    i: &Interp,
    window: &WindowRef,
) -> (
    Option<usize>,
    Option<bool>,
    Option<usize>,
    Option<bool>,
    bool,
) {
    let stored = window.borrow().scroll_bars;
    let frame = frame_of_window(i, window);
    let graphical = frame
        .as_ref()
        .is_some_and(|frame| crate::editor::frame_is_graphical(i, frame));
    let frame_vertical_width = match frame
        .as_ref()
        .and_then(|frame| frame_scroll_parameter(i, frame, "scroll-bar-width"))
    {
        Some(Value::Int(width)) => usize::try_from(width.max(0)).unwrap_or(usize::MAX),
        _ => 16,
    };
    let vertical_value = frame
        .as_ref()
        .and_then(|frame| frame_scroll_parameter(i, frame, "vertical-scroll-bars"))
        .unwrap_or_else(|| {
            i.q_soft("default-frame-scroll-bars")
                .map(|symbol| i.symbol_value(symbol))
                .unwrap_or(Value::Nil)
        });
    let frame_vertical_side = frame_vertical_scroll_side(i, &vertical_value);
    let vertical_scroll_value = buffer_scroll_parameter(i, window, "vertical-scroll-bar");
    let frame_horizontal_height = match frame
        .as_ref()
        .and_then(|frame| frame_scroll_parameter(i, frame, "scroll-bar-height"))
    {
        Some(Value::Int(height)) => usize::try_from(height.max(0)).unwrap_or(usize::MAX),
        _ => 8,
    };
    let frame_horizontal_side = frame_horizontal_scroll_side(
        &frame
            .as_ref()
            .and_then(|frame| frame_scroll_parameter(i, frame, "horizontal-scroll-bars"))
            .unwrap_or(Value::Nil),
    );
    let horizontal_scroll_value = buffer_scroll_parameter(i, window, "horizontal-scroll-bar");
    let buffer_vertical_side =
        buffer_vertical_scroll_side(i, vertical_scroll_value.as_ref(), frame_vertical_side);
    let buffer_horizontal_side =
        buffer_horizontal_scroll_side(i, horizontal_scroll_value.as_ref(), frame_horizontal_side);
    let buffer_vertical_width = buffer_scroll_parameter(i, window, "scroll-bar-width")
        .and_then(|value| match value {
            Value::Int(width) => Some(usize::try_from(width.max(0)).unwrap_or(usize::MAX)),
            _ => None,
        })
        .unwrap_or(frame_vertical_width);
    let buffer_horizontal_height = buffer_scroll_parameter(i, window, "scroll-bar-height")
        .and_then(|value| match value {
            Value::Int(height) => Some(usize::try_from(height.max(0)).unwrap_or(usize::MAX)),
            _ => None,
        })
        .unwrap_or(frame_horizontal_height);
    let settings = match stored {
        Some((width, vertical_type, height, horizontal_type, persistent)) => {
            let vertical_side = match vertical_type {
                VerticalScrollBarType::FrameDefault => frame_vertical_side,
                VerticalScrollBarType::Disabled => None,
                VerticalScrollBarType::Left => Some(true),
                VerticalScrollBarType::Right => Some(false),
            };
            let horizontal_side = match horizontal_type {
                HorizontalScrollBarType::FrameDefault => frame_horizontal_side,
                HorizontalScrollBarType::Disabled => None,
                HorizontalScrollBarType::Bottom => Some(false),
            };
            (
                Some(width.unwrap_or(frame_vertical_width)),
                vertical_side,
                Some(height.unwrap_or(frame_horizontal_height)),
                horizontal_side,
                persistent,
            )
        }
        None => (
            Some(buffer_vertical_width),
            buffer_vertical_side,
            Some(buffer_horizontal_height),
            buffer_horizontal_side,
            false,
        ),
    };
    if graphical {
        settings
    } else {
        (None, None, None, None, false)
    }
}

pub(super) fn f_window_scroll_bars(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let frame = frame_of_window(i, &window);
    let char_width = frame
        .as_ref()
        .map_or(1, |frame| crate::editor::frame_char_width(i, frame).max(1));
    let char_height = frame
        .as_ref()
        .map_or(1, |frame| crate::editor::frame_char_height(i, frame).max(1));
    let stored = window.borrow().scroll_bars;
    let graphical = frame
        .as_ref()
        .is_some_and(|frame| crate::editor::frame_is_graphical(i, frame));
    let (width, vertical, height, horizontal, persistent) = match stored {
        Some(stored) => stored,
        // GNU's TTY window has no scroll bars: report the frame defaults
        // and ignore buffer-local bar settings for this non-graphical view.
        None if !graphical => (
            None,
            VerticalScrollBarType::FrameDefault,
            None,
            HorizontalScrollBarType::FrameDefault,
            false,
        ),
        None => {
            let width = buffer_scroll_parameter(i, &window, "scroll-bar-width")
                .and_then(|value| match value {
                    Value::Int(width) => Some(usize::try_from(width.max(0)).unwrap_or(usize::MAX)),
                    _ => None,
                });
            let vertical = buffer_vertical_scroll_type(
                i,
                buffer_scroll_parameter(i, &window, "vertical-scroll-bar").as_ref(),
            );
            let height = buffer_scroll_parameter(i, &window, "scroll-bar-height")
                .and_then(|value| match value {
                    Value::Int(height) => {
                        Some(usize::try_from(height.max(0)).unwrap_or(usize::MAX))
                    }
                    _ => None,
                });
            let horizontal = buffer_horizontal_scroll_type(
                i,
                buffer_scroll_parameter(i, &window, "horizontal-scroll-bar").as_ref(),
            );
            (width, vertical, height, horizontal, false)
        }
    };
    let (effective_width, effective_vertical, effective_height, effective_horizontal, _) =
        window_scroll_bar_settings(i, &window);
    let cols = if effective_vertical.is_some() {
        effective_width
            .map(|width| width.div_ceil(char_width))
            .unwrap_or(0)
    } else {
        0
    };
    let lines = if effective_horizontal.is_some() {
        effective_height
            .map(|height| height.div_ceil(char_height))
            .unwrap_or(0)
    } else {
        0
    };
    Ok(Value::list(vec![
        width.map_or(Value::Nil, |width| Value::Int(width as i128)),
        Value::Int(cols as i128),
        match vertical {
            VerticalScrollBarType::FrameDefault => Value::t(),
            VerticalScrollBarType::Disabled => Value::Nil,
            VerticalScrollBarType::Left => Value::Sym(i.q("left")),
            VerticalScrollBarType::Right => Value::Sym(i.q("right")),
        },
        height.map_or(Value::Nil, |height| Value::Int(height as i128)),
        Value::Int(lines as i128),
        match horizontal {
            HorizontalScrollBarType::FrameDefault => Value::t(),
            HorizontalScrollBarType::Disabled => Value::Nil,
            HorizontalScrollBarType::Bottom => Value::Sym(i.q("bottom")),
        },
        Value::from_bool(persistent),
    ]))
}

pub(crate) fn f_window_scroll_bar_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let (width, vertical, _, _, _) = window_scroll_bar_settings(i, &window);
    Ok(Value::Int(if vertical.is_some() {
        width.unwrap_or(0) as i128
    } else {
        0
    }))
}

pub(crate) fn f_window_scroll_bar_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let (_, _, height, horizontal, _) = window_scroll_bar_settings(i, &window);
    Ok(Value::Int(if horizontal.is_some() {
        height.unwrap_or(0) as i128
    } else {
        0
    }))
}

pub(super) fn frame_scroll_bar_dimensions(i: &Interp, frame: &FrameRef) -> (usize, usize) {
    if !crate::editor::frame_is_graphical(i, frame) {
        return (0, 0);
    }
    let vertical_value =
        frame_scroll_parameter(i, frame, "vertical-scroll-bars").unwrap_or_else(|| {
            i.q_soft("default-frame-scroll-bars")
                .map(|symbol| i.symbol_value(symbol))
                .unwrap_or(Value::Nil)
        });
    let vertical = frame_vertical_scroll_side(i, &vertical_value);
    let horizontal = frame_horizontal_scroll_side(
        &frame_scroll_parameter(i, frame, "horizontal-scroll-bars").unwrap_or(Value::Nil),
    );
    let width = match frame_scroll_parameter(i, frame, "scroll-bar-width") {
        Some(Value::Int(width)) => usize::try_from(width.max(0)).unwrap_or(usize::MAX),
        _ => 16,
    };
    let height = match frame_scroll_parameter(i, frame, "scroll-bar-height") {
        Some(Value::Int(height)) => usize::try_from(height.max(0)).unwrap_or(usize::MAX),
        _ => 8,
    };
    (
        if vertical.is_some() { width } else { 0 },
        if horizontal.is_some() { height } else { 0 },
    )
}

fn f_frame_scroll_bar_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_any(i, &arg(&a, 0))?;
    Ok(Value::Int(frame_scroll_bar_dimensions(i, &frame).0 as i128))
}

fn f_frame_scroll_bar_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_any(i, &arg(&a, 0))?;
    Ok(Value::Int(frame_scroll_bar_dimensions(i, &frame).1 as i128))
}

fn f_frame_fringe_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_any(i, &arg(&a, 0))?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::Int(0));
    }
    let parameters = frame.borrow().params.clone();
    let width = crate::frontend::frame_fringe_pixels(i, &parameters, "left-fringe")
        .saturating_add(crate::frontend::frame_fringe_pixels(
            i,
            &parameters,
            "right-fringe",
        ));
    Ok(Value::Int(width as i128))
}

/// `window-current-scroll-bars' — GNU window.el `window-normalize-window
/// window t' → plain "N is not a live window"; tty batch is (nil . nil).
fn f_window_current_scroll_bars(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_err_live(i, &arg(&a, 0))?;
    let (_, vertical, _, horizontal, _) = window_scroll_bar_settings(i, &window);
    Ok(Value::cons(
        vertical.map_or(Value::Nil, |left| {
            Value::Sym(i.q(if left { "left" } else { "right" }))
        }),
        if horizontal.is_some() {
        Value::Sym(i.q("bottom"))
        } else {
            Value::Nil
        },
    ))
}

fn f_sel_window(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    match sel_window(i) {
        Some(w) => Ok(Value::Window(w)),
        None => Ok(Value::Nil),
    }
}

fn f_old_selected_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if let Some(symbol) = i.q_soft("remacs--mode-line-selected-window")
        && i.bound_p(symbol)
    {
        return Ok(i.symbol_value(symbol));
    }
    if i.noninteractive && let Some(window) = &i.batch_initial_window {
        return Ok(Value::Window(window.clone()));
    }
    f_sel_window(i, a)
}

/// `window-valid-p': any window object — leaf or internal — that
/// hasn't been deleted (GNU's WINDOW_VALID_P).
fn f_window_valid_p(_i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::from_bool(
        matches!(&a[0], Value::Window(w) if !w.borrow().dead),
    ))
}

/// `window-new-normal' — the `new_normal' slot stored by
/// `set-window-new-normal' (0 until first set in batch).
fn f_window_new_normal(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    Ok(w.borrow().new_normal.clone())
}

/// `window-fringes' — GNU returns (LEFT RIGHT OUTSIDE-MARGINS
/// PERSISTENT) with the live-window check; OUTSIDE-MARGINS is a
/// boolean, so nil (not 0) on tty where fringes don't exist.
pub(super) fn f_window_fringes(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let stored = window.borrow().fringes;
    let frame = frame_of_window(i, &window);
    if !frame
        .as_ref()
        .is_some_and(|frame| crate::editor::frame_is_graphical(i, frame))
    {
        return Ok(Value::list(vec![
            Value::Int(0),
            Value::Int(0),
            Value::Nil,
            Value::Nil,
        ]));
    }
    let default_width = |name: &str| {
        frame
            .as_ref()
            .and_then(|frame| {
                let parameter = i.q_soft(name)?;
                Some(crate::lisp::eval::plist_get(
                    &frame.borrow().params,
                    parameter,
                ))
            })
            .and_then(|value| match value {
                Value::Int(width) => usize::try_from(width.max(0)).ok(),
                _ => None,
            })
            .unwrap_or(8)
    };
    let (left, right, outside, persistent) = stored.unwrap_or((None, None, false, false));
    Ok(Value::list(vec![
        Value::Int(left.unwrap_or_else(|| default_width("left-fringe")) as i128),
        Value::Int(right.unwrap_or_else(|| default_width("right-fringe")) as i128),
        if outside { Value::t() } else { Value::Nil },
        if persistent { Value::t() } else { Value::Nil },
    ]))
}

fn window_param(i: &Interp, w: &WindowRef, name: SymId) -> Value {
    let _ = i;
    crate::lisp::eval::plist_get(&w.borrow().params, name)
}

fn frame_deletable(i: &mut Interp, frame: &FrameRef) -> Result<bool, Flow> {
    let predicate = i.q("frame-deletable-p");
    if i.fbound_p(predicate) {
        return i.apply(&Value::Sym(predicate), vec![Value::Frame(frame.clone())])
            .map(|value| value.truthy());
    }
    // The fallback is used before frame.el is loaded.
    Ok(super::frame_selection::has_replacement_frame(i, frame, false)
        && !i.frames.iter().any(|other| {
            !Rc::ptr_eq(other, frame) && !other.borrow().dead
                && super::frame_minibuffer(i, other)
                    .and_then(|window| frame_of_window(i, &window))
                    .is_some_and(|owner| Rc::ptr_eq(&owner, frame))
        }))
}

fn f_window_deletable_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU's `decode_any_window' convention: "N is not a valid window".
    let mut w = win_err_valid(i, &arg(&a, 0))?;
    let no_run = arg(&a, 1).truthy();
    let ignore_parameters = super::window_parameters_ignored(i);
    let delete_window = i.q("delete-window");
    if !ignore_parameters && !i.sym_is(&window_param(i, &w, delete_window), sym::T) {
        w = super::atomic_window_root(i, &w);
    }
    let frame = frame_of_window(i, &w).or_else(|| sel_frame(i));
    let Some(frame) = frame else {
        return Ok(Value::Nil);
    };
    let is_root = frame
        .borrow()
        .root
        .as_ref()
        .map(|r| Rc::ptr_eq(r, &w))
        .unwrap_or(false);
    // Tab path (first GNU clause, applies to the root too — bug#71386):
    // `(> (frame-parameter frame 'tab-bar-lines) 0)'.
    {
        let tbl_name = i.q("tab-bar-lines");
        let tbl = crate::lisp::eval::plist_get(&frame.borrow().params, tbl_name);
        let tbl = if matches!(tbl, Value::Int(n) if n > 0) {
            tbl
        } else {
            Value::Nil
        };
        if tbl.truthy() {
            // GNU calls `tab-bar-tabs-function' unconditionally; an
            // unset function there signals void-variable.
            let tf_sym = i.q("tab-bar-tabs-function");
            let tf = i.symbol_value(tf_sym);
            if matches!(tf, Value::Sym(s) if s == sym::UNBOUND) {
                return Err(i.signal_data(sym::VOID_VARIABLE, vec![Value::Sym(tf_sym)]));
            }
            let tabs = i.apply(&tf, vec![Value::Frame(frame.clone())])?;
            let ntabs = tabs.list_to_vec().map(|v| v.len()).unwrap_or(0);
            if ntabs > 1 {
                let qr = i.q("quit-restore");
                let tab = i.q("tab");
                let is_tab_qr = |win: &WindowRef| {
                    let v = window_param(i, win, qr);
                    matches!(&v, Value::Cons(c) if c.borrow().cdr.list_to_vec().map(|x| matches!(x.first(), Some(v2) if i.sym_is(v2, tab))).unwrap_or(false))
                        || i.sym_is(&v, tab)
                };
                if is_root || is_tab_qr(&w) {
                    let qwindow = i.q("window");
                    let qframe = i.q("frame");
                    let qsame = i.q("same");
                    let counted = frame
                        .borrow()
                        .windows
                        .iter()
                        .filter(|ww| {
                            let v = window_param(i, ww, qr);
                            if let Value::Cons(c) = &v {
                                let car = c.borrow().car.clone();
                                i.sym_is(&car, qwindow)
                                    || i.sym_is(&car, tab)
                                    || i.sym_is(&car, qframe)
                                    || i.sym_is(&car, qsame)
                            } else {
                                false
                            }
                        })
                        .count();
                    if counted < 2 {
                        return Ok(Value::Sym(tab));
                    }
                }
            }
        }
    }
    if !is_root && w.borrow().minibuffer {
        return Ok(Value::Nil);
    }
    if is_root {
        // Root: deletable only if the frame itself is and the hook
        // (with arg t) does not veto.
        if !frame_deletable(i, &frame)? || no_run || !run_deletable_hook(i, &w, true)? {
            return Ok(Value::Nil);
        }
        return Ok(Value::Sym(i.q("frame")));
    }
    if !ignore_parameters {
        let main = Value::Sym(i.q("window-main-window"));
        let main = i.apply(&main, vec![Value::Frame(frame)])?;
        if matches!(main, Value::Window(main) if Rc::ptr_eq(&main, &w)) {
            return Ok(Value::Nil);
        }
    }
    if !no_run {
        let ok = run_deletable_hook(i, &w, false)?;
        if !ok {
            return Ok(Value::Nil);
        }
    }
    Ok(Value::t())
}

/// `(run-hook-with-args-until-failure 'window-deletable-functions w flag)'
/// run in the window's buffer when the window is live, as GNU does.
fn run_deletable_hook(i: &mut Interp, w: &WindowRef, arg2: bool) -> Result<bool, Flow> {
    let hook_sym = i.q("window-deletable-functions");
    let saved = i.current_buffer;
    let live = !w.borrow().dead && w.borrow().horiz.is_none();
    if live {
        let bid = w.borrow().buffer;
        if i.buffers.get(bid).map(|b| b.borrow().live).unwrap_or(false) {
            i.set_current_buffer(bid);
        }
    }
    let hook_fn = Value::Sym(i.q("run-hook-with-args-until-failure"));
    let res = i.apply(
        &hook_fn,
        vec![
            Value::Sym(hook_sym),
            Value::Window(w.clone()),
            if arg2 { Value::t() } else { Value::Nil },
        ],
    );
    if live {
        i.set_current_buffer(saved);
    }
    res.map(|v| v.truthy())
}

/// GNU `decode_valid_window' for the `window-*-child'/sibling/
/// parent family — `wrong-type-argument window-valid-p' on
/// non-windows and dead windows (window.c, 31.x).
fn valid_window_arg(i: &mut Interp, v: &Value) -> Result<WindowRef, Flow> {
    win_valid(i, v)
}

/// `window-parent' — the internal combination window above WINDOW,
/// nil for the root and minibuffer windows.
fn f_window_parent(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = valid_window_arg(i, &arg(&a, 0))?;
    Ok(w_parent(&w).map(Value::Window).unwrap_or(Value::Nil))
}

/// `window-top-child': first child of a vc combination window;
/// nil on leaves and hc internals.
fn f_window_top_child(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = valid_window_arg(i, &arg(&a, 0))?;
    let wb = w.borrow();
    Ok(if wb.horiz == Some(false) {
        wb.children
            .first()
            .map(|k| Value::Window(k.clone()))
            .unwrap_or(Value::Nil)
    } else {
        Value::Nil
    })
}

/// `window-left-child': first child of an hc combination window.
fn f_window_left_child(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = valid_window_arg(i, &arg(&a, 0))?;
    let wb = w.borrow();
    Ok(if wb.horiz == Some(true) {
        wb.children
            .first()
            .map(|k| Value::Window(k.clone()))
            .unwrap_or(Value::Nil)
    } else {
        Value::Nil
    })
}

/// `window-combination-p': internal windows only.  GNU decodes with
/// decode_any_window — plain "N is not a valid window" error.
fn f_window_combination_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_err_valid(i, &arg(&a, 0))?;
    Ok(Value::from_bool(w.borrow().horiz.is_some()))
}

/// Sibling navigation: children of the same parent, or the frame's
/// parentless chain (root … minibuffer).  Never wraps.
pub(crate) fn siblings(i: &mut Interp, w: &Value, next: bool) -> EvalResult {
    let win = valid_window_arg(i, w)?;
    let Some(f) = frame_of_window(i, &win).or_else(|| sel_frame(i)) else {
        return Ok(Value::Nil);
    };
    let (group, pos) = w_siblings(&f.borrow(), &win);
    if pos == usize::MAX {
        return Ok(Value::Nil);
    }
    let idx = if next {
        pos.checked_add(1)
    } else {
        pos.checked_sub(1)
    };
    match idx.and_then(|j| group.get(j)) {
        Some(t) => Ok(Value::Window(t.clone())),
        _ => Ok(Value::Nil),
    }
}

fn f_next_sibling(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    siblings(i, &arg(&a, 0), true)
}

fn f_prev_sibling(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    siblings(i, &arg(&a, 0), false)
}

/// GNU `window-text-height': the text display area, excluding header/tab/mode
/// lines and any partial-height row at the bottom.
fn f_window_text_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_live(i, &arg(&a, 0))?;
    if let Some(frame) = frame_of_window(i, &w)
        && crate::editor::ns_frame::has_native_layout(&frame)
    {
        return super::native_window_body_size(i, &frame, &w, false, &arg(&a, 1));
    }
    let (height, minibuffer, leaf) = {
        let window = w.borrow();
        (window.height, window.minibuffer, window.horiz.is_none())
    };
    let (header, tab, mode) = if leaf && !minibuffer {
        (
            window_format_line_height(i, &w, "header-line-format")?,
            window_format_line_height(i, &w, "tab-line-format")?,
            window_mode_line_height(i, &w)?,
        )
    } else {
        (0, 0, 0)
    };
    let (_, _, scroll_height, horizontal_scroll_side, _) =
        window_scroll_bar_settings(i, &w);
    let frame = crate::editor::frame_of_window(i, &w);
    let char_height = frame
        .as_ref()
        .map_or(1, |frame| crate::editor::frame_char_height(i, frame).max(1));
    let bottom_divider = frame
        .as_ref()
        .map_or(0, |frame| window_divider_widths(i, frame, &w).1);
    let total_pixels = if frame.as_ref().is_some_and(|frame| super::batch_frame_bar_rows(i, frame).is_some()) {
        window_pixel_extent(i, &w, false)? as f64
    } else {
        (height as f64 * window_pixel_scale_y(i, &w)).round()
    };
    let decoration_pixels = (header + tab + mode).saturating_mul(char_height) as f64;
    let scroll_pixels = if horizontal_scroll_side.is_some() {
        scroll_height.unwrap_or(0) as f64
    } else {
        0.0
    };
    let body_pixels =
        (total_pixels - decoration_pixels - scroll_pixels - bottom_divider as f64).max(0.0)
            as usize;
    if a.get(1).is_some_and(Value::truthy) {
        Ok(Value::Int(body_pixels as i128))
    } else {
        Ok(Value::Int((body_pixels / char_height) as i128))
    }
}

fn f_window_new_total(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    Ok(Value::Int(w.borrow().new_total))
}

fn f_window_new_pixel(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    Ok(Value::Int(w.borrow().new_pixel))
}

fn f_window_height_px(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    let (_, top, _, bottom) = pixel_edges_of(i, &Value::Window(w))?;
    Ok(Value::Int(bottom.saturating_sub(top)))
}

fn f_window_width_px(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    let (left, _, right, _) = pixel_edges_of(i, &Value::Window(w))?;
    Ok(Value::Int(right.saturating_sub(left)))
}

fn f_window_left_px(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    let (left, _, _, _) = pixel_edges_of(i, &Value::Window(w))?;
    Ok(Value::Int(left))
}

fn f_window_top_px(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    let (_, top, _, _) = pixel_edges_of(i, &Value::Window(w))?;
    Ok(Value::Int(top))
}

/// `window-old-point' — GNU decodes a LIVE window (old_pointm).
fn f_window_old_point(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_live(i, &arg(&a, 0))?;
    Ok(Value::Int(w.borrow().old_point_position() as i128 + 1))
}

fn f_window_buffer1(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_any(i, &arg(&a, 0))?;
    let data = w.borrow();
    if data.horiz.is_some() || data.old_buffer.is_nil() {
        return Ok(Value::Nil);
    }
    let frame = data
        .change_frame
        .and_then(|id| i.frames.iter().find(|f| f.borrow().id == id));
    let stamp = data
        .change_clock
        .as_ref()
        .map(|clock| clock.get())
        .or_else(|| frame.map(|frame| frame.borrow().change_stamp.get()));
    if stamp.is_some_and(|stamp| stamp != data.change_stamp) {
        Ok(Value::t())
    } else {
        Ok(data.old_buffer.clone())
    }
}

fn f_window_has_params(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    let p = w.borrow().params.clone();
    Ok(Value::from_bool(!p.is_nil()))
}

/// `window-min-size' — GNU's decode_any_window convention: nil →
/// selected, non-window → plain "N is not a valid window" error.
/// Safe minimum plus decorations, clamped to `window-min-height'/
/// `window-min-width' unless IGNORE suppresses them.
fn f_win_min_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = crate::editor::win_err_valid(i, &arg(&a, 0))?;
    let horiz = arg(&a, 1).truthy();
    let ignore = arg(&a, 2);
    Ok(Value::Int(crate::editor::window_minimum(
        i,
        &window,
        horiz,
        &ignore,
        arg(&a, 3).truthy(),
    )))
}

/// `window-size' — GNU's subr uses CHECK_VALID_WINDOW (typed
/// `window-valid-p' error) and returns the total size.
pub(super) fn f_window_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = crate::editor::win_valid(i, &arg(&a, 0))?;
    let horiz = arg(&a, 1).truthy();
    if let Some(frame) = frame_of_window(i, &w)
        && crate::editor::ns_frame::has_native_layout(&frame)
    {
        if arg(&a, 2).truthy() {
            return Ok(Value::Int(window_pixel_extent(i, &w, horiz)?));
        }
        let args = vec![Value::Window(w), arg(&a, 3)].into();
        return if horiz { super::f_window_total_width(i, args) }
            else { super::f_window_height(i, args) };
    }
    if arg(&a, 2).truthy()
        && frame_of_window(i, &w)
            .is_some_and(|frame| super::batch_frame_bar_rows(i, &frame).is_some())
    {
        return Ok(Value::Int(window_pixel_extent(i, &w, horiz)?));
    }
    let (wd, ht) = {
        let w = w.borrow();
        (w.width, w.height)
    };
    Ok(Value::Int(if horiz { wd } else { ht } as i128))
}

/// `window-safe-min-size' — `window-safe-min-height'/`-width' (1/2).
fn f_window_safe_min_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match arg(&a, 0) {
        Value::Nil | Value::Window(_) => {}
        ref other => return Err(err_not_valid_window(i, other)),
    }
    let horiz = arg(&a, 1).truthy();
    let symbol = i.q(if horiz {
        "window-safe-min-width"
    } else {
        "window-safe-min-height"
    });
    Ok(i.symbol_value(symbol))
}

pub(crate) fn pixelwise_window_extent_adjustment(w: &WindowRef, horizontal: bool) -> i128 {
    let (local, extent) = {
        let window = w.borrow();
        (
            if horizontal {
                window.pixelwise_width_adjustment
            } else {
                window.pixelwise_height_adjustment
            },
            if horizontal {
                window.width
            } else {
                window.height
            },
        )
    };
    let Some(parent) = crate::editor::w_parent(w) else {
        return local;
    };
    let inherited = pixelwise_window_extent_adjustment(&parent, horizontal);
    let (axis, children, total) = {
        let parent = parent.borrow();
        let children = parent.children.clone();
        let total = children
            .iter()
            .map(|child| {
                let child = child.borrow();
                if horizontal {
                    child.width
                } else {
                    child.height
                }
            })
            .sum::<usize>();
        (parent.horiz, children, total)
    };
    if axis != Some(horizontal) || total == 0 {
        return local + inherited;
    }
    let Some(index) = children.iter().position(|child| Rc::ptr_eq(child, w)) else {
        return local + inherited;
    };
    let start = children[..index]
        .iter()
        .map(|child| {
            let child = child.borrow();
            if horizontal {
                child.width
            } else {
                child.height
            }
        })
        .sum::<usize>();
    let edge_adjustment =
        |edge: usize| (inherited as f64 * edge as f64 / total as f64).round() as i128;
    local + edge_adjustment(start + extent) - edge_adjustment(start)
}

fn some_window_candidates(i: &mut Interp, a: &[Value], largest: bool) -> Vec<WindowRef> {
    let dedicated_ok = a.get(1).is_some_and(|v| v.truthy());
    let not_selected = a.get(2).is_some_and(|v| v.truthy());
    let filter_other = a.get(3).is_some_and(|v| v.truthy());
    let ignore = super::window_parameters_ignored(i);
    let no_other = i.q("no-other-window");
    let Some(selected) = sel_window(i) else {
        return Vec::new();
    };
    let nomini = Value::Sym(i.q("nomini"));
    super::window_list::windows(i, &selected, &nomini, &arg(a, 0))
        .into_iter()
        .filter(|window| {
            let data = window.borrow();
            let marked = !ignore && crate::lisp::eval::plist_get(&data.params, no_other).truthy();
            // Emacs 31.1 tests window-no-other-p directly in get-largest-window.
            (dedicated_ok || !data.dedicated.truthy())
                && !(not_selected && Rc::ptr_eq(window, &selected))
                && (!filter_other || marked == largest)
        })
        .collect()
}

fn f_split_window_internal(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Fsplit_window_internal decodes
    // WINDOW via decode_valid_window FIRST — nil → selected window,
    // non-window → `wta window-valid-p'.  Then SIZE must be a fixnum
    // (nil/non-fixnum → `fixnump' wta) and on a tty frame every
    // explicit SIZE fails — positive in `wset_new_size' ("Resizing old
    // window failed"), non-positive in the minimum-size check ("Size
    // of new window too small (after split)") — verified on GNU
    // -Q --batch for right/below and 0/±N.  All remacs frames are
    // tty-equivalent, so the tty branch applies unconditionally.
    // (This strictness is only on the -internal worker: the public
    // `split-window' computes its own size before delegating.)
    let _w = win_valid(i, &a[0])?;
    match &a[1] {
        Value::Int(s) => {
            if *s > 0 {
                return Err(i.error("Resizing old window failed".to_string()));
            }
            return Err(i.error("Size of new window too small (after split)".to_string()));
        }
        other => return Err(i.wrong_type_mut("fixnump", other)),
    }
}

fn f_delete_window_internal(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Fdelete_window_internal uses decode_window —
    // plain `windowp', not valid-p.
    let w = match &a[0] {
        Value::Window(w) => w.clone(),
        other => return Err(i.wrong_type_mut("windowp", other)),
    };
    let wid = w.borrow().id;
    for f in &i.frames {
        let mut fb = f.borrow_mut();
        if fb.windows.len() <= 1 {
            continue;
        }
        if let Some(pos) = fb.windows.iter().position(|x| x.borrow().id == wid) {
            let removed = fb.windows.remove(pos);
            removed.borrow_mut().dead = true;
            // Unlink from the combination parent.
            if let Some(p) = w_parent(&removed) {
                p.borrow_mut().children.retain(|k| !Rc::ptr_eq(k, &removed));
                removed.borrow_mut().parent = None;
            }
            if fb.selected.borrow().id == wid {
                if let Some(first) = fb.windows.first() {
                    fb.selected = first.clone();
                }
            }
            return Ok(Value::Nil);
        }
    }
    Ok(Value::Nil)
}

fn f_get_lru_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let selected = sel_window(i);
    let full_width = Value::Sym(i.q("window-full-width-p"));
    let mut preferred: Option<(u64, WindowRef)> = None;
    let mut fallback: Option<(u64, WindowRef)> = None;
    for window in some_window_candidates(i, &a, false) {
        let ordinary = selected.as_ref().is_none_or(|selected| !Rc::ptr_eq(&window, selected));
        let slot = if ordinary && i.apply(&full_width, vec![Value::Window(window.clone())])?.truthy() {
            &mut preferred
        } else {
            &mut fallback
        };
        let time = window.borrow().use_time;
        if slot.as_ref().is_none_or(|(previous, _)| time < *previous) {
            *slot = Some((time, window));
        }
    }
    Ok(preferred.or(fallback).map_or(Value::Nil, |(_, window)| Value::Window(window)))
}

fn f_get_mru_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Fget_mru_window: highest use-time among the candidates
    // (rev() so ties keep the first, matching GNU's strict-> scan).
    match some_window_candidates(i, &a, false)
        .iter()
        .rev()
        .max_by_key(|w| w.borrow().use_time)
    {
        Some(w) => Ok(Value::Window(w.clone())),
        None => Ok(Value::Nil),
    }
}

fn f_get_largest_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let width = Value::Sym(i.q("window-pixel-width"));
    let height = Value::Sym(i.q("window-pixel-height"));
    let mut best_area = 0;
    let mut best = Value::Nil;
    for window in some_window_candidates(i, &a, true) {
        let window = Value::Window(window);
        let pixels_wide = i.apply(&width, vec![window.clone()])?;
        let pixels_high = i.apply(&height, vec![window.clone()])?;
        let area = want_int(i, &pixels_wide)?.saturating_mul(want_int(i, &pixels_high)?);
        if area > best_area {
            best_area = area;
            best = window;
        }
    }
    Ok(best)
}

fn f_posn_at_point(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 1))?;
    let native = frame_of_window(i, &window)
        .is_some_and(|frame| super::ns_frame::has_native_layout(&frame));
    let _automatic_compositions = if native {
        Some(crate::frontend::prepare_window_automatic_compositions(i, &window)?)
    } else {
        None
    };
    let window = Value::Window(window);
    let visible = super::f_pos_visible_in_window_p(
        i,
        vec![arg(&a, 0), window.clone(), Value::t()].into(),
    )?;
    let values = visible.list_to_vec().unwrap_or_default();
    let (Some(x), Some(mut y)) = (
        values.first().and_then(Value::int),
        values.get(1).and_then(Value::int),
    ) else {
        return Ok(Value::Nil);
    };
    if x < -1 {
        return Ok(Value::Nil);
    }
    if y < 0 && let Some(hidden_top) = values.get(2).and_then(Value::int) {
        y += hidden_top;
    }
    f_posn_at_xy(i, vec![Value::Int(x), Value::Int(y), window].into())
}

fn posn_at_xy_native(
    i: &mut Interp,
    frame: &FrameRef,
    coordinate_window: Option<&WindowRef>,
    x: i128,
    y: i128,
    whole: bool,
) -> EvalResult {
    let border = super::frame_internal_border_width(i, frame) as i128;
    let (x, y) = if let Some(window) = coordinate_window {
        let edges = window_pixel_edges_in_frame(i, frame, window);
        let left = if whole {
            edges.0
        } else {
            NativeWindowGeometry::new(i, frame, window, edges)?
                .body
                .text_edges
                .0
        };
        (left + x, edges.1 + y)
    } else {
        (x - border, y - border)
    };
    let owner = {
        let frame_data = frame.borrow();
        frame_data
            .windows
            .iter()
            .chain(frame_data.minibuffer.iter())
            .find_map(|window| {
                let edges = window_pixel_edges_in_frame(i, frame, window);
                contains_pixel(edges, x, y).then(|| (window.clone(), edges))
            })
    };
    let Some((window, edges)) = owner else {
        let frame_y = y + border;
        let tab_height = super::ns_frame::tab_bar_size(i, frame).pixels as i128;
        let width = super::ns_frame::dimensions(i, frame)
            .map_or_else(|| super::frame_pixel_width(i, frame), |size| size.native.0);
        let inner_width = width as i128 - 2 * border;
        let area = if (0..inner_width).contains(&x) && (0..tab_height).contains(&frame_y) {
            Value::Sym(i.q("tab-bar"))
        } else {
            Value::Nil
        };
        return Ok(Value::list(vec![
            Value::Frame(frame.clone()),
            area,
            Value::cons(Value::Int(x + border), Value::Int(frame_y)),
            Value::Int(0),
        ]));
    };
    let geometry = NativeWindowGeometry::new(i, frame, &window, edges)?;
    native_window_posn(i, frame, &window, &geometry, x, y)
}

fn native_window_posn(
    i: &mut Interp,
    frame: &FrameRef,
    window: &WindowRef,
    geometry: &NativeWindowGeometry,
    x: i128,
    y: i128,
) -> EvalResult {
    let area = geometry.area_at(x, y);
    let formatted_line = matches!(area, Some(MouseArea::TabLine | MouseArea::HeaderLine | MouseArea::ModeLine));
    let _automatic_compositions = (!formatted_line)
        .then(|| crate::frontend::prepare_window_automatic_compositions(i, window))
        .transpose()?;
    let wx = x - geometry.edges.0;
    let wy = y - geometry.edges.1;
    let text_x = x - geometry.body.text_edges.0;
    let text_y = y - geometry.body.bounds.1;
    let (cell_width, line_height) = (geometry.cell_width, geometry.line_height);
    let (returned_x, returned_y) = match area {
        None => (text_x, text_y),
        Some(
            MouseArea::LeftMargin
            | MouseArea::RightMargin
            | MouseArea::LeftFringe
            | MouseArea::RightFringe,
        ) => (wx, text_y),
        _ => (wx, wy),
    };
    let (buffer_id, vscroll) = {
        let window = window.borrow();
        (window.buffer, window.vscroll as i128)
    };
    let text_width = geometry.body.text_edges.1 - geometry.body.text_edges.0;
    let adjacent_text_pixel = match area {
        Some(MouseArea::LeftFringe) if text_x == -1 => Some(0),
        Some(MouseArea::RightFringe) if text_x == text_width => Some(text_width as usize),
        _ => None,
    };
    let text_geometry = (!formatted_line).then(|| {
        crate::frontend::window_text_geometry(
            i, window, area.is_none() || adjacent_text_pixel.is_some(),
        )
    }).flatten();
    let (row, glyph_y, glyph_height) = {
        let below_header_y = (text_y + vscroll).max(0);
        let rendered = text_geometry.as_ref().and_then(|metrics| {
                let mut offset = below_header_y;
                metrics.position_heights().iter().copied().enumerate().find_map(|(row, height)| {
                    let height = height.max(1) as i128;
                    if offset < height {
                        Some((row, offset, height))
                    } else {
                        offset -= height;
                        None
                    }
                })
            });
        rendered.unwrap_or((
            (below_header_y / line_height) as usize,
            below_header_y % line_height,
            line_height,
        ))
    };
    let source_x = match area {
        None | Some(MouseArea::RightMargin | MouseArea::RightFringe) => text_x,
        Some(MouseArea::VerticalScrollBar) if geometry.vertical_scroll_side == Some(false) => {
            text_x
        }
        _ => 0,
    };
    let source_column = (source_x / cell_width).max(0) as usize;
    let source_position = || {
        let width = super::win_body_width(i, window);
        let numbering = crate::frontend::line_number_display_settings(i, buffer_id, width);
        let buffer_column = source_column.saturating_sub(numbering.gutter);
        // A divider can lie below the displayed glyph rows. The event still
        // reports the corresponding position produced by the display iterator.
        let clip_to_text_area = y < geometry.body.bounds.3;
        crate::frontend::position_at_display_cell(i, window, row, Some(buffer_column), clip_to_text_area)
            .or_else(|| i.buffers.get(buffer_id).map(|buffer| buffer.borrow().zv))
    };
    let position_value = |position: Option<usize>| {
        position.map_or(Value::Nil, |position| Value::Int(position as i128 + 1))
    };
    let buffer_position = || position_value(source_position());
    let fringe_glyph = || {
        let hit = adjacent_text_pixel.and_then(|pixel| {
            text_geometry.as_ref()?.glyph_positions.iter()
                .find(|metrics| metrics.row == row)?.position_at_pixel(pixel)
        });
        hit.map_or_else(
            || (buffer_position(), cell_width, glyph_height),
            |hit| (position_value(Some(hit.position)), hit.width as i128, hit.height as i128),
        )
    };
    let (point, string, column, row, dx, dy, glyph_width, glyph_height) = match area {
        Some(part @ (MouseArea::TabLine | MouseArea::HeaderLine | MouseArea::ModeLine)) => {
            let (line_start, display_row, format_name, face_name) = match part {
                MouseArea::TabLine => (
                    geometry.edges.1,
                    (geometry.edges.1 - geometry.header_bottom) / line_height,
                    "tab-line-format",
                    "tab-line",
                ),
                MouseArea::HeaderLine => {
                    (geometry.tab_bottom, -1, "header-line-format", "header-line")
                }
                _ => (
                    geometry.mode_top,
                    native_mode_line_row(i, frame, geometry, vscroll),
                    "mode-line-format",
                    if i.selected_frame
                        .as_ref()
                        .is_some_and(|selected| Rc::ptr_eq(selected, frame))
                        && Rc::ptr_eq(&frame.borrow().selected, window)
                    {
                        "mode-line-active"
                    } else {
                        "mode-line-inactive"
                    },
                ),
            };
            let format = crate::frontend::buffer_setting(i, format_name, buffer_id);
            let window = window.borrow();
            let lines = &window.formatted_lines;
            let line = match part {
                MouseArea::TabLine => &lines.tab,
                MouseArea::HeaderLine => &lines.header,
                _ => &lines.mode,
            };
            let (column, offset, width, string) = if let Some(source) = &line.plain {
                native_line_glyph(i, frame, &Value::Str(source.clone()), face_name, cell_width, wx)
            } else {
                rendered_line_glyph(&line.glyphs, cell_width, wx)
                    .unwrap_or_else(|| native_line_glyph(i, frame, &format, face_name, cell_width, wx))
            };
            (
                Value::Nil,
                string,
                column,
                display_row,
                offset,
                y - line_start,
                width,
                line_height,
            )
        }
        Some(MouseArea::LeftMargin | MouseArea::RightMargin) => {
            let margin_left = if area == Some(MouseArea::LeftMargin) {
                geometry.body.left_margin_edges.0
            } else {
                geometry.body.right_margin_edges.0
            };
            (
                buffer_position(),
                Value::Nil,
                (x - margin_left) / cell_width,
                row as i128,
                x - margin_left,
                glyph_y,
                0,
                glyph_height,
            )
        }
        Some(MouseArea::LeftFringe) => {
            let dx = wx
                - if geometry.fringes_outside_margins {
                    0
                } else {
                    geometry.margins.0
                };
            let (position, width, height) = fringe_glyph();
            (
                position,
                Value::Nil,
                0,
                row as i128,
                dx,
                text_y,
                width,
                height,
            )
        }
        Some(MouseArea::RightFringe) => {
            let dx = wx
                - geometry.margins.0
                - (geometry.body.text_edges.1 - geometry.body.text_edges.0)
                - if geometry.fringes_outside_margins {
                    geometry.margins.1
                } else {
                    0
                };
            let (position, width, height) = fringe_glyph();
            (
                position,
                Value::Nil,
                0,
                row as i128,
                dx,
                text_y,
                width,
                height,
            )
        }
        Some(part) => {
            let width = match part {
                MouseArea::RightDivider => geometry.right_divider,
                MouseArea::BottomDivider => geometry.bottom_divider,
                MouseArea::VerticalLine => 1,
                MouseArea::VerticalScrollBar => {
                    geometry.edges.2
                        - geometry.edges.0
                        - (geometry.body.bounds.2 - geometry.body.bounds.0)
                        - geometry.right_divider
                }
                MouseArea::HorizontalScrollBar => {
                    geometry.mode_top
                        - geometry.header_bottom
                        - (geometry.body.bounds.3 - geometry.body.bounds.1)
                }
                _ => 0,
            };
            let height = if y < geometry.body.bounds.3 {
                glyph_height
            } else {
                0
            };
            let dx = if part == MouseArea::VerticalLine {
                0
            } else {
                wx
            };
            (
                buffer_position(),
                Value::Nil,
                source_column as i128,
                row as i128,
                dx,
                wy,
                width,
                height,
            )
        }
        None => {
            let text_hit = text_geometry.as_ref().and_then(|metrics| {
                let x = usize::try_from(text_x).ok()?;
                metrics.glyph_positions.iter().find(|metrics| metrics.row == row)?.position_at_pixel(x)
            });
            if let Some(hit) = text_hit {
                (
                    position_value(Some(hit.position)),
                    Value::Nil,
                    source_column as i128,
                    (text_y + vscroll).max(0) / line_height,
                    hit.x_offset,
                    glyph_y,
                    hit.width as i128,
                    hit.height as i128,
                )
            } else if let Some((end, glyph, dx, top)) = text_geometry.as_ref().and_then(|geometry| {
                let end = i.buffers.get(buffer_id)?.borrow().zv;
                let (metrics, glyph) = geometry.glyph_positions.iter().rev()
                    .filter(|metrics| metrics.row < row)
                    .find_map(|metrics| metrics.glyph_at_position(end).map(|glyph| (metrics, glyph)))?;
                let top = geometry.position_heights().iter().take(metrics.row).map(|&height| height as i128).sum::<i128>();
                Some((end, glyph, metrics.x_offset_at_glyph(text_x, glyph), top))
            }) {
                (
                    position_value(Some(end)),
                    Value::Nil,
                    source_column as i128,
                    row as i128,
                    dx,
                    text_y + vscroll - top - glyph.y_offset,
                    glyph.width as i128,
                    glyph.height as i128,
                )
            } else {
                let position = source_position();
                let at_line_end = position.is_some_and(|position| {
                    i.buffers.get(buffer_id).is_some_and(|buffer| {
                        let buffer = buffer.borrow();
                        position >= buffer.zv || buffer.text.char_at(position).code() == 10
                    })
                });
                (
                    position_value(position),
                    Value::Nil,
                    source_column as i128,
                    row as i128,
                    text_x % cell_width,
                    glyph_y,
                    if at_line_end { 0 } else { cell_width },
                    glyph_height,
                )
            }
        }
    };
    let field = area.map_or_else(|| point.clone(), |area| area.symbol(i));
    let pair = |x, y| Value::cons(Value::Int(x), Value::Int(y));
    Ok(Value::list(vec![
        Value::Window(window.clone()),
        field,
        pair(returned_x, returned_y),
        Value::Int(0),
        string,
        point,
        pair(column, row),
        Value::Nil,
        pair(dx, dy),
        pair(glyph_width, glyph_height),
    ]))
}

fn native_mode_line_row(
    i: &Interp,
    frame: &FrameRef,
    geometry: &NativeWindowGeometry,
    vscroll: i128,
) -> i128 {
    let default_height = geometry.line_height;
    let body_height = geometry.body.bounds.3 - geometry.body.bounds.1 + vscroll;
    let rows = native_glyph_matrix_rows(i, frame, body_height, default_height);
    let top_decorations = (geometry.header_bottom - geometry.edges.1) / default_height;
    rows - 1 - top_decorations
}

fn native_glyph_matrix_rows(
    i: &Interp,
    frame: &FrameRef,
    body_height: i128,
    default_height: i128,
) -> i128 {
    // The tab-line face is realized with the other basic faces even when
    // its line is hidden. Its smaller font can set the display's row budget.
    let min_height = native_line_face_height(i, frame, "tab-line")
        .unwrap_or(default_height)
        .clamp(1, default_height);
    // Reserve rows for partial lines and for the tab, header and mode lines.
    (body_height.max(0) + min_height - 1) / min_height + 5
}

fn native_line_face_height(i: &Interp, frame: &FrameRef, face: &str) -> Option<i128> {
    let backend = i.font_family_list_backend.as_ref()?;
    let style = crate::frontend::line_face_style(i, frame, face).0;
    let frame_id = frame.borrow().id;
    backend
        .native_font_at(frame_id, &style, None, &[])
        .ok()
        .flatten()
        .map(|font| font.info.height.max(1))
}

fn rendered_line_glyph(
    glyphs: &[crate::frontend::FormattedLineGlyph],
    cell_width: i128,
    x: i128,
) -> Option<(i128, i128, i128, Value)> {
    let x = usize::try_from(x).ok()?;
    let end = glyphs.last()?.pixels.end;
    let column = glyphs.partition_point(|glyph| glyph.pixels.end <= x);
    if let Some(glyph) = glyphs.get(column) {
        if !glyph.pixels.contains(&x) {
            return None;
        }
        let string = glyph.source.as_ref().map_or(Value::Nil, |(source, index)| {
            Value::cons(Value::Str(source.clone()), Value::Int(*index as i128))
        });
        return Some((
            column as i128,
            (x - glyph.pixels.start) as i128,
            glyph.pixels.len() as i128,
            string,
        ));
    }
    let offset = (x - end) as i128;
    Some((column as i128 + offset / cell_width, offset, 0, Value::Nil))
}

fn native_line_glyph(
    i: &Interp,
    frame: &FrameRef,
    format: &Value,
    face_name: &str,
    cell_width: i128,
    x: i128,
) -> (i128, i128, i128, Value) {
    let (style, face_box) = crate::frontend::line_face_style(i, frame, face_name);
    let left_box = face_box.map_or(0, |face_box| i128::from(face_box.vertical_width).abs());
    let Value::Str(text) = format else {
        if x < cell_width + left_box {
            return (0, x, cell_width + left_box, Value::Nil);
        }
        let after_box = x - left_box;
        return (
            after_box / cell_width,
            after_box % cell_width,
            cell_width,
            Value::Nil,
        );
    };
    let characters = text
        .borrow()
        .chars()
        .map(|character| character.code())
        .collect::<Vec<_>>();
    let frame_id = frame.borrow().id;
    let widths = i.font_family_list_backend.as_ref().and_then(|backend| {
        let opened = backend
            .native_font_at(frame_id, &style, None, &[])
            .ok()
            .flatten()?;
        backend
            .font_glyphs(
                &opened.face.postscript_name,
                opened.info.size as f64,
                &characters,
            )
            .ok()
            .flatten()
    });
    let mut offset = x;
    for column in 0..characters.len() {
        let width = widths
            .as_ref()
            .and_then(|widths| widths.get(column))
            .and_then(Option::as_ref)
            .map_or(cell_width, |glyph| i128::from(glyph.width));
        let width = width + if column == 0 { left_box } else { 0 };
        if offset < width {
            return (
                column as i128,
                offset,
                width,
                Value::cons(format.clone(), Value::Int(column as i128)),
            );
        }
        offset -= width;
    }
    (
        characters.len() as i128 + offset / cell_width,
        offset,
        0,
        Value::Nil,
    )
}

fn posn_at_xy_graphical(
    i: &mut Interp,
    frame: &FrameRef,
    window: &WindowRef,
    x: i128,
    y: i128,
    whole: bool,
) -> EvalResult {
    let char_width = crate::editor::frame_char_width(i, frame).max(1) as i128;
    let line_height = crate::editor::frame_char_height(i, frame).max(1) as i128;
    let outside = || {
        Value::list(vec![
            Value::Frame(frame.clone()),
            Value::Nil,
            Value::cons(Value::Int(x), Value::Int(y)),
            Value::Int(0),
        ])
    };
    if x < 0 || y < 0 {
        return Ok(outside());
    }

    let mut text_x = x;
    if whole {
        let (left_margin, left_fringe_override) = {
            let window = window.borrow();
            (
                window.margins.0,
                window.fringes.and_then(|fringes| fringes.0),
            )
        };
        let left_fringe = left_fringe_override.unwrap_or_else(|| {
            crate::editor::frame_parameter_positive_size(i, frame, "left-fringe", 8)
        }) as i128;
        let (scroll_width, vertical_side, _, _, _) = window_scroll_bar_settings(i, window);
        let left_scroll_bar = if vertical_side == Some(true) {
            scroll_width.unwrap_or(0) as i128
        } else {
            0
        };
        text_x -= left_scroll_bar + left_fringe + left_margin as i128 * char_width;
    }
    if text_x < 0 {
        return Ok(outside());
    }

    let window_column = (text_x / char_width) as usize;
    let width = crate::editor::win_body_width(i, window);
    if window_column >= width {
        return Ok(outside());
    }
    let numbering = crate::frontend::line_number_display_settings(i, window.borrow().buffer, width);
    let column = window_column.saturating_sub(numbering.gutter);
    let (row, offset_y, row_height) =
        if let Some((prefix_height, row_heights)) =
            crate::frontend::window_text_pixel_rows(i, window)
        {
            let prefix_height = prefix_height as i128;
            if y < prefix_height {
                return Ok(outside());
            }
            let vscroll = window.borrow().vscroll;
            let mut offset = (y - prefix_height) as usize;
            offset = offset.saturating_add(vscroll);
            let mut found = None;
            for (index, height) in row_heights.iter().copied().enumerate() {
                if offset < height {
                    found = Some((index, offset, height));
                    break;
                }
                offset -= height;
            }
            match found {
                Some((row, offset_y, height)) => (row, offset_y as i128, height as i128),
                None => return Ok(outside()),
            }
        } else {
            let row = (y / line_height) as usize;
            (
                row,
                y - row as i128 * line_height,
                line_height,
            )
        };
    let position = if let Some(position) = crate::frontend::position_at_display_cell(i, window, row, Some(column), true) {
        position
    } else {
        let (_, window_top, _, _) = pixel_edges_of(i, &Value::Window(window.clone()))?;
        let (_, _, _, body_bottom) = inside_pixel_edges_of(i, window)?;
        if y >= body_bottom.saturating_sub(window_top) {
            return Ok(outside());
        }
        let Some(buffer) = i.buffers.get(window.borrow().buffer) else {
            return Ok(outside());
        };
        let point_max = buffer.borrow().zv;
        point_max
    };
    let offset_x = text_x % char_width;
    let position = position as i128 + 1;
    Ok(Value::list(vec![
        Value::Window(window.clone()),
        Value::Int(position),
        Value::cons(Value::Int(x), Value::Int(y)),
        Value::Int(0),
        Value::Nil,
        Value::Int(position),
        Value::cons(Value::Int(column as i128), Value::Int(row as i128)),
        Value::Nil,
        Value::cons(Value::Int(offset_x), Value::Int(offset_y)),
        Value::cons(Value::Int(char_width), Value::Int(row_height)),
    ]))
}

fn f_update_for_mouse_movement(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let Value::Frame(frame) = &a[0] else {
        return Err(i.wrong_type_mut("framep", &a[0]));
    };
    let x = crate::lisp::builtins::want_fixnum(i, &a[1])?;
    let y = crate::lisp::builtins::want_fixnum(i, &a[2])?;
    if frame.borrow().dead || i.noninteractive {
        return Ok(Value::Nil);
    }
    let terminal = &a[0];
    if attached_tty::index(i, terminal).is_none() && local_terminal(i, terminal).is_none() {
        return Ok(Value::Nil);
    }
    let show_help = i.q("show-help-function");
    let show_help = i.symbol_value(show_help);
    let (help, inhibit_substitution) = if show_help.is_nil() || x < 0 || y < 0 {
        (Value::Nil, false)
    } else {
        let position = f_posn_at_xy(
            i, vec![a[1].clone(), a[2].clone(), terminal.clone()].into(),
        )?;
        crate::frontend::tty_hover_help(i, &position, x as usize)
    };
    let visible = if let Some(index) = attached_tty::index(i, terminal) {
        &mut i.attached_terminals[index].hover_help_visible
    } else if let Some(tty) = i.local_terminal.as_mut() {
        &mut tty.hover_help_visible
    } else {
        return Ok(Value::Nil);
    };
    let was_visible = std::mem::replace(visible, help.truthy());
    if show_help.truthy() && (was_visible || help.truthy()) {
        crate::frontend::dispatch_hover_help_value(i, &show_help, help, inhibit_substitution)?;
    }
    Ok(Value::Nil)
}

fn f_posn_at_xy(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Fposn_at_x_y: CHECK_FIXNUM X, CHECK_FIXNUM Y
    // (`fixnump' — floats and markers reject), then the optional FRAME
    // via `frame-live-p'; WHOLE is unused in batch.
    let x = crate::lisp::builtins::want_fixnum(i, &a[0])?;
    if x < -1 {
        return Err(i.wrong_type_mut("wholenump", &a[0]));
    }
    let y = crate::lisp::builtins::want_fixnum(i, &a[1])?;
    if y < -1 {
        return Err(i.wrong_type_mut("wholenump", &a[1]));
    }
    let (frame, window) = match a.get(2) {
        None | Some(Value::Nil) => (sel_frame(i), sel_window(i)),
        Some(Value::Window(window)) => {
            let window = win_live(i, &Value::Window(window.clone()))?;
            (crate::editor::frame_of_window(i, &window), Some(window))
        }
        Some(v) => (Some(crate::editor::frame_live(i, v)?), None),
    };
    let f = match frame {
        Some(f) => f,
        None => return Ok(Value::Nil),
    };
    let whole = a.get(3).is_some_and(Value::truthy);
    if super::ns_frame::has_native_layout(&f) {
        return posn_at_xy_native(i, &f, window.as_ref(), x, y, whole);
    }
    if crate::editor::frame_is_graphical(i, &f) {
        let window = window.unwrap_or_else(|| f.borrow().selected.clone());
        return posn_at_xy_graphical(i, &f, &window, x, y, whole);
    }
    let (x, y) = if let Some(window) = window {
        let (left, top, _, _) = window_pixel_edges_in_frame(i, &f, &window);
        let text_offset = if whole { 0 } else { window.borrow().margins.0 as i128 };
        (
            x.saturating_add(left).saturating_add(text_offset),
            y.saturating_add(top),
        )
    } else {
        (x, y)
    };
    let frame_position = |area| Value::list(vec![
        Value::Frame(f.clone()),
        area,
        Value::cons(Value::Int(x), Value::Int(y)),
        Value::Int(0),
    ]);
    let (menu, tabs) = super::terminal_frame_bar_rows(i, &f);
    if (menu as i128..(menu + tabs) as i128).contains(&y) {
        return Ok(frame_position(Value::Sym(i.q("tab-bar"))));
    }
    let fw = crate::editor::frame_pixel_width(i, &f) as i128;
    let fh = crate::editor::frame_pixel_height(i, &f) as i128;
    if x < 0 || y < 0 || x >= fw || y >= fh {
        return Ok(frame_position(Value::Nil));
    }
    let found = {
        let frame = f.borrow();
        frame.windows.iter().chain(frame.separate_minibuffer())
            .filter(|window| !window.borrow().dead)
            .find_map(|window| {
                let edges = window_pixel_edges_in_frame(i, &f, window);
                contains_pixel(edges, x, y).then(|| (window.clone(), edges))
            })
    };
    let Some((w, (left, top, right, bottom))) = found else {
        return Ok(frame_position(Value::Nil));
    };
    if w.borrow().minibuffer && !i.active_minibuffer().is_some_and(|active| Rc::ptr_eq(active, &w)) {
        let relative = Value::cons(Value::Int(x - left), Value::Int(y - top));
        return Ok(Value::list(vec![
            Value::Window(w),
            Value::Int(1),
            relative.clone(),
            Value::Int(0),
            Value::Nil,
            Value::Int(1),
            relative.clone(),
            Value::Nil,
            relative,
            Value::cons(Value::Int(1), Value::Int(0)),
        ]));
    }
    let (width, height) = (right - left, bottom - top);
    let margins = w.borrow().margins;
    let x = x - left;
    let window_y = y - top;
    let (header, tab, mode) = window_line_decorations(i, &w)?;
    let text_top = (tab + header) as i128;
    let mode_top = height - mode as i128;
    let (decoration, y) = if window_y < tab as i128 {
        (Some("tab-line"), window_y)
    } else if window_y < text_top {
        (Some("header-line"), window_y)
    } else if window_y >= mode_top {
        (Some("mode-line"), window_y)
    } else {
        (None, window_y - text_top)
    };
    if let Some(decoration) = decoration {
        let string = {
            let window = w.borrow();
            let lines = &window.formatted_lines;
            let line = match decoration {
                "tab-line" => &lines.tab,
                "header-line" => &lines.header,
                _ => &lines.mode,
            };
            rendered_line_glyph(&line.glyphs, 1, x).map_or(Value::Nil, |(_, _, _, source)| source)
        };
        let area = i.q(decoration);
        return Ok(Value::list(vec![
            Value::Window(w),
            Value::Sym(area),
            Value::cons(Value::Int(x), Value::Int(y)),
            Value::Int(0),
            string,
            Value::Nil,
            Value::cons(Value::Int(x), Value::Int(y)),
            Value::Nil,
            Value::cons(Value::Int(0), Value::Int(0)),
            Value::cons(Value::Int(1), Value::Int(0)),
        ]));
    }
    let row = y.max(0);
    let has_border = has_window_neighbor(&w, true);
    let right_margin = width - i128::from(has_border) - margins.1 as i128;
    let last_text_column = (right_margin - 1).max(margins.0 as i128);
    let (area, relative_x, relative_y, column) = if has_border && x == width - 1 {
        (Some("vertical-line"), x, window_y, 0)
    } else if x < margins.0 as i128 {
        (Some("left-margin"), x, y, 0)
    } else if x >= right_margin {
        (Some("right-margin"), x, y, last_text_column - margins.0 as i128)
    } else {
        let column = x - margins.0 as i128;
        (None, column, y, column)
    };
    let buf = w.borrow().buffer;
    let body_width = super::win_body_width(i, &w);
    let numbering = crate::frontend::line_number_display_settings(i, buf, body_width);
    let gutter = if numbering.offset == 0 {
        numbering.gutter
    } else {
        crate::frontend::position_at_display_cell(i, &w, row as usize, None, false)
            .map_or(numbering.gutter, |start| {
                crate::frontend::line_number_gutter_at_position(i, &w, buf, start)
            })
    };
    // The left truncation glyph precedes line numbers. The number cells
    // point to the first text glyph immediately after the gutter.
    let has_left_marker = gutter != 0 && w.borrow().hscroll > 0;
    let first_text_column = gutter as i128 + i128::from(has_left_marker);
    let text_column = if column == 0 || area == Some("left-margin") {
        0
    } else {
        (column - gutter as i128).max(i128::from(has_left_marker))
    };
    let rendered = {
        let window = w.borrow();
        let (buffer, rows) = &window.tty_display_rows;
        if *buffer == buf && (area.is_none() || area == Some("right-margin")) {
            let hit_column = if area.is_none() { x } else { last_text_column };
            rows.iter().find_map(|row| {
                row.position_at((top + window_y) as usize, (left + hit_column) as usize)
            })
        } else {
            None
        }
    };
    let displayed_position = rendered.map(|(position, _, _)| position).or_else(|| {
        crate::frontend::position_at_display_cell(i, &w, row as usize, Some(text_column as usize), false)
    });
    let string = if area.is_none() {
        rendered.and_then(|(_, object, _)| object)
            .and_then(|object| crate::frontend::mouse_object_value(i, buf, object))
            .unwrap_or(Value::Nil)
    } else {
        Value::Nil
    };
    let b = i
        .buffers
        .get(buf)
        .ok_or_else(|| i.error("No current buffer"))?;
    let bb = b.borrow();
    let nlines = bb.text.line_of_pos(bb.text.len()) + 1;
    let row_c = (row as usize).min(nlines - 1);
    let y_oob = row as usize >= nlines;
    let bol = bb.text.line_start(row_c);
    let eol = bb.text.line_end(bol);
    let len = eol - bol;
    let xu = text_column as usize;
    // GNU's tty iterator stops at the first char at or right of X —
    // past EOL it lands on the newline/EOL char, and a Y beyond the
    // buffer's last line lands at the last line's EOL.
    let pos0 = displayed_position.unwrap_or(if y_oob || xu >= len {
        bol + len
    } else {
        bol + xu
    });
    let at_line_end = pos0 == bb.text.line_end(pos0);
    drop(bb);
    let (col_row, dx, dy, object_width, object_height) = match area {
        Some("left-margin") => ((x, y), x, 0, 0, 1),
        Some("right-margin") => ((x, y), x - right_margin, 0, 0, 1),
        Some("vertical-line") => ((0, window_y), 0, window_y, 1, 0),
        _ if (1..first_text_column).contains(&column) => {
            ((column, y), column - first_text_column, 0, 1, 0)
        }
        _ if at_line_end && string.is_nil() => {
            let cached_end = {
                let window = w.borrow();
                let (buffer, rows) = &window.tty_display_rows;
                (*buffer == buf)
                    .then(|| rows.iter().find_map(|row| row.coordinates_of(pos0)))
                    .flatten()
            };
            let end = cached_end.map(|(column, row)| {
                (column - left - margins.0 as i128, row as i128 - top - text_top)
            }).or_else(|| {
                let (row, column) = crate::frontend::position_display_cell(i, &w, pos0, true)?;
                Some((column + gutter as i128, row as i128))
            });
            let (end_x, end_y) = end.unwrap_or((len as i128, row_c as i128));
            let dx = if rendered.is_some_and(|(_, _, rtl)| rtl) {
                end_x - column
            } else {
                column - end_x
            };
            ((column, y), dx.max(0), (y - end_y).max(0), 1, 0)
        }
        _ => ((column, y), 0, 0, 1, 0),
    };
    let pos = Value::Int(pos0 as i128 + 1);
    let area_or_position = area.map_or_else(|| pos.clone(), |area| Value::Sym(i.q(area)));
    Ok(Value::list(vec![
        Value::Window(w),
        area_or_position,
        Value::cons(Value::Int(relative_x), Value::Int(relative_y)),
        Value::Int(0),
        string,
        pos,
        Value::cons(Value::Int(col_row.0), Value::Int(col_row.1)),
        Value::Nil,
        Value::cons(Value::Int(dx), Value::Int(dy)),
        Value::cons(Value::Int(object_width), Value::Int(object_height)),
    ]))
}

fn f_posn_pair(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window_value = arg(&a, 1);
    let window = match &window_value {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        Value::Window(window) => {
            let live = {
                let window = window.borrow();
                !window.dead && window.horiz.is_none()
            };
            if live {
                window.clone()
            } else {
                return Err(i.error(format!(
                    "{} is not a live window",
                    i.princ_to_string(&window_value)
                )));
            }
        }
        _ => {
            return Err(i.error(format!(
                "{} is not a live window",
                i.princ_to_string(&window_value)
            )));
        }
    };
    let position = a.first().cloned().unwrap_or(Value::Nil);
    let posn = f_posn_at_point(i, vec![position, Value::Window(window.clone())].into())?;
    let Value::Cons(posn) = posn else {
        return Ok(Value::Nil);
    };
    let Ok(posn) = Value::Cons(posn).list_to_vec() else {
        return Ok(Value::Nil);
    };
    let Some(Value::Cons(coords)) = posn.get(2) else {
        return Ok(Value::Nil);
    };
    let (Some(x), Some(y)) = ({
        let coords = coords.borrow();
        (coords.car.int(), coords.cdr.int())
    }) else {
        return Ok(Value::Nil);
    };
    let (left, top, _, _) = inside_pixel_edges_of(i, &window)?;
    Ok(Value::cons(
        Value::Int(left.saturating_add(x)),
        Value::Int(top.saturating_add(y)),
    ))
}

pub(super) fn f_set_window_vscroll(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let value = match &a[1] {
        Value::Int(value) => *value as f64,
        Value::BigInt(value) => value.to_f64().unwrap_or_else(|| {
            if value.sign() == num_bigint::Sign::Minus {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        }),
        Value::Float(value) => **value,
        other => return Err(i.wrong_type_mut("numberp", other)),
    };
    let pixels_p = a.get(2).is_some_and(Value::truthy);
    let Some(frame) = crate::editor::frame_of_window(i, &window)
        .filter(|frame| crate::editor::frame_is_graphical(i, frame))
    else {
        return Ok(Value::Int(0));
    };
    let value = if value.is_nan() { 0.0 } else { value.max(0.0) };
    let line_height = crate::editor::frame_char_height(i, &frame).max(1) as f64;
    let scale = if pixels_p { 1.0 } else { line_height };
    let pixels = (value * scale).clamp(0.0, usize::MAX as f64).trunc() as usize;
    {
        let mut window = window.borrow_mut();
        window.vscroll = pixels;
        window.preserve_vscroll = a.get(3).is_some_and(Value::truthy);
        window.suspend_vscroll = true;
    }
    if pixels_p {
        Ok(arg(&a, 1).clone())
    } else if pixels == 0 {
        Ok(Value::Int(0))
    } else {
        Ok(Value::float(pixels as f64 / line_height))
    }
}

fn f_scroll_left(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU Fscroll_left: changes hscroll only — point does NOT move;
    // `suspend_auto_hscroll' keeps auto-hscroll from undoing it until
    // point changes (xdisp.c window-point vs old_pointm check).
    let w = sel_window(i).ok_or_else(|| i.error("No window"))?;
    let default = w.borrow().width.saturating_sub(2) as i128;
    let n = crate::editor::scroll_arg(i, &arg(&a, 0), default)?;
    let min = arg(&a, 1).truthy();
    let mut wb = w.borrow_mut();
    // GNU Fscroll_left: set_window_hscroll(w, w->hscroll + arg) with
    // clip_to_bounds(0, ·, MOST_POSITIVE_FIXNUM) — negative arg scrolls
    // right.
    let new = (wb.hscroll as i128 + n).clamp(0, (1 << 61) - 1) as usize;
    wb.hscroll = new;
    if min {
        wb.min_hscroll = new;
    }
    wb.suspend_hscroll = true;
    Ok(Value::Int(new as i128))
}

fn f_scroll_right(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = sel_window(i).ok_or_else(|| i.error("No window"))?;
    let default = w.borrow().width.saturating_sub(2) as i128;
    let n = crate::editor::scroll_arg(i, &arg(&a, 0), default)?;
    let min = arg(&a, 1).truthy();
    let mut wb = w.borrow_mut();
    // GNU Fscroll_right: set_window_hscroll(w, w->hscroll - arg) —
    // negative arg scrolls LEFT (hscroll grows); clip to fixnum.
    let new = (wb.hscroll as i128 - n).clamp(0, (1 << 61) - 1) as usize;
    wb.hscroll = new;
    if min {
        wb.min_hscroll = new;
    }
    wb.suspend_hscroll = true;
    Ok(Value::Int(new as i128))
}

fn f_window_margins(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = match &arg(&a, 0) {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        Value::Window(w) if !w.borrow().dead => w.clone(),
        other => return Err(i.wrong_type_mut("window-live-p", other)),
    };
    let m = w.borrow().margins;
    // GNU always returns (LEFT . RIGHT), nil sides for zero margins.
    let lv = if m.0 == 0 {
        Value::Nil
    } else {
        Value::Int(m.0 as i128)
    };
    let rv = if m.1 == 0 {
        Value::Nil
    } else {
        Value::Int(m.1 as i128)
    };
    Ok(Value::cons(lv, rv))
}

#[derive(Clone, Copy)]
struct PixelMap {
    root_left: usize,
    root_top: usize,
    top_offset_y: usize,
    scale_x: f64,
    scale_y: f64,
}

fn frame_pixel_map(i: &Interp, frame: &FrameRef) -> PixelMap {
    if frame.borrow().tty_layout.is_some() || !crate::editor::frame_is_graphical(i, frame) {
        return PixelMap {
            root_left: 0,
            root_top: 0,
            top_offset_y: 0,
            scale_x: 1.0,
            scale_y: 1.0,
        };
    }
    let root = frame.borrow().root.clone();
    let (root_left, root_top, root_width, root_height) = root
        .as_ref()
        .map(|root| {
            let root = root.borrow();
            (root.left, root.top, root.width, root.height)
        })
        .unwrap_or_else(|| {
            let frame = frame.borrow();
            (0, 0, frame.width, frame.height.saturating_sub(1))
        });
    let char_width = crate::editor::frame_char_width(i, frame);
    let char_height = crate::editor::frame_char_height(i, frame);
    if let Some(root) = root
        && let Some((width, height)) = crate::editor::ns_frame::root_window_pixels(i, frame, &root)
    {
        return PixelMap {
            root_left,
            root_top,
            top_offset_y: crate::editor::ns_frame::tab_bar_size(i, frame).pixels,
            scale_x: if root_width == 0 { char_width as f64 } else { width as f64 / root_width as f64 },
            scale_y: if root_height == 0 { char_height as f64 } else { height as f64 / root_height as f64 },
        };
    }
    let width = crate::editor::frame_pixel_width(i, frame);
    let (frame_height, minibuffer_height) = {
        let frame = frame.borrow();
        (
            frame.height,
            frame
                .minibuffer
                .as_ref()
                .map(|window| window.borrow().height)
                .unwrap_or(1),
        )
    };
    let chrome = crate::frontend::frame_chrome_layout(i, frame, frame_height);
    let height = crate::editor::frame_pixel_height(i, frame)
        .saturating_sub(minibuffer_height.saturating_mul(char_height))
        .saturating_sub(chrome.top_pixels)
        .saturating_sub(chrome.bottom_pixels);
    PixelMap {
        root_left,
        root_top,
        top_offset_y: chrome.top_pixels,
        scale_x: if root_width > 0 {
            width as f64 / root_width as f64
        } else {
            char_width as f64
        },
        scale_y: if root_height > 0 {
            height as f64 / root_height as f64
        } else {
            char_height as f64
        },
    }
}

fn pixelize_cell_edges(map: PixelMap, edges: (i128, i128, i128, i128)) -> (i128, i128, i128, i128) {
    let scale_x =
        |x: i128| (x.saturating_sub(map.root_left as i128) as f64 * map.scale_x).round() as i128;
    let scale_y = |y: i128| {
        (y.saturating_sub(map.root_top as i128) as f64 * map.scale_y).round() as i128
            + map.top_offset_y as i128
    };
    (
        scale_x(edges.0),
        scale_y(edges.1),
        scale_x(edges.2),
        scale_y(edges.3),
    )
}

pub(crate) fn window_pixel_scale_x(i: &Interp, window: &WindowRef) -> f64 {
    crate::editor::frame_of_window(i, window)
        .map(|frame| frame_pixel_map(i, &frame).scale_x)
        .unwrap_or(1.0)
}

pub(crate) fn window_pixel_scale_y(i: &Interp, window: &WindowRef) -> f64 {
    crate::editor::frame_of_window(i, window)
        .map(|frame| frame_pixel_map(i, &frame).scale_y)
        .unwrap_or(1.0)
}

fn window_line_decorations(i: &mut Interp, w: &WindowRef) -> Result<(usize, usize, usize), Flow> {
    let (minibuffer, leaf) = {
        let wb = w.borrow();
        (wb.minibuffer, wb.horiz.is_none())
    };
    let (header, tab, mode) = if leaf && !minibuffer {
        (
            window_format_line_height(i, &w, "header-line-format")?,
            window_format_line_height(i, &w, "tab-line-format")?,
            window_mode_line_height(i, &w)?,
        )
    } else {
        (0, 0, 0)
    };
    Ok((header, tab, mode))
}

/// GUI pixel edges scale the window tree to the current frame size. Body
/// edges then remove header, tab, and mode rows using their actual pixel
/// height rather than the pre-resize cell allocation.
pub(super) fn inside_pixel_edges_of(i: &mut Interp, w: &WindowRef) -> Result<(i128, i128, i128, i128), Flow> {
    let (header, tab, mode) = window_line_decorations(i, w)?;
    let Some(frame) = frame_of_window(i, w) else {
        return Err(i.error("No frame"));
    };
    let char_height = crate::editor::frame_char_height(i, &frame) as i128;
    let full = pixel_edges_of(i, &Value::Window(w.clone()))?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        let margins = w.borrow().margins;
        let left = full.0 + margins.0 as i128;
        let right = full.2 - margins.1 as i128 - i128::from(has_window_neighbor(w, true));
        let top = full.1 + (header + tab) as i128;
        let bottom = full.3 - mode as i128;
        return Ok((left, top, right.max(left), bottom.max(top)));
    }
    let (right_divider, bottom_divider) = window_divider_widths(i, &frame, w);
    let (_, _, scroll_height, horizontal, _) = window_scroll_bar_settings(i, w);
    let scroll_height = scroll_height.unwrap_or(0) as i128;
    let mut top = full.1 + (header + tab) as i128 * char_height;
    let mut bottom = full.3 - mode as i128 * char_height - bottom_divider as i128;
    match horizontal {
        Some(true) => top += scroll_height,
        Some(false) => bottom -= scroll_height,
        None => (),
    }
    Ok((full.0, top, full.2 - right_divider as i128, bottom.max(top)))
}

pub(crate) fn window_pixel_sizes(i: &mut Interp, window: &WindowRef) -> Result<[usize; 4], Flow> {
    let Some(frame) = frame_of_window(i, window) else {
        return Err(i.error("No frame"));
    };
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok([0; 4]);
    }
    let (total, body) = if crate::editor::ns_frame::has_native_layout(&frame) {
        (
            super::native_window_pixel_bounds(i, &frame, window, false)?,
            super::native_window_pixel_bounds(i, &frame, window, true)?,
        )
    } else {
        (
            pixel_edges_of(i, &Value::Window(window.clone()))?,
            inside_pixel_edges_of(i, window)?,
        )
    };
    let extent = |start: i128, end: i128| {
        usize::try_from(end.saturating_sub(start).max(0)).unwrap_or(0)
    };
    Ok([
        extent(total.0, total.2),
        extent(total.1, total.3),
        extent(body.0, body.2),
        extent(body.1, body.3),
    ])
}

pub(crate) fn pixelwise_window_origin_offset(w: &WindowRef, cell_size: (i128, i128)) -> (i128, i128) {
    let mut left = 0i128;
    let mut top = 0i128;
    let mut child = w.clone();
    while let Some(parent) = crate::editor::w_parent(&child) {
        let (axis, siblings, parent_left, parent_top) = {
            let parent = parent.borrow();
            (parent.horiz, parent.children.clone(), parent.left as i128, parent.top as i128)
        };
        if let Some(horizontal) = axis {
            let mut preceding_cells = 0;
            for sibling in &siblings {
                if Rc::ptr_eq(sibling, &child) {
                    break;
                }
                if horizontal {
                    left += pixelwise_window_extent_adjustment(sibling, true);
                    preceding_cells += sibling.borrow().width as i128;
                } else {
                    top += pixelwise_window_extent_adjustment(sibling, false);
                    preceding_cells += sibling.borrow().height as i128;
                }
            }
            // Pending pixel layouts round each edge separately. Their cell
            // origins can differ from the sum of the preceding cell widths.
            let data = child.borrow();
            if horizontal {
                left += (parent_left + preceding_cells - data.left as i128) * cell_size.0;
            } else {
                top += (parent_top + preceding_cells - data.top as i128) * cell_size.1;
            }
        }
        child = parent;
    }
    (left, top)
}

pub(super) fn pixel_edges_of(i: &mut Interp, v: &Value) -> Result<(i128, i128, i128, i128), Flow> {
    let w = win_of(i, v)?;
    let Some(frame) = frame_of_window(i, &w) else {
        return Err(i.error("No frame"));
    };
    Ok(window_pixel_edges_in_frame(i, &frame, &w))
}

pub(crate) fn window_pixel_edges_in_frame(
    i: &Interp,
    frame: &FrameRef,
    w: &WindowRef,
) -> (i128, i128, i128, i128) {
    if let Some(edges) = crate::editor::ns_frame::minibuffer_pixel_edges(i, frame, w) {
        return edges;
    }
    let mut edges = {
        let wb = w.borrow();
        (
            wb.left as i128,
            wb.top as i128,
            (wb.left + wb.width) as i128,
            (wb.top + wb.height) as i128,
        )
    };
    if !crate::editor::frame_is_graphical(i, frame) {
        let frame = frame.borrow();
        if frame.tty_layout.is_none() {
            let offsets = frame.batch_pixel_row_offsets;
            let offset = if frame.separate_minibuffer().is_some_and(|mini| Rc::ptr_eq(mini, w)) {
                offsets.1
            } else {
                offsets.0
            };
            edges.1 -= offset;
            edges.3 -= offset;
        }
    }
    let map = frame_pixel_map(i, frame);
    let cell_size = (map.scale_x.round() as i128, map.scale_y.round() as i128);
    let mut edges = pixelize_cell_edges(map, edges);
    let (left, top) = pixelwise_window_origin_offset(w, cell_size);
    let width_adjustment = pixelwise_window_extent_adjustment(w, true);
    let height_adjustment = pixelwise_window_extent_adjustment(w, false);
    edges.0 += left;
    edges.1 += top;
    edges.2 += left + width_adjustment;
    edges.3 += top + height_adjustment;
    edges
}

pub(super) fn window_pixel_extent(
    i: &mut Interp, window: &WindowRef, horizontal: bool,
) -> Result<i128, Flow> {
    let (left, top, right, bottom) = pixel_edges_of(i, &Value::Window(window.clone()))?;
    Ok(if horizontal { right - left } else { bottom - top })
}

fn f_window_pixel_edges4(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = crate::editor::win_err_valid(i, &arg(&a, 0))?;
    if let Some(frame) = frame_of_window(i, &w)
        && crate::editor::ns_frame::has_native_layout(&frame)
    {
        return super::native_window_edges(i, &frame, &w, false, false, true);
    }
    let (l, t, r, b) = pixel_edges_of(i, &arg(&a, 0))?;
    Ok(Value::list(vec![
        Value::Int(l),
        Value::Int(t),
        Value::Int(r),
        Value::Int(b),
    ]))
}

fn f_window_edges4(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU `window-pixel-edges'/`window-inside-pixel-edges': the arg is
    // decode_live_window — plain "X is not a live window" error.
    let w = crate::editor::win_err_live(i, &arg(&a, 0))?;
    if let Some(frame) = frame_of_window(i, &w)
        && crate::editor::ns_frame::has_native_layout(&frame)
    {
        return super::native_window_edges(i, &frame, &w, true, false, true);
    }
    let (l, t, r, b) = inside_pixel_edges_of(i, &w)?;
    Ok(Value::list(vec![
        Value::Int(l),
        Value::Int(t),
        Value::Int(r),
        Value::Int(b),
    ]))
}

/// `window-absolute-pixel-edges'/`window-inside-absolute-pixel-edges':
/// GNU decodes a valid window ("X is not a valid window") then calls
/// `frame-edges', which is nil on a tty — the list arithmetic dies
/// with `wrong-type-argument number-or-marker-p nil'.
fn f_window_absolute_edges4(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = crate::editor::win_err_valid(i, &arg(&a, 0))?;
    let Some(frame) = crate::editor::frame_of_window(i, &w) else {
        return Err(i.wrong_type_mut("number-or-marker-p", &Value::Nil));
    };
    if crate::editor::ns_frame::has_native_layout(&frame) {
        return super::native_window_edges(i, &frame, &w, false, true, true);
    }
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(i.wrong_type_mut("number-or-marker-p", &Value::Nil));
    }
    let (l, t, r, b) = pixel_edges_of(i, &Value::Window(w))?;
    let l = l + crate::editor::frame_pixel_left(i, &frame);
    let r = r + crate::editor::frame_pixel_left(i, &frame);
    let t = t + crate::editor::frame_pixel_top(i, &frame);
    let b = b + crate::editor::frame_pixel_top(i, &frame);
    Ok(Value::list(vec![
        Value::Int(l),
        Value::Int(t),
        Value::Int(r),
        Value::Int(b),
    ]))
}

/// `window-absolute-body-pixel-edges': live-window decode ("X is not
/// a live window"), then the same `frame-edges' → nil → wta path.
fn f_window_absolute_body_edges4(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = crate::editor::win_err_live(i, &arg(&a, 0))?;
    let Some(frame) = crate::editor::frame_of_window(i, &w) else {
        return Err(i.wrong_type_mut("number-or-marker-p", &Value::Nil));
    };
    if crate::editor::ns_frame::has_native_layout(&frame) {
        return super::native_window_edges(i, &frame, &w, true, true, true);
    }
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(i.wrong_type_mut("number-or-marker-p", &Value::Nil));
    }
    let (l, t, r, b) = inside_pixel_edges_of(i, &w)?;
    let l = l + crate::editor::frame_pixel_left(i, &frame);
    let r = r + crate::editor::frame_pixel_left(i, &frame);
    let t = t + crate::editor::frame_pixel_top(i, &frame);
    let b = b + crate::editor::frame_pixel_top(i, &frame);
    Ok(Value::list(vec![
        Value::Int(l),
        Value::Int(t),
        Value::Int(r),
        Value::Int(b),
    ]))
}

fn f_window_body_edges4(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // Body excludes the header, tab, and mode lines.
    let w = crate::editor::win_err_live(i, &arg(&a, 0))?;
    if let Some(frame) = frame_of_window(i, &w)
        && crate::editor::ns_frame::has_native_layout(&frame)
    {
        return super::native_window_edges(i, &frame, &w, true, false, true);
    }
    let (l, t, r, b) = inside_pixel_edges_of(i, &w)?;
    Ok(Value::list(vec![
        Value::Int(l),
        Value::Int(t),
        Value::Int(r),
        Value::Int(b),
    ]))
}

fn f_window_screen_lines(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_of(i, &arg(&a, 0))?;
    let frame = frame_of_window(i, &w);
    let (_, top, _, bottom) = if let Some(frame) = &frame
        && crate::editor::ns_frame::has_native_layout(frame)
    {
        super::native_window_pixel_bounds(i, frame, &w, true)?
    } else {
        inside_pixel_edges_of(i, &w)?
    };
    let line_height_function = i.q("default-line-height");
    let line_height = if i.fbound_p(line_height_function) {
        i.apply(&Value::Sym(line_height_function), Vec::new())?
    } else {
        Value::Int(
            frame
                .as_ref()
                .map_or(1, |frame| crate::editor::frame_char_height(i, frame).max(1))
                as i128,
        )
    };
    let line_height = match line_height {
        Value::Float(height) if height.is_finite() && *height > 0.0 => *height,
        value => value
            .int()
            .filter(|height| *height > 0)
            .map(|height| height as f64)
            .unwrap_or_else(|| {
                frame
                    .as_ref()
                    .map(|frame| crate::editor::frame_char_height(i, frame).max(1))
                    .unwrap_or(1) as f64
            }),
    };
    let text_height = bottom.saturating_sub(top).max(0) as f64;
    Ok(Value::float(text_height / line_height))
}

// ---------- frames ----------

fn f_frame_root_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_or_win(i, &arg(&a, 0))?;
    // GNU: the lone live window IS the root; once split the root is
    // the internal combination window maintained by split/delete.
    match &f.borrow().root {
        Some(r) => Ok(Value::Window(r.clone())),
        None => Ok(Value::Nil),
    }
}

fn f_frame_sel_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_or_win(i, &arg(&a, 0))?;
    Ok(Value::Window(f.borrow().selected.clone()))
}
/// GNU `frame-old-selected-window' — `old_selected_window' slot:
/// the window selected before the last `do_switch_frame'; nil for
/// a frame that has never been switched away from.
fn f_frame_sel_window_live(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_live(i, &arg(&a, 0))?;
    let fb = f.borrow();
    Ok(fb
        .old_selected
        .as_ref()
        .map(|w| Value::Window(w.clone()))
        .unwrap_or(Value::Nil))
}

/// Leftmost/topmost live leaf of W's subtree.
fn first_leaf(w: &WindowRef) -> WindowRef {
    let first = {
        let wb = w.borrow();
        if wb.horiz.is_some() {
            wb.children.first().cloned()
        } else {
            None
        }
    };
    match first {
        Some(k) => first_leaf(&k),
        None => w.clone(),
    }
}

fn f_frame_first_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU `frame_first_window' walks the window tree to the leftmost/
    // topmost leaf.
    let f = crate::editor::frame_or_win(i, &arg(&a, 0))?;
    match f.borrow().root.as_ref().map(first_leaf) {
        Some(w) => Ok(Value::Window(w)),
        None => Ok(Value::Nil),
    }
}

fn f_minibuffer_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_live(i, &arg(&a, 0))?;
    Ok(crate::editor::frame_minibuffer(i, &f).map_or(Value::Nil, Value::Window))
}

fn f_run_window_configuration_change_hook(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live(i, &arg(&a, 0))?;
    super::changes::configuration_hook(i, &frame)?;
    Ok(Value::Nil)
}
fn f_tty_frame_at(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let (Some(x), Some(y)) = (a[0].int(), a[1].int()) else {
        return Ok(Value::Nil);
    };
    let Some(frame) = tty_top_frame(i, &Value::Nil) else {
        return Ok(Value::Nil);
    };
    let (width, height) = {
        let frame = frame.borrow();
        (frame.width as i128, frame.height as i128)
    };
    if !(0..=width).contains(&x) || !(0..=height).contains(&y) {
        return Ok(Value::Nil);
    }
    Ok(Value::list(vec![Value::Frame(frame), Value::Int(x), Value::Int(y)]))
}
/// tty-top-frame: terminal-live-p check on the optional TERMINAL.
fn f_tty_top_frame(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    want_terminal_live(i, &terminal)?;
    Ok(tty_top_frame(i, &terminal).map_or(Value::Nil, Value::Frame))
}

pub(super) fn tty_top_frame(i: &Interp, terminal: &Value) -> Option<FrameRef> {
    if let Some(index) = attached_tty::index(i, terminal) {
        return attached_tty::foreground_frame(i, &i.attached_terminals[index]).cloned();
    }
    local_terminal(i, terminal)?;
    let selected = sel_frame(i)?;
    local_terminal(i, &Value::Frame(selected.clone())).map(|_| selected)
}
fn f_frame_initial_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match frame_of(i, &arg(&a, 0)) {
        // GNU compares against Vframe_initial_frame — the frame created
        // at startup, i.frames[0] in our model.  A non-frame arg just
        // compares false -> nil (no error).
        Ok(f) => Ok(Value::from_bool(
            i.frames
                .first()
                .map(|sf| Rc::ptr_eq(sf, &f))
                .unwrap_or(false),
        )),
        Err(_) => Ok(Value::Nil),
    }
}

fn f_frame_id(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_live(i, &arg(&a, 0))?;
    let id = f.borrow().lisp_id;
    Ok(if id == 0 { Value::Nil } else { Value::Int(id as i128) })
}

fn f_frame_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_of(i, &arg(&a, 0))?;
    let width = crate::editor::ns_frame::dimensions(i, &f)
        .map_or_else(|| {
            let frame = f.borrow();
            super::batch_window_dimensions(&frame).map_or(frame.width, |(width, _, _)| width)
        }, |size| size.total.0);
    Ok(Value::Int(width as i128))
}

fn f_frame_text_cols(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_of(i, &arg(&a, 0))?;
    let cols = frame_text_cols(i, &frame);
    Ok(Value::Int(cols as i128))
}

fn frame_text_cols(i: &Interp, frame: &FrameRef) -> usize {
    crate::editor::ns_frame::dimensions(i, frame).map_or_else(|| {
        let frame = frame.borrow();
        super::batch_window_dimensions(&frame).map_or(frame.width, |size| size.0)
    }, |size| size.text_cells.0)
}

fn frame_text_lines(i: &Interp, frame: &crate::editor::FrameRef) -> usize {
    if let Some(size) = crate::editor::ns_frame::dimensions(i, frame) {
        return size.text_cells.1;
    }
    let (height, text_margin) = {
        let frame = frame.borrow();
        if let Some((_, height, _)) = super::batch_window_dimensions(&frame) {
            return height;
        }
        (frame.height, frame.text_margin)
    };
    let mut lines = height.saturating_sub(text_margin);
    if crate::editor::frame_is_graphical(i, frame) {
        let tool_bar_rows = crate::frontend::tool_bar_rows_for_frame(i, frame, height);
        let tab_bar_rows =
            crate::editor::frame_parameter_positive_size(i, frame, "tab-bar-lines", 0)
                .min(height.saturating_sub(1 + tool_bar_rows));
        lines = lines.saturating_sub(tool_bar_rows).saturating_sub(tab_bar_rows);
    }
    lines
}

fn f_frame_text_lines(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_of(i, &arg(&a, 0))?;
    Ok(Value::Int(frame_text_lines(i, &frame) as i128))
}

fn f_frame_text_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_of(i, &arg(&a, 0))?;
    if let Some(size) = crate::editor::ns_frame::dimensions(i, &frame) {
        return Ok(Value::Int(size.text.0 as i128));
    }
    let width = frame_text_cols(i, &frame);
    let pixels = width.saturating_mul(crate::editor::frame_char_width(i, &frame));
    Ok(Value::Int(pixels as i128))
}

fn f_frame_text_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_of(i, &arg(&a, 0))?;
    if let Some(size) = crate::editor::ns_frame::dimensions(i, &frame) {
        return Ok(Value::Int(size.text.1 as i128));
    }
    let pixels = frame_text_lines(i, &frame)
        .saturating_mul(crate::editor::frame_char_height(i, &frame));
    Ok(Value::Int(pixels as i128))
}

fn f_frame_native_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_of(i, &arg(&a, 0))?;
    let width = if let Some(size) = crate::editor::ns_frame::dimensions(i, &frame) {
        size.native.0
    } else if crate::editor::frame_is_graphical(i, &frame) || frame.borrow().batch_resized {
        crate::editor::frame_pixel_width(i, &frame)
    } else {
        frame.borrow().width
    };
    Ok(Value::Int(width as i128))
}

fn f_frame_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_of(i, &arg(&a, 0))?;
    let height = crate::editor::ns_frame::dimensions(i, &f)
        .map_or_else(|| {
            let frame = f.borrow();
            frame.batch_native_height.unwrap_or(frame.height)
        }, |size| size.total.1);
    Ok(Value::Int(height as i128))
}

fn f_frame_native_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_of(i, &arg(&a, 0))?;
    let height = if let Some(size) = crate::editor::ns_frame::dimensions(i, &frame) {
        size.native.1
    } else if crate::editor::frame_is_graphical(i, &frame) || frame.borrow().batch_resized {
        crate::editor::frame_pixel_height(i, &frame)
    } else {
        frame.borrow().height
    };
    Ok(Value::Int(height as i128))
}

fn f_set_frame_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_live(i, &arg(&a, 0))?;
    let h = want_int(i, &a[1])?;
    if crate::editor::ns_frame::resize(i, &f, None, Some(h), arg(&a, 3).truthy())? {
        return Ok(Value::Nil);
    }
    if super::tty_layout::resize(i, &f, None, Some(h), arg(&a, 2).truthy())
        || super::resize_batch_frame(i, &f, None, Some(h))?
    {
        return Ok(Value::Nil);
    }
    f.borrow_mut().height = h.max(1) as usize;
    Ok(Value::Nil)
}

fn f_set_frame_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_live(i, &arg(&a, 0))?;
    let w = want_int(i, &a[1])?;
    if crate::editor::ns_frame::resize(i, &f, Some(w), None, arg(&a, 3).truthy())? {
        return Ok(Value::Nil);
    }
    if super::tty_layout::resize(i, &f, Some(w), None, arg(&a, 2).truthy())
        || super::resize_batch_frame(i, &f, Some(w), None)?
    {
        return Ok(Value::Nil);
    }
    f.borrow_mut().width = w.max(1) as usize;
    Ok(Value::Nil)
}

fn f_set_frame_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let f = crate::editor::frame_live(i, &arg(&a, 0))?;
    let w = want_int(i, &a[1])?;
    let h = want_int(i, &a[2])?;
    if crate::editor::ns_frame::resize(i, &f, Some(w), Some(h), arg(&a, 3).truthy())? {
        return Ok(Value::Nil);
    }
    if super::tty_layout::resize(i, &f, Some(w), Some(h), false)
        || super::resize_batch_frame(i, &f, Some(w), Some(h))?
    {
        return Ok(Value::Nil);
    }
    let width = w.max(1);
    let height = h.max(1);
    let width_parameter = Value::Sym(i.q("width"));
    let height_parameter = Value::Sym(i.q("height"));
    let mut fb = f.borrow_mut();
    fb.width = usize::try_from(width).unwrap_or(usize::MAX);
    fb.height = usize::try_from(height).unwrap_or(usize::MAX);
    let mut parameters = fb.params.clone();
    parameters =
        crate::lisp::eval::plist_put_front(&parameters, &width_parameter, Value::Int(width));
    parameters =
        crate::lisp::eval::plist_put_front(&parameters, &height_parameter, Value::Int(height));
    fb.params = parameters;
    Ok(Value::Nil)
}

fn f_frame_list(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let fs: Vec<Value> = i.frames.iter().map(|f| Value::Frame(f.clone())).collect();
    Ok(Value::list(fs))
}

fn f_tty_suppress_bold_inverse_default_colors(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let suppress = arg(&a, 0);
    i.tty_suppress_bold_inverse_default_colors = suppress.truthy();
    Ok(suppress)
}

fn f_tty_colors(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    want_terminal_live(i, &terminal)?;
    Ok(Value::Int(tty_color_cells(i, &terminal) as i128))
}

pub(crate) fn tty_color_cells(i: &Interp, terminal: &Value) -> usize {
    let attached = attached_tty::index(i, terminal);
    let physical = if let Some(index) = attached {
        i.attached_terminals[index].color_cells
    } else {
        local_terminal(i, terminal).map_or(0, |tty| tty.color_cells)
    };
    match terminal {
        Value::Frame(frame) => super::terminal_frame_color_cells(i, frame, physical),
        _ => {
            let frame = if let Some(index) = attached {
                attached_tty::foreground_frame(i, &i.attached_terminals[index])
            } else {
                i.selected_frame.as_ref()
            };
            frame.map_or(physical, |frame| super::terminal_frame_color_cells(i, frame, physical))
        }
    }
}

fn f_tty_color_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::from_bool(f_tty_colors(i, a)?.int().is_some_and(|n| n > 0)))
}

fn tty_physical_size(i: &Interp, frame: &Value) -> Option<(usize, usize)> {
    if let Some(index) = attached_tty::index(i, frame) {
        i.attached_terminal_backend.as_ref()?.size(&i.attached_terminals[index].name)
    } else {
        local_terminal(i, frame).map(|tty| (tty.size)())
    }
}

pub(crate) fn tty_frame_display_size(i: &Interp, frame: &crate::editor::FrameRef) -> Option<(usize, usize)> {
    let device = frame.borrow().tty_layout.as_ref()?.device.clone();
    let physical = tty_physical_size(i, &Value::Frame(frame.clone()))
        .or_else(|| super::tty_layout::physical_size(frame))?;
    Some(device.display_size(physical))
}

fn tty_display_size(i: &Interp, display: Value) -> (usize, usize) {
    // GNU uses a frame argument directly. Every other value selects the
    // current frame, including a terminal object.
    let frame = match display {
        Value::Frame(_) => display,
        _ => Value::Nil,
    };
    let selected = match &frame {
        Value::Frame(frame) => Some(frame),
        _ => i.selected_frame.as_ref(),
    };
    selected.and_then(|frame| tty_frame_display_size(i, frame))
        .or_else(|| tty_physical_size(i, &frame))
        .unwrap_or((80, 25))
}

fn f_tty_px_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::Int(tty_display_size(i, arg(&a, 0)).0 as i128))
}

fn f_tty_px_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    Ok(Value::Int(tty_display_size(i, arg(&a, 0)).1 as i128))
}

pub(crate) fn f_tty_type(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    want_terminal_live(i, &terminal)?;
    let kind = if let Some(index) = attached_tty::index(i, &terminal) {
        Some(i.attached_terminals[index].kind.as_str())
    } else {
        local_terminal(i, &terminal).map(|tty| tty.kind.as_str())
    };
    Ok(kind.filter(|kind| !kind.is_empty()).map_or(Value::Nil, Value::string))
}

/// nil or the terminal record; anything else is a terminal-live-p error.
pub(crate) fn want_terminal_live(i: &mut Interp, v: &Value) -> EvalResult {
    match v {
        Value::Nil => Ok(Value::Nil),
        // GNU accepts a live frame where a terminal is expected (the
        // frame's terminal is used).
        Value::Frame(frame) if !frame.borrow().dead => Ok(Value::Nil),
        w if is_terminal(i, w) => Ok(Value::Nil),
        other => Err(i.wrong_type_mut("terminal-live-p", other)),
    }
}

fn f_tty_no_underline(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    want_terminal_live(i, &terminal)?;
    if let Some(index) = attached_tty::index(i, &terminal) {
        let tty = &mut i.attached_terminals[index];
        if let Some(backend) = &i.attached_terminal_backend {
            backend.disable_plain_underline(&tty.name);
        }
        tty.face_capabilities.underline = false;
    } else if local_terminal(i, &terminal).is_some()
        && let Some(tty) = &mut i.local_terminal
    {
        if let Some(output) = &tty.device_output {
            (output.disable_plain_underline)();
        }
        tty.face_capabilities.underline = false;
    }
    Ok(Value::Nil)
}

/// `window-live-p' check on an optional arg, then nil (all our
/// windows are live).
fn f_window_lines_pixel_dimensions(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    if i.noninteractive {
        return Ok(Value::Nil);
    }
    if let Some(frame) = frame_of_window(i, &window)
        && super::ns_frame::has_native_layout(&frame)
    {
        return native_window_lines_pixel_dimensions(i, &frame, &window, &a);
    }
    let (height, minibuffer, leaf, width) = {
        let window = window.borrow();
        (
            window.height,
            window.minibuffer,
            window.horiz.is_none(),
            window.width,
        )
    };
    let frame = crate::editor::frame_of_window(i, &window);
    let char_height = frame
        .as_ref()
        .map(|frame| crate::editor::frame_char_height(i, frame))
        .unwrap_or(1)
        .max(1);
    let char_width = frame
        .as_ref()
        .map(|frame| crate::editor::frame_char_width(i, frame))
        .unwrap_or(1)
        .max(1);
    let rendered_rows = (height as f64 * window_pixel_scale_y(i, &window) / char_height as f64)
        .round()
        .max(0.0) as usize;
    let (header, tab, mode) = if leaf && !minibuffer {
        (
            window_format_line_height(i, &window, "header-line-format")?,
            window_format_line_height(i, &window, "tab-line-format")?,
            window_mode_line_height(i, &window)?,
        )
    } else {
        (0, 0, 0)
    };
    let body_lines = rendered_rows.saturating_sub(header.saturating_add(tab).saturating_add(mode));
    let body_start = header.saturating_add(tab);
    let total_lines = body_start.saturating_add(body_lines).saturating_add(mode);
    if total_lines == 0 {
        return Ok(Value::Nil);
    }
    let body = a.get(3).is_some_and(Value::truthy);
    let inverse = a.get(4).is_some_and(Value::truthy);
    let left = a.get(5).is_some_and(Value::truthy);
    let body_end = body_start.saturating_add(body_lines);
    let first = match a.get(1) {
        None | Some(Value::Nil) if body => body_start,
        None | Some(Value::Nil) => 0,
        Some(value) => want_int(i, value)?.max(0) as usize,
    };
    let last = match a.get(2) {
        None | Some(Value::Nil) if body => body_end.saturating_sub(1),
        None | Some(Value::Nil) => total_lines.saturating_sub(1),
        Some(value) => want_int(i, value)?.max(0) as usize,
    };
    if first > last {
        return Ok(Value::Nil);
    }
    let width_cells = if body {
        crate::editor::win_body_width(i, &window)
    } else {
        width
    };
    let width_pixels = (width_cells as f64 * window_pixel_scale_x(i, &window))
        .round()
        .max(0.0) as usize;
    let mut rows = Vec::new();
    for index in first..=last.min(total_lines.saturating_sub(1)) {
        let text_row = (body_start..body_end).contains(&index);
        let (row_columns, first_columns) = if text_row {
            window_line_display_metrics(i, &window, index - body_start)
        } else {
            (0, 0)
        };
        let row_width = row_columns.saturating_mul(char_width).min(width_pixels);
        let left_glyph_width = first_columns.saturating_mul(char_width).min(width_pixels);
        let x = if left && inverse {
            left_glyph_width
        } else if left {
            width_pixels.saturating_sub(left_glyph_width)
        } else if inverse {
            width_pixels.saturating_sub(row_width)
        } else {
            row_width
        };
        let row_bottom = index.saturating_add(1).saturating_mul(char_height);
        let y = if body {
            row_bottom.saturating_sub(body_start.saturating_mul(char_height))
        } else {
            row_bottom
        };
        rows.push(Value::cons(Value::Int(x as i128), Value::Int(y as i128)));
    }
    Ok(Value::list(rows))
}

fn native_window_lines_pixel_dimensions(
    i: &mut Interp,
    frame: &FrameRef,
    window: &WindowRef,
    args: &crate::lisp::Argv,
) -> EvalResult {
    if !window_display_is_current(i, window) {
        return Ok(Value::Nil);
    }
    let _automatic_compositions = crate::frontend::prepare_window_automatic_compositions(i, window)?;
    let edges = window_pixel_edges_in_frame(i, frame, window);
    let geometry = NativeWindowGeometry::new(i, frame, window, edges)?;
    let (tab, header, mode) = line_decoration_pixels(i, frame, window, &geometry);
    let decorations = tab + header;
    let body_start = i128::from(tab > 0) + i128::from(header > 0);
    let viewport_width = edges.2 - edges.0;
    let viewport_height = edges.3 - edges.1;
    let nominal_mode_height = edges.3 - geometry.bottom_divider - geometry.mode_top;
    let text_bottom = geometry.body.bounds.3 - edges.1 + nominal_mode_height - mode;
    let vscroll = window.borrow().vscroll as i128;
    let text_top = decorations + (geometry.body.bounds.1 - geometry.header_bottom) - vscroll;
    let nrows = native_glyph_matrix_rows(i, frame, text_bottom - text_top, geometry.line_height);
    let body = arg(args, 3).truthy();
    let inverse = arg(args, 4).truthy();
    let left = arg(args, 5).truthy();
    let index = |i: &mut Interp, value: Value, default| {
        if value.is_nil() {
            return Ok(default);
        }
        let row = want_int(i, &value)?;
        if !(0..=nrows).contains(&row) {
            return Err(i.signal_data(
                sym::ARGS_OUT_OF_RANGE,
                vec![value, Value::Int(0), Value::Int(nrows)],
            ));
        }
        Ok(row)
    };
    let first = index(i, arg(args, 1), if body { body_start } else { 0 })?;
    let last = index(i, arg(args, 2), nrows)?;
    if first > last {
        return Ok(Value::Nil);
    }

    let (limit_y, width, y_base) = if body {
        (
            text_bottom,
            geometry.body.text_edges.1 - geometry.body.text_edges.0,
            decorations,
        )
    } else {
        (viewport_height, viewport_width, 0)
    };
    let mut result = Vec::new();
    let mut push_row = |row, bottom, extent, leading| {
        if (first..=last).contains(&row) && bottom < limit_y {
            let x = match (left, inverse) {
                (true, true) => leading,
                (true, false) => width - leading,
                (false, true) => width - extent,
                (false, false) => extent,
            };
            result.push(Value::cons(Value::Int(x), Value::Int(bottom - y_base)));
        }
    };
    let cell_width = geometry.cell_width;
    let padded_width = ((viewport_width + cell_width - 1) / cell_width) * cell_width;
    let buffer = window.borrow().buffer;
    let leading = |format, face| {
        let format = crate::frontend::buffer_setting(i, format, buffer);
        native_line_glyph(i, frame, &format, face, cell_width, 0).2
    };
    if tab > 0 && first == 0 {
        push_row(
            0,
            tab,
            viewport_width,
            leading("tab-line-format", "tab-line"),
        );
    }
    let header_row = i128::from(tab > 0);
    if header > 0 && (first..=last).contains(&header_row) {
        push_row(
            header_row,
            decorations,
            padded_width,
            leading("header-line-format", "header-line"),
        );
    }
    if mode > 0 && first == nrows - 1 && !body {
        let face = if sel_window(i).is_some_and(|selected| Rc::ptr_eq(&selected, window)) {
            "mode-line-active"
        } else {
            "mode-line-inactive"
        };
        push_row(
            first,
            text_bottom + mode,
            padded_width,
            leading("mode-line-format", face),
        );
    }
    if let Some(rows) = crate::frontend::window_rendered_row_metrics(i, frame, window) {
        let mut y = text_top;
        for (row, height) in rows.heights.into_iter().enumerate() {
            let index = body_start + row as i128;
            if index > last || y >= text_bottom {
                break;
            }
            y += height as i128;
            if y >= limit_y {
                break;
            }
            let (extent, first_width) = rows.pixel_widths.get(row).copied().unwrap_or_default();
            push_row(index, y, extent as i128, first_width as i128);
        }
    }
    Ok(Value::list(result))
}

/// GNU's plain `error "N is not a valid window"' (window.c signals a
/// bare `error', not a typed one, for these predicates).
fn err_not_valid_window(i: &mut Interp, v: &Value) -> Flow {
    let shown = i.princ_to_string(v);
    i.error(format!("{shown} is not a valid window"))
}

/// `set-frame-position' — graphical frames retain their requested native
/// position; text terminals keep GNU's successful no-op behavior.
fn f_set_frame_position(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::t());
    }
    let left = want_int(i, &a[1])?;
    let top = want_int(i, &a[2])?;
    let left_parameter = Value::Sym(i.q("left"));
    let top_parameter = Value::Sym(i.q("top"));
    let mut parameters = frame.borrow().params.clone();
    parameters = crate::lisp::eval::plist_put_front(&parameters, &left_parameter, Value::Int(left));
    parameters = crate::lisp::eval::plist_put_front(&parameters, &top_parameter, Value::Int(top));
    frame.borrow_mut().params = parameters;
    Ok(Value::t())
}

/// Mark a frame for state-change notification at the next redisplay.
fn f_set_frame_window_state_change(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    let changed = arg(&a, 1).truthy();
    frame.borrow_mut().window_state_change = changed;
    Ok(Value::from_bool(changed))
}

fn f_frame_window_state_change(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    Ok(Value::from_bool(frame.borrow().window_state_change))
}

/// `set-frame-size-and-position-pixelwise' — retain the requested text
/// dimensions and position in the frame state. The frontend observes these
/// values on its next frame snapshot and applies the native window geometry.
fn f_set_frame_size_and_position_pixelwise(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    let width_pixels = if a[1].is_nil() {
        None
    } else {
        Some(want_int(i, &a[1])?)
    };
    let height_pixels = if a[2].is_nil() {
        None
    } else {
        Some(want_int(i, &a[2])?)
    };
    let left = want_int(i, &a[3])?;
    let top = want_int(i, &a[4])?;

    if crate::editor::ns_frame::resize(i, &frame, width_pixels, height_pixels, true)? {
        let left_key = Value::Sym(i.q("left"));
        let top_key = Value::Sym(i.q("top"));
        crate::editor::store_frame_parameter(i, &frame, left_key, Value::Int(left))?;
        crate::editor::store_frame_parameter(i, &frame, top_key, Value::Int(top))?;
        return Ok(Value::Nil);
    }

    let char_width = crate::editor::frame_char_width(i, &frame).max(1) as i128;
    let char_height = crate::editor::frame_char_height(i, &frame).max(1) as i128;
    let graphical = crate::editor::frame_is_graphical(i, &frame);
    let (old_width, old_height) = {
        let frame = frame.borrow();
        (frame.width, frame.height)
    };
    let cell_width = width_pixels.map(|pixels| {
        usize::try_from(pixels.max(0).saturating_add(char_width / 2) / char_width)
            .unwrap_or(usize::MAX)
    });
    let cell_height = height_pixels.map(|pixels| {
        usize::try_from(pixels.max(0).saturating_add(char_height / 2) / char_height)
            .unwrap_or(usize::MAX)
    });
    let width = cell_width.unwrap_or(old_width).max(1);
    let height = cell_height.unwrap_or(old_height).max(1);

    let width_parameter = Value::Sym(i.q("width"));
    let height_parameter = Value::Sym(i.q("height"));
    let mut parameters = frame.borrow().params.clone();
    if cell_width.is_some() {
        let value = match (graphical, width_pixels) {
            (true, Some(pixels)) => {
                Value::cons(Value::Sym(i.q("text-pixels")), Value::Int(pixels.max(0)))
            }
            _ => Value::Int(width as i128),
        };
        parameters = crate::lisp::eval::plist_put_front(
            &parameters,
            &width_parameter,
            value,
        );
    }
    if cell_height.is_some() {
        let value = match (graphical, height_pixels) {
            (true, Some(pixels)) => {
                Value::cons(Value::Sym(i.q("text-pixels")), Value::Int(pixels.max(0)))
            }
            _ => Value::Int(height as i128),
        };
        parameters = crate::lisp::eval::plist_put_front(
            &parameters,
            &height_parameter,
            value,
        );
    }
    if graphical {
        let left_parameter = Value::Sym(i.q("left"));
        let top_parameter = Value::Sym(i.q("top"));
        parameters = crate::lisp::eval::plist_put_front(
            &parameters,
            &left_parameter,
            Value::Int(left),
        );
        parameters = crate::lisp::eval::plist_put_front(
            &parameters,
            &top_parameter,
            Value::Int(top),
        );
    }
    let mut frame = frame.borrow_mut();
    frame.width = width;
    frame.height = height;
    frame.params = parameters;
    Ok(Value::Nil)
}

/// `tty-frame-restack' — GNU's tty version always signals that the
/// operation is not implemented.
fn f_tty_frame_restack(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    Err(i.error("tty-frame-restack is not implemented"))
}

/// `resize-mini-window-internal' — GNU CHECK_LIVE_WINDOW first, then
/// the minibuffer-window check.
fn f_resize_mini_window_internal(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = super::win_live_req(i, &a[0])?;
    let frame = frame_of_window(i, &w)
        .filter(|frame| {
            frame
                .borrow()
                .minibuffer
                .as_ref()
                .is_some_and(|mini| Rc::ptr_eq(mini, &w))
        })
        .ok_or_else(|| i.error("Not a valid minibuffer window"))?;
    super::window_layout::apply_pending_minibuffer(i, &frame, &w)
}

fn f_window_size_fixed_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU calls the Lisp helper after accepting only a window, nil, or
    // the `preserved' sentinel for IGNORE.
    let ignore = arg(&a, 2);
    let windowp = Value::Sym(i.q("windowp"));
    let ignore_window = i.apply(&windowp, vec![ignore.clone()])?.truthy();
    let preserved = i.q("preserved");
    if !(ignore_window || ignore.is_nil() || matches!(ignore, Value::Sym(s) if s == preserved)) {
        return Ok(Value::Nil);
    }
    let normalize = Value::Sym(i.q("window-normalize-window"));
    let window = i.apply(&normalize, vec![arg(&a, 0)])?;
    let fixed = Value::Sym(i.q("window--size-fixed-1"));
    i.apply(&fixed, vec![window, arg(&a, 1), ignore])
}

fn f_truncated_partial_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // Match window.el: normalize with LIVE-ONLY, then check the width
    // against the buffer-local truncate-partial-width-windows setting.
    let normalize = Value::Sym(i.q("window-normalize-window"));
    let window = i.apply(&normalize, vec![arg(&a, 0), Value::t()])?;
    let full_width = Value::Sym(i.q("window-full-width-p"));
    if i.apply(&full_width, vec![window.clone()])?.truthy() {
        return Ok(Value::Nil);
    }
    let window_buffer = Value::Sym(i.q("window-buffer"));
    let buffer = i.apply(&window_buffer, vec![window.clone()])?;
    let option = Value::Sym(i.q("truncate-partial-width-windows"));
    let setting = Value::Sym(i.q("buffer-local-value"));
    let setting = i.apply(&setting, vec![option, buffer])?;
    match setting {
        integer @ (Value::Int(_) | Value::BigInt(_)) => {
            let total_width = Value::Sym(i.q("window-total-width"));
            let width = i.apply(&total_width, vec![window])?;
            let less = Value::Sym(i.q("<"));
            i.apply(&less, vec![width, integer])
        }
        other => Ok(other),
    }
}

/// `window-mode-line-height' follows the window buffer's mode-line-format;
/// GNU uses a typed `window-live-p' check here.
fn f_window_mode_line_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let lines = window_mode_line_height(i, &window)?;
    let pixels = lines.saturating_mul(window_char_height(i, &window));
    Ok(Value::Int(pixels as i128))
}

pub(crate) fn window_format_line_height(
    i: &mut Interp,
    window: &WindowRef,
    variable: &str,
) -> Result<usize, Flow> {
    let window = window.borrow();
    if window.minibuffer {
        return Ok(0);
    }
    Ok(usize::from(crate::frontend::mode_line::window_line_format_for_lisp(i, &window, variable).truthy()))
}

pub(crate) fn window_mode_line_height(i: &mut Interp, window: &WindowRef) -> Result<usize, Flow> {
    let has_mode_line = {
        let window = window.borrow();
        !window.minibuffer && window.horiz.is_none()
    };
    if has_mode_line {
        window_format_line_height(i, window, "mode-line-format")
    } else {
        Ok(0)
    }
}

fn window_char_height(i: &Interp, window: &WindowRef) -> usize {
    crate::editor::frame_of_window(i, window)
        .map(|frame| crate::editor::frame_char_height(i, &frame))
        .unwrap_or(1)
}

fn f_window_header_line_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let lines = window_format_line_height(i, &window, "header-line-format")?;
    Ok(Value::Int((lines * window_char_height(i, &window)) as i128))
}

fn f_window_tab_line_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let lines = window_format_line_height(i, &window, "tab-line-format")?;
    Ok(Value::Int((lines * window_char_height(i, &window)) as i128))
}

/// `set-window-new-normal' — decode_valid_window; stores the SIZE
/// value in `new_normal' and returns it (nil when omitted).
fn f_set_window_new_normal(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_valid(i, &arg(&a, 0))?;
    let size = arg(&a, 1);
    w.borrow_mut().new_normal = size.clone();
    Ok(size)
}

fn f_set_window_new_pixel(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_valid(i, &arg(&a, 0))?;
    let previous = if arg(&a, 2).truthy() { w.borrow().new_pixel } else { 0 };
    let min = -previous;
    let max = i32::MAX as i128 - previous;
    let size = match &a[1] {
        Value::Int(size) if (min..=max).contains(size) => previous + size,
        value @ (Value::Int(_) | Value::BigInt(_)) => {
            return Err(i.signal_data(sym::ARGS_OUT_OF_RANGE, vec![value.clone(), Value::Int(min), Value::Int(max)]));
        }
        other => return Err(i.wrong_type_mut("integerp", other)),
    };
    w.borrow_mut().new_pixel = size;
    Ok(Value::Int(size))
}

/// `set-window-combination-limit' — sets the flag on an internal
/// window; GNU signals a plain error on leaves.
fn f_set_window_combination_limit(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_valid(i, &a[0])?;
    if window.borrow().horiz.is_none() {
        return Err(i.error("Combination limit is meaningful for internal windows only"));
    }
    let limit = arg(&a, 1);
    window.borrow_mut().combination_limit = limit.clone();
    Ok(limit)
}

/// `window-next-buffers' — list of buffers recorded by
/// `unrecord-window-buffer'/quit-restore; nil selects the selected
/// window.
fn f_window_next_buffers(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = match arg(&a, 0) {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        other => win_live(i, &other)?,
    };
    Ok(w.borrow().next_buffers.clone())
}

/// `window-prev-buffers' — list of `(buffer start point)' entries
/// for buffers previously shown in WINDOW.
fn f_window_prev_buffers(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = match arg(&a, 0) {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        other => win_live(i, &other)?,
    };
    Ok(w.borrow().prev_buffers.clone())
}

/// `window-discard-buffer-from-window' — GNU removes BUFFER from
/// WINDOW's prev-buffers/next-buffers lists; ALL also clears matching
/// fourth-field or nested-buffer references in quit-restore records.
fn f_window_discard_buffer_from_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let bufv = arg(&a, 0);
    let bid = match &bufv {
        Value::Buffer(b) => {
            let id = b.borrow().id;
            if !i.buffer_live(id) {
                return Err(i.error("Not a live buffer"));
            }
            id
        }
        other => return Err(i.wrong_type_mut("bufferp", other)),
    };
    let w = match &a[1] {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        other => win_live(i, other)?,
    };
    let same_buf = |v: &Value| -> bool { matches!(v, Value::Buffer(b) if b.borrow().id == bid) };
    let all = arg(&a, 2).truthy();
    // prev-buffers entries are (BUFFER START MARKER POINT MARKER).
    let mut wb = w.borrow_mut();
    if let Ok(items) = wb.prev_buffers.clone().list_to_vec() {
        let kept: Vec<Value> = items
            .into_iter()
            .filter(|e| {
                if let Value::Cons(c) = e {
                    !same_buf(&c.borrow().car)
                } else {
                    true
                }
            })
            .collect();
        wb.prev_buffers = Value::list(kept);
    }
    if let Ok(items) = wb.next_buffers.clone().list_to_vec() {
        let kept: Vec<Value> = items.into_iter().filter(|e| !same_buf(e)).collect();
        wb.next_buffers = Value::list(kept);
    }
    drop(wb);

    if all {
        let record_references_buffer = |record: &Value| -> bool {
            let Ok(fields) = record.list_to_vec() else {
                return false;
            };
            if fields.get(3).is_some_and(|value| same_buf(value)) {
                return true;
            }
            match fields.get(1) {
                Some(Value::Cons(pair)) => same_buf(&pair.borrow().car),
                _ => false,
            }
        };
    let quit_restore = i.q("quit-restore");
    let quit_restore_prev = i.q("quit-restore-prev");
        let params = w.borrow().params.clone();
        let restore = crate::lisp::eval::plist_get(&params, quit_restore);
        let restore_prev = crate::lisp::eval::plist_get(&params, quit_restore_prev);
        if record_references_buffer(&restore_prev) {
            let params = w.borrow().params.clone();
            let params = crate::lisp::eval::plist_put(&params, quit_restore_prev, Value::Nil);
            w.borrow_mut().params = params;
        }
        if record_references_buffer(&restore) {
            let params = w.borrow().params.clone();
            let restore_prev = crate::lisp::eval::plist_get(&params, quit_restore_prev);
            let params = crate::lisp::eval::plist_put(&params, quit_restore, restore_prev);
            let params = crate::lisp::eval::plist_put(&params, quit_restore_prev, Value::Nil);
            w.borrow_mut().params = params;
        }
    }
    Ok(Value::Nil)
}

/// `set-window-next-buffers' — replace WINDOW's next-buffers list.
fn f_set_window_next_buffers(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = match &a[0] {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        other => win_live(i, other)?,
    };
    w.borrow_mut().next_buffers = arg(&a, 1);
    Ok(Value::Nil)
}

/// `set-window-prev-buffers' — replace WINDOW's prev-buffers list.
fn f_set_window_prev_buffers(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = match &a[0] {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        other => win_live(i, other)?,
    };
    w.borrow_mut().prev_buffers = arg(&a, 1);
    Ok(Value::Nil)
}

/// `set-window-margins' — window-live-p check (nil = selected
/// window), stores the margin widths on the window; GNU returns t.
pub(super) fn f_set_window_margins(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = match &a[0] {
        Value::Nil => sel_window(i).ok_or_else(|| i.error("No window"))?,
        Value::Window(w) => w.clone(),
        other => return Err(i.wrong_type_mut("window-live-p", other)),
    };
    let l = arg(&a, 1).int().unwrap_or(0).max(0) as usize;
    let r = arg(&a, 2).int().unwrap_or(0).max(0) as usize;
    w.borrow_mut().margins = (l, r);
    Ok(Value::t())
}

/// `set-window-fringes' — window-live-p check; GNU returns t.
pub(super) fn f_set_window_fringes(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &a[0])?;
    let fringe_width = |i: &mut Interp, value: &Value| -> Result<Option<usize>, Flow> {
        match value {
            Value::Nil => Ok(None),
            Value::Int(width) => Ok(Some(usize::try_from((*width).max(0)).unwrap_or(usize::MAX))),
            other => Err(i.wrong_type_mut("integer-or-nil", other)),
        }
    };
    let left = fringe_width(i, &a[1])?;
    let right = fringe_width(i, &a[2])?;
    window.borrow_mut().fringes = Some((left, right, arg(&a, 3).truthy(), arg(&a, 4).truthy()));
    Ok(Value::t())
}

fn scroll_bar_dimensions_fit(
    i: &mut Interp,
    window: &WindowRef,
    width: Option<usize>,
    height: Option<usize>,
) -> Result<(bool, bool), Flow> {
    let Some(frame) = crate::editor::frame_of_window(i, window) else {
        return Ok((false, false));
    };
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok((false, false));
    }

    let (left, top, right, bottom) = pixel_edges_of(i, &Value::Window(window.clone()))?;
    let window_width = usize::try_from(right.saturating_sub(left).max(0)).unwrap_or(0);
    let window_height = usize::try_from(bottom.saturating_sub(top).max(0)).unwrap_or(0);
    let char_width = window_pixel_scale_x(i, window).round().max(1.0) as usize;
    let char_height = window_pixel_scale_y(i, window).round().max(1.0) as usize;

    let frame_scroll_bar_width = frame_scroll_parameter(i, &frame, "scroll-bar-width")
        .and_then(|value| value.int())
        .and_then(|value| usize::try_from(value.max(0)).ok())
        .unwrap_or(16);
    let requested_width = width.unwrap_or(frame_scroll_bar_width);
    let (margins, left_fringe, right_fringe, minibuffer, leaf) = {
        let window = window.borrow();
        (
            window.margins,
            window.fringes.and_then(|fringes| fringes.0),
            window.fringes.and_then(|fringes| fringes.1),
            window.minibuffer,
            window.horiz.is_none(),
        )
    };
    let frame_left_fringe = frame_scroll_parameter(i, &frame, "left-fringe")
        .and_then(|value| value.int())
        .and_then(|value| usize::try_from(value.max(0)).ok())
        .unwrap_or(8);
    let frame_right_fringe = frame_scroll_parameter(i, &frame, "right-fringe")
        .and_then(|value| value.int())
        .and_then(|value| usize::try_from(value.max(0)).ok())
        .unwrap_or(8);
    let margins_width = margins
        .0
        .saturating_add(margins.1)
        .saturating_mul(char_width);
    let fringes_width = left_fringe
        .unwrap_or(frame_left_fringe)
        .saturating_add(right_fringe.unwrap_or(frame_right_fringe));
    let vertical_fits = window_width
        .saturating_sub(margins_width)
        .saturating_sub(fringes_width)
        .saturating_sub(requested_width)
        >= char_width.saturating_mul(2);

    let frame_scroll_bar_height = frame_scroll_parameter(i, &frame, "scroll-bar-height")
        .and_then(|value| value.int())
        .and_then(|value| usize::try_from(value.max(0)).ok())
        .unwrap_or(8);
    let requested_height = height.unwrap_or(frame_scroll_bar_height);
    let decoration_lines = if leaf && !minibuffer {
        window_format_line_height(i, window, "header-line-format")?
            .saturating_add(window_format_line_height(i, window, "tab-line-format")?)
            .saturating_add(window_mode_line_height(i, window)?)
    } else {
        0
    };
    let horizontal_fits = window_height
        .saturating_sub(decoration_lines.saturating_mul(char_height))
        .saturating_sub(requested_height)
        >= char_height;

    Ok((vertical_fits, horizontal_fits))
}

/// `set-window-scroll-bars' — window-live-p check; return whether the
/// effective scroll bar settings changed.
pub(super) fn f_set_window_scroll_bars(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &a[0])?;
    let width = match arg(&a, 1) {
        Value::Nil => None,
        Value::Int(width) => Some(usize::try_from(width.max(0)).unwrap_or(usize::MAX)),
        other => return Err(i.wrong_type_mut("integer-or-nil", &other)),
    };
    let vertical = if width == Some(0) {
        VerticalScrollBarType::Disabled
    } else {
        window_vertical_scroll_type_argument(i, &arg(&a, 2))?
    };
    let height = match arg(&a, 3) {
        Value::Nil => None,
        Value::Int(height) => Some(usize::try_from(height.max(0)).unwrap_or(usize::MAX)),
        other => return Err(i.wrong_type_mut("integer-or-nil", &other)),
    };
    let horizontal = if height == Some(0) {
        HorizontalScrollBarType::Disabled
    } else {
        window_horizontal_scroll_type_argument(i, &arg(&a, 4))?
    };
    let (vertical_fits, horizontal_fits) =
        scroll_bar_dimensions_fit(i, &window, width, height)?;
    let all_fit = vertical_fits && horizontal_fits;
    let previous = window_scroll_bar_settings(i, &window);
    let previous_raw = window.borrow().scroll_bars;
    let (previous_width, previous_vertical, previous_height, previous_horizontal, persistent) =
        previous_raw.unwrap_or((
            previous.0,
            previous.1.map_or(VerticalScrollBarType::Disabled, |left| {
                if left {
                    VerticalScrollBarType::Left
                } else {
                    VerticalScrollBarType::Right
                }
            }),
            previous.2,
            previous.3.map_or(HorizontalScrollBarType::Disabled, |_| {
                HorizontalScrollBarType::Bottom
            }),
            previous.4,
        ));
    let next = (
        if vertical_fits { width } else { previous_width },
        if vertical_fits {
            vertical
        } else {
            previous_vertical
        },
        if horizontal_fits {
            height
        } else {
            previous_height
        },
        if horizontal_fits {
            horizontal
        } else {
            previous_horizontal
        },
        if all_fit {
            arg(&a, 5).truthy()
        } else {
            persistent
        },
    );
    window.borrow_mut().scroll_bars = Some(next);
    let current = window_scroll_bar_settings(i, &window);
    let changed =
        previous.0 != current.0
            || previous.1 != current.1
            || previous.2 != current.2
            || previous.3 != current.3;
    if !all_fit && !changed {
        window.borrow_mut().scroll_bars = previous_raw;
    }
    Ok(Value::from_bool(changed))
}

fn f_raise_frame(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    if crate::editor::frame_is_graphical(i, &frame)
        && let Some(backend) = i.frame_window_backend.clone()
    {
        backend
            .raise(frame.borrow().id)
            .map_err(|error| i.error(format!("Frame raise failed: {error}")))?;
    }
    Ok(Value::Nil)
}

fn f_lower_frame(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    if crate::editor::frame_is_graphical(i, &frame)
        && let Some(backend) = i.frame_window_backend.clone()
    {
        backend
            .lower(frame.borrow().id)
            .map_err(|error| i.error(format!("Frame lower failed: {error}")))?;
    }
    Ok(Value::Nil)
}

fn f_iconify_frame(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    if crate::editor::frame_is_graphical(i, &frame) {
        crate::editor::set_frame_visibility(i, &frame, false)?;
    }
    Ok(Value::Nil)
}

/// `frame-after-make-frame' — GNU checks FRAME with frame-live-p
/// and returns the VALUE flag.
fn f_frame_after_make_frame(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Frame(_) => Ok(arg(&a, 1)),
        other => Err(i.wrong_type_mut("frame-live-p", other)),
    }
}

/// `frame--set-was-invisible' — GNU decode_live_frame: nil means the
/// selected frame; return value is WAS-INVISIBLE normalized to t/nil.
fn f_frame_set_was_invisible(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Nil => Ok(arg(&a, 1)),
        Value::Frame(f) if !f.borrow().dead => Ok(arg(&a, 1)),
        other => Err(i.wrong_type_mut("frame-live-p", other)),
    }
}


/// `tty-find-type' (GNU faces.el): return the longest prefix of TYPE
/// to which PRED returns non-nil; only prefixes followed by a
/// dash/underscore in the original name are tried (last "-_."-delimited
/// suffix is stripped each round).  A non-callable PRED signals
/// `invalid-function' with it as datum; TYPE must be a string.
fn f_tty_find_type(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let callable = match &a[0] {
        Value::Sym(s) => i.fbound_p(*s),
        Value::Lambda(_) | Value::Subr(_) => true,
        _ => false,
    };
    if !callable {
        let s = i.q("invalid-function");
        return Err(i.signal_data(s, vec![a[0].clone()]));
    }
    let mut typ = a[1].clone();
    loop {
        // GNU's while: nil short-circuits to nil; PRED sees the raw value.
        if typ.is_nil() {
            return Ok(Value::Nil);
        }
        if i.apply(&a[0], vec![typ.clone()])?.truthy() {
            return Ok(typ);
        }
        let s = match &typ {
            Value::Str(s) => s.borrow().clone(),
            other => return Err(i.wrong_type_mut("stringp", other)),
        };
        let cut = s
            .chars()
            .enumerate()
            .filter(|(_, c)| *c == '-' || *c == '_' || *c == '.')
            .map(|(index, _)| index)
            .last()
            .map(|p| &s[..p])
            .unwrap_or_default();
        if cut.is_empty() {
            return Ok(Value::Nil);
        }
        typ = Value::string(cut.to_string());
    }
}

/// The parameter alist for the selected terminal or explicit designator.
pub(crate) fn terminal_params<'a>(i: &'a mut Interp, terminal: &Value) -> &'a mut Vec<(Value, Value)> {
    if let Some(index) = attached_tty::index(i, terminal) {
        return &mut i.attached_terminals[index].parameters;
    }
    if uses_ns_terminal(i, terminal) {
        return &mut i.ns_terminal_params;
    }
    &mut i.terminal_params
}

fn f_terminal_parameters(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    let _ = want_terminal_live(i, &terminal)?;
    let entries = terminal_params(i, &terminal)
        .iter()
        .map(|(k, v)| Value::cons(k.clone(), v.clone()))
        .collect();
    Ok(Value::list(entries))
}

pub(super) fn f_terminal_parameter(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU checks PARAMETER (symbolp) before
    // TERMINAL (terminal-live-p).
    if i.sym_id(&a[1]).is_none() {
        return Err(i.wrong_type_mut("symbolp", &a[1]));
    }
    let _ = want_terminal_live(i, &a[0])?;
    // assq over the alist.
    for (k, v) in terminal_params(i, &a[0]) {
        if crate::lisp::builtins::eq_values(k, &a[1]) {
            return Ok(v.clone());
        }
    }
    Ok(Value::Nil)
}

/// `set-terminal-parameter` — set/overwrite a parameter on the
/// terminal's alist.
fn f_set_terminal_parameter(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _ = want_terminal_live(i, &a[0])?;
    attached_tty::update_terminal_mode(i, &a[0], &a[1], &a[2])?;
    let parameters = terminal_params(i, &a[0]);
    for entry in parameters.iter_mut() {
        if crate::lisp::builtins::eq_values(&entry.0, &a[1]) {
            return Ok(std::mem::replace(&mut entry.1, a[2].clone()));
        }
    }
    parameters.insert(0, (a[1].clone(), a[2].clone()));
    Ok(Value::Nil)
}

fn f_frame_face_hash_table(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // Validate FRAME like GNU (frame-live-p), then hand back a hash
    // table of the frame's faces: symbol → lface vector
    // [face ATTR...] — `frame-face-alist' maphashes over this.
    let frame = match a.first() {
        None | Some(Value::Nil) => i.selected_frame.clone(),
        Some(Value::Frame(frame)) if !frame.borrow().dead => Some(frame.clone()),
        Some(other) => return Err(i.wrong_type_mut("frame-live-p", other)),
    };
    let frame_attributes = frame
        .as_ref()
        .map(|frame| frame.borrow().face_attributes.clone())
        .unwrap_or_default();
    use crate::lisp::value::{HashTest, LispHash};
    let mut h = LispHash::new(HashTest::Eq);
    let un = Value::Sym(i.q("unspecified"));
    // GNU stores an lface vector per face — populate its attribute slots
    // from the face's stored plist (face_table, seeded with spec attrs;
    // face_t_table overrides for new-frame defaults written via isla t).
    const SLOTS: &[&str] = &[
        ":family",
        ":foundry",
        ":width",
        ":height",
        ":weight",
        ":slant",
        ":underline",
        ":inverse-video",
        ":foreground",
        ":background",
        ":stipple",
        ":overline",
        ":strike-through",
        ":box",
        ":font",
        ":inherit",
        ":fontset",
        ":distant-foreground",
        ":extend",
    ];
    let mut names: Vec<_> = crate::editor::KNOWN_FACES
        .iter()
        .map(|name| i.q(name))
        .collect();
    names.extend(i.face_table.iter().map(|(face, _)| *face));
    names.extend(frame_attributes.iter().map(|(face, _)| *face));
    for n in names {
        let sym = Value::Sym(n);
        let key = crate::lisp::builtins::hashfn::hash_key_for(i, &sym, HashTest::Eq);
        let mut v = Vec::with_capacity(20);
        v.push(Value::Sym(i.q("face")));
        v.resize(20, un.clone());
        // Apply spec attrs from face_table then face_t_table overrides.
        for src_plist in [
            i.face_table
                .iter()
                .find(|(m, _)| *m == n)
                .map(|(_, p)| p.clone()),
            i.face_t_table
                .iter()
                .find(|(m, _)| *m == n)
                .map(|(_, p)| p.clone()),
            frame_attributes
                .iter()
                .find(|(m, _)| *m == n)
                .map(|(_, p)| p.clone()),
        ]
        .into_iter()
        .flatten()
        {
            for (si, attr) in SLOTS.iter().enumerate() {
                let kw = i.q(attr);
                let val = crate::lisp::eval::plist_get(&src_plist, kw);
                if !val.is_nil() || crate::lisp::eval::plist_lookup(&src_plist, kw).is_some() {
                    v[si + 1] = val;
                }
            }
        }
        h.map.insert(key.clone(), Value::vector(v));
        h.put_key(key, sym);
    }
    Ok(Value::Hash(Rc::new(RefCell::new(h))).tracked())
}

/// `controlling-tty-p' — GNU validates the optional TERMINAL with
/// terminal-live-p; in batch we are never the controlling tty → nil.
fn f_controlling_tty_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    want_terminal_live(i, &terminal)?;
    Ok(Value::from_bool(local_terminal(i, &terminal).is_some_and(|tty| tty.controlling)))
}

pub(crate) fn local_terminal<'a>(
    i: &'a Interp,
    terminal: &Value,
) -> Option<&'a crate::frontend::LocalTerminal> {
    let tty = i.local_terminal.as_ref()?;
    let graphical = match terminal {
        Value::Frame(frame) if !frame.borrow().dead => crate::editor::frame_is_graphical(i, frame),
        Value::Nil => i.selected_frame.as_ref()
            .is_some_and(|frame| crate::editor::frame_is_graphical(i, frame)),
        value if is_terminal(i, value) => is_ns_terminal(i, value),
        _ => return None,
    };
    (!graphical && attached_tty::index(i, terminal).is_none()).then_some(tty)
}

pub(crate) fn input_quit_char(i: &Interp) -> i128 {
    local_terminal(i, &Value::Nil).map_or(7, |tty| i128::from(tty.quit_char))
}

fn f_terminal_live_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // A live terminal returns its window-system type (t for a text
    // terminal), as GNU does; nil selects the current terminal.
    Ok(match &a[0] {
        Value::Nil => i.selected_frame.as_ref().map_or(Value::t(), |frame| {
            crate::editor::frame_system_type(i, frame)
        }),
        Value::Frame(frame) if !frame.borrow().dead => crate::editor::frame_system_type(i, frame),
        value if is_ns_terminal(i, value) => Value::Sym(i.q("ns")),
        value if attached_tty::index(i, value).is_some() => Value::t(),
        value if is_terminal(i, value) => {
            if i.ns_terminal.is_some() {
                Value::t()
            } else {
                i.selected_frame.as_ref().map_or(Value::t(), |frame| {
                    crate::editor::frame_system_type(i, frame)
                })
            }
        }
        _ => Value::Nil,
    })
}

fn uses_ns_terminal(i: &Interp, value: &Value) -> bool {
    if i.ns_terminal.is_none() {
        return false;
    }
    match value {
        Value::Nil => i
            .selected_frame
            .as_ref()
            .is_some_and(|frame| crate::editor::frame_is_nextstep(i, frame)),
        Value::Frame(frame) => crate::editor::frame_is_nextstep(i, frame),
        other => is_ns_terminal(i, other),
    }
}

fn f_uncombine_window(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // nil = selected window; nothing to uncombine in batch → nil.
    match &a[0] {
        Value::Nil | Value::Window(_) => Ok(Value::Nil),
        other => Err(i.wrong_type_mut("window-valid-p", other)),
    }
}

fn f_combine_windows(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match &a[0] {
        Value::Window(_) => Ok(Value::Nil),
        other => Err(i.wrong_type_mut("window-valid-p", other)),
    }
}

fn f_terminal_list(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let mut terminals = vec![terminal_token(i)];
    terminals.extend(i.ns_terminal.clone());
    terminals.extend(i.attached_terminals.iter().map(|terminal| terminal.token.clone()));
    Ok(Value::list(terminals))
}

/// Batch text has no displayed glyph dimensions; requested mode,
/// header and tab lines still contribute their terminal cell heights.
fn text_line_columns(text: &EmacsText, tab_width: usize) -> Vec<usize> {
    let tab_width = tab_width.max(1);
    let mut columns = Vec::new();
    let mut column = 0usize;
    for character in text.chars() {
        let character = character.unicode().unwrap_or('\u{fffd}');
        if character == '\n' || character == '\r' {
            columns.push(column);
            column = 0;
        } else if character == '\t' {
            column = column.saturating_add(tab_width - column % tab_width);
        } else {
            column = column.saturating_add(UnicodeWidthChar::width(character).unwrap_or(1));
        }
    }
    columns.push(column);
    columns
}

fn window_line_display_metrics(i: &Interp, window: &WindowRef, row: usize) -> (usize, usize) {
    let (buffer, start, hscroll) = {
        let window = window.borrow();
        (window.buffer, window.start(), window.hscroll)
    };
    let Some(buffer) = i.buffers.get(buffer) else {
        return (0, 0);
    };
    let tab_width = i
        .q_soft("tab-width")
        .and_then(|symbol| {
            i.buffer_local_toplevel_value(symbol, buffer.borrow().id)
                .or_else(|| i.default_toplevel_value(symbol))
        })
        .and_then(|value| value.int())
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(8)
        .max(1);
    let buffer = buffer.borrow();
    let start_line = buffer.text.line_of_pos(start.clamp(buffer.begv, buffer.zv));
    let end_line = buffer.text.line_of_pos(buffer.zv.min(buffer.text_len()));
    let mut row_in_display = row;
    for line_number in start_line..=end_line {
        let line_start = buffer.text.line_start(line_number).max(buffer.begv);
        let line_end = buffer.text.line_end(line_start).min(buffer.zv);
        let line = buffer.text.substring(line_start, line_end);
        let line_len = line.chars().count();
        let ranges = crate::frontend::visual_line_ranges_for_window(
            i,
            buffer.id,
            window,
            &line,
            line_start,
        )
        .unwrap_or_else(|| vec![0..line_len]);
        let displayed_rows = ranges.len().max(1);
        if row_in_display >= displayed_rows {
            row_in_display -= displayed_rows;
            continue;
        }
        let Some(range) = ranges.get(row_in_display) else {
            return (0, 0);
        };
        let mut column = 0usize;
        let mut visible_columns = 0usize;
        let mut first_visible_columns = 0usize;
        for (index, character) in line.chars().enumerate() {
            let character = character.unicode().unwrap_or('\u{fffd}');
            let width = if character == '\t' {
                tab_width - column % tab_width
            } else {
                UnicodeWidthChar::width(character).unwrap_or(1)
            };
            if (range.start..range.end).contains(&index) {
                let visible_start = column.max(hscroll);
                let visible_width = column
                    .saturating_add(width)
                    .saturating_sub(visible_start)
                    .min(width);
                if visible_width > 0 {
                    visible_columns = visible_columns.saturating_add(visible_width);
                    if first_visible_columns == 0 {
                        first_visible_columns = visible_width;
                    }
                }
            }
            column = column.saturating_add(width);
        }
        return (visible_columns, first_visible_columns);
    }
    (0, 0)
}

/// Find the last display row before POSITION and its pixel height.  Render a
/// temporary view from the preceding physical line so image row heights come
/// from the same display pipeline as the GUI.
fn previous_display_row_start_and_height(
    i: &mut Interp,
    window: &WindowRef,
    position: usize,
) -> Option<(usize, usize)> {
    let buffer_id = window.borrow().buffer;
    let buffer = i.buffers.get(buffer_id)?.clone();
    let (seed, saved_buffer_point) = {
        let buffer = buffer.borrow();
        let position = position.clamp(buffer.begv, buffer.zv);
        if position <= buffer.begv {
            return None;
        }
        let line = buffer.text.line_of_pos(position);
        let line_start = buffer.text.line_start(line).max(buffer.begv);
        let seed = if position > line_start {
            line_start
        } else {
            let first_line = buffer.text.line_of_pos(buffer.begv);
            if line <= first_line {
                return None;
            }
            buffer.text.line_start(line - 1).max(buffer.begv)
        };
        (seed, buffer.point())
    };
    let display_property = i.q_soft("display")?;
    let line_has_display = {
        let buffer = buffer.borrow();
        let line = buffer.text.line_of_pos(seed);
        let line_start = buffer.text.line_start(line).max(buffer.begv);
        let line_end = buffer.text.line_end(line_start).min(buffer.zv);
        buffer
            .text
            .props
            .borrow()
            .iter()
            .any(|property| {
                property.prop == display_property
                    && property.start < line_end
                    && property.end > line_start
            })
            || buffer.overlays.iter().any(|overlay| {
                overlay.buffer == Some(buffer_id)
                    && overlay.start < line_end
                    && overlay.end > line_start
                    && !overlay
                        .property(i, &Value::Sym(display_property))
                        .is_nil()
            })
    };
    if !line_has_display {
        return None;
    }
    let (saved_start, saved_vscroll, saved_suspend_vscroll, saved_point, saved_old_point, saved_old_point_marker) = {
        let mut window = window.borrow_mut();
        let saved = (
            window.start(),
            window.vscroll,
            window.suspend_vscroll,
            window.point(),
            window.old_point,
            window.old_point_marker.clone(),
        );
        window.set_start(seed);
        window.vscroll = 0;
        window.suspend_vscroll = true;
        window.set_point(seed);
        window.old_point = seed;
        window.old_point_marker = Value::Nil;
        saved
    };
    buffer.borrow_mut().set_point(seed);

    let candidate = crate::frontend::window_text_pixel_rows(i, window).and_then(
        |(_, row_heights)| {
            let mut candidate = None;
            for (row, height) in row_heights.into_iter().enumerate() {
                let Some(row_start) = crate::frontend::position_at_display_cell(i, window, row, Some(0), true)
                else {
                    break;
                };
                if row_start >= position {
                    break;
                }
                candidate = Some((row_start, height));
            }
            candidate
        },
    );

    buffer.borrow_mut().set_point(saved_buffer_point);
    {
        let mut window = window.borrow_mut();
        window.set_start(saved_start);
        window.vscroll = saved_vscroll;
        window.suspend_vscroll = saved_suspend_vscroll;
        window.set_point(saved_point);
        window.old_point = saved_old_point;
        window.old_point_marker = saved_old_point_marker;
    }
    candidate
}

fn f_window_text_pixel_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let w = win_live(i, &arg(&a, 0))?;
    let frame = crate::editor::frame_of_window(i, &w);
    let graphical_window = frame.as_ref()
        .is_some_and(|frame| crate::editor::frame_is_graphical(i, frame));
    let native_window = frame.as_ref().is_some_and(crate::editor::ns_frame::has_native_layout);
    let terminal = frame.is_some() && !graphical_window;
    let (buffer, height, minibuffer, params) = {
        let w = w.borrow();
        (w.buffer, w.height, w.minibuffer, w.params.clone())
    };
    let (beg, end) = i
        .buffers
        .get(buffer)
        .map(|b| {
            let b = b.borrow();
            let end = if terminal { b.zv } else { b.text_len() };
            (b.begv as i128 + 1, end as i128 + 1)
        })
        .unwrap_or((1, 1));
    let from = arg(&a, 1);
    let from_is_cons = matches!(&from, Value::Cons(_));
    let (mut start, offset) = match &from {
        Value::Nil => (beg, 0),
        Value::Sym(s) if *s == sym::T => {
            let start = i
                .buffers
                .get(buffer)
                .map(|buffer| {
                    let buffer = buffer.borrow();
                    let mut position = beg.saturating_sub(1).max(0) as usize;
                    let end = end.saturating_sub(1).max(0) as usize;
                    while position < end
                        && matches!(
                            buffer.text.char_at(position).unicode(),
                            Some(' ' | '\t' | '\n')
                        )
                    {
                        position += 1;
                    }
                    while position > beg.saturating_sub(1).max(0) as usize
                        && matches!(
                            buffer.text.char_at(position - 1).unicode(),
                            Some(' ' | '\t')
                        )
                    {
                        position -= 1;
                    }
                    position as i128 + 1
                })
                .unwrap_or(beg);
            (start, 0)
        }
        Value::Cons(c) => {
            let (position, offset) = {
                let c = c.borrow();
                (c.car.clone(), c.cdr.clone())
            };
            let start = crate::lisp::builtins::want_int_or_mark(i, &position)?.clamp(beg, end);
            let offset = crate::lisp::builtins::want_fixnum(i, &offset)? as libc::c_int;
            (start, offset)
        }
        _ => (
            crate::lisp::builtins::want_int_or_mark(i, &from)?.clamp(beg, end),
            0,
        ),
    };
    let to = arg(&a, 2);
    let to_position = if to.is_nil() {
        end
    } else if i.sym_id(&to) == Some(sym::T) {
        i.buffers
            .get(buffer)
            .map(|buffer| {
                let buffer = buffer.borrow();
                let mut position = end.saturating_sub(1).max(0) as usize;
                let beginning = beg.saturating_sub(1).max(0) as usize;
                while position > beginning
                    && matches!(
                        buffer.text.char_at(position - 1).unicode(),
                        Some(' ' | '\t' | '\n')
                    )
                {
                    position -= 1;
                }
                while position < end.saturating_sub(1).max(0) as usize
                    && matches!(buffer.text.char_at(position).unicode(), Some(' ' | '\t'))
                {
                    position += 1;
                }
                (position as i128 + 1).max(start)
            })
            .unwrap_or(start)
    } else {
        crate::lisp::builtins::want_int_or_mark(i, &to)?.clamp(start, end)
    };

    if terminal && offset != 0 && let Some(buffer) = i.buffers.get(buffer) {
        let buffer = buffer.borrow();
        let motion = crate::buffer::extra::visual_vertical_motion(
            i, &buffer, &w, (start - 1) as usize, offset as i128, None, None,
        );
        if let Some((mut position, moved)) = motion {
            if offset > 0 && moved < offset as i128 && position == buffer.zv
                && let Some((row_start, _)) = crate::buffer::extra::visual_vertical_motion(
                    i, &buffer, &w, position, 0, None, None,
                )
            {
                position = row_start;
            }
            start = position as i128 + 1;
        }
    }
    let start0 = start.saturating_sub(1).max(0) as usize;
    let end0 = to_position.saturating_sub(1).max(start0 as i128) as usize;
    let window_start = w.borrow().start();
    if offset < 0
        && a.get(6).is_some_and(Value::truthy)
        && to_position == start
        && start0 == window_start
        && graphical_window
    {
        let mut position = start0;
        let mut height = 0usize;
        let wanted_height = offset.unsigned_abs() as usize;
        let mut measured = false;
        while height < wanted_height {
            let Some((previous, row_height)) =
                previous_display_row_start_and_height(i, &w, position)
            else {
                break;
            };
            if previous >= position {
                break;
            }
            height = height.saturating_add(row_height.max(1));
            position = previous;
            measured = true;
        }
        if measured {
            return Ok(Value::list(vec![
                Value::Int(0),
                Value::Int(height as i128),
                Value::Int(position as i128 + 1),
            ]));
        }
    }
    let ignore_line_at_end = a.get(6).is_some_and(Value::truthy);
    let layout_size = if (native_window && offset == 0) || terminal {
        crate::frontend::window_layout_pixel_size(
            i, &w, start0..end0, &arg(&a, 3), &arg(&a, 4), ignore_line_at_end,
        )?
    } else {
        None
    };
    let (pixel_width, mut measured_height, y_limit) = if let Some((width, height)) = layout_size {
        let limit = terminal.then(|| arg(&a, 4)).filter(|value| !value.is_nil())
            .map(|value| value.int().and_then(|limit| usize::try_from(limit).ok()).unwrap_or(0));
        (width, height, limit)
    } else {
        let segment = i
            .buffers
            .get(buffer)
            .map(|buffer| buffer.borrow().text.substring(start0, end0))
            .unwrap_or_default();
        let tab_symbol = i.q("tab-width");
        let tab_width = i
            .buffer_local_toplevel_value(tab_symbol, buffer)
            .or_else(|| i.default_toplevel_value(tab_symbol))
            .and_then(|value| value.int())
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(8)
            .max(1);
        let (char_width, x_limit_default) = if graphical_window {
            frame
                .as_ref()
                .map(|frame| {
                    let char_width = crate::editor::frame_char_width(i, frame).max(1);
                    let body_cells = w
                        .borrow()
                        .width
                        .saturating_sub(w.borrow().margins.0.saturating_add(w.borrow().margins.1));
                    let x_limit = (body_cells as f64 * window_pixel_scale_x(i, &w)).round() as usize;
                    (char_width, x_limit)
                })
                .unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        let x_limit = match a.get(3) {
            Some(value) if native_window && !value.is_nil() => value
                .int().filter(|number| (0..=i128::from(i32::MAX)).contains(number))
                .map_or(i32::MAX as usize, |number| number as usize),
            Some(value) if !value.is_nil() => {
                crate::lisp::builtins::want_int(i, value)?.max(0) as usize
            }
            _ => x_limit_default,
        };
        let mut display_pixel_size = if graphical_window {
            crate::frontend::window_text_display_pixel_size(
                i,
                &w,
                &segment,
                start0,
                tab_width,
                char_width,
                window_char_height(i, &w).max(1),
            )
        } else {
            None
        };
        let y_limit = match a.get(4) {
            Some(value) if native_window && !value.is_nil() => Some(value.int()
                .filter(|number| (0..=i128::from(i32::MAX)).contains(number)).unwrap_or(0) as usize),
            Some(value) if !value.is_nil() => {
                Some(crate::lisp::builtins::want_int(i, value)?.max(0) as usize)
            }
            _ => None,
        };
        let mut text_lines = text_line_columns(&segment, tab_width);
        let ends_at_line_start = segment
            .chars()
            .last()
            .is_some_and(|character| matches!(character.unicode(), Some('\n' | '\r')));
        if ignore_line_at_end && ends_at_line_start && !text_lines.is_empty() {
            text_lines.pop();
            if let Some((_, rows)) = &mut display_pixel_size
                && rows.len() > 1
            {
                rows.pop();
            }
        }
        let raw_pixel_width = text_lines
            .iter()
            .map(|columns| columns.saturating_mul(char_width))
            .max()
            .unwrap_or(0);
        let mut pixel_width = display_pixel_size
            .as_ref()
            .map_or(raw_pixel_width, |(width, _)| *width)
            .min(x_limit);
        if x_limit == 0 {
            pixel_width = 0;
        }

        let text_line_height = if graphical_window { window_char_height(i, &w).max(1) } else { 0 };
        let text_height = display_pixel_size.as_ref().map_or_else(
            || text_lines.len().saturating_mul(text_line_height),
            |(_, rows)| rows.iter().copied().fold(0, usize::saturating_add),
        );
        (pixel_width as i128, text_height, y_limit)
    };

    // Read formats in WINDOW's buffer, which can differ from the
    // caller's current buffer. Window parameters override those values.
    let saved = i.current_buffer;
    i.set_current_buffer(buffer);
    let mut formats = Vec::new();
    for name in ["mode-line-format", "header-line-format", "tab-line-format"] {
        let symbol = i.q(name);
        let parameter = crate::lisp::eval::plist_get(&params, symbol);
        let enabled = if i
            .sym_id(&parameter)
            .is_some_and(|s| i.symbol_name(s) == "none")
        {
            false
        } else {
            parameter.truthy() || i.symbol_value(symbol).truthy()
        };
        formats.push(enabled);
    }
    i.set_current_buffer(saved);
    let mode = !minibuffer && formats[0] && height > 1;
    let header = !minibuffer && formats[1] && height > 1 + usize::from(mode);
    let tab = !minibuffer && formats[2] && height > 1 + usize::from(mode) + usize::from(header);
    let lines = arg(&a, 5);
    let all = i.sym_id(&lines) == Some(sym::T);
    let decoration_line_height = if graphical_window { window_char_height(i, &w).max(1) } else { 1 };
    for (name, wanted) in [
        ("mode-line", mode),
        ("header-line", header),
        ("tab-line", tab),
    ] {
        if wanted && (all || i.sym_id(&lines).is_some_and(|s| i.symbol_name(s) == name)) {
            measured_height = measured_height.saturating_add(decoration_line_height);
        }
    }
    if let Some(y_limit) = y_limit {
        measured_height = measured_height.min(y_limit);
    }
    if from_is_cons && (offset != 0 || layout_size.is_none()) {
        Ok(Value::list(vec![
            Value::Int(pixel_width),
            Value::Int(measured_height as i128),
            Value::Int(start),
        ]))
    } else {
        Ok(Value::cons(
            Value::Int(pixel_width),
            Value::Int(measured_height as i128),
        ))
    }
}

fn tty_output_size(i: &Interp, terminal: &Value) -> Option<std::rc::Rc<std::cell::Cell<usize>>> {
    if let Some(index) = attached_tty::index(i, terminal) {
        return Some(i.attached_terminals[index].output_buffer_size.clone());
    }
    local_terminal(i, terminal)?
        .device_output
        .as_ref()
        .map(|output| output.buffer_size.clone())
}

fn f_tty_output_buffer_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    want_terminal_live(i, &terminal)?;
    let size = tty_output_size(i, &terminal).ok_or_else(|| i.error("Not a tty terminal"))?;
    Ok(Value::Int(size.get() as i128))
}

fn f_tty_set_output_buffer_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let size = a[0]
        .int()
        .filter(|n| *n >= 0 && a[0].fixnump())
        .ok_or_else(|| i.error("Invalid output buffer size"))?;
    let terminal = arg(&a, 1);
    want_terminal_live(i, &terminal)?;
    let token = match &terminal {
        Value::Nil => super::sel_frame(i)
            .map(|frame| super::frame_terminal(i, &frame))
            .unwrap_or(Value::Nil),
        Value::Frame(frame) => super::frame_terminal(i, frame),
        other => other.clone(),
    };
    let mark = i.specbind_depth();
    let changing = i.q("tty--changing-output-buffer-size");
    let result = (|| {
        i.specbind(changing, token.clone())?;
        attached_tty::set_suspended(i, &token, true)?;
        if let Some(setting) = tty_output_size(i, &token) {
            setting.set(size as usize);
            attached_tty::set_suspended(i, &token, false)?;
        }
        Ok(Value::Nil)
    })();
    i.unbind_to(mark).and(result)
}

/// `make-frame-invisible' — GNU only refuses to hide the last
/// visible or iconified frame unless FORCE is non-nil.
fn f_make_frame_invisible(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live(i, &arg(&a, 0))?;
    let frame_id = frame.borrow().id;
    let another_visible_or_iconified_frame = i
        .frames
        .iter()
        .filter(|other| {
            let other = other.borrow();
            !other.dead && other.id != frame_id
        })
        .any(|other| {
            crate::editor::frame_visibility(i, other)
                != crate::frontend::FrameVisibility::Hidden
        });
    if !arg(&a, 1).truthy() && !another_visible_or_iconified_frame {
        return Err(i.error("Attempt to make invisible the sole visible or iconified frame"));
    }
    if crate::editor::frame_is_graphical(i, &frame) {
        crate::editor::set_frame_invisible(i, &frame)?;
    }
    Ok(Value::Nil)
}

/// `reconsider-frame-fonts' — refresh GUI font resources and reapply the
/// frame's default face after the system font configuration changes.
fn f_reconsider_frame_fonts(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live(i, &a[0])?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(i.error("Window system frame should be used"));
    }

    let font_parameter_key = i.q("font-parameter");
    let frame_id = frame.borrow().id;
    let font_parameter = crate::lisp::eval::plist_get_v(
        &frame.borrow().params,
        &i.sym(font_parameter_key),
    );
    let parameters = if font_parameter.is_nil() {
        Value::Nil
    } else {
        let font_key = i.q("font");
        Value::list(vec![Value::cons(
            Value::Sym(font_key),
            font_parameter.clone(),
        )])
    };

    if let Some(backend) = i.font_family_list_backend.clone() {
        backend
            .reconsider_frame_fonts(frame_id)
            .map_err(|message| i.error(message))?;
    }
    i.native_font_entity_cache.clear();
    i.display_font_objects.retain(|(id, _, _, _), _| *id != frame_id);

    let function = Value::Sym(i.q("face-set-after-frame-default"));
    i.apply(&function, vec![Value::Frame(frame.clone()), parameters])?;

    // `face-set-after-frame-default' may update this parameter while applying
    // the face attributes.  GNU restores the explicit frame parameter after
    // the default face has been recreated.
    if !font_parameter.is_nil() {
        let key = Value::Sym(font_parameter_key);
        let params = crate::lisp::eval::plist_put_front(
            &frame.borrow().params,
            &key,
            font_parameter,
        );
        frame.borrow_mut().params = params;
    }
    Ok(Value::Nil)
}

fn f_terminal_name(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = arg(&a, 0);
    let _ = want_terminal_live(i, &terminal)?;
    if let Some(index) = attached_tty::index(i, &terminal) {
        return Ok(Value::string(&i.attached_terminals[index].name));
    }
    if uses_ns_terminal(i, &terminal) && let Some(name) = crate::editor::ns_terminal_name(i) {
        return Ok(name);
    }
    if let Some(tty) = local_terminal(i, &terminal) {
        return Ok(Value::string(&tty.name));
    }
    Ok(Value::string("initial_terminal"))
}

fn f_set_window_new_total(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU:
    // decode_valid_window + CHECK_FIXNUM; returns SIZE (or SIZE+old when
    // ADD is non-nil).
    let w = win_valid(i, &arg(&a, 0))?;
    let n = want_int(i, &a[1])?;
    if arg(&a, 2).truthy() {
        let sum = n + w.borrow().new_total;
        w.borrow_mut().new_total = sum;
        Ok(Value::Int(sum))
    } else {
        w.borrow_mut().new_total = n;
        Ok(a[1].clone())
    }
}

fn f_frame_pointer_visible_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU: FRAME is a plain
    // framep arg (dead frames ok); batch tty always shows it.
    let frame = frame_any(i, &arg(&a, 0))?;
    if crate::editor::frame_is_graphical(i, &frame) {
        Ok(Value::from_bool(frame.borrow().pointer_visible))
    } else {
        Ok(Value::t())
    }
}
/// Mark WINDOW second most recently used only while the selected
/// window still carries the latest selection count.
fn f_window_bump_use_time(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let selected = sel_window(i).ok_or_else(|| i.error("No window"))?;
    if Rc::ptr_eq(&window, &selected) || selected.borrow().use_time != i.window_select_count {
        return Ok(Value::Nil);
    }
    let previous = i.window_select_count;
    window.borrow_mut().use_time = previous;
    selected.borrow_mut().use_time = crate::editor::next_use_time(i);
    Ok(Value::Int(previous as i128))
}

/// `window-normal-size' — GNU Fwindow_normal_size decodes WINDOW with
/// decode_valid_window (wrong-type `window-valid-p').
fn f_window_normal_size(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_valid(i, &arg(&a, 0))?;
    let window = window.borrow();
    let size = if arg(&a, 1).truthy() {
        window.normal_size.1
    } else {
        window.normal_size.0
    };
    Ok(Value::float(size))
}

fn f_window_resize_apply(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    super::window_layout::apply_pending_pixels(i, &frame, arg(&a, 1).truthy())
}

fn f_window_resize_apply_total(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    super::window_layout::apply_pending_totals(i, &frame, arg(&a, 1).truthy())
}

/// `run-window-scroll-functions' — GNU Frun_window_scroll_functions
/// decodes WINDOW with decode_live_window (wrong-type `window-live-p').
pub(crate) fn f_run_window_scroll_functions(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let argument = arg(&a, 0);
    let window = win_live(i, &argument)?;
    let buffer = window.borrow().buffer;
    let caller = i.current_buffer;
    i.set_current_buffer(buffer);
    let hook = i.q("window-scroll-functions");
    let start = Value::Int(window.borrow().start() as i128 + 1);
    // GNU passes the original WINDOW argument: nil stays nil even
    // though decode_live_window has resolved the selected window.
    let result = crate::lisp::builtins::evalfn::f_run_hook_with_args(
        i,
        vec![Value::Sym(hook), argument, start].into(),
    );
    if i.buffer_live(caller) {
        i.set_current_buffer(caller);
    }
    result
}

pub(crate) fn run_pre_redisplay_function(
    i: &mut Interp,
    windows: Vec<WindowRef>,
) -> Result<(), Flow> {
    let windows: Vec<_> = windows
        .into_iter()
        .filter(|window| !window.borrow().dead)
        .collect();
    let function = i
        .q_soft("pre-redisplay-function")
        .filter(|symbol| i.bound_p(*symbol))
        .map(|symbol| i.symbol_value(symbol))
        .filter(|function| function.truthy());
    if let Some(function) = function {
        let windows_arg = Value::list(windows.iter().cloned().map(Value::Window).collect());
        i.apply(&function, vec![windows_arg])?;
    }
    for window in windows {
        run_window_fontification_functions(i, &window)?;
    }
    Ok(())
}

pub(crate) fn apply_window_start_requests(i: &mut Interp, windows: &[WindowRef]) -> Result<(), Flow> {
    for window in windows {
        let Some(request) = window.borrow_mut().start_request.take() else {
            continue;
        };
        let Some(frame) = frame_of_window(i, window) else { continue };
        let (buffer_id, start) = {
            let mut window = window.borrow_mut();
            if request == super::WindowStartRequest::Forced
                && !std::mem::take(&mut window.preserve_vscroll)
            {
                window.vscroll = 0;
                window.suspend_vscroll = false;
            }
            (window.buffer, window.start())
        };
        let Some(buffer) = i.buffers.get(buffer_id) else { continue };
        let start = crate::frontend::normalize_visual_window_start(i, window, &buffer.borrow(), start, None);
        window.borrow_mut().set_start(start);
        if request == super::WindowStartRequest::Forced {
            notify_window_scroll(i, window)?;
        }
        if window.borrow().dead {
            continue;
        }
        let edges = window_pixel_edges_in_frame(i, &frame, window);
        let geometry = NativeWindowGeometry::new(i, &frame, window, edges)?;
        let text_height = geometry.body.bounds.3 - geometry.body.bounds.1;
        let (buffer_id, window_point, vscroll) = {
            let window = window.borrow();
            (window.buffer, window.point(), window.vscroll as i128)
        };
        let Some(buffer) = i.buffers.get(buffer_id) else { continue };
        let selected = sel_window(i).is_some_and(|selected| Rc::ptr_eq(&selected, window));
        let point = if selected { buffer.borrow().point() } else { window_point };
        let visible = crate::frontend::position_display_cell(i, window, point, true)
            .is_some_and(|(row, _)| {
                let top = row as i128 * geometry.line_height - vscroll;
                top < text_height && top + geometry.line_height > 0
            });
        if visible {
            let mut window = window.borrow_mut();
            window.change_start = Some(window.start());
        } else if request == super::WindowStartRequest::Forced {
            let middle = ((text_height.max(0) / 2 + vscroll) / geometry.line_height) as usize;
            let point = crate::frontend::position_at_display_cell(i, window, middle, Some(0), true)
                .unwrap_or_else(|| buffer.borrow().zv);
            if selected {
                buffer.borrow_mut().set_point(point);
            } else {
                window.borrow_mut().set_point(point);
            }
        } else {
            // Let normal redisplay choose the start when keeping point would
            // put it outside the requested viewport.
            window.borrow_mut().suspend_vscroll = false;
            let (width, height) = {
                let frame = frame.borrow();
                (frame.width, frame.height)
            };
            crate::frontend::render_frame_grid_with_input_cached(i, &frame, width, height, None);
            notify_window_scroll(i, window)?;
        }
    }
    Ok(())
}

pub(super) fn notify_window_scroll(i: &mut Interp, window: &WindowRef) -> Result<(), Flow> {
    let result = f_run_window_scroll_functions(i, vec![Value::Window(window.clone())].into());
    let mut window = window.borrow_mut();
    window.change_start = Some(window.start());
    result.map(|_| ())
}

#[cfg(test)]
mod fontification_symbol_tests {
    use super::*;

    #[test]
    fn redisplay_fontification_keeps_hook_and_property_symbols_after_unintern() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(progn
                           (defvar qa-fontification-ran nil)
                           (defvar qa-pre-redisplay-ran nil)
                           (with-current-buffer \"*scratch*\"
                             (erase-buffer)
                             (insert \"abc\")
                             (setq pre-redisplay-function
                               (lambda (_windows)
                                 (setq qa-pre-redisplay-ran t)))
                             (setq-local fontification-functions
                               (list (lambda (_position)
                                       (setq qa-fontification-ran t))))
                             (unintern 'pre-redisplay-function obarray)
                             (unintern 'fontification-functions obarray)
                             (unintern 'fontified obarray)))",
                    )
                    .unwrap();
                let window = interp
                    .selected_frame
                    .as_ref()
                    .unwrap()
                    .borrow()
                    .selected
                    .clone();

                run_pre_redisplay_function(&mut interp, vec![window]).unwrap();

                assert!(interp.eval_str("qa-fontification-ran").unwrap().truthy());
                assert!(interp.eval_str("qa-pre-redisplay-ran").unwrap().truthy());
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

fn fontified_interval_end(
    i: &Interp,
    buffer_id: usize,
    position: usize,
    limit: usize,
    property: SymId,
) -> Option<usize> {
    let buffer = i.buffers.get(buffer_id)?;
    let buffer = buffer.borrow();
    buffer
        .text
        .props
        .borrow()
        .iter()
        .filter(|prop| {
            prop.prop == property
                && prop.start <= position
                && position < prop.end
                && prop.value.truthy()
        })
        .map(|prop| prop.end.min(limit))
        .max()
}

fn run_window_fontification_functions(i: &mut Interp, window: &WindowRef) -> Result<(), Flow> {
    let buffer_id = window.borrow().buffer;
    let Some(fontification_functions) = i
        .q_soft("fontification-functions")
        .filter(|symbol| i.bound_p(*symbol))
    else {
        return Ok(());
    };
    let functions = i
        .buffer_local_toplevel_value(fontification_functions, buffer_id)
        .or_else(|| i.default_toplevel_value(fontification_functions))
        .unwrap_or(Value::Nil);
    if functions.is_nil() {
        return Ok(());
    }
    let Some(fontified) = i.q_soft("fontified") else {
        return Ok(());
    };

    let ranges = crate::frontend::visible_fontification_ranges(i, window);
    if ranges.is_empty() {
        return Ok(());
    }

    let previous_buffer = i.current_buffer;
    i.set_current_buffer(buffer_id);
    let mark = i.specbind_depth();
    let inhibit_redisplay = i.q("inhibit-redisplay");
    let result = (|| {
        i.specbind(inhibit_redisplay, Value::t())?;
        'ranges: for range in ranges {
            let end = range.end;
            let mut position = range.start;
            while position < end {
                if window.borrow().dead || !i.buffer_live(buffer_id) {
                    break 'ranges;
                }
                if let Some(hidden_end) =
                    crate::frontend::hidden_text_end(i, window, buffer_id, position)
                {
                    position = hidden_end.min(end);
                    continue;
                }
                let buffer = i
                    .buffers
                    .get(buffer_id)
                    .ok_or_else(|| i.error("Fontification buffer is no longer live"))?;
                let fontified_value = {
                    let buffer = buffer.borrow();
                    crate::buffer::primitives::prop_at_bb(i, &buffer, position, fontified)
                };
                if fontified_value.truthy() {
                    position = fontified_interval_end(i, buffer_id, position, end, fontified)
                        .unwrap_or(position.saturating_add(1))
                        .max(position.saturating_add(1));
                    continue;
                }
                crate::lisp::builtins::evalfn::f_run_hook_with_args(
                    i,
                    vec![
                        Value::Sym(fontification_functions),
                        Value::Int(position as i128 + 1),
                    ]
                    .into(),
                )?;
                if i.buffer_live(buffer_id) {
                    i.set_current_buffer(buffer_id);
                }
                let buffer = i
                    .buffers
                    .get(buffer_id)
                    .ok_or_else(|| i.error("Fontification buffer is no longer live"))?;
                let fontified_value = {
                    let buffer = buffer.borrow();
                    crate::buffer::primitives::prop_at_bb(i, &buffer, position, fontified)
                };
                if fontified_value.truthy() {
                    position = fontified_interval_end(i, buffer_id, position, end, fontified)
                        .unwrap_or(position.saturating_add(1))
                        .max(position.saturating_add(1));
                } else {
                    position = position.saturating_add(1);
                }
            }
        }
        Ok(())
    })();
    let unwind = i.unbind_to(mark);
    if i.buffer_live(previous_buffer) {
        i.set_current_buffer(previous_buffer);
    }
    unwind?;
    result?;
    Ok(())
}

/// `frame-scale-factor' — the GUI front-end reports its device scale;
/// text frames retain GNU's unit scale.
fn f_frame_scale_factor(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = frame_live(i, &arg(&a, 0))?;
    let scale = i
        .q_soft("scale-factor")
        .map(|parameter| {
            crate::lisp::eval::plist_get_v(&frame.borrow().params, &Value::Sym(parameter))
        })
        .and_then(|value| match value {
            Value::Float(value) => Some(*value),
            Value::Int(value) => Some(value as f64),
            _ => None,
        })
        .unwrap_or(1.0);
    Ok(Value::float(scale))
}

/// `tty-frame-list-z-order' — GNU Ftty_frame_list_z_order decodes
/// FRAME with decode_live_frame (wrong-type `frame-live-p').
fn f_tty_frame_list_z_order(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _ = frame_live(i, &arg(&a, 0))?;
    f_frame_list(i, a)
}

fn f_x_focus_frame(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = crate::editor::frame_live(i, &arg(&a, 0))?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::Nil);
    }

    let id = frame.borrow().id;
    let application = i.application_visibility_backend.clone();
    let window = i.frame_window_backend.clone();
    if crate::editor::frame_is_nextstep(i, &frame)
        && let (Some(application), Some(window)) = (&application, &window)
    {
        window.prepare_frame(i, id)
            .and_then(|()| application.activate_unhidden(Some(id), true))
            .map_err(|error| i.error(format!("Frame focus failed: {error}")))?;
        return Ok(Value::Nil);
    }
    if let Some(application) = application {
        application.activate()
            .map_err(|error| i.error(format!("Application activation failed: {error}")))?;
    }
    if let Some(window) = window {
        window.raise(id)
            .map_err(|error| i.error(format!("Frame focus failed: {error}")))?;
    }
    Ok(Value::Nil)
}

fn f_make_frame_visible(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU
    // decode_live_frame: nil → selected frame; any non-frame (or a
    // dead frame) is `(wrong-type-argument frame-live-p X)'.
    let frame = match &arg(&a, 0) {
        Value::Frame(f) if !f.borrow().dead => f.clone(),
        Value::Nil => match crate::editor::sel_frame(i) {
            Some(f) => f,
            None => return Ok(Value::Nil),
        },
        other => return Err(i.wrong_type_mut("frame-live-p", other)),
    };
    if crate::editor::frame_is_graphical(i, &frame)
        && crate::editor::frame_visibility(i, &frame) != crate::frontend::FrameVisibility::Visible
    {
        crate::editor::set_frame_visibility(i, &frame, true)?;
    }
    Ok(Value::Frame(frame))
}

/// frame-*-width/height parameter getters: arg must satisfy framep
/// (any frame); value is 0 on our single batch frame.
fn f_zero_framep(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match arg(&a, 0) {
        Value::Nil | Value::Frame(_) => Ok(Value::Int(0)),
        other => Err(i.wrong_type_mut("framep", &other)),
    }
}

fn f_frame_internal_border_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame = match arg(&a, 0) {
        Value::Nil => crate::editor::sel_frame(i),
        Value::Frame(frame) => Some(frame),
        other => return Err(i.wrong_type_mut("framep", &other)),
    };
    Ok(Value::Int(
        frame
            .as_ref()
            .map(|frame| crate::editor::frame_internal_border_width(i, frame) as i128)
            .unwrap_or(0),
    ))
}

fn f_frame_bottom_divider_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    frame_divider_width(i, &arg(&a, 0), "bottom-divider-width")
}

fn f_frame_right_divider_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    frame_divider_width(i, &arg(&a, 0), "right-divider-width")
}

fn frame_divider_width(i: &mut Interp, value: &Value, parameter: &str) -> EvalResult {
    let frame = match value {
        Value::Nil => crate::editor::sel_frame(i),
        Value::Frame(frame) => Some(frame.clone()),
        other => return Err(i.wrong_type_mut("framep", other)),
    };
    let width = frame
        .as_ref()
        .filter(|frame| crate::editor::frame_is_graphical(i, frame))
        .map(|frame| crate::editor::frame_parameter_positive_size(i, frame, parameter, 0))
        .unwrap_or(0);
    Ok(Value::Int(width as i128))
}

/// window-*-height/divider-width getters: decode_live_window —
/// `window-live-p' on non-windows, 0 on the single batch window.
pub(super) fn f_window_vscroll(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let Some(frame) = crate::editor::frame_of_window(i, &window)
        .filter(|frame| crate::editor::frame_is_graphical(i, frame))
    else {
        return Ok(Value::Int(0));
    };
    let pixels = window.borrow().vscroll;
    if pixels == 0 || arg(&a, 1).truthy() {
        return Ok(Value::Int(pixels as i128));
    }
    Ok(Value::float(
        pixels as f64 / crate::editor::frame_char_height(i, &frame).max(1) as f64,
    ))
}

fn f_window_bottom_divider_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let width = frame_of_window(i, &window)
        .map_or(0, |frame| window_divider_widths(i, &frame, &window).1);
    Ok(Value::Int(width as i128))
}

fn f_window_right_divider_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    let width = frame_of_window(i, &window)
        .map_or(0, |frame| window_divider_widths(i, &frame, &window).0);
    Ok(Value::Int(width as i128))
}

pub(crate) fn window_divider_widths(
    i: &Interp,
    frame: &FrameRef,
    window: &WindowRef,
) -> (usize, usize) {
    if window.borrow().minibuffer || !crate::editor::frame_is_graphical(i, frame) {
        return (0, 0);
    }
    let right = crate::editor::frame_parameter_positive_size(i, frame, "right-divider-width", 0);
    let bottom = crate::editor::frame_parameter_positive_size(i, frame, "bottom-divider-width", 0);
    let right = if right > 0 && has_window_neighbor(window, true) { right } else { 0 };
    let bottom = if bottom > 0
        && (frame.borrow().separate_minibuffer().is_some() || has_window_neighbor(window, false))
    {
        bottom
    } else {
        0
    };
    (right, bottom)
}

pub(crate) fn has_window_neighbor(window: &WindowRef, horizontal: bool) -> bool {
    let mut child = window.clone();
    while let Some(parent) = w_parent(&child) {
        let data = parent.borrow();
        if data.horiz == Some(horizontal)
            && data.children.last().is_some_and(|last| !Rc::ptr_eq(last, &child))
        {
            return true;
        }
        drop(data);
        child = parent;
    }
    false
}

fn old_window_pixel_size(window: &WindowRef, index: usize) -> usize {
    window
        .borrow()
        .old_pixel_size
        .map_or(0, |sizes| sizes[index])
}

/// `window-old-pixel-width' — GNU's decode_valid_window.
fn f_window_old_pixel_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_valid(i, &arg(&a, 0))?;
    Ok(Value::Int(old_window_pixel_size(&window, 0) as i128))
}

fn f_window_old_pixel_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_valid(i, &arg(&a, 0))?;
    Ok(Value::Int(old_window_pixel_size(&window, 1) as i128))
}

fn f_window_old_body_pixel_width(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    Ok(Value::Int(old_window_pixel_size(&window, 2) as i128))
}

fn f_window_old_body_pixel_height(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let window = win_live(i, &arg(&a, 0))?;
    Ok(Value::Int(old_window_pixel_size(&window, 3) as i128))
}

/// `tty-frame-edges' / `tty-frame-geometry' — GNU term.c subs:
/// the optional FRAME is decoded with `frame-live-p' (arg 1), then
/// batch ttys return nil (no tracked edge/geometry list).
fn f_tty_frame_edges(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    match a.first() {
        None | Some(Value::Nil) => {}
        Some(v) => {
            let _ = crate::editor::frame_live(i, v)?;
        }
    }
    Ok(Value::Nil)
}
fn f_tty_frame_geometry(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_tty_frame_edges(i, a)
}

fn f_make_terminal_frame(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let entries = crate::lisp::builtins::want_list(i, &a[0])?;
    if !i.noninteractive && let Some(request) = attached_tty::request(i, &entries)? {
        return super::make_frame(i, entries, Some(request), false);
    }
    Err(i.error("Unknown terminal type"))
}

/// `redirect-debugging-output' — GNU print.c: FILE is expanded via
/// `expand-file-name', opened O_WRONLY|O_CREAT with O_APPEND only when
/// APPEND is non-nil (else O_TRUNC), then dup2'd onto stderr.  A nil
/// FILE resets stderr to the saved original dup.  `file-error'-family
/// on fopen failure: ("Cannot open debugging output stream" strerror
/// EXPANDED-FILE).
fn f_redirect_debugging_output(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // Saved copy of the original stderr (GNU's static stderr_dup);
    // -1 until the first successful redirect.
    static STDERR_DUP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
    if a[0].is_nil() {
        #[cfg(unix)]
        unsafe {
            let orig = STDERR_DUP.swap(-1, std::sync::atomic::Ordering::SeqCst);
            if orig >= 0 {
                libc::dup2(orig, libc::STDERR_FILENO);
                libc::close(orig);
            }
        }
        return Ok(Value::Nil);
    }
    let raw = crate::lisp::builtins::want_string(i, &a[0])?;
    let path = crate::editor::expand_file_name_str(i, &raw);
    #[cfg(unix)]
    unsafe {
        if STDERR_DUP.load(std::sync::atomic::Ordering::SeqCst) < 0 {
            let n = libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 3);
            if n >= 0 {
                STDERR_DUP.store(n, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }
    let append = a.get(1).map(|v| v.truthy()).unwrap_or(false);
    match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .append(append)
        .truncate(!append)
        .open(crate::editor::native_path(i, &path)?)
    {
        Ok(f) => {
            #[cfg(unix)]
            unsafe {
                use std::os::unix::io::IntoRawFd;
                let fd = f.into_raw_fd();
                libc::dup2(fd, libc::STDERR_FILENO);
                if fd != libc::STDERR_FILENO {
                    libc::close(fd);
                }
            }
            let _ = f;
            Ok(Value::Nil)
        }
        Err(e) => {
            let s = match e.kind() {
                std::io::ErrorKind::NotFound => sym::FILE_MISSING,
                std::io::ErrorKind::PermissionDenied => i.q("permission-denied"),
                _ => sym::FILE_ERROR,
            };
            Err(i.signal_data(
                s,
                vec![
                    Value::string("Cannot open debugging output stream"),
                    Value::string(crate::editor::file_error_string(&e)),
                    Value::string(path),
                ],
            ))
        }
    }
}

/// `search-emacs-glossary' — GNU's menu-bar defun is a subr in the
/// native-compiled dump (0 args); body is `(info "(emacs)Glossary")'.
fn f_search_emacs_glossary(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let info = Value::Sym(i.q("info"));
    i.apply(&info, vec![Value::string("(emacs)Glossary")])
}
