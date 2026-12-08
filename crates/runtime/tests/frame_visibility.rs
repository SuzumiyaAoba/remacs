use remacs_runtime::{
    frontend::{FrameVisibility, FrameWindowBackend},
    lisp::{Interp, Value},
};
use std::{cell::RefCell, rc::Rc};

#[derive(Default)]
struct WindowRecorder(RefCell<Vec<(usize, FrameVisibility)>>);

impl FrameWindowBackend for WindowRecorder {
    fn set_visible(&self, frame: usize, visible: bool) -> Result<(), String> {
        self.set_visibility(
            frame,
            if visible {
                FrameVisibility::Visible
            } else {
                FrameVisibility::Iconified
            },
        )
    }

    fn set_visibility(&self, frame: usize, visibility: FrameVisibility) -> Result<(), String> {
        self.0.borrow_mut().push((frame, visibility));
        Ok(())
    }

    fn raise(&self, _: usize) -> Result<(), String> {
        Ok(())
    }
    fn lower(&self, _: usize) -> Result<(), String> {
        Ok(())
    }
    fn warp_pointer_in_frame(
        &self,
        _: usize,
        _: i128,
        _: i128,
    ) -> Result<Option<(i128, i128)>, String> {
        Ok(None)
    }
    fn warp_pointer_absolute(
        &self,
        _: usize,
        _: i128,
        _: i128,
    ) -> Result<Option<(i128, i128)>, String> {
        Ok(None)
    }
}

#[test]
fn parameter_setters_send_distinct_native_visibility_requests() {
    let mut interp = Interp::new();
    let backend = Rc::new(WindowRecorder::default());
    interp.set_frame_window_backend(Some(backend.clone()));
    let tty = interp
        .eval_str(
            "(progn (set-frame-parameter nil 'visibility nil) (frame-visible-p (selected-frame)))",
        )
        .unwrap();
    assert_eq!(interp.prin1_to_string(&tty), "t");
    assert!(backend.0.borrow().is_empty());

    interp
        .eval_str("(set-frame-parameter nil 'window-system 'ns)")
        .unwrap();
    let values = interp
        .eval_str(
            "(let ((frame (selected-frame)))
           (list
            (progn (set-frame-parameter frame 'visibility nil) (frame-visible-p frame))
            (progn (modify-frame-parameters frame '((visibility . icon))) (frame-visible-p frame))
            (progn (set-frame-parameter frame 'visibility t) (frame-visible-p frame))
            (progn (set-frame-parameter frame 'visibility 'other) (frame-visible-p frame))
            (progn (set-frame-parameter frame 'visibility (make-symbol \"icon\")) (frame-visible-p frame))
            (progn (modify-frame-parameters frame '((visibility) (visibility . icon)))
                   (frame-visible-p frame))))",
        )
        .unwrap();
    assert_eq!(interp.prin1_to_string(&values), "(nil icon t t t nil)");
    let states: Vec<_> = backend.0.borrow().iter().map(|(_, state)| *state).collect();
    assert_eq!(
        states,
        vec![
            FrameVisibility::Hidden,
            FrameVisibility::Iconified,
            FrameVisibility::Visible,
            FrameVisibility::Visible,
            FrameVisibility::Visible,
            FrameVisibility::Iconified,
            FrameVisibility::Hidden,
        ]
    );

    // An invalid alist must be rejected before issuing any native request.
    assert!(
        interp
            .eval_str("(modify-frame-parameters nil '((visibility . t) invalid-element))",)
            .is_err()
    );
    assert_eq!(backend.0.borrow().len(), states.len());
    let visible = interp
        .eval_str("(frame-visible-p (selected-frame))")
        .unwrap();
    assert!(visible.is_nil());
    let parameter = interp
        .eval_str("(frame-parameter nil 'visibility)")
        .unwrap();
    assert!(parameter.is_nil());

    backend.0.borrow_mut().clear();
    interp
        .eval_str(
            "(let ((frame (selected-frame)))
               (iconify-frame frame)
               (make-frame-visible frame)
               (make-frame-invisible frame t))",
        )
        .unwrap();
    assert_eq!(
        backend
            .0
            .borrow()
            .iter()
            .map(|(_, state)| *state)
            .collect::<Vec<_>>(),
        vec![
            FrameVisibility::Iconified,
            FrameVisibility::Visible,
            FrameVisibility::Hidden
        ],
    );

    let frame = interp.selected_frame.clone().unwrap();
    for (setting, expected) in [
        ("nil", FrameVisibility::Hidden),
        ("'icon", FrameVisibility::Iconified),
        ("t", FrameVisibility::Visible),
        ("(make-symbol \"icon\")", FrameVisibility::Visible),
    ] {
        interp
            .eval_str(&format!("(set-frame-parameter nil 'visibility {setting})"))
            .unwrap();
        assert_eq!(
            remacs_runtime::editor::frame_visibility(&interp, &frame),
            expected
        );
    }
}

#[test]
fn make_frame_initial_visibility_parameters_reach_the_native_frontend() {
    let mut interp = Interp::new_with_noninteractive(false);
    let backend = Rc::new(WindowRecorder::default());
    interp.set_frame_window_backend(Some(backend.clone()));
    interp
        .eval_str("(set-frame-parameter nil 'window-system 'ns)")
        .unwrap();

    let Value::Frame(hidden) = interp
        .eval_str("(make-frame '((visibility . nil)))")
        .unwrap()
    else {
        panic!("make-frame did not return a frame");
    };
    assert_eq!(
        remacs_runtime::editor::frame_visibility(&interp, &hidden),
        FrameVisibility::Hidden
    );
    assert_eq!(
        backend.0.borrow().last().map(|(_, visibility)| *visibility),
        Some(FrameVisibility::Hidden)
    );

    backend.0.borrow_mut().clear();
    let Value::Frame(iconified) = interp
        .eval_str("(make-frame '((visibility . icon)))")
        .unwrap()
    else {
        panic!("make-frame did not return a frame");
    };
    assert_eq!(
        remacs_runtime::editor::frame_visibility(&interp, &iconified),
        FrameVisibility::Iconified
    );
    assert_eq!(
        backend.0.borrow().last().map(|(_, visibility)| *visibility),
        Some(FrameVisibility::Iconified)
    );
}

#[test]
fn make_frame_invisible_allows_hiding_one_of_multiple_visible_frames() {
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(|| {
            let mut interp = Interp::new();
            interp.set_frame_window_backend(Some(Rc::new(WindowRecorder::default())));
            interp
                .eval_str(
                    "(set-frame-parameter nil 'window-system 'ns) (setq qa-first-frame (selected-frame))",
                )
                .unwrap();
            interp
                .eval_str("(setq qa-other-frame (make-frame '((window-system . ns))))")
                .unwrap();

            interp
                .eval_str("(make-frame-invisible qa-first-frame)")
                .unwrap();
            let first_visibility = interp.eval_str("(frame-visible-p qa-first-frame)").unwrap();
            assert_eq!(interp.prin1_to_string(&first_visibility), "nil");
            let other_visibility = interp.eval_str("(frame-visible-p qa-other-frame)").unwrap();
            assert_eq!(interp.prin1_to_string(&other_visibility), "t");

            assert!(
                interp
                    .eval_str("(make-frame-invisible qa-other-frame)")
                    .is_err()
            );
            let other_visibility = interp.eval_str("(frame-visible-p qa-other-frame)").unwrap();
            assert_eq!(interp.prin1_to_string(&other_visibility), "t");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn make_frame_visible_does_not_request_visibility_for_an_already_visible_frame() {
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(|| {
            let mut interp = Interp::new();
            let backend = Rc::new(WindowRecorder::default());
            interp.set_frame_window_backend(Some(backend.clone()));
            interp
                .eval_str("(set-frame-parameter nil 'window-system 'ns)")
                .unwrap();
            let frame_id = interp.selected_frame.as_ref().unwrap().borrow().id;

            interp.eval_str("(make-frame-visible (selected-frame))").unwrap();
            assert!(backend.0.borrow().is_empty());

            interp
                .eval_str("(set-frame-parameter nil 'visibility nil)")
                .unwrap();
            backend.0.borrow_mut().clear();
            interp.eval_str("(make-frame-visible (selected-frame))").unwrap();
            assert_eq!(
                backend.0.borrow().as_slice(),
                &[(frame_id, FrameVisibility::Visible)]
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
