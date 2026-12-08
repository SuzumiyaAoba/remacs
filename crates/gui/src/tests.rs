#[cfg(target_os = "macos")]
use super::keys::is_native_command_w;
use super::keys::unicode_key_text;
use super::{
    ChanIo, EditorView, GuiEvent, build_editor_view, command_keystroke, keystroke_to_code,
    start_logic,
};
use gpui::{EntityInputHandler, Keystroke, Modifiers, point, px};
use remacs_runtime::editor::{CHAR_CTL, CHAR_META, CHAR_SHIFT, CHAR_SUPER};
use remacs_runtime::frontend::{
    Grid, InputEvent, KeyIo, MouseButton, MouseInput, MousePosition, MouseWheelDirection,
    render_grid_with_input_cached,
};
use remacs_runtime::lisp::Interp;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

mod fallback_prompts;
mod frame_order;
mod frame_visibility;

#[test]
fn managed_view_reports_viewport_geometry_before_first_render() {
    let mut app = gpui::TestAppContext::single();
    let (tx, rx) = mpsc::channel();
    let _handle = app.add_window(|window, cx| {
        let mut view = super::build_managed_editor_view(
            window,
            cx,
            tx,
            Default::default(),
            Some(42),
            None,
            false,
            false,
        );
        view.report_initial_geometry(window, cx);
        let geometry = rx.try_iter().find_map(|event| match event {
            GuiEvent::ForFrame { frame_id: 42, event } => match *event {
                GuiEvent::Geometry(geometry) => Some(geometry),
                _ => None,
            },
            _ => None,
        });
        let geometry = geometry.expect("geometry before the first render");
        assert!(geometry.pixel_width > 0 && geometry.pixel_height > 0);
        view
    });
}

fn monitor_bounds(x: f32, y: f32, width: f32, height: f32) -> gpui::Bounds<gpui::Pixels> {
    gpui::Bounds::new(point(px(x), px(y)), gpui::size(px(width), px(height)))
}

#[test]
fn dialog_cancel_button_retains_its_native_role_and_label() {
    for label in ["Cancel", "cancel", "CANCEL", "CaNcEl"] {
        let button = super::dialog_prompt_buttons(vec![label.into()])
            .pop()
            .unwrap();
        assert!(matches!(button, gpui::PromptButton::Cancel(_)));
        assert_eq!(button.label().as_str(), label);
    }
}

#[test]
fn dialog_other_button_labels_keep_their_roles_and_order() {
    let labels = ["Continue", "Cancel task", "OK", "Cancel", "キャンセル"];
    let buttons =
        super::dialog_prompt_buttons(labels.iter().map(|label| (*label).into()).collect());
    assert_eq!(
        buttons
            .iter()
            .map(|button| button.label().as_str())
            .collect::<Vec<_>>(),
        labels
    );
    assert!(matches!(buttons[3], gpui::PromptButton::Cancel(_)));
    for index in [0, 1, 2, 4] {
        assert!(matches!(buttons[index], gpui::PromptButton::Other(_)));
    }
}

#[test]
fn dialog_duplicate_cancel_labels_keep_distinct_native_roles() {
    let buttons =
        super::dialog_prompt_buttons(vec!["Yes".into(), "Cancel".into(), "Cancel".into()]);
    assert!(matches!(buttons[0], gpui::PromptButton::Other(_)));
    assert!(matches!(buttons[1], gpui::PromptButton::Cancel(_)));
    assert!(matches!(buttons[2], gpui::PromptButton::Other(_)));
    assert_eq!(buttons[2].label().as_str(), "Cancel");
}

#[test]
fn frame_visibility_applies_hide_iconify_and_show_to_window() {
    use remacs_runtime::frontend::FrameVisibility;

    let mut app = gpui::TestAppContext::single();
    let (tx, _rx) = mpsc::channel();
    let handle = app.add_window(|_window, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, |_view, window, _cx| {
            for focus_on_map in [false, true] {
                for state in [
                    FrameVisibility::Hidden,
                    FrameVisibility::Visible,
                    FrameVisibility::Iconified,
                    FrameVisibility::Hidden,
                    FrameVisibility::Visible,
                ] {
                    super::apply_frame_visibility(window, state, focus_on_map);
                    assert_eq!(window.is_visible(), state == FrameVisibility::Visible);
                }
            }
        })
        .unwrap();
}

#[test]
fn initial_frame_visibility_applies_to_existing_primary_window() {
    use remacs_runtime::frontend::FrameVisibility;

    let mut app = gpui::TestAppContext::single();
    let (tx, _rx) = mpsc::channel();
    let handle = app.add_window(|_, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, |_, window, _| {
            assert!(window.is_visible());
            // An early visibility request may have arrived before a frame ID was
            // bound to this initial native window. The first snapshot must apply it.
            super::apply_initial_frame_visibility(window, FrameVisibility::Hidden, false);
            assert!(!window.is_visible());
            super::apply_initial_frame_visibility(window, FrameVisibility::Iconified, false);
            assert!(!window.is_visible());
            super::apply_initial_frame_visibility(window, FrameVisibility::Visible, false);
            assert!(window.is_visible());
        })
        .unwrap();
}

#[test]
fn initial_frame_visibility_is_preserved_in_snapshots() {
    use super::logic::GuiRequest;
    use remacs_runtime::frontend::FrameVisibility;

    let mut interp = Interp::new();
    interp
        .eval_str("(set-frame-parameter nil 'window-system 'ns)")
        .unwrap();
    let (mut io, _tx, _grx) = chan_pair();
    let (requests, received) = smol::channel::unbounded();
    io.gui_requests = Some(requests);
    io.legacy_grid_output = false;
    for (setting, expected) in [
        (None, FrameVisibility::Visible),
        (Some("nil"), FrameVisibility::Hidden),
        (Some("'icon"), FrameVisibility::Iconified),
        (Some("t"), FrameVisibility::Visible),
    ] {
        if let Some(setting) = setting {
            // This is the parameter application performed after an init file.
            // Init-file discovery is deliberately outside this transport test.
            interp
                .eval_str(&format!(
                    "(let ((initial-frame-alist (list (cons 'visibility {setting}))))
                   (modify-frame-parameters nil initial-frame-alist))"
                ))
                .unwrap();
        }
        io.render(&interp).unwrap();
        let GuiRequest::FrameSnapshots(mailbox) = received.try_recv().unwrap() else {
            panic!("expected a frame snapshot");
        };
        let snapshots = mailbox.take_latest().unwrap();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].visibility, expected);
    }

    // #3333: a request can precede creation of the additional native window.
    // Its first snapshot must still retain the visibility set in that call.
    let states = interp
        .eval_str(
            "(let ((hidden (make-frame '((window-system . ns) (name . \"qa3333-hidden\"))))
               (visible (make-frame '((window-system . ns) (name . \"qa3333-visible\")))))
           (make-frame-invisible hidden t)
           (list (frame-visible-p hidden) (frame-visible-p visible)))",
        )
        .unwrap();
    assert_eq!(interp.prin1_to_string(&states), "(nil t)");
    io.render(&interp).unwrap();
    let GuiRequest::FrameSnapshots(mailbox) = received.try_recv().unwrap() else {
        panic!("expected the new frames' first snapshot");
    };
    let snapshots = mailbox.take_latest().unwrap();
    assert_eq!(snapshots.len(), 3);
    for (name, visibility) in [
        ("qa3333-hidden", FrameVisibility::Hidden),
        ("qa3333-visible", FrameVisibility::Visible),
    ] {
        let frame = snapshots.iter().find(|frame| frame.name == name).unwrap();
        assert_eq!(frame.visibility, visibility);
    }
}

#[test]
fn pending_frame_snapshots_coalesce_before_prompt_requests() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            use super::logic::GuiRequest;

            let mut interp = Interp::new();
            interp
                .eval_str("(set-frame-parameter nil 'window-system 'ns)")
                .unwrap();
            let (mut io, _events, _grids) = chan_pair();
            let (requests, received) = smol::channel::unbounded();
            io.gui_requests = Some(requests.clone());
            io.legacy_grid_output = false;

            io.render(&interp).unwrap();
            interp
                .eval_str("(set-frame-parameter nil 'name \"intermediate\")")
                .unwrap();
            io.render(&interp).unwrap();
            interp
                .eval_str("(set-frame-parameter nil 'name \"latest\")")
                .unwrap();
            io.render(&interp).unwrap();

            let frame_id = interp.selected_frame.as_ref().unwrap().borrow().id;
            let (reply, _response) = mpsc::sync_channel(1);
            requests
                .send_blocking(GuiRequest::Prompt {
                    frame_id,
                    message: "Continue?".into(),
                    detail: None,
                    header: None,
                    items: Vec::new(),
                    reply,
                })
                .unwrap();

            let GuiRequest::FrameSnapshots(mailbox) = received.try_recv().unwrap() else {
                panic!("expected a frame snapshot notification first");
            };
            assert!(matches!(
                received.try_recv().unwrap(),
                GuiRequest::Prompt { .. }
            ));
            assert!(received.try_recv().is_err());

            let snapshots = mailbox.take_latest().unwrap();
            assert_eq!(snapshots.len(), 1);
            assert_eq!(snapshots[0].name, "latest");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn gui_initial_frame_visibility_loads_init_and_honors_quick() {
    use super::logic::{ClipboardRequest, FrameSnapshot, GuiRequest, start_logic_with_frames};
    use remacs_runtime::frontend::FrameVisibility;

    struct TempInit(std::path::PathBuf);
    impl Drop for TempInit {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let root = TempInit(std::env::temp_dir().join(format!(
        "remacs-gui-initial-visibility-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
    )));
    std::fs::create_dir(&root.0).unwrap();
    let init = root.0.join("init.el");
    let changed = format!("{}/changed/", root.0.to_string_lossy());
    std::fs::write(
        &init,
        format!(
            ";;; -*- lexical-binding: t -*-
          (setq initial-frame-alist '((visibility . nil)) user-emacs-directory {changed:?})
          (setq command-line-args-left
                (append '(\"--eval\" \"(setq gui-init-consumed t)\") command-line-args-left))
          (add-hook 'window-setup-hook
                    (lambda () (set-frame-parameter nil 'name
                                  (concat user-emacs-directory
                                          (if gui-init-consumed \"ran\" \"bad\")))))\n"
        ),
    )
    .unwrap();
    for (quick, explicit_load, expected) in [
        (false, false, FrameVisibility::Hidden),
        (true, false, FrameVisibility::Visible),
        (true, true, FrameVisibility::Hidden),
    ] {
        let mut args = vec![
            "--init-directory".into(),
            root.0.to_string_lossy().into_owned(),
        ];
        if quick {
            args.push("-Q".into());
        }
        if explicit_load {
            args.extend(["--load".into(), init.to_string_lossy().into_owned()]);
        }
        let (events, _quit, requests, clipboard, _, logic) =
            start_logic_with_frames(Vec::new(), None, args).unwrap();
        // Redisplay can query the pasteboard before publishing its first
        // snapshot. Model an empty clipboard on the test's UI side.
        let pasteboard = std::thread::spawn(move || {
            while let Ok(request) = clipboard.recv_blocking() {
                match request {
                    ClipboardRequest::Ready(ready) => {
                        ready.store(true, std::sync::atomic::Ordering::Release);
                    }
                    ClipboardRequest::Read(_, reply) => {
                        let _ = reply.send(Ok(None));
                    }
                    ClipboardRequest::ReadInfo(reply) => {
                        let _ = reply.send(Ok(None));
                    }
                    ClipboardRequest::ReadChangeCount(reply) => {
                        let _ = reply.send(Ok(None));
                    }
                    _ => panic!("unexpected clipboard write during frame startup"),
                }
            }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let first: Vec<FrameSnapshot> = loop {
            match requests.try_recv() {
                Ok(GuiRequest::FrameSnapshots(mailbox)) => {
                    if let Some(snapshots) = mailbox.take_latest() {
                        break snapshots;
                    }
                }
                Ok(GuiRequest::OpenDisplay { reply }) => {
                    reply.send(()).unwrap();
                }
                #[cfg(target_os = "macos")]
                Ok(GuiRequest::DisplayMetrics { reply }) => {
                    reply.send(None).unwrap();
                }
                #[cfg(target_os = "macos")]
                Ok(GuiRequest::DefaultFixedPitchFont { reply }) => {
                    reply.send(None).unwrap();
                }
                Ok(GuiRequest::FrameVisibility { .. } | GuiRequest::FrameOrder { .. }) => {}
                Ok(other) => panic!(
                    "unexpected startup service: {:?}",
                    std::mem::discriminant(&other)
                ),
                Err(_) => {}
            }
            if requests.is_closed() {
                panic!("startup closed before a frame snapshot: {:?}", logic.join());
            }
            assert!(
                std::time::Instant::now() < deadline,
                "startup produced no snapshot"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let primary = first
            .iter()
            .find(|frame| Some(frame.frame_id) == frame.primary_frame_id)
            .expect("initial frame snapshot");
        assert_eq!(
            primary.visibility, expected,
            "quick={quick} explicit={explicit_load}"
        );
        if !quick || explicit_load {
            assert_eq!(primary.name, format!("{changed}ran"));
        }
        drop(events);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !requests.is_closed() {
            let _ = requests.try_recv();
            assert!(
                std::time::Instant::now() < deadline,
                "logic thread did not stop"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        logic.join().unwrap().unwrap();
        pasteboard.join().unwrap();
    }
}

#[test]
fn frame_display_selection_uses_requested_secondary_monitor() {
    let displays = [
        (1, monitor_bounds(0.0, 0.0, 1920.0, 1080.0)),
        (2, monitor_bounds(1920.0, 0.0, 1920.0, 1080.0)),
    ];
    // A base window on the primary display (or no base window yet) must not
    // override the monitor selected by the requested frame bounds.
    for fallback in [Some(1), None] {
        assert_eq!(
            super::display_for_frame_bounds(
                monitor_bounds(2020.0, 100.0, 640.0, 480.0),
                displays,
                fallback
            ),
            Some(2)
        );
    }
}

#[test]
fn frame_display_selection_matches_windows_center_validation() {
    let displays = [
        (1, monitor_bounds(0.0, 0.0, 1920.0, 1080.0)),
        (2, monitor_bounds(1920.0, 0.0, 1920.0, 1080.0)),
    ];
    // The origin is on the primary display, but the center is on the second.
    // Include a center exactly on the shared edge.
    for left in [1600.0, 1800.0] {
        assert_eq!(
            super::display_for_frame_bounds(
                monitor_bounds(left, 100.0, 640.0, 480.0),
                displays,
                Some(1)
            ),
            Some(2)
        );
    }
}

#[test]
fn frame_display_selection_handles_monitors_left_of_and_above_primary() {
    let displays = [
        (1, monitor_bounds(0.0, 0.0, 1920.0, 1080.0)),
        (2, monitor_bounds(-1280.0, 0.0, 1280.0, 1024.0)),
        (3, monitor_bounds(0.0, -1024.0, 1280.0, 1024.0)),
    ];
    for (left, top, expected) in [(-1100.0, 100.0, 2), (100.0, -900.0, 3)] {
        assert_eq!(
            super::display_for_frame_bounds(
                monitor_bounds(left, top, 640.0, 480.0),
                displays,
                Some(1)
            ),
            Some(expected)
        );
    }
}

#[test]
fn frame_display_selection_retains_fallback_outside_available_monitors() {
    let displays = [(1, monitor_bounds(0.0, 0.0, 1920.0, 1080.0))];
    let offscreen = monitor_bounds(5000.0, 5000.0, 640.0, 480.0);
    assert_eq!(
        super::display_for_frame_bounds(offscreen, displays, Some(1)),
        Some(1)
    );
    assert_eq!(
        super::display_for_frame_bounds(offscreen, displays, None),
        None
    );
    assert_eq!(
        super::display_for_frame_bounds(offscreen, [], Some(2)),
        Some(2)
    );
}

fn ks(
    key: &str,
    key_char: Option<&str>,
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
) -> Keystroke {
    Keystroke {
        modifiers: Modifiers {
            control,
            alt,
            shift,
            platform,
            function: false,
            hyper: false,
        },
        key: key.into(),
        key_char: key_char.map(|s| s.into()),
    }
}

#[test]
fn multichar_os_text_does_not_enter_the_command_key_path() {
    assert!(!command_keystroke(&ks(
        "日本語",
        Some("日本語"),
        false,
        false,
        false,
        false
    )));
    assert!(!command_keystroke(&ks(
        "",
        Some("A日B"),
        false,
        false,
        false,
        false
    )));
    assert!(command_keystroke(&ks(
        "return", None, false, false, false, false
    )));
    assert!(command_keystroke(&ks(
        "x",
        Some("x"),
        true,
        false,
        false,
        false
    )));
}

#[test]
fn non_ascii_key_text_has_a_fallback_when_the_input_client_is_skipped() {
    assert_eq!(
        unicode_key_text(&ks("日", Some("日"), false, false, false, false)),
        Some("日")
    );
    assert_eq!(
        unicode_key_text(&ks("😀", Some("😀"), false, false, false, false)),
        Some("😀")
    );
    assert_eq!(
        unicode_key_text(&ks("a", Some("a"), false, false, false, false)),
        None
    );
    assert_eq!(
        unicode_key_text(&ks("", Some("A日B"), false, false, false, false)),
        Some("A日B")
    );
}

#[test]
fn keystroke_plain_chars() {
    assert_eq!(
        keystroke_to_code(&ks("a", Some("a"), false, false, false, false)),
        Some(97)
    );
    assert_eq!(
        keystroke_to_code(&ks("z", None, false, false, false, false)),
        Some(122)
    );
    // Digits and punctuation pass through.
    assert_eq!(
        keystroke_to_code(&ks("5", Some("5"), false, false, false, false)),
        Some(53)
    );
}

#[test]
fn keystroke_shift_folds_into_char() {
    // S-a types "A": shift bit dropped, char is uppercase.
    let code = keystroke_to_code(&ks("a", Some("A"), false, false, true, false)).unwrap();
    assert_eq!(code, 65);
    assert_eq!(code & CHAR_SHIFT, 0);
    // A shifted symbol keeps its physical key as the event base (S-1).
    let code = keystroke_to_code(&ks("1", Some("!"), false, false, true, false)).unwrap();
    assert_eq!(code, '1' as i128 | CHAR_SHIFT);
}

#[test]
fn shift_only_symbol_keys_use_the_command_path() {
    let shifted_space = ks("space", Some(" "), false, false, true, false);
    assert!(command_keystroke(&shifted_space));
    assert_eq!(
        keystroke_to_code(&shifted_space),
        Some(' ' as i128 | CHAR_SHIFT)
    );

    let shifted_digit = ks("1", Some("!"), false, false, true, false);
    assert!(command_keystroke(&shifted_digit));
    assert_eq!(
        keystroke_to_code(&shifted_digit),
        Some('1' as i128 | CHAR_SHIFT)
    );

    // A shifted letter folds to its uppercase character and can stay on the
    // OS text-input path.
    let shifted_letter = ks("a", Some("A"), false, false, true, false);
    assert!(!command_keystroke(&shifted_letter));
    assert_eq!(keystroke_to_code(&shifted_letter), Some('A' as i128));
}

#[test]
fn keystroke_ctrl_folds_to_control_char() {
    // C-x → 24 like a tty.
    assert_eq!(
        keystroke_to_code(&ks("x", Some("x"), true, false, false, false)),
        Some(24)
    );
    // C-u → 21, C-g → 7.
    assert_eq!(
        keystroke_to_code(&ks("u", None, true, false, false, false)),
        Some(21)
    );
    assert_eq!(
        keystroke_to_code(&ks("g", None, true, false, false, false)),
        Some(7)
    );
    // C-? preserves the control modifier rather than folding to DEL.
    assert_eq!(
        keystroke_to_code(&ks("?", None, true, false, false, false)),
        Some(CHAR_CTL | '?' as i128)
    );
}

#[test]
fn keystroke_ctrl_space_folds_to_nul_like_terminal() {
    assert_eq!(
        keystroke_to_code(&ks("space", Some(" "), true, false, false, false)),
        Some(0)
    );
    assert_eq!(
        keystroke_to_code(&ks("space", Some(" "), true, true, false, false)),
        Some(CHAR_META)
    );
}

#[test]
fn keystroke_meta_and_super() {
    // M-f.
    let f = keystroke_to_code(&ks("f", None, false, true, false, false)).unwrap();
    assert_eq!(f, 'f' as i128 | CHAR_META);
    // Cmd-s on macOS → Super.
    let s = keystroke_to_code(&ks("s", None, false, false, false, true)).unwrap();
    assert_eq!(s, 's' as i128 | CHAR_SUPER);
    // C-M-x: ctrl folded, meta kept.
    let x = keystroke_to_code(&ks("x", None, true, true, false, false)).unwrap();
    assert_eq!(x, 24 | CHAR_META);
}

#[cfg(target_os = "macos")]
#[test]
fn command_w_is_left_for_native_window_close() {
    assert!(is_native_command_w(&ks(
        "w", None, false, false, false, true
    )));
    assert!(!is_native_command_w(&ks(
        "w", None, false, false, true, true
    )));
    assert!(!is_native_command_w(&ks(
        "w", None, false, false, false, false
    )));
}

#[test]
fn keystroke_named_keys() {
    use remacs_runtime::editor::event_code_for;
    assert_eq!(
        keystroke_to_code(&ks("return", None, false, false, false, false)),
        Some(event_code_for("return"))
    );
    assert_eq!(
        keystroke_to_code(&ks("tab", None, false, false, false, false)),
        Some(event_code_for("tab"))
    );
    assert_eq!(
        keystroke_to_code(&ks("backspace", None, false, false, false, false)),
        Some(127)
    );
    assert_eq!(
        keystroke_to_code(&ks("escape", None, false, false, false, false)),
        Some(event_code_for("escape"))
    );
    assert_eq!(
        keystroke_to_code(&ks("space", Some(" "), false, false, false, false)),
        Some(32)
    );
    assert_eq!(
        keystroke_to_code(&ks("up", None, false, false, false, false)),
        Some(event_code_for("up"))
    );
    assert_eq!(
        keystroke_to_code(&ks("pageup", None, false, false, false, false)),
        Some(event_code_for("prior"))
    );
    assert_eq!(
        keystroke_to_code(&ks("pagedown", None, false, false, false, false)),
        Some(event_code_for("next"))
    );
    assert_eq!(
        keystroke_to_code(&ks("f5", None, false, false, false, false)),
        Some(event_code_for("f5"))
    );
    assert_eq!(
        keystroke_to_code(&ks("delete", None, false, false, false, false)),
        Some(event_code_for("delete"))
    );
}

#[test]
fn keystroke_modified_named_and_unknown() {
    use remacs_runtime::editor::event_code_for;
    // C-<right> keeps the ctl bit on the symbol event.
    let c = keystroke_to_code(&ks("right", None, true, false, false, false)).unwrap();
    assert_eq!(c, event_code_for("right") | CHAR_CTL);
    // Unknown named keys produce no event.
    assert_eq!(
        keystroke_to_code(&ks("capslock", None, false, false, false, false)),
        None
    );
}

#[test]
fn help_keysym_reaches_the_named_help_binding() {
    let help = ks("help", None, false, false, false, false);
    assert!(command_keystroke(&help));
    assert_eq!(
        keystroke_to_code(&help),
        Some(remacs_runtime::editor::event_code_for("help"))
    );
}

#[test]
fn break_keysym_reaches_the_named_break_binding() {
    let key = ks("break", None, false, false, false, false);
    assert!(command_keystroke(&key));
    assert_eq!(
        keystroke_to_code(&key),
        Some(remacs_runtime::editor::event_code_for("break"))
    );
}

#[test]
fn reset_stop_and_sys_req_keysyms_remain_named_events() {
    use remacs_runtime::editor::event_code_for;
    for name in ["reset", "stop", "sys-req"] {
        let key = ks(name, None, false, false, false, false);
        assert!(command_keystroke(&key), "{name}");
        assert_eq!(
            keystroke_to_code(&key),
            Some(event_code_for(name)),
            "{name}"
        );
    }
}

#[test]
fn begin_keysym_reaches_the_named_begin_binding() {
    let key = ks("begin", None, false, false, false, false);
    assert!(command_keystroke(&key));
    assert_eq!(
        keystroke_to_code(&key),
        Some(remacs_runtime::editor::event_code_for("begin"))
    );
}

#[test]
fn modified_named_keys_follow_gui_command_bindings() {
    let mut i = Interp::new();
    i.eval_str("(progn (insert \"alpha\\nbeta\") (goto-char (point-max)))")
        .unwrap();
    let mut keys = Vec::new();
    let mut arg_mode = false;
    let home = keystroke_to_code(&ks("home", None, true, false, false, false)).unwrap();
    remacs_runtime::frontend::dispatch_key_core(&mut i, home, &mut keys, &mut arg_mode, None)
        .unwrap();
    let point = i.eval_str("(point)").unwrap();
    assert_eq!(i.prin1_to_string(&point), "1");
    i.eval_str("(progn (defun qa297-gui-command () (interactive) (insert \"GUI\")) (global-set-key [C-M-S-s-f5] (quote qa297-gui-command)))")
            .unwrap();
    let command = keystroke_to_code(&ks("f5", None, true, true, true, true)).unwrap();
    remacs_runtime::frontend::dispatch_key_core(&mut i, command, &mut keys, &mut arg_mode, None)
        .unwrap();
    let text = i.eval_str("(buffer-string)").unwrap();
    assert_eq!(i.princ_to_string(&text), "GUIalpha\nbeta");
    assert!(keys.is_empty());
}

#[test]
fn execute_keysym_reaches_the_named_execute_binding() {
    use remacs_runtime::editor::event_code_for;
    let key = ks("execute", None, false, false, false, false);
    assert!(command_keystroke(&key));
    assert_eq!(keystroke_to_code(&key), Some(event_code_for("execute")));
    let modified = ks("execute", None, true, true, true, false);
    assert_eq!(
        keystroke_to_code(&modified),
        Some(event_code_for("execute") | CHAR_CTL | CHAR_META | CHAR_SHIFT)
    );
}

#[test]
fn linefeed_keysym_matches_control_j() {
    for bits in 0..16 {
        let control = bits & 1 != 0;
        let meta = bits & 2 != 0;
        let shift = bits & 4 != 0;
        let super_key = bits & 8 != 0;
        let linefeed = ks("linefeed", None, control, meta, shift, super_key);
        assert!(command_keystroke(&linefeed));
        let expected = 10
            | if meta { CHAR_META } else { 0 }
            | if shift { CHAR_SHIFT } else { 0 }
            | if super_key { CHAR_SUPER } else { 0 };
        assert_eq!(keystroke_to_code(&linefeed), Some(expected));
        assert_eq!(
            keystroke_to_code(&linefeed),
            keystroke_to_code(&ks("j", None, true, meta, shift, super_key))
        );
    }
}

#[test]
fn find_keysym_reaches_the_named_find_binding() {
    use remacs_runtime::editor::event_code_for;
    let key = ks("find", None, false, false, false, false);
    assert!(command_keystroke(&key));
    assert_eq!(keystroke_to_code(&key), Some(event_code_for("find")));
    let modified = ks("find", None, true, true, false, false);
    assert_eq!(
        keystroke_to_code(&modified),
        Some(event_code_for("find") | CHAR_CTL | CHAR_META)
    );
}

#[test]
fn insert_delete_keysyms_reach_default_gui_bindings() {
    use remacs_runtime::editor::event_code_for;
    let cases = [
        ("insertline", "open-line", "\nalpha\nbeta\n"),
        ("deleteline", "kill-line", "\nbeta\n"),
        ("insertchar", "overwrite-mode", "alpha\nbeta\n"),
        ("deletechar", "delete-forward-char", "lpha\nbeta\n"),
    ];
    for (name, _, _) in cases {
        let key = ks(name, None, false, false, false, false);
        assert!(command_keystroke(&key), "{name} must use the command path");
        assert_eq!(keystroke_to_code(&key), Some(event_code_for(name)));
        let modified = ks(name, None, true, true, true, true);
        assert_eq!(
            keystroke_to_code(&modified),
            Some(event_code_for(name) | CHAR_CTL | CHAR_META | CHAR_SHIFT | CHAR_SUPER)
        );
    }

    let mut i = Interp::new();
    let mut keys = Vec::new();
    let mut arg_mode = false;
    for (name, command, expected) in cases {
        let binding = i
            .eval_str(&format!("(lookup-key global-map [{name}])"))
            .unwrap();
        assert_eq!(i.prin1_to_string(&binding), command);
        i.eval_str("(progn (erase-buffer) (insert \"alpha\\nbeta\\n\") (goto-char (point-min)) (setq overwrite-mode nil))").unwrap();
        let code = keystroke_to_code(&ks(name, None, false, false, false, false)).unwrap();
        remacs_runtime::frontend::dispatch_key_core(&mut i, code, &mut keys, &mut arg_mode, None)
            .unwrap();
        let text = i.eval_str("(buffer-string)").unwrap();
        assert_eq!(i.princ_to_string(&text), expected, "{name}");
        if name == "insertchar" {
            assert!(i.eval_str("overwrite-mode").unwrap().truthy());
        }
        assert!(keys.is_empty());
    }
}

#[test]
fn menu_keysym_reaches_the_named_menu_binding() {
    use remacs_runtime::editor::event_code_for;
    let key = ks("menu", None, false, false, false, false);
    assert!(command_keystroke(&key));
    assert_eq!(keystroke_to_code(&key), Some(event_code_for("menu")));
    let modified = ks("menu", None, false, true, true, false);
    assert_eq!(
        keystroke_to_code(&modified),
        Some(event_code_for("menu") | CHAR_META | CHAR_SHIFT)
    );
    let mut interp = Interp::new();
    let binding = interp.eval_str("(lookup-key global-map [menu])").unwrap();
    assert_eq!(interp.prin1_to_string(&binding), "execute-extended-command");
    interp
        .eval_str(
            r#"(progn
      (defun qa-menu-key-received () (interactive) (insert "menu"))
      (global-set-key [M-S-menu] (lambda () (interactive) (insert " modified"))))"#,
        )
        .unwrap();
    let answered = std::cell::Cell::new(false);
    interp.minibuf_reader = Some(std::rc::Rc::new(move |_, _, _| {
        if answered.replace(true) {
            Err(remacs_runtime::lisp::Flow::Quit)
        } else {
            Ok(remacs_runtime::lisp::MinibufInput::Text(
                "qa-menu-key-received".into(),
            ))
        }
    }));
    let mut keys = Vec::new();
    let mut argument = false;
    for event in [&key, &modified] {
        remacs_runtime::frontend::dispatch_key_core(
            &mut interp,
            keystroke_to_code(event).unwrap(),
            &mut keys,
            &mut argument,
            None,
        )
        .unwrap();
    }
    let text = interp.eval_str("(buffer-string)").unwrap();
    assert_eq!(interp.princ_to_string(&text), "menu modified");
    assert!(keys.is_empty());
}

#[test]
fn sun_again_keysym_uses_the_xkb_redo_binding() {
    let key = ks("redo", None, false, false, false, false);
    assert!(command_keystroke(&key));
    let code = keystroke_to_code(&key).unwrap();
    assert_eq!(code, remacs_runtime::editor::event_code_for("redo"));
    let mut i = Interp::new();
    let binding = i.eval_str("(lookup-key global-map [redo])").unwrap();
    assert_eq!(i.prin1_to_string(&binding), "repeat-complex-command");
    i.eval_str("(global-set-key [redo] (lambda () (interactive) (insert \"again received\")))")
        .unwrap();
    let mut keys = Vec::new();
    let mut arg_mode = false;
    remacs_runtime::frontend::dispatch_key_core(&mut i, code, &mut keys, &mut arg_mode, None)
        .unwrap();
    let text = i.eval_str("(buffer-string)").unwrap();
    assert_eq!(i.princ_to_string(&text), "again received");
    assert!(keys.is_empty());
}

#[test]
fn scroll_lock_keysym_toggles_the_default_mode_binding() {
    use remacs_runtime::editor::event_code_for;
    let windows_event = ks("scroll", None, false, false, false, false);
    assert!(command_keystroke(&windows_event));
    assert_eq!(
        keystroke_to_code(&windows_event),
        Some(event_code_for("scroll"))
    );
    for name in ["scroll_lock", "Scroll_Lock"] {
        let key = ks(name, None, false, false, false, false);
        assert!(command_keystroke(&key));
        assert_eq!(keystroke_to_code(&key), Some(event_code_for("Scroll_Lock")));
        let modified = ks(name, None, true, false, true, false);
        assert_eq!(
            keystroke_to_code(&modified),
            Some(event_code_for("Scroll_Lock") | CHAR_CTL | CHAR_SHIFT)
        );
    }
    let mut i = Interp::new();
    let windows = i.eval_str("(eq system-type 'windows-nt)").unwrap().truthy();
    assert_eq!(windows, cfg!(target_os = "windows"));
    let key_name = if windows { "scroll" } else { "Scroll_Lock" };
    let binding = i
        .eval_str(&format!("(lookup-key global-map [{key_name}])"))
        .unwrap();
    assert_eq!(i.prin1_to_string(&binding), "scroll-lock-mode");
    let code = keystroke_to_code(&ks(key_name, None, false, false, false, false)).unwrap();
    let mut keys = Vec::new();
    let mut arg_mode = false;
    for enabled in [true, false] {
        remacs_runtime::frontend::dispatch_key_core(&mut i, code, &mut keys, &mut arg_mode, None)
            .unwrap();
        assert_eq!(i.eval_str("scroll-lock-mode").unwrap().truthy(), enabled);
        assert!(keys.is_empty());
    }
}

#[test]
fn xf86_audio_keysyms_reach_canonical_gui_bindings() {
    use remacs_runtime::editor::event_code_for;
    for name in [
        "XF86AudioLowerVolume",
        "XF86AudioMute",
        "XF86AudioRaiseVolume",
        "XF86AudioPlay",
        "XF86AudioStop",
        "XF86AudioPrev",
        "XF86AudioNext",
        "XF86AudioRecord",
        "XF86AudioPause",
        "XF86AudioMedia",
        "XF86AudioRewind",
        "XF86AudioForward",
        "XF86AudioRepeat",
        "XF86AudioRandomPlay",
        "XF86AudioCycleTrack",
        "XF86AudioMicMute",
        "XF86AudioPreset",
        "XF86Audio",
        "XF86AudioDesc",
    ] {
        let key = ks(name, None, false, false, false, false);
        assert!(command_keystroke(&key), "{name}");
        assert_eq!(keystroke_to_code(&key), Some(event_code_for(name)));
        let modified = ks(name, None, true, true, false, true);
        assert_eq!(
            keystroke_to_code(&modified),
            Some(event_code_for(name) | CHAR_CTL | CHAR_META | CHAR_SUPER)
        );
    }
    let mut i = Interp::new();
    i.eval_str(
        "(global-set-key [XF86AudioPlay] (lambda () (interactive) (insert \"media received\")))",
    )
    .unwrap();
    let key = ks("XF86AudioPlay", None, false, false, false, false);
    let code = keystroke_to_code(&key).unwrap();
    let mut keys = Vec::new();
    let mut arg_mode = false;
    remacs_runtime::frontend::dispatch_key_core(&mut i, code, &mut keys, &mut arg_mode, None)
        .unwrap();
    let text = i.eval_str("(buffer-string)").unwrap();
    assert_eq!(i.princ_to_string(&text), "media received");
    assert!(keys.is_empty());
}

fn chan_pair() -> (ChanIo, Sender<GuiEvent>, smol::channel::Receiver<Grid>) {
    let (etx, erx) = mpsc::channel();
    let (gtx, grx) = smol::channel::bounded(1);
    (ChanIo::new_for_test(erx, gtx), etx, grx)
}

#[test]
fn chanio_key_events_and_unread() {
    let (mut io, tx, _grx) = chan_pair();
    tx.send(GuiEvent::Key(24)).unwrap();
    assert_eq!(io.poll_key(Duration::from_millis(10)).unwrap(), Some(24));
    // Timeout → None.
    assert_eq!(io.poll_key(Duration::from_millis(5)).unwrap(), None);
    // unread returns before queued events.
    tx.send(GuiEvent::Key(97)).unwrap();
    io.unread(7);
    assert_eq!(io.poll_key(Duration::from_millis(10)).unwrap(), Some(7));
    assert_eq!(io.poll_key(Duration::from_millis(10)).unwrap(), Some(97));
}

#[test]
fn chanio_fractional_scroll_remainders_reset_when_input_context_changes() {
    let (mut io, tx, _grx) = chan_pair();
    let position = |buffer_id, window_id| MousePosition {
        buffer_id,
        buffer_position: 0,
        utf16_offset: 0,
        x: 8,
        y: 8,
        row: 0,
        column: 1,
        window_id: Some(window_id),
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    let buffer_a = position(1, 11);
    let buffer_b = position(2, 22);
    let send_scroll = |position, modifiers, delta| {
        tx.send(GuiEvent::Scroll {
            delta,
            horizontal: false,
            pixel_delta: None,
            modifiers,
            position,
        })
        .unwrap();
    };

    send_scroll(buffer_a, 0, -0.6);
    assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
    send_scroll(buffer_b, 0, -0.6);
    assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
    send_scroll(buffer_b, CHAR_CTL, -0.6);
    assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
    send_scroll(buffer_b, CHAR_CTL, -0.6);
    assert!(matches!(
        io.poll_input(Duration::ZERO).unwrap(),
        Some(InputEvent::MouseWheel {
            direction: MouseWheelDirection::Up,
            modifiers: CHAR_CTL,
            position: MousePosition { buffer_id: 2, .. },
            line_count: Some(1),
            pixel_delta: None,
        })
    ));

    send_scroll(buffer_b, CHAR_CTL, 0.6);
    assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
    send_scroll(buffer_b, CHAR_CTL, 0.6);
    assert!(matches!(
        io.poll_input(Duration::ZERO).unwrap(),
        Some(InputEvent::MouseWheel {
            direction: MouseWheelDirection::Down,
            modifiers: CHAR_CTL,
            position: MousePosition { buffer_id: 2, .. },
            line_count: Some(1),
            pixel_delta: None,
        })
    ));
}

#[test]
fn chanio_forwards_pixel_only_wheel_events() {
    let (mut io, tx, _grx) = chan_pair();
    let position = MousePosition {
        buffer_id: 7,
        buffer_position: 0,
        utf16_offset: 0,
        x: 8,
        y: 8,
        row: 0,
        column: 1,
        window_id: Some(11),
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    tx.send(GuiEvent::Scroll {
        delta: -0.25,
        horizontal: false,
        pixel_delta: Some((0, 5)),
        modifiers: 0,
        position,
    })
    .unwrap();

    assert!(matches!(
        io.poll_input(Duration::ZERO).unwrap(),
        Some(InputEvent::MouseWheel {
            direction: MouseWheelDirection::Up,
            modifiers: 0,
            position: MousePosition { buffer_id: 7, .. },
            line_count: None,
            pixel_delta: Some((0, 5)),
        })
    ));
}

#[test]
fn chanio_resize_updates_size() {
    let (mut io, tx, _grx) = chan_pair();
    assert_eq!(io.size(), (80, 24));
    tx.send(GuiEvent::Resize(120, 40)).unwrap();
    assert_eq!(io.poll_key(Duration::from_millis(10)).unwrap(), None);
    assert_eq!(io.size(), (120, 40));
    // Clamped to the minimum.
    tx.send(GuiEvent::Resize(1, 1)).unwrap();
    assert_eq!(io.poll_key(Duration::from_millis(10)).unwrap(), None);
    assert_eq!(io.size(), (10, 3));
}

#[test]
fn chanio_disconnect_errors() {
    let (mut io, tx, _grx) = chan_pair();
    drop(tx);
    assert!(io.poll_key(Duration::from_millis(10)).is_err());
}

#[test]
fn chanio_mouse_click_keeps_down_position_and_modifiers() {
    let (mut io, tx, _grx) = chan_pair();
    let start = MousePosition {
        buffer_id: 7,
        buffer_position: 4,
        utf16_offset: 4,
        x: 31,
        y: 12,
        row: 0,
        column: 4,
        window_id: None,
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    let end = MousePosition {
        buffer_position: 9,
        utf16_offset: 9,
        x: 58,
        row: 0,
        column: 9,
        ..start
    };
    tx.send(GuiEvent::MouseDown {
        button: MouseButton::Left,
        click_count: 1,
        modifiers: CHAR_SHIFT,
        position: start,
    })
    .unwrap();
    assert!(matches!(
        io.poll_input(Duration::from_millis(10)).unwrap(),
        Some(InputEvent::MouseDown(MouseInput {
            dragged: false,
            button: MouseButton::Left,
            modifiers: CHAR_SHIFT,
            start: down,
            end: same,
            ..
        })) if down == start && same == start
    ));

    tx.send(GuiEvent::MouseUp {
        dragged: false,
        button: MouseButton::Left,
        click_count: 1,
        modifiers: 0,
        position: end,
    })
    .unwrap();
    assert!(matches!(
        io.poll_input(Duration::from_millis(10)).unwrap(),
        Some(InputEvent::Mouse(MouseInput {
            dragged: false,
            button: MouseButton::Left,
            modifiers,
            start: down,
            end: up,
            ..
        })) if modifiers == CHAR_SHIFT && down == start && up == end
    ));
}

#[test]
fn chanio_mouse_movement_keeps_shift_modifiers() {
    let (mut io, tx, _grx) = chan_pair();
    let position = MousePosition {
        buffer_id: 7,
        buffer_position: 4,
        utf16_offset: 4,
        x: 31,
        y: 12,
        row: 0,
        column: 4,
        window_id: None,
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    tx.send(GuiEvent::MouseMove {
        frame_id: None,
        text_window_id: Some(3),
        position: Some(position),
        absolute_position: None,
        modifiers: CHAR_SHIFT,
    })
    .unwrap();
    assert!(matches!(
        io.poll_input(Duration::from_millis(10)).unwrap(),
        Some(InputEvent::MouseMoved {
            position: Some(actual),
            modifiers: CHAR_SHIFT,
            ..
        }) if actual == position
    ));

    tx.send(GuiEvent::MouseDragMove {
        position: Some(position),
        modifiers: CHAR_SHIFT,
    })
    .unwrap();
    assert!(matches!(
        io.poll_input(Duration::from_millis(10)).unwrap(),
        Some(InputEvent::MouseMovement {
            position: Some(actual),
            modifiers: CHAR_SHIFT,
        }) if actual == position
    ));
}

#[test]
fn chanio_navigation_buttons_keep_down_data_on_release() {
    let (mut io, tx, _grids) = chan_pair();
    let start = MousePosition {
        buffer_id: 7,
        buffer_position: 4,
        utf16_offset: 4,
        x: 31,
        y: 12,
        row: 0,
        column: 4,
        window_id: Some(17),
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    let end = MousePosition {
        buffer_position: 9,
        utf16_offset: 9,
        x: 58,
        column: 9,
        ..start
    };
    for button in [MouseButton::Back, MouseButton::Forward] {
        tx.send(GuiEvent::MouseDown {
            button,
            click_count: 2,
            modifiers: CHAR_CTL | CHAR_SHIFT,
            position: start,
        })
        .unwrap();
        let Some(InputEvent::MouseDown(actual)) = io.poll_input(Duration::ZERO).unwrap() else {
            panic!("navigation down event");
        };
        assert_eq!(
            actual,
            MouseInput {
                dragged: false,
                button,
                click_count: 2,
                modifiers: CHAR_CTL | CHAR_SHIFT,
                start,
                end: start,
            }
        );
        tx.send(GuiEvent::MouseUp {
            dragged: false,
            button,
            click_count: 1,
            modifiers: 0,
            position: end,
        })
        .unwrap();
        let Some(InputEvent::Mouse(actual)) = io.poll_input(Duration::ZERO).unwrap() else {
            panic!("navigation release event");
        };
        assert_eq!(
            actual,
            MouseInput {
                dragged: false,
                button,
                click_count: 2,
                modifiers: CHAR_CTL | CHAR_SHIFT,
                start,
                end,
            }
        );
    }
}

#[test]
fn chanio_render_and_draw_echo() {
    let (mut io, _tx, grx) = chan_pair();
    let mut i = Interp::new();
    i.eval_str(r#"(insert "hello")"#).unwrap();
    io.render(&i).unwrap();
    let grid = grx.try_recv().unwrap();
    assert_eq!(grid.rows.len(), 24);
    assert!(grid.rows[0].starts_with("hello"));
    assert!(
        grid.mode_rows
            .iter()
            .any(|&r| grid.rows[r].contains("scratch"))
    );
    // draw_echo patches only the last row and moves the cursor.
    io.draw_echo("M-x find-").unwrap();
    let grid = grx.try_recv().unwrap();
    assert!(grid.rows.last().unwrap().starts_with("M-x find-"));
    assert_eq!(grid.cursor, Some((9, 23)));
    assert!(grid.rows[0].starts_with("hello"));
}

#[test]
fn chanio_draw_echo_uses_selected_frame_dimensions() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            let (mut io, _tx, grx) = chan_pair();
            let mut interp = Interp::new();
            interp
                .eval_str(
                    r#"(progn
                         (set-frame-parameter nil 'window-system 'ns)
                         (setq gui-echo-small-frame
                               (make-frame '((window-system . ns)
                                             (width . 30) (height . 12)
                                             (tool-bar-lines . 0) (tab-bar-lines . 0))))
                         (select-frame gui-echo-small-frame))"#,
                )
                .unwrap();
            io.render(&interp).unwrap();
            let _ = grx.try_recv();

            io.draw_echo_with_state(&interp, &"x".repeat(60)).unwrap();
            let grid = grx.try_recv().unwrap();
            assert_eq!(grid.rows.len(), 12);
            assert!(grid.rows.last().unwrap().chars().count() <= 30);
            assert_eq!(grid.cursor.map(|(_, row)| row), Some(11));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn chanio_send_grid_latest_wins_and_closed() {
    let (mut io, _tx, grx) = chan_pair();
    // Bounded(1) + force_send: newest displaces the queued frame.
    {
        let mut g = Grid::blank(0, 0);
        g.rows = vec!["old".into()];
        io.send_grid(g)
    }
    .unwrap();
    {
        let mut g = Grid::blank(0, 0);
        g.rows = vec!["new".into()];
        io.send_grid(g)
    }
    .unwrap();
    assert_eq!(grx.try_recv().unwrap().rows[0], "new");
    drop(grx);
    assert!(io.send_grid(Grid::blank(0, 0)).is_err());
}

#[test]
fn logic_thread_renders_and_quits() {
    let (tx, rx) = start_logic(Vec::new()).unwrap();
    // The loop paints a frame as soon as it starts.
    let grid = rx.recv_blocking().unwrap();
    assert_eq!(grid.rows.len(), 24);
    assert!(grid.rows.iter().any(|r| r.contains("scratch")));
    // C-x C-c → save-buffers-kill-emacs → loop exits, sender drops.
    tx.send(GuiEvent::Key(24)).unwrap();
    tx.send(GuiEvent::Key(3)).unwrap();
    for _ in 0..50 {
        if rx.recv_blocking().is_err() {
            return;
        }
    }
    panic!("logic thread did not exit after C-x C-c");
}

#[test]
fn logic_thread_applies_directory_options_before_visiting_files() {
    struct Owned(std::path::PathBuf);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let root = Owned(std::env::temp_dir().join(format!(
                    "remacs-gui-load-path-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                )));
    for (name, value) in [("A", "loaded-A"), ("B", "loaded-B")] {
        std::fs::create_dir_all(root.0.join(name)).unwrap();
        std::fs::write(
            root.0.join(name).join("qa229-gui.el"),
            format!("(defun qa229-gui-value () \"{value}\")\n(provide 'qa229-gui)\n"),
        )
        .unwrap();
    }
    let file = root.0.join("payload.txt");
    std::fs::write(&file, "GUI").unwrap();
    let file = file.to_string_lossy().into_owned();
    let (tx, rx) = super::start_logic_with_dump_for_test(
        vec![file.clone()],
        None,
        vec![
            "-directory".into(),
            root.0.join("A").to_string_lossy().into_owned(),
            format!("--directory={}", root.0.join("B").display()),
            file,
        ],
    )
    .unwrap();
    let wait_for = |text: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        loop {
            if let Ok(grid) = rx.try_recv() {
                if grid.rows.iter().any(|row| row.contains(text)) {
                    break;
                }
            }
            assert!(!rx.is_closed(), "logic thread closed before {text}");
            assert!(
                std::time::Instant::now() < deadline,
                "no GUI grid contained {text}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for("GUI");
    tx.send(GuiEvent::Key(':' as i128 | CHAR_META)).unwrap();
    for ch in "(progn (require 'qa229-gui) (insert (qa229-gui-value)) (set-buffer-modified-p nil))"
        .chars()
    {
        tx.send(GuiEvent::Key(ch as i128)).unwrap();
    }
    tx.send(GuiEvent::Key(13)).unwrap();
    wait_for("loaded-AGUI");
    tx.send(GuiEvent::Key(24)).unwrap();
    tx.send(GuiEvent::Key(3)).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !rx.is_closed() {
        assert!(
            std::time::Instant::now() < deadline,
            "GUI logic thread did not quit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn startup_actions_run_on_gui_logic_thread() {
    struct Owned(std::path::PathBuf);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let root = Owned(std::env::temp_dir().join(format!(
            "remacs-gui-startup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
    std::fs::create_dir(&root.0).unwrap();
    for kind in ["eval", "load", "funcall"] {
        let file = root.0.join(format!("{kind}.txt"));
        std::fs::write(&file, "").unwrap();
        let marker = format!("GUI-{kind}");
        let form = format!(
            "(progn (insert (if noninteractive \"BAD-BATCH\" \"{marker}\")) (set-buffer-modified-p nil))"
        );
        let mut arguments = vec![file.to_string_lossy().into_owned()];
        match kind {
            "eval" => arguments.extend(["--eval".into(), form]),
            "load" => {
                let script = root.0.join("startup.el");
                std::fs::write(
                    &script,
                    format!(";;; -*- lexical-binding: t; -*-\n{form}\n"),
                )
                .unwrap();
                arguments.extend(["-l".into(), script.to_string_lossy().into_owned()]);
            }
            _ => {
                let script = root.0.join("command.el");
                std::fs::write(
                    &script,
                    format!(
                        ";;; -*- lexical-binding: t; -*-\n(defun qa341-startup-command () {form})\n"
                    ),
                )
                .unwrap();
                arguments.extend([
                    "-l".into(),
                    script.to_string_lossy().into_owned(),
                    "-f".into(),
                    "qa341-startup-command".into(),
                ]);
            }
        }
        let (tx, rx) = super::start_logic_with_dump_for_test(Vec::new(), None, arguments).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            if let Ok(grid) = rx.try_recv() {
                if grid.rows.iter().any(|row| row.contains(&marker)) {
                    break;
                }
            }
            assert!(!rx.is_closed(), "GUI startup closed before {marker}");
            assert!(
                std::time::Instant::now() < deadline,
                "no first frame with {marker}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        tx.send(super::GuiEvent::Key(24)).unwrap();
        tx.send(super::GuiEvent::Key(3)).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !rx.is_closed() {
            assert!(
                std::time::Instant::now() < deadline,
                "GUI did not quit after {kind}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[test]
fn missing_dump_fails_before_ui_startup() {
    let path = std::env::temp_dir().join(format!(
        "remacs-missing-image-{}-{}.pdmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    assert!(
        super::start_logic_with_dump_for_test(
            Vec::new(),
            Some(path.to_string_lossy().into_owned()),
            Vec::new()
        )
        .is_err()
    );
}

/// A scripted editing session over `ChanIo` — same key codes as the
/// terminal pty test, covering `dispatch_key`, `isearch_loop` and
/// `minibuf_loop` for the channel IO flavor.
#[test]
fn logic_thread_drives_editing_session() {
    let (tx, rx) = start_logic(Vec::new()).unwrap();
    rx.recv_blocking().unwrap(); // initial frame
    let meta = CHAR_META;
    let keys: Vec<i128> = vec![
        'h' as i128,
        'i' as i128, // self-insert "hi"
        21,          // C-u
        '3' as i128,
        'z' as i128,        // C-u 3 z
        19,                 // C-s → isearch
        'i' as i128,        // search "i"
        127,                // DEL pops the search char
        6,                  // C-f inside isearch
        13,                 // RET exits isearch
        'x' as i128 | meta, // M-x → minibuffer
        'd' as i128,
        'e' as i128,
        's' as i128,
        'c' as i128,
        9,  // TAB completes
        13, // RET runs it
        7,  // C-g safety
        11, // C-k
        25, // C-y
        31, // C-_ undo
        24,
        3, // C-x C-c
    ];
    for k in keys {
        if tx.send(GuiEvent::Key(k)).is_err() {
            break;
        }
    }
    for _ in 0..400 {
        if rx.recv_blocking().is_err() {
            return;
        }
    }
    panic!("logic thread did not exit after scripted session");
}

#[test]
fn chanio_committed_text_preserves_unicode_and_unread_order() {
    let (mut io, tx, _grx) = chan_pair();
    tx.send(GuiEvent::Text("A日B😀e\u{301}".into())).unwrap();
    assert_eq!(io.poll_key(Duration::ZERO).unwrap(), Some('A' as i128));
    io.unread(7);
    assert_eq!(io.poll_key(Duration::ZERO).unwrap(), Some(7));
    for ch in "日B😀e\u{301}".chars() {
        assert_eq!(io.poll_key(Duration::ZERO).unwrap(), Some(ch as i128));
    }
    tx.send(GuiEvent::Text(String::new())).unwrap();
    assert_eq!(io.poll_key(Duration::ZERO).unwrap(), None);
}

#[test]
fn chanio_preserves_popup_choices_for_nested_input_and_pending_close() {
    let (mut io, tx, _rx) = chan_pair();
    tx.send(GuiEvent::PopupMenuSelection {
        menu_id: 41,
        index: Some(3),
    })
    .unwrap();
    assert!(matches!(
        io.poll_key_or_mouse(Duration::ZERO).unwrap(),
        Some(InputEvent::PopupMenuSelection {
            menu_id: 41,
            index: Some(3)
        })
    ));
    tx.send(GuiEvent::PopupMenuSelection {
        menu_id: 41,
        index: None,
    })
    .unwrap();
    assert!(matches!(
        io.poll_input(Duration::ZERO).unwrap(),
        Some(InputEvent::PopupMenuSelection {
            menu_id: 41,
            index: None
        })
    ));
    tx.send(GuiEvent::FrameDeleteRequest { frame_id: 7 })
        .unwrap();
    assert!(io.poll_key_or_mouse(Duration::ZERO).unwrap().is_none());
    assert!(io.popup_should_cancel());
    assert_eq!(io.take_frame_delete_request(), Some(7));
    assert!(!io.popup_should_cancel());
}

#[test]
fn registered_input_delivers_text_once_and_keeps_commands_separate() {
    let mut app = gpui::TestAppContext::single();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|window, cx| {
        let view = EditorView::new(tx, cx);
        view.focus.focus(window);
        view
    });
    app.simulate_input(handle.into(), "Aa! 日本語😀");
    let text: String = rx
        .try_iter()
        .filter_map(|event| match event {
            GuiEvent::MenuCommand(_)
            | GuiEvent::NativeMenuCommand(_)
            | GuiEvent::NativeToolBarCommand { .. }
            | GuiEvent::PopupMenuSelection { .. }
            | GuiEvent::PopupMenuScroll { .. }
            | GuiEvent::PopupMenuHover { .. }
            | GuiEvent::PopupMenuScrollAt { .. }
            | GuiEvent::OpenFiles(_)
            | GuiEvent::FrameOuterWindowId { .. }
            | GuiEvent::MouseMovePending(_)
            | GuiEvent::MouseMove { .. } => None,
            GuiEvent::ForFrame { .. } => None,
            GuiEvent::FrameVisibility { .. } => None,
            GuiEvent::FrameFocus { .. } | GuiEvent::FrameAppearance { .. } => None,
            GuiEvent::FrameFontMetrics { .. } => None,
            GuiEvent::SystemSleep { .. } | GuiEvent::Xwidget(_) => None,
            GuiEvent::ColorDrop { .. } => None,
            GuiEvent::MouseDragMove { .. } => None,
            #[cfg(target_os = "macos")]
            GuiEvent::NativeService { .. } => None,
            GuiEvent::FrameDeleteRequest { .. } | GuiEvent::PowerOff => None,
            GuiEvent::Text(text) => Some(text),
            GuiEvent::CommandArgs { .. } => None,
            GuiEvent::Drop { .. } => None,
            GuiEvent::Resize(..) => None,
            GuiEvent::Geometry(_) => None,
            GuiEvent::Scroll { .. } => None,
            GuiEvent::TouchEnd { .. } => None,
            GuiEvent::ScrollBar { .. } => None,
            GuiEvent::MouseDown { .. } | GuiEvent::MouseUp { .. } => None,
            GuiEvent::Key(code) => panic!("plain text also produced key {code}"),
            #[cfg(target_os = "macos")]
            GuiEvent::AttachedTerminalInput(_) => panic!("AppKit produced attached terminal input"),
            GuiEvent::ReplaceText { range, text } => {
                panic!("plain text also produced ranged replacement {range:?}: {text:?}")
            }
        })
        .collect();
    assert_eq!(text, "Aa! 日本語😀");
    app.simulate_keystrokes(handle.into(), "ctrl-x ctrl-s alt-f cmd-x return backspace");
    let codes: Vec<_> = rx
        .try_iter()
        .filter_map(|event| match event {
            GuiEvent::MenuCommand(_)
            | GuiEvent::NativeMenuCommand(_)
            | GuiEvent::NativeToolBarCommand { .. }
            | GuiEvent::PopupMenuSelection { .. }
            | GuiEvent::PopupMenuScroll { .. }
            | GuiEvent::PopupMenuHover { .. }
            | GuiEvent::PopupMenuScrollAt { .. }
            | GuiEvent::OpenFiles(_)
            | GuiEvent::FrameOuterWindowId { .. }
            | GuiEvent::MouseMovePending(_)
            | GuiEvent::MouseMove { .. } => None,
            GuiEvent::ForFrame { .. } => None,
            GuiEvent::FrameVisibility { .. } => None,
            GuiEvent::FrameFocus { .. } | GuiEvent::FrameAppearance { .. } => None,
            GuiEvent::FrameFontMetrics { .. } => None,
            GuiEvent::SystemSleep { .. } | GuiEvent::Xwidget(_) => None,
            GuiEvent::ColorDrop { .. } => None,
            GuiEvent::MouseDragMove { .. } => None,
            #[cfg(target_os = "macos")]
            GuiEvent::NativeService { .. } => None,
            GuiEvent::FrameDeleteRequest { .. } | GuiEvent::PowerOff => None,
            GuiEvent::Key(code) => Some(code),
            #[cfg(target_os = "macos")]
            GuiEvent::AttachedTerminalInput(_) => panic!("AppKit produced attached terminal input"),
            GuiEvent::CommandArgs { .. } => None,
            GuiEvent::Drop { .. } => None,
            GuiEvent::Resize(..) => None,
            GuiEvent::Geometry(_) => None,
            GuiEvent::Scroll { .. } => None,
            GuiEvent::TouchEnd { .. } => None,
            GuiEvent::ScrollBar { .. } => None,
            GuiEvent::MouseDown { .. } | GuiEvent::MouseUp { .. } => None,
            GuiEvent::Text(text) => panic!("command also inserted {text:?}"),
            GuiEvent::ReplaceText { range, text } => {
                panic!("command also replaced {range:?} with {text:?}")
            }
        })
        .collect();
    assert_eq!(
        codes,
        vec![
            24,
            19,
            'f' as i128 | CHAR_META,
            'x' as i128 | CHAR_SUPER,
            remacs_runtime::editor::event_code_for("return"),
            127
        ]
    );
}

#[cfg(target_os = "macos")]
#[test]
fn command_w_is_not_sent_to_remacs_keymaps() {
    let mut app = gpui::TestAppContext::single();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|window, cx| {
        let view = EditorView::new(tx, cx);
        view.focus.focus(window);
        view
    });
    app.simulate_keystrokes(handle.into(), "cmd-w");
    assert!(!rx.try_iter().any(|event| matches!(event, GuiEvent::Key(_))));
}

#[test]
fn input_character_index_maps_visible_text_and_rejects_outside_points() {
    let mut interp = Interp::new();
    interp
        .eval_str("(switch-to-buffer (get-buffer-create \"input-hit-test\")) (insert \"A日B\\n\")")
        .unwrap();
    let grid = render_grid_with_input_cached(&interp, 80, 24, None);
    assert!(grid.input.is_some());

    let mut app = gpui::TestAppContext::single();
    let (tx, _rx) = mpsc::channel();
    let handle = app.add_window(|_window, cx| {
        let mut view = EditorView::new(tx, cx);
        view.grid = grid;
        view
    });
    let (inside, following, outside) = handle
        .update(&mut app, |view, window, cx| {
            let inside = view.character_index_for_point(point(px(4.0), px(10.0)), window, cx);
            let following = view.character_index_for_point(point(px(26.0), px(10.0)), window, cx);
            let outside = view.character_index_for_point(point(px(200.0), px(10.0)), window, cx);
            (inside, following, outside)
        })
        .unwrap();
    assert_eq!(inside, Some(0));
    assert_eq!(following, Some(2));
    assert_eq!(outside, None);
}

#[test]
fn input_handler_commits_multichar_text_and_composition_only_once() {
    let mut app = gpui::TestAppContext::single();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|window, cx| {
        let mut view = EditorView::new(tx, cx);
        view.focus.focus(window);
        view.grid = Grid::blank(80, 24);
        view.grid.cursor = Some((2, 3));
        view
    });
    handle
        .update(&mut app, |view, window, cx| {
            view.replace_and_mark_text_in_range(None, "にほん", Some(3..3), window, cx);
            assert_eq!(view.marked_text_range(window, cx), Some(0..3));
            view.replace_and_mark_text_in_range(None, "日本", Some(2..2), window, cx);
        })
        .unwrap();
    app.run_until_parked();
    assert!(
        rx.try_iter()
            .all(|event| matches!(event, GuiEvent::Resize(..) | GuiEvent::Geometry(_)))
    );
    handle
        .update(&mut app, |view, window, cx| {
            view.replace_text_in_range(None, "日本語A日B😀e\u{301}", window, cx);
            view.unmark_text(window, cx);
            assert_eq!(view.marked_text_range(window, cx), None);
            assert_eq!(
                view.selected_text_range(false, window, cx).unwrap().range,
                0..0
            );
        })
        .unwrap();
    let text: Vec<_> = rx
        .try_iter()
        .filter_map(|event| match event {
            GuiEvent::Text(text) => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(text, vec!["日本語A日B😀e\u{301}"]);
}

#[test]
fn registered_text_input_reaches_logic_and_saved_utf8_file() {
    struct Owned(std::path::PathBuf);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let file = Owned(std::env::temp_dir().join(format!(
                "remacs-gui-unicode-{}-{}.txt",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )));
    std::fs::write(&file.0, "").unwrap();
    let (tx, grids) = start_logic(vec![file.0.to_string_lossy().into_owned()]).unwrap();
    let mut app = gpui::TestAppContext::single();
    let handle = app.add_window(|window, cx| build_editor_view(window, cx, tx, grids));
    // Exercise the registered input client, rather than calling the view's
    // handler directly. This is a headless GPUI test; native macOS IME
    // event delivery still needs a separate real-window check.
    app.simulate_input(handle.into(), "日本語A日B😀e\u{301}");
    app.simulate_keystrokes(handle.into(), "ctrl-x ctrl-s ctrl-x ctrl-c");
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        app.run_until_parked();
        let text = std::fs::read_to_string(&file.0).unwrap();
        if text.trim_end_matches('\n') == "日本語A日B😀e\u{301}" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "saved GUI text was {text:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn headless_view_renders_and_reports_size() {
    let mut app_cx = gpui::TestAppContext::single();
    let (tx, rx) = mpsc::channel::<GuiEvent>();
    let (view, cx) = app_cx.add_window_view(|_window, cx| {
        EditorView::new_for_frame(tx, Some(42), cx)
    });
    // The native launcher binds the frame before its first render.
    let reported = rx.try_iter().find_map(|event| match event {
        GuiEvent::ForFrame { frame_id: 42, event } => match *event {
            GuiEvent::Resize(cols, rows) => Some((cols, rows)),
            _ => None,
        },
        _ => None,
    });
    let (cols, rows) = reported.expect("initial resize report for frame 42");
    assert_eq!(cols, view.update(cx, |v, _| v.cols));
    assert!(cols >= 10 && rows >= 3);
    // Push a grid and repaint: exercises the canvas paint path.
    let mut grid = Grid::blank(10, 3);
    grid.rows = vec![
        "line one".to_string(),
        "line two".to_string(),
        "--mode".to_string(),
    ];
    grid.mode_rows = vec![2];
    grid.cursor = Some((3, 1));
    view.update(cx, |v, cx| {
        v.grid = grid;
        cx.notify();
    });
    cx.run_until_parked();
    let cols = view.update(cx, |v, _cx| v.cols);
    assert!(cols >= 10);
}

#[test]
fn build_editor_view_pumps_grids() {
    // Same construction path as run_gui's open_window closure.
    let mut app_cx = gpui::TestAppContext::single();
    let (tx, _rx) = mpsc::channel::<GuiEvent>();
    let (gtx, grx) = smol::channel::bounded::<Grid>(1);
    let handle = app_cx.add_window(|window, cx| build_editor_view(window, cx, tx, grx));
    // A grid pushed through the channel is applied by the pump.
    let mut g = Grid::blank(10, 1);
    g.rows = vec!["pumped".to_string()];
    g.cursor = Some((1, 0));
    gtx.force_send(g).unwrap();
    app_cx.run_until_parked();
    let text = handle
        .update(&mut app_cx, |v, _w, _cx| v.grid.rows[0].clone())
        .unwrap();
    assert_eq!(text, "pumped");
    // Closing the channel ends the pump (quits in production).
    drop(gtx);
    app_cx.run_until_parked();
}

#[test]
fn isearch_mouse_poll_keeps_clicks_and_defers_file_open() {
    let (mut io, tx, _grids) = chan_pair();
    let position = MousePosition {
        buffer_id: 7,
        buffer_position: 0,
        utf16_offset: 0,
        x: 40,
        y: 368,
        row: 23,
        column: 5,
        window_id: Some(8),
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    tx.send(GuiEvent::OpenFiles(vec![("later.txt".into(), Some(3))]))
        .unwrap();
    tx.send(GuiEvent::Key('a' as i128)).unwrap();
    tx.send(GuiEvent::MouseDown {
        button: MouseButton::Left,
        click_count: 1,
        modifiers: 0,
        position,
    })
    .unwrap();
    tx.send(GuiEvent::MouseUp {
        dragged: false,
        button: MouseButton::Left,
        click_count: 1,
        modifiers: 0,
        position,
    })
    .unwrap();
    assert!(io.poll_key_or_mouse(Duration::ZERO).unwrap().is_none());
    assert!(matches!(
        io.poll_key_or_mouse(Duration::ZERO).unwrap(),
        Some(InputEvent::Key(key)) if key == 'a' as i128
    ));
    assert!(matches!(
        io.poll_key_or_mouse(Duration::ZERO).unwrap(),
        Some(InputEvent::MouseDown(mouse)) if mouse.start == position
    ));
    assert!(matches!(
        io.poll_key_or_mouse(Duration::ZERO).unwrap(),
        Some(InputEvent::Mouse(mouse)) if mouse.start == position && mouse.end == position
    ));
    let Some(InputEvent::OpenFiles(files)) = io.poll_input(Duration::ZERO).unwrap() else {
        panic!("file-open request must remain available to the outer loop");
    };
    assert_eq!(files, vec![("later.txt".to_owned(), Some(3))]);
}

#[test]
fn isearch_mouse_echo_area_click_edits_query_and_swallows_release() {
    let mut interp = Interp::new();
    interp
        .eval_str(
            r#"(progn
          (erase-buffer) (insert "foo bar baz") (goto-char 1)
          (setq search-ring nil qa-isearch-edits 0 qa-isearch-releases 0
                qa-isearch-trace nil)
          (add-hook 'post-command-hook
                    (lambda ()
                      (when (minibufferp)
                        (push (list this-command (point) (buffer-string) isearch-mode)
                              qa-isearch-trace))))
          (add-hook 'minibuffer-setup-hook
                    (lambda ()
                      (when (string-prefix-p "I-search edit: " (minibuffer-prompt))
                        (setq qa-isearch-edits (1+ qa-isearch-edits)))))
          (define-key minibuffer-local-map [mouse-1]
                      (lambda () (interactive)
                        (setq qa-isearch-releases (1+ qa-isearch-releases))))
          (global-set-key [f12]
                          (lambda () (interactive)
                            (setq qa-isearch-result
                                  (list (buffer-string) (point) search-ring
                                        isearch-mode qa-isearch-edits qa-isearch-releases))
                            (kill-emacs)))
          (message "I-search: foo"))"#,
        )
        .unwrap();
    let (tx, events) = mpsc::channel();
    let (grids, received_grids) = smol::channel::bounded(64);
    let mut io = ChanIo::new_for_test(events, grids);
    io.render(&interp).unwrap();
    let grid = received_grids.try_recv().unwrap();
    assert!(grid.rows[23].contains("I-search: foo"));
    let mapped = grid
        .input
        .as_ref()
        .unwrap()
        .hit_test_position(23, 10, 10)
        .expect("message text must map to the minibuffer window even with an empty buffer");
    let frame = interp.selected_frame.as_ref().unwrap().borrow();
    let minibuffer = frame.minibuffer.as_ref().unwrap().borrow();
    assert_eq!(mapped.buffer_id, minibuffer.buffer);
    assert_eq!(mapped.window_id, Some(minibuffer.id));
    assert_eq!(mapped.buffer_position, 0);
    let echo_position = MousePosition {
        buffer_id: mapped.buffer_id,
        buffer_position: mapped.buffer_position,
        utf16_offset: mapped.utf16_offset,
        x: 80,
        y: 368,
        row: 23,
        column: mapped.column,
        window_id: mapped.window_id,
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    let body_position = MousePosition {
        buffer_id: frame.selected.borrow().buffer,
        window_id: Some(frame.selected.borrow().id),
        x: 0,
        y: 0,
        row: 0,
        column: 0,
        ..echo_position
    };
    drop(minibuffer);
    drop(frame);

    tx.send(GuiEvent::Key(19)).unwrap();
    tx.send(GuiEvent::Text("foo".into())).unwrap();
    // Only a plain single left click in the echo area starts editing.
    for (button, modifiers, click_count, position) in [
        (MouseButton::Right, 0, 1, echo_position),
        (MouseButton::Left, CHAR_CTL, 1, echo_position),
        (MouseButton::Left, 0, 2, echo_position),
        (MouseButton::Left, 0, 1, body_position),
    ] {
        tx.send(GuiEvent::MouseDown {
            button,
            click_count,
            modifiers,
            position,
        })
        .unwrap();
        tx.send(GuiEvent::MouseUp {
            dragged: false,
            button,
            click_count,
            modifiers,
            position,
        })
        .unwrap();
    }
    tx.send(GuiEvent::MouseDown {
        button: MouseButton::Left,
        click_count: 1,
        modifiers: 0,
        position: echo_position,
    })
    .unwrap();
    // A release outside the echo area is still swallowed before editing.
    tx.send(GuiEvent::MouseUp {
        dragged: false,
        button: MouseButton::Left,
        click_count: 1,
        modifiers: 0,
        position: body_position,
    })
    .unwrap();
    for event in [
        GuiEvent::Key(127), // delete the original three-character query
        GuiEvent::Key(127),
        GuiEvent::Key(127),
        GuiEvent::Text("bar".into()),
        GuiEvent::Key(13), // finish editing
        GuiEvent::Key(13), // accept the resumed search
        GuiEvent::Key(remacs_runtime::editor::event_code_for("f12")),
    ] {
        tx.send(event).unwrap();
    }
    drop(tx);
    remacs_runtime::frontend::run_editor_with(io, &mut interp).unwrap();
    let result_symbol = interp.intern("qa-isearch-result");
    let result = interp.symbol_value(result_symbol);
    let trace_symbol = interp.intern("qa-isearch-trace");
    let trace = interp.symbol_value(trace_symbol);
    assert_eq!(
        interp.prin1_to_string(&result).to_unicode_lossy(),
        "(\"foo bar baz\" 8 (#(\"bar\" 0 3 (isearch-case-fold-search t isearch-regexp-function nil))) nil 1 0)",
        "minibuffer commands: {}",
        interp.prin1_to_string(&trace)
    );
    let mut edit_prompt_seen = false;
    while let Ok(grid) = received_grids.try_recv() {
        edit_prompt_seen |= grid.rows.iter().any(|row| row.contains("I-search edit: "));
    }
    assert!(edit_prompt_seen, "the actual edit prompt must be rendered");
}

#[cfg(target_os = "macos")]
#[test]
fn launch_document_deduplication_preserves_explicit_line_requests() {
    let path = std::path::PathBuf::from("qa-launch-document.txt");
    let arguments = std::collections::HashSet::from([super::launch_document_path(&path)]);
    let plain = gpui::OpenFileRequest { path: path.clone(), line: None };
    let with_line = gpui::OpenFileRequest { path, line: Some(3) };
    assert!(super::is_duplicate_launch_document(&arguments, &plain));
    assert!(!super::is_duplicate_launch_document(&arguments, &with_line));
    assert!(!super::is_duplicate_launch_document(&Default::default(), &plain));
}
