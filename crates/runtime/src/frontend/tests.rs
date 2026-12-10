#[path = "tests_read_event.rs"]
mod read_event_tests;

use super::*;
use crate::frontend::{
    CellColor, GridImageSource, MousePosition, render_grid_mut, render_grid_with_mouse_position_cached,
};
use std::cell::RefCell;
use std::rc::Rc;

/// In-memory frontend: exercise the shared loop without terminal I/O.
struct TestFrontend {
    width: usize,
    height: usize,
    out: Rc<RefCell<Vec<u8>>>,
    pending: Vec<i128>,
    pending_input_error: Option<io::ErrorKind>,
    input_on_render: Option<i128>,
    frame_pixel_geometry: Vec<(usize, i128, i128)>,
}
impl KeyIo for TestFrontend {
    fn poll_key(&mut self, _: Duration) -> io::Result<Option<i128>> {
        if let Some(key) = self.pending.pop() {
            Ok(Some(key))
        } else if let Some(error) = self.pending_input_error.take() {
            Err(io::Error::new(error, "test frontend stopped"))
        } else {
            Ok(None)
        }
    }
    fn unread(&mut self, key: i128) {
        self.pending.push(key);
    }
    fn render(&mut self, i: &Interp) -> io::Result<()> {
        let grid = render_grid(i, self.width, self.height);
        for row in grid.rows {
            self.out.borrow_mut().extend_from_slice(row.as_bytes());
        }
        if let Some(key) = self.input_on_render.take() {
            self.pending.push(key);
        }
        Ok(())
    }
    fn draw_echo(&mut self, text: &str) -> io::Result<()> {
        self.out.borrow_mut().extend_from_slice(text.as_bytes());
        Ok(())
    }
    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    fn frame_pixel_geometry(&self) -> Vec<(usize, i128, i128)> {
        self.frame_pixel_geometry.clone()
    }
}
fn test_term(width: usize, height: usize) -> (TestFrontend, Rc<RefCell<Vec<u8>>>) {
    let out = Rc::new(RefCell::new(Vec::new()));
    (
        TestFrontend {
            width,
            height,
            out: out.clone(),
            pending: Vec::new(),
            pending_input_error: None,
            input_on_render: None,
            frame_pixel_geometry: Vec::new(),
        },
        out,
    )
}

#[test]
fn autosave_retries_after_the_failure_delay() {
    let mut i = interp_with_frame("");
    i.eval_str(
        r#"(setq auto-save-list-file-name nil)
           (setq-local buffer-auto-save-file-name (make-temp-file "qa-autosave-retry-"))
           (insert "previous copy")
           (do-auto-save t t)
           (erase-buffer)
           (insert "latest copy")
           (let ((write-region-post-annotation-function
                  (lambda () (error "Injected auto-save failure"))))
             (do-auto-save t t))"#,
    ).unwrap();
    let buffer = i.current_buffer_ref().unwrap();
    let failure = buffer.borrow().auto_save_failure.expect("failure timestamp");
    buffer.borrow_mut().auto_save_failure = Some(failure - Duration::from_secs(1190));
    i.eval_str("(do-auto-save t t)").unwrap();
    assert_eq!(i.eval_str(
        r#"(let ((file buffer-auto-save-file-name))
             (with-temp-buffer (insert-file-contents file) (buffer-string)))"#,
    ).map(|text| i.princ_to_string(&text)).unwrap(), "previous copy");

    buffer.borrow_mut().auto_save_failure = Some(failure - Duration::from_secs(1200));
    i.eval_str("(do-auto-save t t)").unwrap();
    assert!(buffer.borrow().auto_save_failure.is_none());
    assert!(buffer.borrow().is_auto_saved());
    let text = i.eval_str(
        r#"(let ((file buffer-auto-save-file-name))
             (unwind-protect
                 (with-temp-buffer (insert-file-contents file) (buffer-string))
               (delete-file file)))"#,
    ).unwrap();
    assert_eq!(i.princ_to_string(&text), "latest copy");
}

#[test]
fn autosave_schedule_writes_after_input_and_idleness() {
    let mut i = interp_with_frame("");
    i.noninteractive = false;
    i.eval_str(
        r#"(setq auto-save-interval 1 auto-save-timeout 0
                 auto-save-list-file-name nil)
           (setq-local buffer-auto-save-file-name (make-temp-file "qa-scheduled-save-"))
           (insert "event save")"#,
    ).unwrap();
    let start = std::time::Instant::now();
    let mut schedule = AutoSaveSchedule { generation: i.auto_save_generation, events: 0, last_input: start };
    for _ in 0..20 {
        schedule.record_input(&i, start);
    }
    assert!(!schedule.maybe_save(&mut i, start));
    schedule.record_input(&i, start);
    assert!(schedule.maybe_save(&mut i, start));
    let condition = i.eval_str(
        r#"(let ((file buffer-auto-save-file-name))
             (with-temp-buffer (insert-file-contents file) (equal (buffer-string) "event save")))"#,
    ).unwrap();
    assert!(condition.truthy());
    i.eval_str(r#"(insert " idle save") (setq auto-save-interval 0 auto-save-timeout 1)"#).unwrap();
    schedule.record_input(&i, start);
    assert!(!schedule.maybe_save(&mut i, start + Duration::from_millis(999)));
    assert!(schedule.maybe_save(&mut i, start + Duration::from_secs(1)));
    assert!(!schedule.maybe_save(&mut i, start + Duration::from_secs(2)));
    let condition = i.eval_str(
        r#"(let ((file buffer-auto-save-file-name))
             (unwind-protect
                 (with-temp-buffer
                   (insert-file-contents file)
                   (equal (buffer-string) "event save idle save"))
               (delete-file file)))"#,
    ).unwrap();
    assert!(condition.truthy());

    struct IdleAfterInput {
        keys: Vec<i128>,
        polled_idle: bool,
    }
    impl KeyIo for IdleAfterInput {
        fn poll_key(&mut self, _: Duration) -> io::Result<Option<i128>> {
            if let Some(key) = self.keys.pop() {
                Ok(Some(key))
            } else if !std::mem::replace(&mut self.polled_idle, true) {
                Ok(None)
            } else {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        fn unread(&mut self, key: i128) { self.keys.push(key); }
        fn render(&mut self, _: &Interp) -> io::Result<()> { Ok(()) }
        fn draw_echo(&mut self, _: &str) -> io::Result<()> { Ok(()) }
        fn size(&self) -> (usize, usize) { (80, 24) }
    }
    i.eval_str(
        r#"(erase-buffer)
           (setq auto-save-interval 1 auto-save-timeout 0)
           (setq-local buffer-auto-save-file-name (make-temp-file "qa-command-loop-save-"))"#,
    ).unwrap();
    let frontend = IdleAfterInput { keys: vec!['x' as i128; 21], polled_idle: false };
    assert_eq!(run_editor_with(frontend, &mut i).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    let condition = i.eval_str(
        r#"(let ((file buffer-auto-save-file-name))
             (unwind-protect
                 (with-temp-buffer
                   (insert-file-contents file)
                   (equal (buffer-string) (make-string 21 ?x)))
               (delete-file file)))"#,
    ).unwrap();
    assert!(condition.truthy());
}

#[test]
fn sit_for_redisplays_and_returns_early_without_consuming_input() {
    let mut i = interp_with_frame("");
    let (mut frontend, out) = test_term(80, 25);
    frontend.input_on_render = Some('x' as i128);
    let term = Rc::new(RefCell::new(frontend));
    install_minibuf_reader(&term, &mut i);

    let result = i.eval_str(r#"(progn (insert "X") (sit-for 10))"#).unwrap();

    assert!(result.is_nil(), "input should make sit-for return nil");
    assert!(
        String::from_utf8_lossy(&out.borrow()).contains('X'),
        "sit-for should render edits made before it starts waiting"
    );
    assert!(matches!(
        i.pending_frontend_input.pop_front(),
        Some(InputEvent::Key(key)) if key == 'x' as i128
    ));
    let timed_out = i.eval_str("(sit-for 0.001)").unwrap();
    assert!(
        timed_out.truthy(),
        "sit-for should return t after its timeout"
    );
}

fn interp_with_frame(text: &str) -> crate::lisp::Interp {
    let mut i = crate::lisp::Interp::new();
    let buf_id = i.create_buffer("test-buf");
    {
        let b = i.buffers.get(buf_id).unwrap();
        b.borrow_mut().insert(text);
        b.borrow_mut().set_point(0);
    }
    let mb_id = i.create_buffer(" *Minibuf-0*");
    let frame = crate::editor::Frame::new_tty(buf_id, mb_id, 80, 25);
    i.selected_frame = Some(frame.clone());
    i.frames.push(frame);
    i.set_current_buffer(buf_id);
    i
}

#[test]
fn explicit_posting_group_checks_group_parameter_without_buffer_name() {
    let mut i = interp_with_frame("");
    let source = include_str!("../../../../lisp/gnus-msg.el");
    let start = source
        .find("(defun gnus-configure-posting-styles")
        .expect("gnus-configure-posting-styles definition");
    let end = source[start..]
        .find("\n(defun ")
        .map(|offset| start + offset)
        .expect("next top-level function");
    let definition = &source[start..end];
    let test_source = format!(
        "(progn {definition}
          (defvar gnus-newsgroup-name nil)
          (defvar gnus-summary-buffer nil)
          (defvar gnus-posting-styles nil)
          (defvar gnus-inhibit-posting-styles nil)
          (defvar qa-group-parameter-lookup nil)
          (defun gnus-buffer-live-p (_buffer) nil)
          (defun gnus-group-find-parameter (group parameter &rest _ignored)
            (setq qa-group-parameter-lookup (list group parameter))
            nil)
          (let ((gnus-newsgroup-name nil)
                (gnus-summary-buffer nil)
                (gnus-posting-styles nil)
                (gnus-inhibit-posting-styles nil))
            (with-temp-buffer
              (gnus-configure-posting-styles \"comp.test\")))
          qa-group-parameter-lookup)"
    );
    let result = match i.eval_str(&test_source) {
        Ok(result) => result,
        Err(crate::lisp::Flow::Signal(signal)) => {
            let symbol = signal.symbol();
            let data = signal.data();
            panic!(
                "posting-style test eval failed: {} {}",
                i.prin1_to_string(&symbol),
                i.prin1_to_string(&data)
            );
        }
        Err(flow) => panic!("posting-style test eval failed: {flow:?}"),
    };
    assert_eq!(
        i.prin1_to_string(&result).to_unicode_lossy(),
        "(\"comp.test\" posting-style)"
    );
}

#[test]
fn display_replacement_string_faces_style_its_own_text() {
    let mut i = interp_with_frame("x");
    i.eval_str(
        r##"(progn
          (make-face 'qa-display-source-face)
          (set-face-attribute 'qa-display-source-face nil :background "#00ff00")
          (make-face 'qa-display-replacement-face)
          (set-face-attribute 'qa-display-replacement-face nil
                              :foreground "#ff0000" :weight 'bold)
          (erase-buffer)
          (let ((start (point)))
            (insert "x")
            (put-text-property start (1+ start) 'face 'qa-display-source-face)
            (put-text-property
             start (1+ start) 'display
             (propertize "replacement"
                         'face 'qa-display-replacement-face
                         'mouse-face 'highlight))))"##,
    )
    .unwrap();
    let grid = render_grid(&i, 40, 4);
    assert!(grid.rows[0].starts_with("replacement"));
    let style = grid.char_attrs[0][0];
    assert_eq!(style.fg, Some(CellColor(255, 0, 0)));
    assert_eq!(style.bg, Some(CellColor(0, 255, 0)));
    assert!(style.bold);
    assert!(!style.inverse);

    let frame = i.selected_frame.as_ref().unwrap();
    let mouse_position = MousePosition {
        buffer_id: i.current_buffer,
        buffer_position: 0,
        utf16_offset: 0,
        x: 0,
        y: 0,
        row: 0,
        column: 0,
        window_id: Some(frame.borrow().selected.borrow().id),
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    let hovered = render_grid_with_mouse_position_cached(&i, 40, 4, None, Some(mouse_position));
    assert!(hovered.char_attrs[0][0].inverse);
}

#[test]
fn mouse_face_highlight_is_limited_to_the_hovered_shared_buffer_window() {
    let mut i = interp_with_frame("hover\n");
    i.eval_str(
        "(put-text-property 1 6 'mouse-face 'highlight) \
         (setq qa-mouse-face-first (selected-window)) \
         (setq qa-mouse-face-second (split-window-below 6)) \
         (set-window-buffer qa-mouse-face-second (current-buffer))",
    )
    .unwrap();
    let Value::Window(first) = i.eval_str("qa-mouse-face-first").unwrap() else {
        panic!("first split window");
    };
    let Value::Window(second) = i.eval_str("qa-mouse-face-second").unwrap() else {
        panic!("second split window");
    };
    let first_id = first.borrow().id;
    let second_id = second.borrow().id;
    let position = MousePosition {
        buffer_id: i.current_buffer_ref().unwrap().borrow().id,
        buffer_position: 0,
        utf16_offset: 0,
        x: 0,
        y: 0,
        row: 0,
        column: 0,
        window_id: Some(second_id),
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    let frame = i.selected_frame.as_ref().unwrap().clone();
    let grid = crate::frontend::render_frame_grid_with_mouse_position_cached(
        &i,
        &frame,
        80,
        25,
        None,
        Some(position),
    );
    let first_area = grid
        .window_text_areas
        .iter()
        .find(|area| area.window_id == first_id)
        .unwrap();
    let second_area = grid
        .window_text_areas
        .iter()
        .find(|area| area.window_id == second_id)
        .unwrap();
    assert!(!grid.char_attrs[first_area.top][first_area.text_left].inverse);
    assert!(grid.char_attrs[second_area.top][second_area.text_left].inverse);
}

#[test]
fn nonselected_frame_keeps_input_grid_for_mouse_face_hover() {
    let mut i = interp_with_frame("hover\n");
    i.eval_str(
        "(put-text-property 1 6 'mouse-face 'highlight) \
         (set-frame-parameter nil 'window-system 'ns)",
    )
    .unwrap();
    let first_frame = i.selected_frame.as_ref().unwrap().clone();
    let buffer_id = i.current_buffer_ref().unwrap().borrow().id;
    let Value::Frame(second_frame) = i
        .eval_str("(make-frame '((window-system . ns) (name . \"qa-hover-frame-b\")))")
        .unwrap()
    else {
        panic!("second frame");
    };
    let second_window = second_frame.borrow().selected.clone();
    let second_window_id = second_window.borrow().id;
    let set_window_buffer = Value::Sym(i.intern("set-window-buffer"));
    let buffer = i.buffer_value(buffer_id).unwrap();
    i.apply(
        &set_window_buffer,
        vec![Value::Window(second_window), buffer],
    )
    .unwrap();
    i.selected_frame = Some(first_frame.clone());

    let position = MousePosition {
        buffer_id,
        buffer_position: 0,
        utf16_offset: 0,
        x: 0,
        y: 0,
        row: 0,
        column: 0,
        window_id: Some(second_window_id),
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    let grid = crate::frontend::render_frame_grid_with_mouse_position_cached(
        &i,
        &second_frame,
        80,
        25,
        None,
        Some(position),
    );
    assert!(grid.input.is_some());
    let area = grid
        .window_text_areas
        .iter()
        .find(|area| area.window_id == second_window_id)
        .unwrap();
    assert!(grid.char_attrs[area.top][area.text_left].inverse);
}

#[test]
fn nonselected_window_with_its_own_buffer_gets_mouse_face_hover() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(progn
          (set-frame-parameter nil 'window-system 'ns)
          (setq qa-mouse-face-first (selected-window)
                qa-mouse-face-buffer (get-buffer-create \"*qa-mouse-face-other*\")
                qa-mouse-face-second (split-window-below 6))
          (with-current-buffer qa-mouse-face-buffer
            (insert (propertize \"hover\" 'mouse-face 'highlight)))
          (set-window-buffer qa-mouse-face-second qa-mouse-face-buffer)
          (select-window qa-mouse-face-first))",
    )
    .unwrap();
    let frame = i.selected_frame.as_ref().unwrap().clone();
    let Value::Window(second) = i.eval_str("qa-mouse-face-second").unwrap() else {
        panic!("second split window");
    };
    let Value::Buffer(buffer) = i.eval_str("qa-mouse-face-buffer").unwrap() else {
        panic!("second window buffer");
    };
    let window_id = second.borrow().id;
    let buffer_id = buffer.borrow().id;
    let grid = crate::frontend::render_frame_grid_with_mouse_position_cached(
        &i, &frame, 80, 25, None, None,
    );
    let area = grid
        .window_text_areas
        .iter()
        .find(|area| area.window_id == window_id)
        .unwrap();
    let hit = grid
        .input
        .as_ref()
        .unwrap()
        .hit_test_position(area.top, area.text_left, 0)
        .unwrap();
    assert_eq!(hit.buffer_id, buffer_id);
    assert_eq!(hit.window_id, Some(window_id));

    let position = MousePosition {
        buffer_id: hit.buffer_id,
        buffer_position: hit.buffer_position,
        utf16_offset: hit.utf16_offset,
        x: 0,
        y: 0,
        row: area.top,
        column: area.text_left,
        window_id: hit.window_id,
        area: None,
        mode_line_buffer_name: false,
        object: hit.object,
        timestamp: 0,
    };
    let hovered = crate::frontend::render_frame_grid_with_mouse_position_cached(
        &i,
        &frame,
        80,
        25,
        None,
        Some(position),
    );
    assert!(hovered.char_attrs[area.top][area.text_left].inverse);
}

#[test]
fn nontext_mouse_area_does_not_use_buffer_hover_properties() {
    let mut i = interp_with_frame("hover\n");
    i.eval_str(
        "(put-text-property 1 6 'mouse-face 'highlight) \
         (put-text-property 1 6 'pointer 'hand)",
    )
    .unwrap();
    let window_id = i.selected_frame.as_ref().unwrap().borrow().selected.borrow().id;
    let position = MousePosition {
        buffer_id: i.current_buffer_ref().unwrap().borrow().id,
        buffer_position: 0,
        utf16_offset: 0,
        x: 0,
        y: 0,
        row: 0,
        column: 0,
        window_id: Some(window_id),
        area: Some(crate::frontend::MouseArea::LeftMargin),
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    };
    let grid = render_grid_with_mouse_position_cached(&i, 40, 4, None, Some(position));
    assert!(!grid.char_attrs[0][0].inverse);
    assert!(grid.hover_cursor.is_none());
}

#[test]
fn formatted_mode_header_and_tab_lines_apply_mouse_face_on_hover() {
    let mut i = interp_with_frame("");
    i.eval_str(
        r##"(progn
          (setq-local mode-line-format
                      '((:propertize " Hover " mouse-face (:background "#ff0000"))))
          (setq-local header-line-format
                      '((:propertize " Hover " mouse-face (:background "#ff0000"))))
          (setq-local tab-line-format
                      '((:propertize " Hover " mouse-face (:background "#ff0000")))))"##,
    )
    .unwrap();
    let frame = i.selected_frame.as_ref().unwrap().clone();
    let window_id = frame.borrow().selected.borrow().id;
    let buffer_id = i.current_buffer_ref().unwrap().borrow().id;
    let grid = crate::frontend::render_frame_grid_with_mouse_position_cached(
        &i, &frame, 80, 25, None, None,
    );
    let red = Some(CellColor(255, 0, 0));
    let line_targets = [
        (
            grid.mode_lines
                .iter()
                .find(|line| line.window_id == window_id)
                .unwrap()
                .row,
            grid.mode_lines
                .iter()
                .find(|line| line.window_id == window_id)
                .unwrap()
                .left,
            crate::frontend::MouseArea::ModeLine,
        ),
        (
            grid.header_lines
                .iter()
                .find(|line| line.window_id == window_id)
                .unwrap()
                .row,
            grid.header_lines
                .iter()
                .find(|line| line.window_id == window_id)
                .unwrap()
                .left,
            crate::frontend::MouseArea::HeaderLine,
        ),
        (
            grid.tab_lines
                .iter()
                .find(|line| line.window_id == window_id)
                .unwrap()
                .row,
            grid.tab_lines
                .iter()
                .find(|line| line.window_id == window_id)
                .unwrap()
                .left,
            crate::frontend::MouseArea::TabLine,
        ),
    ];
    for (row, left, area) in line_targets {
        let position = MousePosition {
            buffer_id,
            buffer_position: 0,
            utf16_offset: 0,
            x: 2,
            y: 0,
            row,
            column: 2,
            window_id: Some(window_id),
            area: Some(area),
            mode_line_buffer_name: false,
            object: None,
            timestamp: 0,
        };
        let hovered = crate::frontend::render_frame_grid_with_mouse_position_cached(
            &i,
            &frame,
            80,
            25,
            None,
            Some(position),
        );
        assert_eq!(hovered.char_attrs[row][left + 2].bg, red);
        assert_ne!(hovered.char_attrs[row][left].bg, red);
    }
}

#[test]
fn window_display_table_overrides_the_whole_buffer_display_table() {
    let mut i = interp_with_frame("ab");
    i.eval_str(
        "(let ((buffer-table (make-display-table)) (window-table (make-display-table)))
           (aset buffer-table ?a [?A])
           (aset window-table ?b [?B])
           (setq-local buffer-display-table buffer-table)
           (set-window-display-table nil window-table))",
    ).unwrap();
    assert!(render_grid_mut(&mut i, 40, 4).rows[0].starts_with("aB"));
    i.eval_str("(set-window-display-table nil (make-char-table 'unrelated))").unwrap();
    assert!(render_grid_mut(&mut i, 40, 4).rows[0].starts_with("Ab"));
}

#[test]
fn disable_eval_display_wrapper_applies_inner_spec_without_evaluation() {
    let mut i = interp_with_frame("X");
    i.eval_str(
        "(put-text-property (point-min) (point-max) 'display\
                           '(disable-eval \"Y\"))",
    )
    .unwrap();

    let grid = render_grid_mut(&mut i, 40, 4);
    assert!(grid.rows[0].starts_with("Y"));

    i.eval_str(
        "(setq qa-disable-eval-ran nil)\
         (put-text-property\
          (point-min) (point-max) 'display\
          '(disable-eval\
            (when (progn (setq qa-disable-eval-ran t) t) \"Z\")))",
    )
    .unwrap();
    let grid = render_grid_mut(&mut i, 40, 4);
    assert!(grid.rows[0].starts_with("X"));
    assert!(i.eval_str("qa-disable-eval-ran").unwrap().is_nil());
}

#[test]
fn overlay_string_faces_style_before_and_after_text() {
    let mut i = interp_with_frame("x");
    i.eval_str(
        r##"(progn
          (make-face 'qa-overlay-before-face)
          (set-face-attribute 'qa-overlay-before-face nil :foreground "#ff0000")
          (make-face 'qa-overlay-after-face)
          (set-face-attribute 'qa-overlay-after-face nil :foreground "#0000ff")
          (erase-buffer)
          (insert "x")
          (let ((overlay (make-overlay (point-min) (point-max))))
            (overlay-put overlay 'before-string
                         (propertize "B" 'face 'qa-overlay-before-face))
            (overlay-put overlay 'after-string
                         (propertize "A" 'face 'qa-overlay-after-face))))"##,
    )
    .unwrap();
    let grid = render_grid(&i, 40, 4);
    assert!(grid.rows[0].starts_with("BxA"));
    assert_eq!(grid.char_attrs[0][0].fg, Some(CellColor(255, 0, 0)));
    assert_eq!(grid.char_attrs[0][2].fg, Some(CellColor(0, 0, 255)));
}

#[test]
fn long_display_replacement_wraps_across_continuation_rows() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(progn\
           (setq-local truncate-lines nil)\
           (let ((start (point)))\
             (insert \"X\")\
             (put-text-property start (1+ start) 'display (make-string 32 ?y))))",
    )
    .unwrap();

    let grid = render_grid(&i, 8, 6);
    for row in 0..4 {
        assert!(
            grid.rows[row].starts_with("yyyyyyy\\"),
            "display replacement continuation row {row}: {:?}",
            grid.rows[row]
        );
    }
}

#[test]
fn horizontal_scroll_with_truncate_lines_nil_disables_wrapping() {
    let mut i = interp_with_frame("");
    i.eval_str("(setq-local truncate-lines nil auto-hscroll-mode nil)")
        .unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert(&"0123456789".repeat(20));
    i.eval_str("(set-window-hscroll (selected-window) 23)")
        .unwrap();
    let window = i.selected_frame.as_ref().unwrap().borrow().selected.clone();

    let grid = render_grid(&i, 10, 4);
    assert_eq!(window.borrow().hscroll, 23);
    assert_eq!(grid.rows[0], "$45678901$");
    assert!(grid.rows[1].trim().is_empty());

    i.eval_str("(goto-char (point-max)) (insert \"\\n\\n\") (goto-char (point-min))")
        .unwrap();
    let grid = render_grid(&i, 10, 5);
    assert_eq!(grid.rows[1].trim_end(), "$");
}

#[test]
fn terminal_split_reserves_distinct_border_and_wrap_columns() {
    let mut i = interp_with_frame("ABCDEFGHIJKLMNOPQRSTUVWXYZ");
    i.eval_str(
        r#"(progn
          (setq-local truncate-lines nil truncate-partial-width-windows nil)
          (let ((right (split-window (selected-window) nil 'right))
                (buffer (get-buffer-create " *right-side*")))
            (with-current-buffer buffer (insert "R"))
            (set-window-buffer right buffer)))"#,
    )
    .unwrap();

    let grid = render_grid(&i, 20, 6);
    assert!(grid.rows[0].starts_with("ABCDEFGH\\|R"), "{:?}", grid.rows[0]);
}

#[test]
fn terminal_frame_resize_retains_logical_geometry_until_physical_resize() {
    let mut i = interp_with_frame("");
    crate::editor::initialize_local_terminal_frame(&mut i, 16, 12);
    i.eval_str("(set-frame-size nil 13 7) (set-frame-width nil 10 t)")
        .unwrap();

    let frame = i.selected_frame.as_ref().unwrap().clone();
    crate::editor::tty_layout::sync_physical_size(&mut i, &frame, (16, 12));
    let sizes = "(list (frame-width) (frame-height) (frame-total-lines)
                       (window-total-width (frame-root-window))
                       (window-total-height (frame-root-window))
                       (window-total-width (minibuffer-window))
                       (display-pixel-width) (tty-display-pixel-height))";
    let current = i.eval_str(sizes).unwrap();
    assert_eq!(i.prin1_to_string(&current), "(10 7 8 10 6 10 13 8)");

    crate::editor::tty_layout::sync_physical_size(&mut i, &frame, (24, 16));
    let current = i.eval_str(sizes).unwrap();
    assert_eq!(i.prin1_to_string(&current), "(24 15 16 24 14 24 24 16)");
}

#[test]
fn terminal_bidi_reorders_wrapped_rows_and_prefixes() {
    let mut i = interp_with_frame("ABCDEF אבגדה xy 123 uvw זחטיכ tail\nEND");
    i.eval_str(
        "(setq-local bidi-paragraph-direction 'right-to-left\n\
                     truncate-lines nil truncate-partial-width-windows nil wrap-prefix \">>\")",
    )
    .unwrap();

    let grid = render_grid(&i, 16, 8);
    assert_eq!(&grid.rows[..4], [
        "/vw הדגבא ABCDEF",
        "/יטחז xy 123 u<<",
        "        tail כ<<",
        "             END",
    ]);
}

#[test]
fn terminal_bidi_motion_counts_truncated_boundaries() {
    for (direction, next, last_start, expected) in [
        ("right-to-left", "NEXT", 26, "((0 1) (1 24) (0 1) (0 16) (-1 21))"),
        ("left-to-right", "אבג", 25, "((0 1) (1 23) (0 1) (0 4) (-1 21))"),
    ] {
        let mut i = interp_with_frame(&format!("abcdefghijklmnopqrs\n{next}\nlast"));
        crate::editor::reflow_frame_windows(i.selected_frame.as_ref().unwrap(), 16, 25);
        let result = i.eval_str(&format!(
            r#"(progn
                 (setq-local bidi-paragraph-direction '{direction} truncate-lines t)
                 (set-window-hscroll nil 3)
                 (mapcar (lambda (target)
                           (goto-char (car target))
                           (list (vertical-motion (cdr target)) (point)))
                         '((21 . 0) (21 . 1) (22 . -1) (22 0 . -1) ({last_start} . -1))))"#,
        ))
        .unwrap();
        assert_eq!(i.prin1_to_string(&result), expected, "{direction}");
    }
}

#[test]
fn horizontal_scroll_bar_drag_uses_display_columns_for_wide_chars_and_tabs() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(horizontal_scroll_bar_drag_uses_display_columns_for_wide_chars_and_tabs_inner)
        .expect("spawn wide horizontal scroll bar test thread")
        .join()
        .expect("wide horizontal scroll bar test thread");
}

fn horizontal_scroll_bar_drag_uses_display_columns_for_wide_chars_and_tabs_inner() {
    let mut i = interp_with_frame("");
    i.eval_str(
        r#"(progn
          (set-frame-parameter nil 'window-system 'gpui)
          (set-frame-parameter nil 'horizontal-scroll-bars 'bottom)
          (set-window-scroll-bars (selected-window) nil nil nil 'bottom t)
          (setq-local truncate-lines t)
          (erase-buffer)
          (insert (make-string 100 ?漢) "\t" (make-string 20 ?x))
          (goto-char (point-min)))"#,
    )
    .unwrap();

    let grid = render_grid(&i, 80, 25);
    let (window_id, max_offset, text_width) = grid
        .scroll_bars
        .iter()
        .find(|bar| bar.orientation == GridScrollBarOrientation::Horizontal)
        .map(|bar| (bar.window_id, bar.max_offset, bar.text_width))
        .expect("graphical frame has a horizontal scroll bar");
    assert!(max_offset > 100, "display-column max offset: {max_offset}");

    dispatch_scroll_bar(
        &mut i,
        window_id,
        GridScrollBarOrientation::Horizontal,
        max_offset,
        max_offset,
        text_width,
    );
    let window = i.selected_frame.as_ref().unwrap().borrow().selected.clone();
    assert_eq!(window.borrow().hscroll, max_offset);

    let scrolled = render_grid(&i, 80, 25);
    assert!(
        scrolled.rows[0].trim_end().ends_with(&"x".repeat(20)),
        "rightmost text should be visible: {:?}",
        scrolled.rows[0]
    );
}

#[test]
fn vertical_scroll_bar_reaches_buffer_end_with_header_and_tab_lines() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(vertical_scroll_bar_reaches_buffer_end_with_header_and_tab_lines_inner)
        .expect("spawn vertical scroll bar test thread")
        .join()
        .expect("vertical scroll bar test thread");
}

fn vertical_scroll_bar_reaches_buffer_end_with_header_and_tab_lines_inner() {
    let mut i = interp_with_frame("");
    i.eval_str(
        r#"(progn
          (set-frame-parameter nil 'window-system 'gpui)
          (set-frame-parameter nil 'vertical-scroll-bars 'right)
          (set-window-scroll-bars (selected-window) nil 'right nil nil t)
          (setq-local header-line-format "header"
                      tab-line-format "tabs"
                      mode-line-format "mode")
          (erase-buffer)
          (dotimes (line 100)
            (insert (format "line-%03d" line))
            (unless (= line 99) (insert "\n")))
          (goto-char (point-min)))"#,
    )
    .unwrap();

    let grid = render_grid(&i, 80, 25);
    let (window_id, max_offset, text_width) = grid
        .scroll_bars
        .iter()
        .find(|bar| bar.orientation == GridScrollBarOrientation::Vertical)
        .map(|bar| (bar.window_id, bar.max_offset, bar.text_width))
        .expect("graphical frame has a vertical scroll bar");
    assert!(max_offset > 0);

    dispatch_scroll_bar(
        &mut i,
        window_id,
        GridScrollBarOrientation::Vertical,
        max_offset,
        max_offset,
        text_width,
    );
    let scrolled = render_grid(&i, 80, 25);
    assert!(
        scrolled.rows.iter().any(|row| row.contains("line-099")),
        "last buffer line should be visible after scrolling to max_offset {max_offset}"
    );
}

#[test]
fn wrapped_continuations_render_string_and_space_wrap_prefixes() {
    let mut i = interp_with_frame("");
    i.eval_str("(setq-local truncate-lines nil wrap-prefix \"  \")")
        .unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert(&"0123456789".repeat(10));
    i.eval_str("(goto-char (point-min))").unwrap();

    let string_prefix = render_grid(&i, 8, 6);
    assert_eq!(string_prefix.rows[0], "0123456\\");
    assert_eq!(string_prefix.rows[1], "  78901\\");

    i.eval_str("(setq-local wrap-prefix '(space :width 2))")
        .unwrap();
    let display_prefix = render_grid(&i, 8, 6);
    assert_eq!(display_prefix.rows[0], "0123456\\");
    assert_eq!(display_prefix.rows[1], "  78901\\");
}

#[test]
fn visual_line_mode_wraps_at_word_boundaries() {
    let mut i = interp_with_frame("");
    i.eval_str("(setq-local truncate-partial-width-windows nil) (visual-line-mode 1)")
        .unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert("one two three four five");
    i.eval_str("(goto-char (point-min))").unwrap();

    let grid = render_grid(&i, 10, 6);
    assert_eq!(grid.rows[0].trim_end(), "one two");
    assert_eq!(grid.rows[1].trim(), "three");
    assert_eq!(grid.rows[2].trim(), "four five");
}

#[test]
fn visual_line_numbers_count_continuation_rows_only_in_visual_mode() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(setq-local truncate-lines nil
                     display-line-numbers 'visual
                     display-line-numbers-width 2)",
    )
    .unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert(&"x".repeat(200));
    i.eval_str("(goto-char (point-min))").unwrap();

    let visual = render_grid(&i, 20, 6);
    assert_eq!(visual.rows[0].chars().take(4).collect::<String>(), "  1 ");
    assert_eq!(visual.rows[1].chars().take(4).collect::<String>(), "  1 ");
    assert_eq!(visual.rows[2].chars().take(4).collect::<String>(), "  2 ");

    i.eval_str("(setq-local display-line-numbers t)").unwrap();
    let window = i.selected_frame.as_ref().unwrap().borrow().selected.clone();
    window.borrow_mut().set_start(15);
    i.current_buffer_ref().unwrap().borrow_mut().set_point(15);
    let absolute = render_grid(&i, 20, 6);
    assert_eq!(absolute.rows[0].chars().take(4).collect::<String>(), "    ");
}

#[test]
fn relative_line_numbers_can_show_zero_on_the_current_line() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(setq-local display-line-numbers 'relative
                     display-line-numbers-width 2
                     display-line-numbers-current-absolute nil)",
    )
    .unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert("one\ntwo\nthree");
    i.current_buffer_ref().unwrap().borrow_mut().set_point(4);

    let grid = render_grid(&i, 20, 6);
    assert_eq!(grid.rows[0].chars().take(4).collect::<String>(), "  1 ");
    assert_eq!(grid.rows[1].chars().take(4).collect::<String>(), "  0 ");
    assert_eq!(grid.rows[2].chars().take(4).collect::<String>(), "  1 ");
}

#[test]
fn line_numbers_start_at_narrowing_unless_widen_is_set() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(setq-local display-line-numbers t
                     display-line-numbers-width 2
                     display-line-numbers-widen nil)",
    )
    .unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert("one\ntwo\nthree\nfour\nfive\n");
    i.eval_str(
        "(goto-char (point-min))\
         (forward-line 3)\
         (narrow-to-region (point) (point-max))",
    )
    .unwrap();

    let narrowed = render_grid(&i, 20, 6);
    assert!(
        narrowed.rows[0].starts_with("  1 four"),
        "{:?}",
        narrowed.rows[0]
    );
    assert_eq!(narrowed.cursor, Some((4, 0)));

    i.eval_str("(setq-local display-line-numbers-widen t)")
        .unwrap();
    let widened = render_grid(&i, 20, 6);
    assert!(
        widened.rows[0].starts_with("  4 four"),
        "{:?}",
        widened.rows[0]
    );
}

#[test]
fn vertical_motion_moves_through_wrapped_visual_rows() {
    let mut i = interp_with_frame("");
    i.eval_str("(setq-local truncate-lines nil line-move-visual t)")
        .unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert(&"x".repeat(200));

    i.eval_str("(goto-char (point-min))").unwrap();
    i.eval_str("(vertical-motion 1)").unwrap();
    assert_eq!(point(&i), 79);
}

#[test]
fn terminal_vertical_motion_uses_the_supplied_current_column() {
    let mut i = interp_with_frame("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\nshort\nEND");
    crate::editor::reflow_frame_windows(i.selected_frame.as_ref().unwrap(), 16, 25);
    let result = i.eval_str(
        r#"(progn
             (setq-local truncate-lines nil truncate-partial-width-windows nil)
             (list (progn (goto-char 1) (list (vertical-motion 1 nil 2) (point)))
                   (progn (goto-char 4) (list (vertical-motion '(5 . 0) nil 0) (point)))
                   (progn (goto-char 1) (list (vertical-motion 1 nil 15) (point)))
                   (progn (goto-char 1) (list (vertical-motion 1 nil -5) (point)))
                   (progn (goto-char 4) (list (vertical-motion 0 nil -2) (point)))
                   (progn (set-window-hscroll nil 3)
                          (goto-char 4)
                          (list (vertical-motion '(0 . 0) nil 0) (point)))
                   (progn (goto-char 1)
                          (list (vertical-motion '(20 . 0) nil 0) (point)))))"#,
    )
    .unwrap();
    assert_eq!(i.prin1_to_string(&result), "((1 14) (0 9) (1 16) (1 20) (0 4) (0 7) (0 19))");
}

#[test]
fn terminal_bidirectional_motion_starts_at_the_supplied_column() {
    let mut i = interp_with_frame("ABCDEFGHIJKLMNO אבגדה xyz uvw זחטיכ tail\nEND");
    crate::editor::reflow_frame_windows(i.selected_frame.as_ref().unwrap(), 16, 25);
    let result = i.eval_str(
        r#"(progn
             (setq-local bidi-paragraph-direction 'right-to-left
                         truncate-lines nil truncate-partial-width-windows nil)
             (list (progn (goto-char 1) (list (vertical-motion 1 nil 2) (point)))
                   (progn (goto-char 1) (list (vertical-motion '(10 . 0) nil 5) (point)))
                   (progn (goto-char 1) (list (vertical-motion 1 nil 1.25) (point)))
                   (progn (goto-char 4) (list (vertical-motion '(0 . 0) nil 0) (point)))))"#,
    )
    .unwrap();
    assert_eq!(i.prin1_to_string(&result), "((1 2) (0 10) (1 30) (0 4))");
}

#[test]
fn terminal_motion_preserves_tabs_that_cross_a_visual_row() {
    let mut i = interp_with_frame("ABCDEFG\tHIJKLMN XYZ abcdefghij 123456789\nEND");
    crate::editor::reflow_frame_windows(i.selected_frame.as_ref().unwrap(), 16, 25);
    let result = i.eval_str(
        r#"(progn
             (setq-local truncate-lines nil truncate-partial-width-windows nil)
             (mapcar (lambda (reorder)
                       (setq-local bidi-display-reordering reorder)
                       (list (progn (goto-char 1) (list (vertical-motion '(3 . 1) nil 2) (point)))
                             (progn (goto-char 8) (list (vertical-motion 1 nil 10) (point)))))
                     '(t nil)))"#,
    )
    .unwrap();
    assert_eq!(i.prin1_to_string(&result), "(((1 11) (1 23)) ((1 11) (1 23)))");
}

#[test]
fn terminal_hinted_word_motion_wraps_at_the_last_separator() {
    let mut i = interp_with_frame("ABCDEFG HIJKLM NOPQRST UVWXYZ abcdefghi jklm\nEND");
    crate::editor::reflow_frame_windows(i.selected_frame.as_ref().unwrap(), 16, 25);
    let result = i.eval_str(
        r#"(progn
             (setq-local word-wrap t wrap-prefix ">>"
                         truncate-lines nil truncate-partial-width-windows nil)
             (list (progn (goto-char 8) (list (vertical-motion '(10 . 0) nil 0) (point)))
                   (progn (goto-char 8) (list (vertical-motion 1 nil 0) (point)))))"#,
    )
    .unwrap();
    assert_eq!(i.prin1_to_string(&result), "((0 15) (1 16))");
}

#[test]
fn vertical_motion_wraps_the_current_buffer_in_another_windows_geometry() {
    let mut i = interp_with_frame("shown");
    crate::editor::reflow_frame_windows(i.selected_frame.as_ref().unwrap(), 16, 25);
    let result = i.eval_str(
        r#"(let ((window (selected-window))
                 (shown (current-buffer))
                 (hidden (get-buffer-create " *motion-test*")))
             (with-current-buffer hidden
               (setq-local truncate-lines nil truncate-partial-width-windows nil
                           wrap-prefix ">>")
               (insert "ABCDEFGHIJKLMNOabcdefghijklmnopqrstuv\nEND")
               (goto-char (point-min))
               (list (save-excursion (list (vertical-motion 2 window) (point)))
                     (list (vertical-motion '(3 . 1) window) (point))
                     (eq (current-buffer) hidden)
                     (eq (window-buffer window) shown))))"#,
    )
    .unwrap();
    assert_eq!(i.prin1_to_string(&result), "((2 29) (1 17) t t)");
}

#[test]
fn invisible_text_does_not_consume_wrapped_rows() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(progn\
           (setq-local truncate-lines nil)\
           (let ((start (point)))\
             (insert (make-string 200 ?x) \"VISIBLE\")\
             (put-text-property start (+ start 200) 'invisible t)))",
    )
    .unwrap();

    let grid = render_grid(&i, 20, 6);
    assert!(grid.rows[0].starts_with("VISIBLE"));
    assert!(grid.rows[0].chars().all(|character| character != 'x'));
}

#[test]
fn relative_image_file_is_searched_in_image_load_path() {
    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "remacs-image-load-path-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).unwrap();
    let _cleanup = TempDir(directory.clone());
    let image_path = directory.join("icon");
    std::fs::write(&image_path, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();

    let mut i = interp_with_frame("x");
    let search_path = i
        .prin1_to_string(&crate::lisp::Value::string(
            directory.to_string_lossy().as_ref(),
        ))
        .to_string();
    let unrelated_directory = i
        .prin1_to_string(&crate::lisp::Value::string(
            "/definitely/not/the/image/directory/",
        ))
        .to_string();
    i.eval_str(&format!(
        "(setq image-load-path (list {search_path}))\
         (setq-local default-directory {unrelated_directory})\
         (put-text-property (point-min) (point-max) 'display\
                            '(image :type svg :file \"icon\"))"
    ))
    .unwrap();

    let grid = render_grid(&i, 40, 4);
    let expected = image_path.to_string_lossy().into_owned();
    assert!(grid.images.iter().any(|image| {
        matches!(&image.source, GridImageSource::FileWithSvgOptions { path, base_uri: None, css: None }
            if path == &expected)
    }));
}

#[test]
fn scroll_up_advances_within_a_wrapped_physical_line() {
    let mut i = interp_with_frame("");
    i.noninteractive = false;
    i.eval_str("(setq-local truncate-lines nil)").unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert(&"x".repeat(5000));
    let window = i.selected_frame.as_ref().unwrap().borrow().selected.clone();

    i.eval_str("(goto-char (point-min)) (scroll-up 1)").unwrap();
    // The terminal's continuation glyph occupies the last of its 80 cells.
    assert_eq!(window.borrow().start(), 79);
    assert_eq!(point(&i), 79);
}

#[test]
fn partial_width_window_honors_truncate_partial_width_windows() {
    let mut i = interp_with_frame("");
    i.eval_str("(setq-local truncate-lines nil truncate-partial-width-windows 1000)")
        .unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert(&"x".repeat(200));
    i.eval_str("(split-window-right)").unwrap();

    let grid = render_grid(&i, 80, 8);
    assert_eq!(grid.window_text_areas.len(), 2);
    for area in &grid.window_text_areas {
        let first_row = grid.rows[area.top]
            .chars()
            .skip(area.left)
            .take(area.width)
            .collect::<String>();
        let second_row = grid.rows[area.top + 1]
            .chars()
            .skip(area.left)
            .take(area.width)
            .collect::<String>();
        assert!(first_row.contains('x'));
        assert!(
            !second_row.contains('x'),
            "partial window wrapped: {second_row:?}"
        );
    }
}

#[test]
fn header_and_tab_lines_reserve_body_and_mode_line_rows() {
    let mut i = interp_with_frame("body\n");
    i.eval_str(
        "(setq-local tab-line-format \"TAB\"\
                     header-line-format \"HEADER\"\
                     mode-line-format \"MODE\")",
    )
    .unwrap();
    let frame = i.selected_frame.as_ref().unwrap().clone();
    let window_id = frame.borrow().selected.borrow().id;

    let grid = render_grid(&i, 20, 8);
    let area = grid
        .window_text_areas
        .iter()
        .find(|area| area.window_id == window_id)
        .unwrap();
    let mode_line = grid
        .mode_lines
        .iter()
        .find(|line| line.window_id == window_id)
        .unwrap();
    assert!(grid.rows[0].starts_with("TAB"));
    assert!(grid.rows[1].starts_with("HEADER"));
    assert_eq!(area.top, 2);
    assert_eq!(mode_line.row, area.top + area.rows);
}

#[test]
fn mode_line_m_is_empty_for_non_string_mode_name() {
    let mut i = interp_with_frame("x");
    i.eval_str("(setq-local mode-line-format \"%m\" mode-name '(\"Mode\" (:eval \"extra\")))")
        .unwrap();
    let window_id = i
        .selected_frame
        .as_ref()
        .unwrap()
        .borrow()
        .selected
        .borrow()
        .id;

    let grid = render_grid(&i, 40, 4);
    let mode_line = grid
        .mode_lines
        .iter()
        .find(|line| line.window_id == window_id)
        .unwrap();
    assert!(grid.rows[mode_line.row].trim().is_empty());
}

#[test]
fn wrapped_point_moving_to_earlier_visual_row_scrolls_back() {
    let mut i = interp_with_frame("");
    i.eval_str("(setq-local truncate-lines nil)").unwrap();
    i.current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .insert(&"x".repeat(5000));
    i.eval_str("(goto-char (point-max))").unwrap();

    let at_end = render_grid(&i, 12, 4);
    assert!(at_end.cursor.is_some());
    let window = i.selected_frame.as_ref().unwrap().borrow().selected.clone();
    assert!(window.borrow().start() > 0);

    i.eval_str("(beginning-of-line)").unwrap();
    let at_beginning = render_grid(&i, 12, 4);
    assert!(at_beginning.cursor.is_some());
    assert_eq!(window.borrow().start(), 0);
}

#[test]
fn isearch_extends_match_in_place_and_overlays_paint() {
    let mut i = interp_with_frame("xxx yyy xxx\n");
    let mut st = Isearch::new(&mut i, false, false);
    for c in "xxx".chars() {
        st.step(&mut i, c as i128);
    }
    // GNU semantics: each char re-searches from the match's
    // START (`isearch-other-end'), so the span grows in place.
    assert_eq!(st.spans, vec![(0, 0), (0, 1), (0, 2), (0, 3)]);
    assert_eq!(st.positions, vec![0, 1, 2, 3]);
    st.refresh_overlays(&mut i);
    let grid = render_grid(&i, 80, 24);
    // Current match 0..3 inverse (isearch), the second xxx at
    // 8..11 lazy-highlighted (underline).
    assert!(
        grid.attrs[0][..3].iter().all(|c| c.inverse),
        "{:?}",
        &grid.attrs[0][..4]
    );
    assert!(
        grid.attrs[0][8..11].iter().all(|c| c.underline),
        "{:?}",
        &grid.attrs[0][8..11]
    );
    assert!(!grid.attrs[0][4].inverse && !grid.attrs[0][4].underline);
}

#[test]
fn isearch_lazy_count_formats_prefix_suffix_and_binds_counts() {
    let mut i = interp_with_frame("foo foo foo\n");
    i.eval_str(
        r#"(setq isearch-lazy-count t
                 lazy-count-prefix-format "[%s of %s] "
                 lazy-count-suffix-format " <%s/%s>")"#,
    )
    .unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    for c in "foo".chars() {
        st.step(&mut i, c as i128);
    }
    st.refresh_overlays(&mut i);
    assert_eq!(st.label().0, "[1 of 3] I-search: foo <1/3>");

    st.step(&mut i, 19); // C-s → second occurrence
    st.refresh_overlays(&mut i);
    assert_eq!(st.label().0, "[2 of 3] I-search: foo <2/3>");
    i.eval_str(
        r#"(setq qa-isearch-lazy-count-values nil
               isearch-update-post-hook
               (lambda ()
                 (setq qa-isearch-lazy-count-values
                       (list isearch-lazy-count-current
                             isearch-lazy-count-total
                             isearch-lazy-count-invisible))))"#,
    )
    .unwrap();
    st.run_lisp_hook(&mut i, "isearch-update-post-hook");
    let count_values = i.eval_str("qa-isearch-lazy-count-values").unwrap();
    assert_eq!(i.prin1_to_string(&count_values), "(2 3 nil)");

    i.eval_str("(goto-char (point-max))").unwrap();
    let mut backward = Isearch::new(&mut i, true, false);
    for c in "foo".chars() {
        backward.step(&mut i, c as i128);
    }
    backward.refresh_overlays(&mut i);
    assert_eq!(backward.label().0, "[1 of 3] I-search backward: foo <1/3>");
    backward.run_lisp_hook(&mut i, "isearch-update-post-hook");
    let count_values = i.eval_str("qa-isearch-lazy-count-values").unwrap();
    assert_eq!(i.prin1_to_string(&count_values), "(3 3 nil)");
}

#[test]
fn isearch_lazy_highlight_uses_configured_match_limit() {
    let text = vec!["x ".repeat(10); 21].join("\n");
    let mut i = interp_with_frame(&text);
    i.eval_str("(setq lazy-highlight-initial-delay 0 lazy-highlight-interval 0 lazy-highlight-max-at-a-time nil)")
        .unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    st.step(&mut i, 'x' as i128);
    st.refresh_overlays(&mut i);
    assert!(
        st.lazy_ovs.len() > 200,
        "nil max-at-a-time should highlight all visible matches; got {}",
        st.lazy_ovs.len()
    );

    i.eval_str("(setq lazy-highlight-max-at-a-time 5)").unwrap();
    st.refresh_overlays(&mut i);
    assert_eq!(st.lazy_ovs.len(), 5);
}

#[test]
fn regexp_isearch_highlights_capture_groups_and_clears_their_overlays() {
    let mut i = interp_with_frame("foo-42bar\n");
    let mut st = Isearch::new(&mut i, false, true);
    for c in "foo-\\([0-9]+\\)\\([a-z]+\\)".chars() {
        st.step(&mut i, c as i128);
    }
    assert!(!st.failing, "regexp should match: {}", st.query);
    assert_eq!(st.spans.last(), Some(&(0, 9)));

    st.refresh_overlays(&mut i);
    let overlay_faces = i
        .eval_str(
            "(mapcar (lambda (ov)\
               (list (overlay-start ov) (overlay-end ov)\
                     (overlay-get ov 'face) (overlay-get ov 'priority)))\
             (overlays-in (point-min) (point-max)))",
        )
        .unwrap();
    assert_eq!(
        i.prin1_to_string(&overlay_faces),
        "((1 10 isearch 1001) (5 7 isearch-group-1 1002) (7 10 isearch-group-2 1002))"
    );

    i.eval_str("(setq search-highlight-submatches nil)")
        .unwrap();
    st.refresh_overlays(&mut i);
    let overlay_faces = i
        .eval_str(
            "(mapcar (lambda (ov) (overlay-get ov 'face))\
             (overlays-in (point-min) (point-max)))",
        )
        .unwrap();
    assert_eq!(i.prin1_to_string(&overlay_faces), "(isearch)");

    st.clear(&mut i);
    let overlays = i.eval_str("(overlays-in (point-min) (point-max))").unwrap();
    assert_eq!(i.prin1_to_string(&overlays), "nil");
}

#[test]
fn isearch_uses_search_default_mode_for_regexp_and_function_modes() {
    let mut i = isearch_interp("foo\n");

    i.eval_str("(setq search-default-mode t)").unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    assert!(st.regexp);
    for c in "f.*".chars() {
        st.step(&mut i, c as i128);
    }
    assert!(!st.failing, "regexp default should match foo");
    assert_eq!(st.spans.last(), Some(&(0, 3)));

    i.current_buffer_ref().unwrap().borrow_mut().set_point(0);
    i.eval_str(
        "(setq search-default-mode\
         (lambda (_string &optional lax) (if lax \"foo\" \"bar\")))",
    )
    .unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    assert!(!st.regexp);
    st.step(&mut i, 'x' as i128);
    assert!(!st.failing, "the regexp function should supply the pattern");
    assert_eq!(st.spans.last(), Some(&(0, 3)));

    i.current_buffer_ref().unwrap().borrow_mut().set_point(0);
    i.eval_str("(setq search-default-mode nil)").unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    assert!(!st.regexp);
    for c in "f.*".chars() {
        st.step(&mut i, c as i128);
    }
    assert!(st.failing, "nil default should keep literal search");
}

/// Interp whose current buffer holds `text`, point at start.
fn isearch_interp(text: &str) -> crate::lisp::Interp {
    let mut i = crate::lisp::Interp::new();
    let buf_id = i.create_buffer("s");
    i.set_current_buffer(buf_id);
    i.buffers.get(buf_id).unwrap().borrow_mut().insert(text);
    i.buffers.get(buf_id).unwrap().borrow_mut().set_point(0);
    i
}

fn point(i: &Interp) -> usize {
    i.current_buffer_ref().unwrap().borrow().point()
}

fn mouse_position(i: &Interp, character: usize) -> MousePosition {
    let buffer_id = i.current_buffer_ref().unwrap().borrow().id;
    MousePosition {
        buffer_id,
        buffer_position: character,
        utf16_offset: character,
        x: character as i128,
        y: 0,
        row: 0,
        column: character,
        window_id: None,
        area: None,
        mode_line_buffer_name: false,
        object: None,
        timestamp: 0,
    }
}

fn dispatch_test_keys(i: &mut Interp, codes: &[i128]) {
    let (frontend, _) = test_term(80, 25);
    let term = Rc::new(RefCell::new(frontend));
    let mut keys = Vec::new();
    let mut arg_mode = false;
    for &code in codes {
        super::dispatch_key(&term, i, code, &mut keys, &mut arg_mode).unwrap();
    }
}

#[test]
fn gui_text_input_applies_keyboard_translate_table() {
    let mut i = interp_with_frame("");
    i.eval_str("(setq current-input-method nil) (keyboard-translate ?a ?b)")
        .unwrap();
    let (frontend, _) = test_term(80, 25);
    let term = Rc::new(RefCell::new(frontend));
    let mut keys = Vec::new();
    let mut arg_mode = false;

    super::dispatch_text(&term, &mut i, "a", &mut keys, &mut arg_mode).unwrap();

    let text = i.eval_str("(buffer-string)").unwrap();
    assert_eq!(i.prin1_to_string(&text), "\"b\"");
}

#[test]
fn read_event_applies_extra_keyboard_modifiers() {
    let mut i = crate::lisp::Interp::new();
    i.minibuf_reader = Some(Rc::new(|_, _, _| {
        Ok(crate::lisp::eval::MinibufInput::Key('b' as i128))
    }));

    let event = i
        .eval_str("(let ((extra-keyboard-modifiers ?\\C-a)) (read-event))")
        .unwrap();
    assert_eq!(i.prin1_to_string(&event), "2");
}

#[test]
fn gui_command_dispatch_applies_input_and_key_translation_maps() {
    for map in ["input-decode-map", "key-translation-map"] {
        let mut i = interp_with_frame("");
        i.eval_str(&format!(
            "(setq-local current-input-method \"qa-input-method\") \
             (setq-local input-method-function (lambda (_) (list ?z))) \
             (define-key {map} (kbd \"C-c a\") (kbd \"C-c b\")) \
             (define-key global-map (kbd \"C-c b\") \
               (lambda () (interactive) (insert \"translated\")))"
        ))
        .unwrap();
        let (frontend, _) = test_term(80, 25);
        let term = Rc::new(RefCell::new(frontend));
        let mut keys = Vec::new();
        let mut arg_mode = false;
        super::dispatch_key(&term, &mut i, 3, &mut keys, &mut arg_mode).unwrap();
        super::dispatch_text(&term, &mut i, "a", &mut keys, &mut arg_mode).unwrap();

        let text = i.eval_str("(buffer-string)").unwrap();
        assert_eq!(i.prin1_to_string(&text), "\"translated\"");
    }
}

#[test]
fn gui_command_dispatch_applies_function_key_map() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(define-key global-map [backtab] \
         (lambda () (interactive) (insert \"backtab\")))",
    )
    .unwrap();

    dispatch_test_keys(&mut i, &[crate::editor::event_code_for("S-tab")]);

    let text = i.eval_str("(buffer-string)").unwrap();
    assert_eq!(i.prin1_to_string(&text), "\"backtab\"");
}

fn dispatch_test_mouse(i: &mut Interp, mouse: MouseInput) {
    let (frontend, _) = test_term(80, 25);
    let term = Rc::new(RefCell::new(frontend));
    let mut keys = Vec::new();
    let mut arg_mode = false;
    dispatch_mouse(&term, i, mouse, &mut keys, &mut arg_mode).unwrap();
}

#[test]
fn mouse_click_moves_point_to_hit_tested_position() {
    let mut i = interp_with_frame("alpha beta\n");
    i.eval_str("(require 'mouse) (setq mouse-1-click-follows-link nil)")
        .unwrap();
    let position = mouse_position(&i, 7);
    dispatch_test_mouse(
        &mut i,
        MouseInput {
            dragged: false,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: 0,
            start: position,
            end: position,
        },
    );
    assert_eq!(point(&i), 7);
}

#[test]
fn double_and_triple_mouse_clicks_select_word_and_line() {
    let mut double = interp_with_frame("alpha beta\nsecond line\n");
    double
        .eval_str("(require 'mouse) (setq mouse-1-click-follows-link nil)")
        .unwrap();
    let position = mouse_position(&double, 2);
    dispatch_test_mouse(
        &mut double,
        MouseInput {
            dragged: false,
            button: MouseButton::Left,
            click_count: 2,
            modifiers: 0,
            start: position,
            end: position,
        },
    );
    let selected = double
        .eval_str("(buffer-substring-no-properties (region-beginning) (region-end))")
        .unwrap();
    assert_eq!(double.prin1_to_string(&selected), "\"alpha\"");

    let mut triple = interp_with_frame("alpha beta\nsecond line\n");
    triple
        .eval_str("(require 'mouse) (setq mouse-1-click-follows-link nil)")
        .unwrap();
    let position = mouse_position(&triple, 2);
    dispatch_test_mouse(
        &mut triple,
        MouseInput {
            dragged: false,
            button: MouseButton::Left,
            click_count: 3,
            modifiers: 0,
            start: position,
            end: position,
        },
    );
    let selected = triple
        .eval_str("(buffer-substring-no-properties (region-beginning) (region-end))")
        .unwrap();
    assert!(
        triple
            .prin1_to_string(&selected)
            .starts_with("\"alpha beta")
    );
    assert!(!triple.prin1_to_string(&selected).contains("second"));

    let mut drag = interp_with_frame("alpha beta\n");
    drag.eval_str("(require 'mouse)").unwrap();
    let start = mouse_position(&drag, 1);
    let end = mouse_position(&drag, 7);
    dispatch_test_mouse(
        &mut drag,
        MouseInput {
            dragged: false,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: 0,
            start,
            end,
        },
    );
    let selected = drag
        .eval_str("(buffer-substring-no-properties (region-beginning) (region-end))")
        .unwrap();
    assert_eq!(drag.prin1_to_string(&selected), "\"lpha b\"");
}

#[test]
fn mouse_1_link_click_translates_to_mouse_2_at_the_same_position() {
    let mut i = interp_with_frame("link body\n");
    i.eval_str(
        r#"
        (require 'mouse)
        (setq mouse-1-click-follows-link t qa-mouse-link-followed nil)
        (put-text-property 1 5 'follow-link t)
        (define-key global-map [mouse-2]
          (lambda (event) (interactive "e") (setq qa-mouse-link-followed 'global)))
        (let ((map (make-sparse-keymap)))
          (define-key map [mouse-2]
            (lambda (event) (interactive "e") (setq qa-mouse-link-followed 'local)))
          (put-text-property 1 5 'keymap map))
    "#,
    )
    .unwrap();
    let position = mouse_position(&i, 2);
    let mut keys = Vec::new();
    let mut arg_mode = false;
    dispatch_mouse_down(
        &mut i,
        MouseInput {
            dragged: false,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: 0,
            start: position,
            end: position,
        },
        &mut keys,
        &mut arg_mode,
    )
    .unwrap();
    dispatch_test_mouse(
        &mut i,
        MouseInput {
            dragged: false,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: 0,
            start: position,
            end: position,
        },
    );
    let followed = i.eval_str("qa-mouse-link-followed").unwrap();
    assert_eq!(i.prin1_to_string(&followed), "local");
}

#[test]
fn isearch_chars_move_point_to_match() {
    let mut i = isearch_interp("one two one\n");
    let mut st = Isearch::new(&mut i, false, false);
    assert!(matches!(
        st.step(&mut i, 't' as i128),
        IsearchAction::Continue
    ));
    assert!(matches!(
        st.step(&mut i, 'w' as i128),
        IsearchAction::Continue
    ));
    assert!(matches!(
        st.step(&mut i, 'o' as i128),
        IsearchAction::Continue
    ));
    // "two" ends at index 7.
    assert_eq!(point(&i), 7);
    assert!(!st.failing);
    assert!(st.label().0.contains("I-search: two"));
}

#[test]
fn isearch_del_after_failed_extension_restores_the_last_successful_match() {
    let mut i = isearch_interp("foo\n");
    let mut st = Isearch::new(&mut i, false, false);
    for c in "fo".chars() {
        st.step(&mut i, c as i128);
    }
    let successful_point = point(&i);
    let successful_span = *st.spans.last().unwrap();
    assert_eq!(successful_span, (0, 2));

    st.step(&mut i, 'z' as i128);
    assert!(st.failing);
    st.step(&mut i, 127); // DEL removes only the failing input character.

    assert_eq!(st.query, "fo");
    assert!(!st.failing);
    assert_eq!(point(&i), successful_point);
    assert_eq!(st.spans.last(), Some(&successful_span));
}

#[test]
fn isearch_meta_control_d_deletes_query_char_without_exiting() {
    let mut i = isearch_interp("needle\n");
    let mut st = Isearch::new(&mut i, false, false);
    for c in "needle".chars() {
        st.step(&mut i, c as i128);
    }

    // C-M-d is folded to M-^D before it reaches the shared I-search loop.
    assert!(matches!(
        st.step(&mut i, CHAR_META | 4),
        IsearchAction::Continue
    ));
    assert_eq!(st.query, "needl");
    assert!(!st.failing);
    assert_eq!(point(&i), 5);
    assert!(matches!(st.step(&mut i, 127), IsearchAction::Continue));
    assert_eq!(st.query, "needle");
    assert_eq!(point(&i), 6);

    i.eval_str("(setq search-ring '(\"new query\") search-ring-yank-pointer nil)").unwrap();
    assert!(matches!(st.step(&mut i, CHAR_META | 'p' as i128), IsearchAction::Continue));
    assert_eq!(st.query, "new query");
    assert!(matches!(st.step(&mut i, 127), IsearchAction::Continue));
    assert_eq!(st.query, "needle");
    assert_eq!(point(&i), 6);
}

#[test]
fn isearch_cq_quotes_control_s_and_keeps_search_active() {
    let mut i = isearch_interp("\u{13}text\n");
    let mut st = Isearch::new(&mut i, false, false);

    assert!(matches!(st.step(&mut i, 17), IsearchAction::Continue));
    assert!(matches!(st.step(&mut i, 19), IsearchAction::Continue));
    assert_eq!(st.query, "\u{13}");
    assert!(!st.failing);
    assert_eq!(point(&i), 1);

    i.eval_str(
        "(setq kill-ring '(\"text\") kill-ring-yank-pointer kill-ring)
         (define-key isearch-mode-map (kbd \"C-q\") #'isearch-yank-kill)
         (define-key isearch-mode-map (kbd \"C-y\") #'isearch-quote-char)",
    ).unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    assert!(matches!(st.step(&mut i, 17), IsearchAction::Continue));
    assert_eq!(st.query, "text");
    assert!(matches!(st.step(&mut i, 25), IsearchAction::Continue));
    assert!(matches!(st.step(&mut i, 19), IsearchAction::Continue));
    assert_eq!(st.query, "text\u{13}");

    i.eval_str(
        "(goto-char (point-min))
         (setq kill-ring '(\"text\" \"ex\") kill-ring-yank-pointer kill-ring)
         (define-key isearch-mode-map \"v\" #'isearch-yank-kill)
         (define-key isearch-mode-map \"b\" #'isearch-yank-pop-only)",
    ).unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    assert!(matches!(st.step(&mut i, 'v' as i128), IsearchAction::Continue));
    assert_eq!(st.query, "text");
    assert!(matches!(st.step(&mut i, 'b' as i128), IsearchAction::Continue));
    assert_eq!(st.query, "ex");

    i.eval_str(
        "(erase-buffer)
         (insert \"ééééx\\023\\023\")
         (goto-char (point-min))
         (setq isearch-allow-prefix t)
         (define-key isearch-mode-map (kbd \"C-q\") #'isearch-quote-char)",
    ).unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    for key in [21, 'é' as i128, 'x' as i128, CHAR_META | '2' as i128, 17, 19] {
        assert!(matches!(st.step(&mut i, key), IsearchAction::Continue));
    }
    assert_eq!(st.query, "ééééx\u{13}\u{13}");
    assert_eq!(point(&i), 7);
    assert!(!st.failing);
}

#[test]
fn isearch_input_method_keys_keep_search_active_and_transient_is_one_shot() {
    let mut i = isearch_interp("x\n");
    i.eval_str(
        r#"
        (setq current-input-method nil
              qa-isearch-toggle-input-method nil
              qa-isearch-specified-input-method nil
              qa-isearch-transient-input-method nil)
        (defun isearch-toggle-input-method ()
          (setq qa-isearch-toggle-input-method t))
        (defun isearch-toggle-specified-input-method ()
          (setq qa-isearch-specified-input-method t))
        (defun isearch-transient-input-method ()
          (setq qa-isearch-transient-input-method t
                current-transient-input-method t))
        (defun deactivate-transient-input-method ()
          (setq current-transient-input-method nil))
        "#,
    )
    .unwrap();
    let mut st = Isearch::new(&mut i, false, false);

    assert!(matches!(st.step(&mut i, 28), IsearchAction::Continue));
    assert!(matches!(st.step(&mut i, 30), IsearchAction::Continue));
    assert!(matches!(st.step(&mut i, 24), IsearchAction::Continue));
    assert!(matches!(
        st.step(&mut i, '\\' as i128),
        IsearchAction::Continue
    ));
    assert!(matches!(
        st.step(&mut i, 'x' as i128),
        IsearchAction::Continue
    ));

    assert_eq!(st.query, "x");
    assert_eq!(point(&i), 1);
    assert!(
        i.eval_str("qa-isearch-toggle-input-method")
            .unwrap()
            .truthy()
    );
    assert!(
        i.eval_str("qa-isearch-specified-input-method")
            .unwrap()
            .truthy()
    );
    assert!(
        i.eval_str("qa-isearch-transient-input-method")
            .unwrap()
            .truthy()
    );
    assert!(
        !i.eval_str("current-transient-input-method")
            .unwrap()
            .truthy()
    );
    i.eval_str(
        r#"(defvar qa-isearch-input-keys nil)
           (defun qa-isearch-input-binding ()
             (interactive)
             (push (this-single-command-keys) qa-isearch-input-keys))
           (define-key isearch-mode-map (kbd "C-\\") #'qa-isearch-input-binding)
           (define-key isearch-mode-map (kbd "C-x \\") #'qa-isearch-input-binding)"#,
    ).unwrap();
    assert!(matches!(st.step(&mut i, 28), IsearchAction::Continue));
    assert!(matches!(st.step(&mut i, 24), IsearchAction::Continue));
    assert!(matches!(st.step(&mut i, '\\' as i128), IsearchAction::Continue));
    assert!(i.eval_str("(equal qa-isearch-input-keys '([24 92] [28]))").unwrap().truthy());
    assert_eq!(st.query, "x");

    i.eval_str(
        r#"(erase-buffer)
           (insert "日🙂")
           (goto-char (point-min))
           (defun read-char-by-name (&rest _) ?日)
           (provide 'emoji)
           (defun emoji--init () nil)
           (defun emoji--read-emoji () '("🙂"))"#,
    ).unwrap();
    let mut st = Isearch::new(&mut i, false, false);
    for key in [24, 56, 13, 24, 56, 101, 13] {
        assert!(matches!(st.step(&mut i, key), IsearchAction::Continue));
    }
    assert_eq!(st.query, "日🙂");
    assert_eq!(point(&i), 2);
    i.eval_str(r#"(define-key isearch-mode-map "\C-x8\r" #'qa-isearch-input-binding)"#).unwrap();
    for key in [24, 56, 13] {
        assert!(matches!(st.step(&mut i, key), IsearchAction::Continue));
    }
    assert!(i.eval_str("(equal (car qa-isearch-input-keys) [24 56 13])").unwrap().truthy());
    assert_eq!(st.query, "日🙂");
}

#[test]
fn isearch_query_replace_receives_active_query_and_regexp_mode() {
    for regexp in [false, true] {
        let mut i = interp_with_frame("foo foo\n");
        i.eval_str(
            r#"
            (setq isearch-allow-prefix t)
            (defun isearch-query-replace (&optional arg)
              (setq qa-isearch-query isearch-string
                    qa-isearch-regexp isearch-regexp
                    qa-isearch-prefix arg
                    qa-isearch-replacement 'literal))
            (defun isearch-query-replace-regexp (&optional arg)
              (setq qa-isearch-query isearch-string
                    qa-isearch-regexp isearch-regexp
                    qa-isearch-prefix arg
                    qa-isearch-replacement 'regexp))
            "#,
        )
        .unwrap();
        if regexp {
            i.eval_str("(define-key isearch-mode-map (kbd \"M-%\") #'isearch-query-replace-regexp)")
                .unwrap();
        }
        for (prefix, expected) in [
            (&[][..], "nil"),
            (&[21][..], "(4)"),
            (&[21, '-' as i128][..], "-"),
            (&[21, '3' as i128][..], "3"),
        ] {
            i.eval_str("(goto-char (point-min))").unwrap();
            let (mut term, _) = test_term(80, 24);
            term.pending = std::iter::once(CHAR_META | '%' as i128)
                .chain(prefix.iter().rev().copied())
                .chain(['o' as i128, 'o' as i128, 'f' as i128])
                .collect();
            let term = Rc::new(RefCell::new(term));

            super::isearch_loop(&term, &mut i, false, regexp).unwrap();

            let query = i.eval_str("qa-isearch-query").unwrap();
            assert_eq!(i.prin1_to_string(&query), "\"foo\"");
            assert_eq!(i.eval_str("qa-isearch-regexp").unwrap().truthy(), regexp);
            let command = i.eval_str("qa-isearch-replacement").unwrap();
            assert_eq!(i.prin1_to_string(&command), if regexp { "regexp" } else { "literal" });
            let argument = i.eval_str("qa-isearch-prefix").unwrap();
            assert_eq!(i.prin1_to_string(&argument), expected);
        }
    }
}

#[test]
fn isearch_meta_s_o_passes_current_query_to_occur() {
    let mut i = interp_with_frame("foo foo\n");
    i.eval_str(
        r#"
        (setq qa-isearch-occur-pattern nil)
        (defun occur (pattern &optional nlines)
          (setq qa-isearch-occur-pattern pattern))
        "#,
    )
    .unwrap();
    let (mut term, _) = test_term(80, 24);
    term.pending = vec![
        'o' as i128,
        CHAR_META | 's' as i128,
        'o' as i128,
        'o' as i128,
        'f' as i128,
    ];
    let term = Rc::new(RefCell::new(term));

    super::isearch_loop(&term, &mut i, false, false).unwrap();

    let pattern = i.eval_str("qa-isearch-occur-pattern").unwrap();
    assert_eq!(i.prin1_to_string(&pattern), "\"foo\"");

    i.eval_str("(goto-char (point-min)) (define-key isearch-mode-map (kbd \"M-s o\") #'isearch-highlight-lines-matching-regexp)")
        .unwrap();
    let mut search = Isearch::new(&mut i, false, false);
    for key in ['f' as i128, 'o' as i128, 'o' as i128, CHAR_META | 's' as i128] {
        assert!(matches!(search.step(&mut i, key), IsearchAction::Continue));
    }
    assert!(matches!(search.step(&mut i, 'o' as i128),
        IsearchAction::Highlight(pattern, true) if pattern == "foo"));
    assert!(matches!(search.step(&mut i, CHAR_META | 's' as i128), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, 'h' as i128), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, 'r' as i128),
        IsearchAction::Highlight(pattern, false) if pattern == "foo"));
    assert!(matches!(search.step(&mut i, CHAR_META | 's' as i128), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, 'r' as i128), IsearchAction::Continue));
    assert!(search.regexp);
    i.eval_str("(define-key isearch-mode-map (kbd \"M-s w\") #'isearch-toggle-regexp)")
        .unwrap();
    assert!(matches!(search.step(&mut i, CHAR_META | 's' as i128), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, 'w' as i128), IsearchAction::Continue));
    assert!(!search.regexp);
}

#[test]
fn isearch_repeat_keys_reuse_previous_search_string_in_both_directions() {
    let mut forward = isearch_interp("foo x foo\n");
    forward.eval_str("(setq search-ring '(\"foo\"))").unwrap();
    forward
        .current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .set_point(4);
    let mut forward_state = Isearch::new(&mut forward, false, false);
    assert!(matches!(
        forward_state.step(&mut forward, 19),
        IsearchAction::Continue
    ));
    assert_eq!(forward_state.query, "foo");
    assert_eq!(forward_state.spans.last(), Some(&(6, 9)));
    assert_eq!(point(&forward), 9);

    let mut backward = isearch_interp("foo x foo\n");
    backward.eval_str("(setq search-ring '(\"foo\"))").unwrap();
    backward
        .current_buffer_ref()
        .unwrap()
        .borrow_mut()
        .set_point(9);
    let mut backward_state = Isearch::new(&mut backward, true, false);
    assert!(matches!(
        backward_state.step(&mut backward, 18),
        IsearchAction::Continue
    ));
    assert_eq!(backward_state.query, "foo");
    assert_eq!(backward_state.spans.last(), Some(&(6, 9)));
    assert_eq!(point(&backward), 6);
}

#[test]
fn isearch_cs_repeats_and_del_unwinds() {
    let mut i = isearch_interp("aa aa\n");
    let mut st = Isearch::new(&mut i, false, false);
    st.step(&mut i, 'a' as i128);
    assert_eq!(point(&i), 1);
    for end in [2, 4, 5] {
        st.step(&mut i, 19);
        assert_eq!(point(&i), end);
        assert!(!st.failing);
    }
    st.step(&mut i, 19);
    assert!(st.failing);
    for end in [5, 4, 2, 1] {
        st.step(&mut i, 127);
        assert_eq!(point(&i), end);
        assert!(!st.failing);
    }
}

#[test]
fn isearch_repeat_advances_after_an_empty_match() {
    let mut i = isearch_interp("x\ny");
    let mut st = Isearch::new(&mut i, false, true);
    st.step(&mut i, '^' as i128);
    assert_eq!(point(&i), 0);
    st.step(&mut i, 19);
    assert_eq!(point(&i), 2);
    st.step(&mut i, 19);
    assert!(st.failing);
}

#[test]
fn isearch_repeat_after_failure_wraps_to_the_start() {
    let mut i = isearch_interp("foo x foo\n");
    let mut st = Isearch::new(&mut i, false, false);
    for c in "foo".chars() {
        st.step(&mut i, c as i128);
    }
    st.step(&mut i, 19); // C-s → second occurrence
    assert_eq!(point(&i), 9);
    st.step(&mut i, 19); // no further occurrence → failing
    assert!(st.failing);

    st.step(&mut i, 19); // C-s from failure wraps to the first occurrence
    assert!(!st.failing);
    assert_eq!(point(&i), 3);
    assert_eq!(st.spans.last(), Some(&(0, 3)));
    assert!(st.label().0.starts_with("Wrapped I-search: foo"));

    i.current_buffer_ref().unwrap().borrow_mut().set_point(10);
    let mut backward = Isearch::new(&mut i, true, false);
    for c in "foo".chars() {
        backward.step(&mut i, c as i128);
    }
    backward.step(&mut i, 18); // C-r → first occurrence
    assert_eq!(point(&i), 0);
    backward.step(&mut i, 18); // no earlier occurrence → failing
    assert!(backward.failing);

    backward.step(&mut i, 18); // C-r from failure wraps to the last occurrence
    assert!(!backward.failing);
    assert_eq!(point(&i), 6);
    assert_eq!(backward.spans.last(), Some(&(6, 9)));
    assert!(
        backward
            .label()
            .0
            .starts_with("Wrapped I-search backward: foo")
    );
}

#[test]
fn isearch_cg_restores_entry() {
    let mut i = isearch_interp("xx yy\n");
    let mut st = Isearch::new(&mut i, false, false);
    st.step(&mut i, 'y' as i128);
    assert!(point(&i) > 0);
    assert!(matches!(st.step(&mut i, 7), IsearchAction::Abort));
    assert_eq!(point(&i), 0);
}

#[test]
fn isearch_cg_after_failed_extension_discards_suffix_before_abort() {
    let mut i = isearch_interp("foo\n");
    let mut st = Isearch::new(&mut i, false, false);
    for c in "foz".chars() {
        st.step(&mut i, c as i128);
    }
    assert!(st.failing);

    assert!(matches!(st.step(&mut i, 7), IsearchAction::Continue));
    assert_eq!(st.query, "fo");
    assert!(!st.failing);
    assert_eq!(point(&i), 2);
    assert_eq!(st.spans.last(), Some(&(0, 2)));

    assert!(matches!(st.step(&mut i, 7), IsearchAction::Abort));
    assert_eq!(point(&i), 0);
}

#[test]
fn isearch_ret_sets_mark() {
    let mut i = isearch_interp("xx yy\n");
    let mut st = Isearch::new(&mut i, false, false);
    st.step(&mut i, 'y' as i128);
    assert!(matches!(st.step(&mut i, 13), IsearchAction::Done));
    let b = i.current_buffer_ref().unwrap();
    let bb = b.borrow();
    assert_eq!(bb.mark_position(), Some(0));
    assert!(bb.point() > 0);
}

#[test]
fn isearch_backward_searches_backward() {
    let mut i = isearch_interp("aa bb aa\n");
    // Point at end.
    i.current_buffer_ref().unwrap().borrow_mut().set_point(8);
    let mut st = Isearch::new(&mut i, true, false);
    st.step(&mut i, 'a' as i128);
    // Backward match puts point at match start (index 7).
    assert_eq!(point(&i), 7);
    assert!(st.label().0.contains("backward"));
}

#[test]
fn isearch_direction_change_applies_to_later_query_extensions() {
    let mut i = isearch_interp("foox foo\n");
    let mut st = Isearch::new(&mut i, false, false);
    for c in "foo".chars() {
        st.step(&mut i, c as i128);
    }
    st.step(&mut i, 19); // C-s → second occurrence
    assert_eq!(st.spans.last(), Some(&(5, 8)));

    st.step(&mut i, 18); // C-r changes the active direction
    assert!(st.backward);
    assert!(st.label().0.contains("I-search backward"));
    st.step(&mut i, 'x' as i128);

    assert_eq!(st.query, "foox");
    assert!(!st.failing);
    assert_eq!(point(&i), 0);
    assert_eq!(st.spans.last(), Some(&(0, 4)));
}

#[test]
fn isearch_other_key_redispatches() {
    let mut i = isearch_interp("text\n");
    let mut st = Isearch::new(&mut i, false, false);
    st.step(&mut i, 'x' as i128);
    assert!(matches!(st.step(&mut i, 24), IsearchAction::Continue));
    match st.step(&mut i, 19) {
        IsearchAction::ReDispatch(keys) => assert_eq!(keys, [24, 19]),
        _ => panic!("C-x C-s should re-dispatch as a complete sequence"),
    }
}

#[test]
fn isearch_failing_then_empty_query() {
    let mut i = isearch_interp("abc\n");
    let mut st = Isearch::new(&mut i, false, false);
    st.step(&mut i, 'z' as i128);
    st.step(&mut i, 'z' as i128);
    assert!(st.failing);
    assert!(st.label().0.starts_with("Failing"));
    st.step(&mut i, 127); // DEL pops one char
    st.step(&mut i, 127);
    assert_eq!(st.query, "");
}

// ---------- key translation ----------

#[test]
fn modified_named_keys_round_trip_without_hashing_the_prefix() {
    use crate::editor::{event_code_for, key_name_for};
    let left = event_code_for("left") | CHAR_CTL | CHAR_META;
    assert_eq!(event_code_for("M-C-left"), left);
    assert_eq!(event_code_for("C-M-left"), left);
    assert_eq!(key_name_for(left).as_deref(), Some("C-M-left"));
    assert_eq!(crate::editor::describe_key(left), "C-M-<left>");
    // These names have identical initial hash slots. Modifier handling
    // must preserve the existing collision resolution for base names.
    let dp = event_code_for("dp");
    let f2 = event_code_for("f2");
    assert_ne!(dp, f2);
    assert_eq!(event_code_for("C-dp"), dp | CHAR_CTL);
    assert_eq!(event_code_for("C-f2"), f2 | CHAR_CTL);
    assert_eq!(key_name_for(dp | CHAR_CTL).as_deref(), Some("C-dp"));
    assert_eq!(key_name_for(f2 | CHAR_CTL).as_deref(), Some("C-f2"));
}

// ---------- input loops ----------

/// An Interp whose current buffer is a minibuffer that already
/// holds `prompt` (what `minibuf_read' leaves for the reader):
/// the prompt, the local map, the `exit' catch, and the prompt
/// stack entry `minibuf_contents' reads.
fn interp_with_minibuffer(prompt: &str) -> crate::lisp::Interp {
    let mut i = crate::lisp::Interp::new();
    let mb = i.create_buffer(" *Minibuf-1*");
    let map = i
        .intern_soft("minibuffer-local-map")
        .map(|id| i.symbol_value(id))
        .unwrap_or(Value::Nil);
    let km = i.q("local-keymap");
    {
        let b = i.buffers.get(mb).unwrap();
        let mut bb = b.borrow_mut();
        bb.insert(prompt);
        bb.locals.insert(km, map);
    }
    i.set_current_buffer(mb);
    i.minibuf_prompts.push(prompt.into());
    i.minibuf_level = 1;
    i.minibuf_catching_exit = true;
    let exit_sym = Value::Sym(i.q("exit"));
    i.catch_tags.push(exit_sym);
    i
}

#[test]
fn minibuf_loop_reads_text() {
    let (t, _out) = test_term(20, 5);
    let term = Rc::new(RefCell::new(t));
    for k in [b'a' as i128, b'b' as i128, 13] {
        term.borrow_mut().unread(k);
    }
    // pending is a stack — reverse order.
    term.borrow_mut().pending.reverse();
    let mut i = interp_with_minibuffer("P: ");
    match minibuf_loop(
        &term,
        &mut i,
        &crate::lisp::text::EmacsText::from("P: "),
        false,
    ) {
        Ok(crate::lisp::eval::MinibufInput::Text(s)) => assert_eq!(s, "ab"),
        other => panic!("expected Text, got {:?}", other.map(|_| ())),
    }
    // The typed text lives in the minibuffer buffer.
    let b = i.current_buffer_ref().unwrap();
    assert_eq!(b.borrow().text.text(), "P: ab");
}

#[test]
fn minibuf_loop_del_and_cg() {
    let (t, _out) = test_term(20, 5);
    let term = Rc::new(RefCell::new(t));
    // type 'x', DEL, then C-g abort.
    for k in [b'x' as i128, 127, 7] {
        term.borrow_mut().unread(k);
    }
    term.borrow_mut().pending.reverse();
    let mut i = interp_with_minibuffer("");
    // GNU: `abort-minibuffers' throws `exit' with a function that
    // signals `minibuffer-quit' after unwind.
    match minibuf_loop(
        &term,
        &mut i,
        &crate::lisp::text::EmacsText::from(""),
        false,
    ) {
        Ok(crate::lisp::eval::MinibufInput::Call(f)) => {
            let r = i.apply(&f, vec![]);
            assert!(
                matches!(r, Err(crate::lisp::Flow::Signal(..))),
                "expected minibuffer-quit signal, got {:?}",
                r.map(|_| ())
            );
        }
        other => panic!("expected Call, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn minibuf_loop_icomplete_exhibits() {
    // GNU icomplete: `icomplete-minibuffer-setup' runs via
    // `minibuffer-setup-hook' inside `minibuf_read', installing a
    // buffer-local `post-command-hook' that exhibits completion
    // prospects through an overlay `after-string'.
    let (t, out) = test_term(40, 5);
    let term = Rc::new(RefCell::new(t));
    for k in [b'a' as i128, 13] {
        term.borrow_mut().unread(k);
    }
    term.borrow_mut().pending.reverse();
    let mut i = crate::lisp::Interp::new();
    i.eval_str("(require 'icomplete) (icomplete-mode 1)")
        .unwrap();
    // `completing-read''s dynamic context (the specbind f_completing_read
    // installs around minibuf_read).
    let mark = i.specbind_depth();
    let mct = i.q("minibuffer-completion-table");
    let table = i.eval_str("(list \"alpha\" \"alpine\" \"beta\")").unwrap();
    let _ = i.specbind(mct, table);
    let t2 = term.clone();
    i.minibuf_reader = Some(Rc::new(move |interp, prompt, single| {
        minibuf_loop(&t2, interp, prompt, single)
    }));
    let r = i.minibuf_read("Pick: ", Default::default());
    let _ = i.unbind_to(mark);
    assert_eq!(r.unwrap(), "a");
    let drawn = String::from_utf8_lossy(&out.borrow()).into_owned();
    // GNU renders `a[lp]{ha | ine}' for input `a' against
    // (alpha alpine beta): [lp] is the common completion,
    // {ha | ine} the remaining prospects.
    assert!(
        drawn.contains("a[lp]{ha | ine}"),
        "expected prospects in echo, got: {drawn:?}"
    );
}

#[test]
fn minibuf_loop_fido_ret() {
    // fido-mode: RET runs `icomplete-fido-ret' →
    // `icomplete-force-complete-and-exit' → completes to the
    // first flex-sorted match and exits with it.
    let (t, out) = test_term(40, 5);
    let term = Rc::new(RefCell::new(t));
    for k in [b'a' as i128, b'p' as i128, 13] {
        term.borrow_mut().unread(k);
    }
    term.borrow_mut().pending.reverse();
    let mut i = crate::lisp::Interp::new();
    i.eval_str("(require 'icomplete) (fido-mode 1)").unwrap();
    let mark = i.specbind_depth();
    let mct = i.q("minibuffer-completion-table");
    let table = i.eval_str("(list \"alpha\" \"alpine\" \"beta\")").unwrap();
    let _ = i.specbind(mct, table);
    let t2 = term.clone();
    i.minibuf_reader = Some(Rc::new(move |interp, prompt, single| {
        minibuf_loop(&t2, interp, prompt, single)
    }));
    let r = i.minibuf_read("Pick: ", Default::default());
    let _ = i.unbind_to(mark);
    let got = match r {
        Ok(v) => v,
        Err(f) => {
            let d = match &f {
                crate::lisp::error::Flow::Signal(signal) => format!(
                    "signal {} {}",
                    i.prin1_to_string(&signal.symbol()),
                    i.prin1_to_string(&signal.data())
                ),
                other => format!("{other:?}"),
            };
            let msgs = i
                .buffers
                .by_name("*Messages*")
                .and_then(|id| i.buffers.get(id))
                .map(|b| {
                    let t = b.borrow().text.text();
                    t.chars()
                        .rev()
                        .take(800)
                        .collect::<crate::lisp::text::EmacsText>()
                        .chars()
                        .rev()
                        .collect::<crate::lisp::text::EmacsText>()
                })
                .unwrap_or_default();
            panic!(
                "minibuf_read failed: {d}\necho: {}\nmessages-tail: {msgs}",
                String::from_utf8_lossy(&out.borrow())
            );
        }
    };
    assert!(
        got == "alpha" || got == "alpine",
        "expected flex match, got: {got:?}"
    );
    let drawn = String::from_utf8_lossy(&out.borrow()).into_owned();
    // fido shows full prospect names: `ap{alpha | alpine}'.
    assert!(drawn.contains("ap{alpha | alpine}"), "echo: {drawn:?}");
}

#[test]
fn minibuf_loop_icomplete_vertical() {
    // icomplete-vertical-mode renders prospects one-per-line via
    // `icomplete--render-vertical' (exercises the loop rewrites).
    let (t, out) = test_term(40, 8);
    let term = Rc::new(RefCell::new(t));
    for k in [b'a' as i128, 13] {
        term.borrow_mut().unread(k);
    }
    term.borrow_mut().pending.reverse();
    let mut i = crate::lisp::Interp::new();
    i.eval_str("(require 'icomplete) (icomplete-mode 1) (icomplete-vertical-mode 1)")
        .unwrap();
    let mark = i.specbind_depth();
    let mct = i.q("minibuffer-completion-table");
    let table = i.eval_str("(list \"alpha\" \"alpine\" \"beta\")").unwrap();
    let _ = i.specbind(mct, table);
    let t2 = term.clone();
    i.minibuf_reader = Some(Rc::new(move |interp, prompt, single| {
        minibuf_loop(&t2, interp, prompt, single)
    }));
    let r = i.minibuf_read("Pick: ", Default::default());
    let _ = i.unbind_to(mark);
    assert_eq!(r.unwrap(), "a");
    let drawn = String::from_utf8_lossy(&out.borrow()).into_owned();
    // Vertical layout: each prospect on its own line.
    assert!(
        drawn.contains("alpha") || drawn.contains("alpine"),
        "echo: {drawn:?}, messages: {:?}",
        i.eval_str("(with-current-buffer \"*Messages*\" (buffer-string))")
    );
}

#[test]
fn minibuf_loop_mb_depth_nested() {
    // GNU mb-depth: `minibuffer-depth-setup' (on
    // `minibuffer-setup-hook') puts a `[N] ' `before-string'
    // overlay on the prompt when `minibuffer-depth' > 1.
    let (t, _out) = test_term(30, 5);
    let term = Rc::new(RefCell::new(t));
    for k in [b'a' as i128, 13] {
        term.borrow_mut().unread(k);
    }
    term.borrow_mut().pending.reverse();
    let mut i = crate::lisp::Interp::new();
    i.eval_str(
        "(require 'mb-depth)
             (minibuffer-depth-indicate-mode 1)
             (defvar mb-probe-depth nil)
             (defvar mb-probe-ind nil)
             ;; Record depth + the indicator overlay inside the
             ;; nested read (appended so it runs after
             ;; `minibuffer-depth-setup').
             (add-hook 'minibuffer-setup-hook
                       (lambda ()
                         (setq mb-probe-depth (minibuffer-depth))
                         (dolist (ov (overlays-in (point-min) (point-max)))
                           (let ((s (overlay-get ov 'before-string)))
                             (when s (setq mb-probe-ind s)))))
                       t)
             ;; One-shot: fire a nested read from inside the outer
             ;; read's command loop (GNU reaches this via e.g. M-x
             ;; in the minibuffer).
             (defun mb-probe-cmd ()
               (remove-hook 'post-command-hook #'mb-probe-cmd)
               (let ((enable-recursive-minibuffers t))
                 (read-string \"L2: \")))
             (add-hook 'post-command-hook #'mb-probe-cmd)",
    )
    .unwrap();
    let t2 = term.clone();
    i.minibuf_reader = Some(Rc::new(move |interp, prompt, single| {
        // Nested reads (level ≥ 2) get canned input; the outer
        // read (level 1) uses the real command loop.
        if interp.minibuf_level > 1 {
            return Ok(crate::lisp::eval::MinibufInput::Text("inner".into()));
        }
        minibuf_loop(&t2, interp, prompt, single)
    }));
    let r = i.minibuf_read("L1: ", Default::default());
    assert_eq!(r.unwrap(), "a");
    // The nested read ran at depth 2 with the depth indicator.
    let d = i.eval_str("mb-probe-depth").unwrap();
    assert!(matches!(&d, crate::lisp::Value::Int(n) if *n == 2));
    let ind = i.eval_str("mb-probe-ind").unwrap();
    let s = match &ind {
        crate::lisp::Value::Str(s) => s.borrow().clone(),
        other => panic!("expected indicator string, got {other:?}"),
    };
    assert_eq!(s, "[2] ");
}

#[test]
fn minibuf_loop_single_key_mode() {
    let (t, _out) = test_term(20, 5);
    let term = Rc::new(RefCell::new(t));
    term.borrow_mut().unread(b'y' as i128);
    let mut i = crate::lisp::Interp::new();
    match minibuf_loop(
        &term,
        &mut i,
        &crate::lisp::text::EmacsText::from("y/n "),
        true,
    ) {
        Ok(crate::lisp::eval::MinibufInput::Key(k)) => assert_eq!(k, b'y' as i128),
        _ => panic!("expected Key"),
    }
}

#[test]
fn isearch_obeys_printing_key_bindings() {
    let mut i = isearch_interp("xx alpha beta\n");
    i.eval_str(
        "(defvar qa-isearch-key nil)
         (defvar qa-isearch-sequence nil)
         (defvar qa-isearch-custom-prefix nil)
         (setq isearch-allow-prefix t)
         (defun qa-isearch-key-command (prefix)
           (interactive \"P\")
           (setq qa-isearch-key last-command-event
                 qa-isearch-sequence (this-single-command-keys)
                 qa-isearch-custom-prefix prefix
                 isearch-string \"beta\"))
         (define-key isearch-mode-map \"a\" #'qa-isearch-key-command)
         (define-prefix-command 'qa-isearch-prefix)
         (define-key isearch-mode-map \"p\" 'qa-isearch-prefix)
         (define-key isearch-mode-map \"pq\" #'qa-isearch-key-command)
         (define-key isearch-mode-map \"u\" nil)
         (define-key isearch-mode-map (kbd \"C-r\") #'qa-isearch-key-command)
         (define-key isearch-mode-map (kbd \"C-s\") #'isearch-exit)
         (define-key isearch-mode-map \"x\" #'isearch-exit)",
    ).unwrap();
    let mut search = Isearch::new(&mut i, false, false);
    assert!(matches!(search.step(&mut i, 'l' as i128), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, 'a' as i128), IsearchAction::Continue));
    assert_eq!(search.query, "beta");
    assert_eq!(point(&i), 13);
    assert_eq!(i.eval_str("qa-isearch-key").unwrap().int(), Some('a' as i128));
    assert!(matches!(search.step(&mut i, 127), IsearchAction::Continue));
    assert_eq!(search.query, "l");
    assert_eq!(point(&i), 5);
    assert!(matches!(search.step(&mut i, 21), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, 'p' as i128), IsearchAction::Continue));
    assert_eq!(i.eval_str("qa-isearch-key").unwrap().int(), Some('a' as i128));
    assert!(matches!(search.step(&mut i, 'q' as i128), IsearchAction::Continue));
    assert!(i.eval_str("(equal qa-isearch-sequence [?p ?q])").unwrap().truthy());
    assert!(i.eval_str("(equal qa-isearch-custom-prefix '(4))").unwrap().truthy());
    assert_eq!(i.eval_str("qa-isearch-key").unwrap().int(), Some('q' as i128));
    i.eval_str("(setq search-exit-option nil)").unwrap();
    assert!(matches!(search.step(&mut i, 'u' as i128), IsearchAction::RunCommand(117)));
    assert!(matches!(search.step(&mut i, 'p' as i128), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, 'z' as i128),
        IsearchAction::ReDispatch(keys) if keys == [i128::from(b'p'), i128::from(b'z')]));
    assert!(matches!(search.step(&mut i, 18), IsearchAction::Continue));
    assert_eq!(i.eval_str("qa-isearch-key").unwrap().int(), Some(18));
    assert!(i.eval_str("(null qa-isearch-custom-prefix)").unwrap().truthy());
    i.eval_str(
        "(defvar qa-isearch-help-called nil)
         (defun isearch-help-for-help () (setq qa-isearch-help-called t))
         (define-key isearch-help-map \"b\" #'qa-isearch-key-command)",
    ).unwrap();
    assert!(matches!(search.step(&mut i, 8), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, '?' as i128), IsearchAction::Continue));
    assert!(i.eval_str("qa-isearch-help-called").unwrap().truthy());
    assert!(matches!(search.step(&mut i, crate::editor::event_code_for("f1")), IsearchAction::Continue));
    assert!(matches!(search.step(&mut i, 'b' as i128), IsearchAction::Continue));
    assert!(i.eval_str("(equal qa-isearch-sequence [f1 ?b])").unwrap().truthy());
    assert_eq!(search.query, "beta");
    assert!(matches!(search.step(&mut i, 19), IsearchAction::Done));
}

#[test]
fn isearch_passes_prefix_to_commands_outside_the_search_map() {
    let mut i = interp_with_frame("abc\n");
    i.eval_str(
        r#"(defvar qa-outside-prefix nil)
           (defun qa-isearch-outside (prefix) (interactive "P")
             (setq qa-outside-prefix prefix)
             (goto-char (point-max)))
           (define-key (current-global-map) "\C-f" #'qa-isearch-outside)
           (setq isearch-allow-prefix t search-exit-option nil
                 search-nonincremental-instead nil)"#,
    ).unwrap();
    let (mut terminal, _) = test_term(80, 24);
    terminal.pending = vec![13, 127, 6, 21, 'b' as i128];
    let terminal = Rc::new(RefCell::new(terminal));
    isearch_loop(&terminal, &mut i, false, false).unwrap();
    assert!(i.eval_str("(equal qa-outside-prefix '(4))").unwrap().truthy());
    assert_eq!(point(&i), 2);
    assert!(i.eval_str("(equal (car search-ring) \"b\")").unwrap().truthy());

    i.eval_str("(setq search-exit-option t unread-command-events nil)").unwrap();
    terminal.borrow_mut().pending = vec![19, 24, 21];
    isearch_loop(&terminal, &mut i, false, false).unwrap();
    assert!(i.eval_str("(equal (list prefix-arg unread-command-events) '((4) (24 19)))")
        .unwrap().truthy());
}

#[test]
fn isearch_cleans_up_when_frontend_input_fails() {
    let mut i = interp_with_frame("abc\n");
    i.eval_str(
        r#"(defvar qa-isearch-input-failure nil)
           (add-hook 'isearch-mode-end-hook
                     (lambda () (push (list isearch-mode isearch-string
                                             (overlays-in (point-min) (point-max)))
                                       qa-isearch-input-failure))
                     nil t)"#,
    ).unwrap();
    let (mut terminal, _) = test_term(80, 24);
    terminal.pending.push('b' as i128);
    terminal.pending_input_error = Some(io::ErrorKind::BrokenPipe);
    let terminal = Rc::new(RefCell::new(terminal));
    let error = isearch_loop(&terminal, &mut i, false, false).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(error.to_string(), "test frontend stopped");
    assert!(i.eval_str(r#"(equal qa-isearch-input-failure '((nil "b" nil)))"#)
        .unwrap().truthy());
    assert!(i.eval_str("(null isearch-mode)").unwrap().truthy());
}

#[test]
fn isearch_ends_in_the_original_buffer_after_a_buffer_switch() {
    let mut i = interp_with_frame("abc\n");
    i.eval_str(
        r#"(defvar qa-isearch-switch-result nil)
           (defvar qa-isearch-origin (current-buffer))
           (defvar qa-isearch-destination (get-buffer-create "qa-isearch-destination"))
           (make-local-variable 'isearch-mode)
           (with-current-buffer qa-isearch-destination
             (setq-local isearch-mode 'untouched))
           (add-hook 'isearch-mode-end-hook
                     (lambda ()
                       (setq qa-isearch-switch-result
                             (list (eq (current-buffer) qa-isearch-origin)
                                   isearch-mode
                                   isearch-string
                                   (overlays-in (point-min) (point-max)))))
                     nil t)
           (define-key isearch-mode-map "x"
             (lambda () (interactive) (switch-to-buffer qa-isearch-destination)))"#,
    ).unwrap();
    let (mut terminal, _) = test_term(80, 24);
    terminal.pending = vec![13, 'x' as i128, 'b' as i128];
    let terminal = Rc::new(RefCell::new(terminal));
    isearch_loop(&terminal, &mut i, false, false).unwrap();
    assert!(i.eval_str(r#"(equal
        (list (eq (current-buffer) qa-isearch-destination)
              isearch-mode qa-isearch-switch-result)
        '(t untouched (t nil "b" nil)))"#).unwrap().truthy());
    assert_eq!(terminal.borrow().pending, vec![13]);
}

#[test]
fn isearch_loop_end_to_end() {
    let (t, _out) = test_term(20, 5);
    let term = Rc::new(RefCell::new(t));
    // Type 'y', then RET to finish.
    for k in [b'y' as i128, 13] {
        term.borrow_mut().unread(k);
    }
    term.borrow_mut().pending.reverse();
    let mut i = interp_with_frame("xx yy\n");
    isearch_loop(&term, &mut i, false, false).unwrap();
    let b = i.current_buffer_ref().unwrap();
    assert_eq!(b.borrow().point(), 4); // after the first "y" match

    let stored = i
        .eval_str(
            r#"(let ((entry (car search-ring)))
                 (and (equal entry "y")
                      (eq (get-text-property 0 'isearch-case-fold-search entry) t)
                      (plist-member (text-properties-at 0 entry) 'isearch-regexp-function)))"#,
        )
        .unwrap();
    assert!(stored.truthy());

    i.eval_str("(progn (goto-char (point-max)) (setq case-fold-search nil isearch-last-case-fold-search nil))")
        .unwrap();
    for key in [CHAR_META | 'p' as i128, 13] {
        term.borrow_mut().unread(key);
    }
    term.borrow_mut().pending.reverse();
    isearch_loop(&term, &mut i, false, false).unwrap();
    assert!(i.eval_str("(eq isearch-last-case-fold-search t)").unwrap().truthy());
}

#[test]
fn isearch_loop_abort_restores() {
    let (t, _out) = test_term(20, 5);
    let term = Rc::new(RefCell::new(t));
    for k in [b'y' as i128, 7] {
        term.borrow_mut().unread(k);
    }
    term.borrow_mut().pending.reverse();
    let mut i = interp_with_frame("xx yy\n");
    isearch_loop(&term, &mut i, false, false).unwrap();
    assert_eq!(i.current_buffer_ref().unwrap().borrow().point(), 0);
}

#[test]
fn isearch_mode_watcher_errors_abort_keyboard_macro_replay() {
    let (t, _out) = test_term(20, 5);
    let term = Rc::new(RefCell::new(t));
    let mut i = interp_with_frame("xx yy\n");
    i.eval_str(
        "(defun qa-isearch-mode-watcher (_symbol _value operation _where)\
           (when (eq operation 'set)\
             (signal 'file-error '(\"isearch mode watcher\"))))\
         (add-variable-watcher 'isearch-mode #'qa-isearch-mode-watcher)",
    )
    .unwrap();
    i.macro_replaying = true;
    i.macro_replay.push_back((b'g' as i128, None));

    isearch_loop(&term, &mut i, false, false).unwrap();

    assert!(i.macro_replay.is_empty());
    assert!(matches!(
        i.macro_pending_flow,
        Some(crate::lisp::Flow::Signal(ref signal))
            if signal.is_symbol(crate::lisp::sym::FILE_ERROR)
    ));
    let mode = i.q("isearch-mode");
    assert!(i.symbol_value(mode).is_nil());
}

#[test]
fn nonblocking_sleep_short() {
    let mut i = crate::lisp::Interp::new();
    nonblocking_sleep(&mut i, Duration::from_millis(1)).unwrap();
}

#[test]
fn dispatch_inserts_undo_boundaries_per_command() {
    let (t, _out) = test_term(20, 5);
    let term = Rc::new(RefCell::new(t));
    let mut i = interp_with_frame("");
    let mut keys = Vec::new();
    let mut arg_mode = false;
    // Each self-insert char is one command → one undo boundary.
    dispatch_key(&term, &mut i, b'a' as i128, &mut keys, &mut arg_mode).unwrap();
    dispatch_key(&term, &mut i, b'b' as i128, &mut keys, &mut arg_mode).unwrap();
    let b = i.current_buffer_ref().unwrap();
    assert_eq!(b.borrow().text.text(), "ab");
    // C-/ runs `undo' → removes the last command's "b" insertion.
    dispatch_key(&term, &mut i, 31, &mut keys, &mut arg_mode).unwrap();
    assert_eq!(b.borrow().text.text(), "a");
}

#[test]
fn dispatch_self_insert_expands_abbrev() {
    let (t, _out) = test_term(20, 5);
    let term = Rc::new(RefCell::new(t));
    let mut i = interp_with_frame("");
    i.eval_str("(define-abbrev global-abbrev-table \"tq\" \"quick\") (abbrev-mode 1)")
        .unwrap();
    let mut keys = Vec::new();
    let mut arg_mode = false;
    dispatch_key(&term, &mut i, b't' as i128, &mut keys, &mut arg_mode).unwrap();
    dispatch_key(&term, &mut i, b'q' as i128, &mut keys, &mut arg_mode).unwrap();
    dispatch_key(&term, &mut i, b' ' as i128, &mut keys, &mut arg_mode).unwrap();
    let b = i.current_buffer_ref().unwrap();
    assert_eq!(b.borrow().text.text(), "quick ");
    // With abbrev-mode off, no expansion happens.
    i.eval_str("(abbrev-mode 0)").unwrap();
    let mut keys = Vec::new();
    dispatch_key(&term, &mut i, b't' as i128, &mut keys, &mut arg_mode).unwrap();
    dispatch_key(&term, &mut i, b'q' as i128, &mut keys, &mut arg_mode).unwrap();
    dispatch_key(&term, &mut i, b' ' as i128, &mut keys, &mut arg_mode).unwrap();
    assert_eq!(b.borrow().text.text(), "quick tq ");
}

#[test]
fn lookup_routes_to_bindings() {
    let mut i = crate::lisp::Interp::new();
    let seq = |k: i128| Value::vector(vec![Value::Int(k)]);
    // 'a' -> t default -> self-insert-command
    match lookup_command(&mut i, &seq(97)) {
        LookupResult::Command(v) => {
            assert_eq!(i.princ_to_string(&v), "self-insert-command")
        }
        _ => panic!("'a' should resolve to self-insert-command"),
    }
    // C-u -> universal-argument
    match lookup_command(&mut i, &seq(21)) {
        LookupResult::Command(v) => {
            assert_eq!(i.princ_to_string(&v), "universal-argument")
        }
        _ => panic!("C-u should resolve to universal-argument"),
    }
    // C-x alone -> prefix keymap
    assert!(matches!(
        lookup_command(&mut i, &seq(24)),
        LookupResult::Prefix
    ));
    // C-x C-c -> save-buffers-kill-terminal (GNU's binding)
    let two = Value::vector(vec![Value::Int(24), Value::Int(3)]);
    match lookup_command(&mut i, &two) {
        LookupResult::Command(v) => {
            assert_eq!(i.princ_to_string(&v), "save-buffers-kill-terminal")
        }
        _ => panic!("C-x C-c should resolve"),
    }
}

#[test]
fn prefix_argument_before_isearch_selects_regexp_mode() {
    let mut i = interp_with_frame("");
    let mut keys = Vec::new();
    let mut arg_mode = false;
    let mut modes = Vec::new();
    {
        let mut hook = |_: &mut Interp, backward, regexp| {
            modes.push((backward, regexp));
            Ok(())
        };
        dispatch_key_core(&mut i, 19, &mut keys, &mut arg_mode, Some(&mut hook)).unwrap();
        dispatch_key_core(&mut i, 21, &mut keys, &mut arg_mode, Some(&mut hook)).unwrap();
        dispatch_key_core(&mut i, 19, &mut keys, &mut arg_mode, Some(&mut hook)).unwrap();
        dispatch_key_core(&mut i, 21, &mut keys, &mut arg_mode, Some(&mut hook)).unwrap();
        dispatch_key_core(&mut i, 18, &mut keys, &mut arg_mode, Some(&mut hook)).unwrap();
    }
    assert_eq!(modes, vec![(false, false), (false, true), (true, true)]);
}

#[test]
fn mouse_click_in_shared_buffer_targets_the_clicked_window() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            let mut i = interp_with_frame("alpha beta\n");
            i.eval_str(
                "(require 'mouse) (setq mouse-1-click-follows-link nil) \
                 (setq qa-click-first (selected-window) \
                       qa-click-second (split-window-below 6)) \
                 (set-window-buffer qa-click-second (window-buffer qa-click-first))",
            )
            .unwrap();
            let Value::Window(second) = i.eval_str("qa-click-second").unwrap() else {
                panic!("second window")
            };
            // The first window remains selected; only MousePosition.window_id
            // identifies the target when both windows show the same buffer.
            let position = MousePosition {
                buffer_id: i.current_buffer_ref().unwrap().borrow().id,
                buffer_position: 6,
                utf16_offset: 6,
                x: 6,
                y: 0,
                row: 0,
                column: 6,
                window_id: Some(second.borrow().id),
                area: None,
                mode_line_buffer_name: false,
                object: None,
                timestamp: 0,
            };
            dispatch_test_mouse(
                &mut i,
                MouseInput {
                    dragged: false,
                    button: MouseButton::Left,
                    click_count: 1,
                    modifiers: 0,
                    start: position,
                    end: position,
                },
            );
            let state = i
                .eval_str(
                    "(list (eq (selected-window) qa-click-second) \
                     (window-point qa-click-second) (window-point qa-click-first))",
                )
                .unwrap();
            assert_eq!(i.prin1_to_string(&state), "(t 7 1)");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn horizontal_scroll_mouse_hit_test_skips_hidden_source_prefix() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            let mut i = interp_with_frame("abcdefghij\n");
            i.eval_str(
                "(setq-local auto-hscroll-mode nil truncate-lines t) \
                 (set-window-hscroll nil 3) (goto-char (point-max))",
            )
            .unwrap();
            let frame = i.selected_frame.as_ref().unwrap().clone();
            let selected_id = frame.borrow().selected.borrow().id;
            let grid = crate::frontend::render_grid_with_input_cached(&i, 80, 25, None);
            let area = grid
                .window_text_areas
                .iter()
                .find(|area| area.window_id == selected_id)
                .unwrap();
            let position = grid
                .input
                .as_ref()
                .unwrap()
                .hit_test_position(area.top, area.left, 0)
                .unwrap();
            assert_eq!(position.buffer_position, 3);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn c1_control_renders_as_octal_and_keeps_cursor_columns_aligned() {
    std::thread::Builder::new()
        .stack_size(128 << 20)
        .spawn(|| {
            let mut i = interp_with_frame("a\u{80}b");
            i.eval_str("(goto-char 3)").unwrap();

            let column = i.eval_str("(current-column)").unwrap();
            assert_eq!(i.prin1_to_string(&column), "5");

            let grid = render_grid(&i, 80, 25);
            assert!(grid.rows[0].starts_with("a\\200b"));
            assert_eq!(grid.cursor, Some((5, 0)));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn printable_text_input_uses_key_bindings_prefixes_hooks_and_overwrite() {
    std::thread::Builder::new()
        .stack_size(128 << 20)
        .spawn(|| {
            let (frontend, _out) = test_term(80, 25);
            let term = Rc::new(RefCell::new(frontend));
            let mut i = interp_with_frame("");
            let mut keys = Vec::new();
            let mut arg_mode = false;

            i.eval_str(
                "(global-set-key (kbd \"a\") \
                   (lambda () (interactive) (insert \"X\")))",
            )
            .unwrap();
            dispatch_text(&term, &mut i, "a", &mut keys, &mut arg_mode).unwrap();
            let buffer = i.current_buffer_ref().unwrap();
            assert_eq!(buffer.borrow().text.text(), "X");

            i.eval_str("(erase-buffer)").unwrap();
            dispatch_key(&term, &mut i, 21, &mut keys, &mut arg_mode).unwrap();
            dispatch_text(&term, &mut i, "b", &mut keys, &mut arg_mode).unwrap();
            assert_eq!(buffer.borrow().text.text(), "bbbb");

            i.eval_str(
                "(erase-buffer) \
                 (setq qa-post-self-insert-count 0) \
                 (add-hook 'post-self-insert-hook \
                   (lambda () (setq qa-post-self-insert-count \
                                   (1+ qa-post-self-insert-count))))",
            )
            .unwrap();
            dispatch_text(&term, &mut i, "c", &mut keys, &mut arg_mode).unwrap();
            assert_eq!(
                i.eval_str("qa-post-self-insert-count").unwrap().int(),
                Some(1)
            );

            i.eval_str("(erase-buffer) (insert \"ab\") (goto-char 2) (overwrite-mode 1)")
                .unwrap();
            dispatch_text(&term, &mut i, "x", &mut keys, &mut arg_mode).unwrap();
            assert_eq!(buffer.borrow().text.text(), "ax");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn committed_text_uses_the_visited_files_transformed_lock_name() {
    std::thread::Builder::new()
        .stack_size(128 << 20)
        .spawn(|| {
            let (frontend, _out) = test_term(80, 25);
            let term = Rc::new(RefCell::new(frontend));
            let mut i = interp_with_frame("");
            i.eval_str(
                r#"(progn
                  (setq qa-input-lock-dir (file-truename (make-temp-file "qa-input-lock-" t))
                        qa-input-lock-file (expand-file-name "input" qa-input-lock-dir)
                        qa-input-custom-lock (expand-file-name ".#custom" qa-input-lock-dir)
                        create-lockfiles t
                        lock-file-name-transforms
                        (list (list (regexp-quote qa-input-lock-file)
                                    (expand-file-name "custom" qa-input-lock-dir) nil)))
                  (with-temp-file qa-input-lock-file (insert ""))
                  (find-file qa-input-lock-file))"#,
            )
            .unwrap();
            dispatch_text(&term, &mut i, "日本語", &mut Vec::new(), &mut false).unwrap();
            let result = i
                .eval_str(
                    r#"(unwind-protect
                          (list (buffer-string)
                                (and (file-symlink-p qa-input-custom-lock) t)
                                (file-locked-p qa-input-lock-file))
                        (set-buffer-modified-p nil)
                        (kill-buffer (current-buffer))
                        (delete-directory qa-input-lock-dir t))"#,
                )
                .unwrap();
            assert_eq!(i.prin1_to_string(&result), r#"("日本語" t t)"#);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn tty_visibility_distinguishes_horizontal_scroll_from_vertical_visibility() {
    let mut interp = interp_with_frame("abcdefghij\n");
    interp.noninteractive = false;
    let result = interp
        .eval_str(
            "(setq truncate-lines t)
             (set-window-hscroll nil 3)
             (let ((coordinates (pos-visible-in-window-p 1 nil t)))
               (list (pos-visible-in-window-p 1)
                     (and coordinates (< (car coordinates) 0))
                     (posn-at-point 1)))",
        )
        .unwrap();
    assert_eq!(interp.prin1_to_string(&result), "(t t nil)");
}

#[test]
fn tty_position_at_point_uses_text_coordinates_and_accepts_the_last_visible_line() {
    let mut interp = interp_with_frame("abcdef\nABCDEF\n");
    interp.noninteractive = false;
    let result = interp
        .eval_str(
            "(let ((right (split-window-right)))
                (set-window-margins right 2 0)
                (set-window-point right 9)
                (list (pos-visible-in-window-p 9 right t)
                      (mapcar (lambda (argument)
                                (let ((posn (posn-at-point argument right)))
                                  (list (eq (posn-window posn) right)
                                        (posn-point posn) (posn-x-y posn) (length posn))))
                              '(nil 9 t))))",
        )
        .unwrap();
    assert_eq!(
        interp.prin1_to_string(&result),
        "((1 1) ((t 9 (1 . 1) 10) (t 9 (1 . 1) 10) (t 15 (0 . 2) 10)))"
    );
}

#[test]
fn window_size_hooks_see_current_frontend_pixel_geometry() {
    std::thread::Builder::new()
        .stack_size(128 << 20)
        .spawn(|| {
            let mut i = interp_with_frame("");
            let frame = i.selected_frame.as_ref().unwrap().clone();
            let frame_id = frame.borrow().id;
            let (frontend, _out) = test_term(80, 25);
            let term = Rc::new(RefCell::new(frontend));

            i.eval_str("(set-frame-parameter nil 'window-system 'ns)")
                .unwrap();
            run_frontend_changes(&term, &mut i).unwrap();
            i.eval_str(
                "(setq qa-window-pixel-hook-value nil) \
                 (add-hook 'window-size-change-functions \
                   (lambda (frame) \
                     (setq qa-window-pixel-hook-value \
                           (list (frame-width frame) \
                                 (frame-pixel-width frame) \
                                 (frame-pixel-height frame)))))",
            )
            .unwrap();
            {
                let mut frontend = term.borrow_mut();
                frontend.width = 81;
                frontend.frame_pixel_geometry = vec![(frame_id, 1234, 876)];
            }
            crate::editor::reflow_frame_windows(&frame, 81, 25);
            run_frontend_changes(&term, &mut i).unwrap();

            let observed = i.eval_str("qa-window-pixel-hook-value").unwrap();
            assert_eq!(i.prin1_to_string(&observed), "(81 1234 876)");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn range_replacement_text_records_keyboard_macro_events() {
    let mut i = interp_with_frame("abcd");
    i.eval_str("(start-kbd-macro nil)").unwrap();

    let mut keys = Vec::new();
    let mut arg_mode = false;
    super::dispatch_text_range(&mut i, &(1..3), "日本", &mut keys, &mut arg_mode);

    assert_eq!(i.kbd_macro_events.len(), 2);
    assert!(matches!(
        &i.kbd_macro_events[0],
        Value::Int(code) if *code == '日' as i128
    ));
    assert!(matches!(
        &i.kbd_macro_events[1],
        Value::Int(code) if *code == '本' as i128
    ));

    i.kbd_macro_events.clear();
    super::dispatch_text_range(&mut i, &(0..0), "あ", &mut keys, &mut arg_mode);
    assert_eq!(i.kbd_macro_events.len(), 1);
    assert!(matches!(
        &i.kbd_macro_events[0],
        Value::Int(code) if *code == 'あ' as i128
    ));
}

#[path = "scroll_bar_event_tests.rs"]
mod scroll_bar_event_tests;

#[path = "minibuffer_scroll_bar_tests.rs"]
mod minibuffer_scroll_bar_tests;

#[test]
fn gui_mouse_autoselect_preserves_the_active_minibuffer_selection() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(progn (setq mouse-autoselect-window t) \
               (setq qa-autoselect-lower (split-window-below)))",
    )
    .unwrap();
    let Value::Window(lower) = i.eval_str("qa-autoselect-lower").unwrap() else {
        panic!("lower text window");
    };
    let frame = i.selected_frame.as_ref().unwrap().clone();
    let (frame_id, minibuffer) = {
        let frame = frame.borrow();
        (frame.id, frame.minibuffer.clone().unwrap())
    };
    i.minibuf_level = 1;
    frame.borrow_mut().selected = minibuffer.clone();

    let mut keys = Vec::new();
    let mut arg_mode = false;
    super::dispatch_gui_window_autoselect(
        &mut i,
        Some(frame_id),
        Some(lower.borrow().id),
        Some((2, 2)),
        None,
        &mut keys,
        &mut arg_mode,
    )
    .unwrap();

    assert!(
        Rc::ptr_eq(&frame.borrow().selected, &minibuffer),
        "mouse movement over a text window must not unselect the active minibuffer"
    );
    assert!(keys.is_empty());
    assert!(!arg_mode);
}

#[test]
fn frame_move_recomputes_cached_mouse_position_from_absolute_coordinates() {
    let mut i = interp_with_frame("");
    let frame = i.selected_frame.as_ref().unwrap().clone();
    let frame_id = frame.borrow().id;
    i.gui_mouse_absolute_position = Some((110, 60));
    i.gui_mouse_frame_position = Some((frame_id, 40, 20));
    i.gui_mouse_frame_pixel_position = Some((frame_id, 40, 20));
    let left = Value::Sym(i.q("left"));
    let top = Value::Sym(i.q("top"));
    let mut params = frame.borrow().params.clone();
    params = crate::lisp::eval::plist_put_front(&params, &left, Value::Int(70));
    params = crate::lisp::eval::plist_put_front(&params, &top, Value::Int(40));
    frame.borrow_mut().params = params;

    let char_width = crate::editor::frame_char_width(&i, &frame).max(1) as i128;
    let char_height = crate::editor::frame_char_height(&i, &frame).max(1) as i128;
    super::dispatch_frame_moved(&mut i, frame_id, 20, 10).unwrap();

    assert_eq!(i.gui_mouse_absolute_position, Some((110, 60)));
    assert_eq!(i.gui_mouse_frame_pixel_position, Some((frame_id, 90, 50)));
    assert_eq!(
        i.gui_mouse_frame_position,
        Some((
            frame_id,
            90_i128.div_euclid(char_width),
            50_i128.div_euclid(char_height),
        ))
    );
}

#[test]
fn gui_mouse_autoselect_does_not_switch_windows_while_popup_is_active() {
    let mut i = interp_with_frame("");
    i.eval_str(
        "(progn (setq mouse-autoselect-window t) \
               (setq qa-autoselect-lower (split-window-below)))",
    )
    .unwrap();
    let Value::Window(lower) = i.eval_str("qa-autoselect-lower").unwrap() else {
        panic!("lower text window");
    };
    let frame = i.selected_frame.as_ref().unwrap().clone();
    let (frame_id, selected) = {
        let frame = frame.borrow();
        (frame.id, frame.selected.clone())
    };
    i.gui_popup_menu = Some(Rc::new(crate::frontend::PopupMenu {
        id: 1,
        position: crate::frontend::PopupMenuPosition {
            frame_id,
            anchor: crate::frontend::PopupMenuAnchor::Frame,
            from_event: false,
            x: 0,
            y: 0,
        },
        entries: Vec::new(),
        navigation: RefCell::new(crate::frontend::PopupMenuNavigation::default()),
        scroll_offset: std::cell::Cell::new(0),
        visible_rows: std::cell::Cell::new(0),
    }));

    let mut keys = Vec::new();
    let mut arg_mode = false;
    super::dispatch_gui_window_autoselect(
        &mut i,
        Some(frame_id),
        Some(lower.borrow().id),
        Some((2, 2)),
        None,
        &mut keys,
        &mut arg_mode,
    )
    .unwrap();

    assert!(
        Rc::ptr_eq(&frame.borrow().selected, &selected),
        "mouse movement behind a popup must not change the selected window"
    );
    assert!(keys.is_empty());
    assert!(!arg_mode);
}

#[test]
fn popup_hover_uses_the_selected_row_style() {
    let mut i = interp_with_frame(" ");
    i.eval_str("(set-frame-parameter nil 'window-system 'ns)")
        .unwrap();
    let frame_id = i.selected_frame.as_ref().unwrap().borrow().id;
    let ignore = Value::Sym(i.intern("ignore"));
    let menu = Rc::new(crate::frontend::PopupMenu {
        id: 7,
        position: crate::frontend::PopupMenuPosition {
            frame_id,
            anchor: crate::frontend::PopupMenuAnchor::Frame,
            from_event: false,
            x: 0,
            y: 0,
        },
        entries: ["First", "Second"]
            .into_iter()
            .map(|label| crate::frontend::PopupMenuEntry {
                label: label.to_string(),
                command: None,
                separator: false,
                submenu: false,
                depth: 0,
                value: Some(ignore.clone()),
                checked: false,
                help: None,
                key_hint: None,
            })
            .collect(),
        navigation: RefCell::new(crate::frontend::PopupMenuNavigation::default()),
        scroll_offset: std::cell::Cell::new(0),
        visible_rows: std::cell::Cell::new(0),
    });
    i.gui_popup_menu = Some(menu.clone());

    let before = render_grid(&i, 40, 16);
    let first = before
        .popup_menu_items
        .iter()
        .find(|item| item.selection == Some(0))
        .unwrap();
    let before_style = before.attrs[first.row][first.left].clone();
    assert!(menu.hover(None, Some(0)));

    let after = render_grid(&i, 40, 16);
    let first = after
        .popup_menu_items
        .iter()
        .find(|item| item.selection == Some(0))
        .unwrap();
    let after_style = after.attrs[first.row][first.left].clone();
    assert_ne!(before_style, after_style);
}
