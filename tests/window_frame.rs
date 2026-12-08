//! Tests for window/frame primitives (crates/runtime/src/editor/{mod,winxtra}.rs).

mod common;
use common::{ev, ev_err};

#[test]
fn window_basics() {
    assert_eq!(ev("(windowp (selected-window))"), "t");
    assert_eq!(ev("(windowp nil)"), "nil");
    assert_eq!(ev("(window-live-p (selected-window))"), "t");
    assert_eq!(ev("(window-valid-p (selected-window))"), "t");
    assert_eq!(ev("(window-valid-p 5)"), "nil");
    assert_eq!(
        ev("(buffer-name (window-buffer (selected-window)))"),
        "\"*scratch*\""
    );
}

#[test]
fn frame_basics() {
    assert_eq!(ev("(framep (selected-frame))"), "t");
    assert_eq!(ev("(frame-live-p (selected-frame))"), "t");
    assert_eq!(ev("(frame-width)"), "80");
    // Emacs -Q batch frame: 25 rows (24 window + echo area).
    assert_eq!(ev("(frame-height)"), "25");
    assert_eq!(ev("(length (frame-list))"), "1");
    assert_eq!(ev("(frame-char-width)"), "1");
    assert_eq!(ev("(frame-char-height)"), "1");
}

#[test]
fn window_edges() {
    assert_eq!(ev("(window-edges)"), "(0 0 80 24)");
    assert_eq!(ev("(window-pixel-edges)"), "(0 0 80 24)");
    // GNU -Q batch tty: inside edges exclude the mode line.
    assert_eq!(ev("(window-inside-pixel-edges)"), "(0 0 80 23)");
    assert_eq!(ev("(window-body-pixel-edges)"), "(0 0 80 23)");
}

#[test]
fn window_sizes() {
    assert_eq!(ev("(window-height)"), "24");
    assert_eq!(ev("(window-width)"), "80");
    assert_eq!(ev("(window-total-height)"), "24");
    // GNU -Q batch tty: the text area excludes the mode line.
    assert_eq!(ev("(window-text-height)"), "23");
    assert_eq!(ev("(window-pixel-width)"), "80");
    assert_eq!(ev("(window-pixel-height)"), "24");
}

#[test]
fn split_and_delete() {
    // GNU -Q --batch (tty frame): `split-window-internal' requires a
    // fixnum SIZE and then fails on every explicit value — positive in
    // `wset_new_size' ("Resizing old window failed"), non-positive in
    // the minimum-size check ("Size of new window too small (after
    // split)").  Only `split-window' (which normalizes size first)
    // succeeds interactively.
    assert_eq!(
        ev_err("(split-window-internal (selected-window) 10 'right nil)"),
        "error"
    );
    assert_eq!(
        ev_err("(split-window-internal (selected-window) 8 'below nil)"),
        "error"
    );
    // A usable split goes through `split-window'.  GNU -Q tty: a
    // 'right split is unshifted — the menu-bar line only materializes
    // on a *vertical* split.
    assert_eq!(
        ev("(let ((w2 (split-window nil nil 'right)))
              (list (length (window-list-1))
                    (window-edges (selected-window))
                    (window-edges w2)))"),
        "(2 (0 0 40 24) (40 0 80 24))"
    );
    // Deleting the new window leaves the original.
    assert_eq!(
        ev("(let ((w2 (split-window nil nil 'right)))
              (delete-window-internal w2)
              (list (length (window-list-1))
                    (window-live-p w2)))"),
        "(1 nil)"
    );
}

#[test]
fn window_resize() {
    // GNU: the root window of a frame cannot be resized.
    assert_eq!(
        ev("(condition-case e (window-resize (selected-window) -4 nil)
             (error (cadr e)))"),
        "\"Cannot resize the root window of a frame\""
    );
    // GNU -Q --batch: split halves 24→12, resize -4 → window-height 8.
    assert_eq!(
        ev("(progn (split-window)
                  (window-resize (selected-window) -4 nil)
                  (window-height))"),
        "8"
    );
    // GNU -Q --batch: hsplit 80→40, resize -10 horizontal → width 29.
    assert_eq!(
        ev("(progn (split-window (selected-window) nil t)
                  (window-resize (selected-window) -10 t)
                  (window-width))"),
        "29"
    );
}

#[test]
fn window_navigation() {
    // GNU -Q tty: `split-window-internal' rejects an explicit fixnum
    // SIZE; the sibling-navigation check goes through `split-window'.
    assert_eq!(
        ev("(let ((w (selected-window))
                (w2 (split-window nil nil 'right)))
              (list (eq (window-next-sibling w) w2)
                    (eq (window-prev-sibling w2) w)))"),
        "(t t)"
    );
    assert_eq!(ev("(eq (frame-root-window) (car (window-list-1)))"), "t");
    assert_eq!(ev("(eq (frame-selected-window) (selected-window))"), "t");
}

#[test]
fn minibuffer_window() {
    assert_eq!(ev("(windowp (minibuffer-window))"), "t");
    assert_eq!(
        ev("(buffer-name (window-buffer (minibuffer-window)))"),
        "\" *Minibuf-0*\""
    );
}

#[test]
fn get_buffer_window_list() {
    // GNU 31.1 batch results: minibuffer window only counted when
    // MINIBUF is t (or nil while the minibuffer is active); 'nomini
    // never counts it.  Selected window comes first.
    assert_eq!(
        ev("(list (length (get-buffer-window-list (current-buffer)))
                 (length (get-buffer-window-list (current-buffer) 'nomini t t))
                 (length (get-buffer-window-list \" *Minibuf-0*\"))
                 (length (get-buffer-window-list \" *Minibuf-0*\" t))
                 (length (get-buffer-window-list \" *Minibuf-0*\" 'nomini))
                 (length (get-buffer-window-list nil 'nomini (selected-frame)))
                 (eq (car (get-buffer-window-list nil nil nil t))
                     (selected-window)))"),
        "(1 1 0 1 0 1 t)"
    );
    // `window-normalize-buffer' errors on dead/missing buffers.
    assert_eq!(
        ev(
            "(condition-case e (progn (get-buffer-window-list \"no-such-xyz\")
                                    :noerr)
               (error (car e)))"
        ),
        "error"
    );
    assert_eq!(
        ev("(let ((b (get-buffer-create \"gbwl-dead\")) v)
              (setq v b) (kill-buffer b)
              (condition-case e (progn (get-buffer-window-list v) :noerr)
                  (error (car e))))"),
        "error"
    );
    // INDIRECT: a window showing an indirect buffer counts for its
    // base buffer's window list (and vice versa).
    assert_eq!(
        ev("(let ((base (current-buffer))
                 (ind (make-indirect-buffer (current-buffer) \"gbwl-ind\")))
              (set-window-buffer (selected-window) ind)
              (prog1
                  (list (eq (car (get-buffer-window-list
                                    base 'nomini t t))
                            (selected-window))
                        (eq (car (get-buffer-window-list
                                    ind 'nomini t t))
                            (selected-window)))
                (set-window-buffer (selected-window) base)))"),
        "(t t)"
    );
}

#[test]
fn frame_params() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        for (form, expected) in [
            (
                "(progn (set-frame-height nil 41)
                         (list (frame-height) (frame-text-lines) (window-total-height)))",
                "(25 41 40)",
            ),
            (
                "(progn (set-frame-width nil 100)
                         (list (frame-width) (frame-text-cols) (window-total-width)))",
                "(80 100 100)",
            ),
            (
                "(progn (split-window-below)
                         (set-frame-size nil 60 23)
                         (list (frame-width) (frame-height)
                               (mapcar #'window-edges (window-list))
                               (window-edges (minibuffer-window))))",
                "(80 25 ((0 1 60 12) (0 12 60 23)) (0 23 60 24))",
            ),
            (
                "(progn (tab-bar-mode 1)
                         (set-frame-height nil 22)
                         (list (frame-width) (frame-height) (frame-text-lines)
                               (window-edges (frame-root-window))
                               (window-edges (minibuffer-window))))",
                "(60 24 22 (0 2 60 23) (0 23 60 24))",
            ),
            (
                "(let ((geometry (lambda () (mapcar #'window-edges (window-list nil t))))
                       (fail-vertical
                        (lambda (original window delta horizontal &rest args)
                          (if horizontal
                              (apply original window delta horizontal args)
                            (error \"Resize interrupted\")))))
                   (let ((before (funcall geometry)))
                     (advice-add 'window--resize-root-window :around fail-vertical)
                     (unwind-protect
                         (list (condition-case err (set-frame-size nil 65 24)
                                 (error (error-message-string err)))
                               (equal (mapcar (lambda (edges)
                                                (list (nth 0 edges) (nth 1 edges)
                                                      65 (nth 3 edges)))
                                              before)
                                      (funcall geometry))
                               (frame-text-cols))
                       (advice-remove 'window--resize-root-window fail-vertical))))",
                "(\"Resize interrupted\" t 65)",
            ),
            (
                "(let ((saved (current-window-configuration)))
                   (set-frame-size nil 70 30)
                   (set-window-configuration saved)
                   (list (window-edges (frame-root-window))
                         (window-edges (minibuffer-window))))",
                "((0 2 70 31) (0 31 70 32))",
            ),
        ] {
            let value = interp.eval_str(form).expect(form);
            assert_eq!(interp.prin1_to_string(&value), expected);
        }
    });
}

#[test]
fn batch_mode_line_keeps_initial_display_selection() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(let ((initial (selected-window))
                   (other (split-window-below)))
               (select-window other)
               (redisplay t)
               (let ((old (eq initial (old-selected-window)))
                     (active (mode-line-window-selected-p)))
                 (delete-window initial)
                 (list old active
                       (eq initial (old-selected-window))
                       (window-live-p (old-selected-window))
                       (mode-line-window-selected-p))))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result), "(t nil t nil nil)");
    });
}

#[test]
fn safe_window_shrinking_checks_neighbor_edges() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(let* ((single (window-safely-shrinkable-p))
                    (right (split-window-right))
                    (horizontal (list (window-safely-shrinkable-p)
                                      (window-safely-shrinkable-p right))))
               (delete-window right)
               (let ((below (split-window-below)))
                 (list single horizontal (window-safely-shrinkable-p below)
                       (condition-case error (window-safely-shrinkable-p right)
                         (wrong-type-argument (cadr error)))
                       (condition-case error (window-safely-shrinkable-p (frame-root-window))
                         (wrong-type-argument (cadr error))))))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result), "(t (nil nil) t window-valid-p window-live-p)");
    });
}

#[test]
fn shrink_window_fits_visible_short_buffer() {
    assert_eq!(
        ev("(progn
               (erase-buffer)
               (insert \"short\\n\")
               (goto-char (point-min))
               (split-window-below)
               (let ((before (window-total-height)))
                 (shrink-window-if-larger-than-buffer)
                 (list before (window-total-height)
                       (window-total-height (next-window)))))"),
        "(12 4 20)"
    );
}

#[test]
fn batch_line_capacity_excludes_margins_separator_and_numbers() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(let* ((left (selected-window))
                    (right (split-window-right))
                    (plain (list (window-max-chars-per-line left)
                                 (window-max-chars-per-line right))))
               (set-window-margins left 2 3)
               (let ((margined (window-max-chars-per-line left)))
                 (setq-local display-line-numbers t)
                 (list plain margined (line-number-display-width 'columns)
                       (window-max-chars-per-line left) (window-max-chars-per-line right))))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result), "((38 39) 33 4.0 29 35)");
    });
}

#[test]
fn window_font_metrics_follow_named_and_remapped_faces() {
    assert_eq!(
        ev("(progn
               (require 'face-remap)
               (set-frame-parameter nil 'window-system 'gpui)
               (set-frame-parameter nil 'char-width 10)
               (set-frame-parameter nil 'char-height 20)
               (make-face 'window-metrics-large)
               (set-face-attribute 'window-metrics-large nil :height 2.0)
               (let ((default (list (window-font-width) (window-font-height)))
                     (named (list (window-font-width nil 'window-metrics-large)
                                  (window-font-height nil 'window-metrics-large))))
                 (face-remap-add-relative 'default '(:height 1.5))
                 (list default named (list (window-font-width) (window-font-height)))))"),
        "((10 20) (20 40) (15 30))"
    );
}

#[test]
fn batch_text_pixel_size_clips_tabs_and_keeps_carriage_returns() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(progn
               (erase-buffer)
               (insert \"\\ta\")
               (let ((clipped (window-text-pixel-size nil nil nil 3))
                     (wrapped (window-text-pixel-size nil nil nil 4)))
                 (erase-buffer)
                 (insert \"abc\\r\\n\")
                 (list clipped wrapped (window-text-pixel-size nil t t))))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result), "((3 . 1) (4 . 2) (5 . 1))");
    });
}

#[test]
fn returning_to_tab_with_killed_file_buffer_offers_restore() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(let ((file (make-temp-file \"remacs-killed-tab-\")) original)
               (unwind-protect
                   (progn
                     (tab-bar-mode 1)
                     (setq original (find-file-noselect file))
                     (switch-to-buffer original)
                     (tab-bar-new-tab)
                     (kill-buffer original)
                     (tab-bar-switch-to-prev-tab)
                     (let* ((placeholder (window-buffer))
                            (button (with-current-buffer placeholder (next-button (point-min)))))
                       (when button
                         (with-current-buffer placeholder (button-activate button)))
                       (list (string-prefix-p \" *Old buffer \" (buffer-name placeholder))
                             (not (null button))
                             (equal file (buffer-file-name (window-buffer))))))
                 (delete-file file)))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result), "(t t t)");
        let restored = interp.eval_str(
            "(let ((window (split-window-below))
                   (buffer (get-buffer-create \"deleted configuration buffer\")))
               (set-window-buffer window buffer)
               (let ((config (current-window-configuration))
                     (window-restore-killed-buffer-windows 'delete))
                 (delete-window window)
                 (kill-buffer buffer)
                 (set-window-configuration config)
                 (window-live-p window)))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&restored), "t");
    });
}

#[test]
fn window_configuration_restores_its_frame_without_overwriting_the_caller() {
    assert_eq!(
        ev("(let* ((caller (selected-frame))
                   (caller-window (selected-window))
                   (other (make-frame))
                   (window (frame-root-window other))
                   (saved-buffer (get-buffer-create \"saved configuration buffer\"))
                   (changed-buffer (get-buffer-create \"changed configuration buffer\")))
              (set-window-buffer window saved-buffer)
              (select-frame caller)
              (let* ((configuration (current-window-configuration other))
                     (target (eq other (window-configuration-frame configuration)))
                     (selected-configuration
                      (with-selected-frame other (current-window-configuration))))
                (set-window-buffer window changed-buffer)
                (set-window-configuration selected-configuration t)
                (let ((kept (and (eq caller-window (selected-window))
                                 (eq saved-buffer (window-buffer window)))))
                  (set-window-configuration selected-configuration)
                  (let ((selected (eq other (selected-frame))))
                    (select-frame caller)
                    (delete-frame other)
                    (list target kept selected (set-window-configuration configuration)
                          (eq caller-window (selected-window)))))))"),
        "(t t t nil t)"
    );
}

#[test]
fn frame_configuration_restores_each_live_frame() {
    assert_eq!(
        ev("(progn
               (require 'frame)
               (let* ((first (selected-frame))
                      (second (make-frame))
                      (saved-buffer (get-buffer-create \"frame configuration buffer\"))
                      (second-window (frame-root-window second)))
                 (set-window-buffer second-window saved-buffer)
                 (split-window second-window)
                 (select-frame first)
                 (let* ((snapshot (current-frame-configuration))
                        (ordered (equal (mapcar #'car (cdr snapshot)) (frame-list)))
                        (owners (mapcar (lambda (entry)
                                          (eq (car entry)
                                              (window-configuration-frame (nth 2 entry))))
                                        (cdr snapshot))))
                   (delete-other-windows second-window)
                   (set-window-buffer second-window (get-buffer-create \"changed buffer\"))
                   (select-frame second)
                   (set-frame-configuration snapshot)
                   (list ordered owners (eq first (selected-frame))
                         (eq saved-buffer (window-buffer second-window))
                         (length (window-list second))))))"),
        "(t (t t) t t 2)"
    );
}

#[test]
fn graphical_frame_configuration_restores_an_explicit_name_twice() {
    assert_eq!(
        ev("(progn
               (require 'frame)
               (set-frame-parameter nil 'window-system 'gpui)
               (set-frame-parameter nil 'name \"Saved display name\")
               (let ((configuration (current-frame-configuration)))
                 (set-frame-parameter nil 'explicit-name nil)
                 (let ((explicit (frame-parameter nil 'explicit-name)))
                   (set-frame-parameter nil 'name \"Changed display name\")
                   (set-frame-configuration configuration)
                   (let ((first (frame-parameter nil 'name)))
                     (set-frame-parameter nil 'name \"Second change\")
                     (set-frame-configuration configuration)
                     (list explicit first (frame-parameter nil 'name)
                           (cdr (assq 'explicit-name (frame-parameters))))))))"),
        "(t \"Saved display name\" \"Saved display name\" t)"
    );
}

#[test]
fn mode_line_frame_label_uses_the_formatting_windows_frame() {
    assert_eq!(
        ev("(progn
              (set-frame-parameter nil 'window-system 'ns)
              (let* ((first (selected-window))
                     (frame (make-frame '((window-system . ns) (name . \"Other frame\"))))
                     (second (frame-selected-window frame))
                     (default (format-mode-line \"%F\" t first)))
                (set-frame-parameter (window-frame first) 'name \"Pinned label\")
                (let ((named (format-mode-line \"%F\" t first)))
                  (set-frame-parameter (window-frame first) 'title \"Independent title\")
                  (mapcar #'substring-no-properties
                          (list default named (format-mode-line \"%F\" t first)
                                (format-mode-line \"[%12F]\" t second))))))"),
        "(\"Emacs\" \"Pinned label\" \"Independent title\" \"[Other frame ]\")"
    );
}

#[test]
fn batch_window_body_edges_follow_pixel_origins() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(progn
               (tab-bar-mode 1)
               (split-window-below)
               (let ((before (window-edges nil nil nil t)))
                 (set-window-configuration (current-window-configuration))
                 (split-window-right)
                 (set-window-margins nil 2 3)
                 (list before (window-body-edges)
                       (window-inside-pixel-edges)
                       (window-body-pixel-edges))))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result),
                   "((0 0 80 12) (2 2 36 12) (2 2 36 12) (2 2 36 12))");
    });
}

#[test]
fn batch_window_at_uses_display_rows_and_window_boundaries() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(progn
               (tab-bar-mode 1)
               (let ((top (selected-window))
                     (bottom (split-window-below)))
                 (let ((before (eq (window-at 0 0) top)))
                   (set-window-configuration (current-window-configuration))
                   (let ((right (split-window-right)))
                     (list before (window-at 0 0)
                           (eq (window-at 0 2) top) (eq (window-at 39 2) top)
                           (eq (window-at 40 2) right)
                           (eq (window-at 0 13) bottom)
                           (eq (window-at 0 24) (minibuffer-window)))))))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result), "(t nil t t t t t)");
    });
}

#[test]
fn batch_coordinates_in_window_classify_restored_display_positions() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(progn
               (tab-bar-mode 1)
               (split-window-below)
               (set-window-configuration (current-window-configuration))
               (split-window-right)
               (set-window-margins nil 2 3)
               (setq-local header-line-format \"Header\")
               (setq-local tab-line-format \"Tab\")
               (mapcar (lambda (position)
                         (condition-case error
                             (coordinates-in-window-p position nil)
                           (wrong-type-argument (cadr error))))
                       '((0 . 0) (0 . 2) (-0.5 . 3) (3.75 . 6.125)
                         (39 . 7) (39 . 12) (invalid . 4))))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result),
                   "(nil tab-line header-line (1 . 4) vertical-line mode-line numberp)");
    });
}

#[test]
fn batch_mouse_positions_follow_drawn_windows_and_tab_bar() {
    common::on_big_stack(|| {
        let (mut interp, _) = common::batch_interp();
        let result = interp.eval_str(
            "(progn
               (tab-bar-mode 1)
               (let ((frame (selected-frame))
                     (top (selected-window))
                     (bottom (split-window-below)))
                 (let ((before (eq (posn-window (posn-at-x-y 0 12 frame)) bottom))
                       (tab (posn-area (posn-at-x-y 0 1 top)))
                       (mini (eq (posn-window (posn-at-x-y 0 24 frame)) (minibuffer-window))))
                   (set-window-configuration (current-window-configuration))
                   (list before tab mini (eq (posn-window (posn-at-x-y 0 12 frame)) top)
                         (posn-area (posn-at-x-y 0 12 frame))
                         (posn-x-y (posn-at-x-y 0 13 frame))))))",
        ).unwrap();
        assert_eq!(interp.prin1_to_string(&result), "(t tab-bar t t mode-line (0 . 0))");
    });
}

#[test]
fn window_params_and_margins() {
    // GNU batch: margins is the cons (nil . nil).
    assert_eq!(ev("(window-margins)"), "(nil)");
    assert_eq!(ev("(window-vscroll)"), "0");
    assert_eq!(ev("(window-has-parameters)"), "nil");
    assert_eq!(ev("(window-scroll-bars)"), "(nil 0 t nil 0 t nil)");
}

#[test]
fn posn_at_point() {
    // posn-at-point returns a posn list; just check it's a list.
    assert_eq!(ev("(consp (posn-at-point 1))"), "t");
}

#[test]
fn scroll_lr() {
    assert_eq!(ev("(progn (scroll-left 5) (window-hscroll))"), "5");
    assert_eq!(
        ev("(progn (scroll-left 5) (scroll-right 3) (window-hscroll))"),
        "2"
    );
}
