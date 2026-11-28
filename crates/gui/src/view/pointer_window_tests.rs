use super::{EditorView, GuiEvent};
use gpui::{CursorStyle, Modifiers, point, px};
use remacs_runtime::{
    editor::reflow_frame_windows,
    frontend::render_grid_with_mouse_position_cached,
    lisp::{Interp, Value},
};
use std::sync::mpsc;

#[test]
fn window_dividers_hit_the_same_regions_that_are_painted() {
    use remacs_runtime::frontend::MouseArea;

    let mut i = Interp::new();
    i.eval_str(
        r#"(progn
        (set-frame-parameter nil 'window-system 'ns)
        (set-frame-parameter nil 'menu-bar-lines 0)
        (set-frame-parameter nil 'tool-bar-lines 0)
        (set-frame-parameter nil 'tab-bar-lines 0)
        (set-frame-parameter nil 'right-divider-width 6)
        (set-frame-parameter nil 'bottom-divider-width 6)
        (set-frame-size nil 80 24)
        (let ((left (selected-window)))
          (split-window left -25 'right)
          (split-window left -6 'below)))"#,
    )
    .unwrap();
    let frame = i.selected_frame.as_ref().unwrap().clone();
    let selected = frame.borrow().selected.borrow().id;
    let grid = render_grid_with_mouse_position_cached(&i, 80, 24, None, None);
    let cell_width = px(8.);
    let line_height = px(super::LINE_HEIGHT);
    let right = grid
        .right_dividers
        .iter()
        .find(|divider| divider.window_id == selected)
        .unwrap();
    let bottom = grid
        .bottom_dividers
        .iter()
        .find(|divider| divider.window_id == selected)
        .unwrap();
    let right = super::right_divider_bounds(&grid, right, cell_width, line_height);
    let bottom = super::bottom_divider_bounds(&grid, bottom, cell_width, line_height);
    for (point, area) in [
        (point(right.left() + px(1.), right.top() + px(1.)), MouseArea::RightDivider),
        (point(bottom.left() + px(1.), bottom.top() + px(1.)), MouseArea::BottomDivider),
        (point(right.left() + px(1.), bottom.top()), MouseArea::BottomDivider),
    ] {
        let position =
            super::input::divider_mouse_position(&grid, point, cell_width, 1.).unwrap();
        assert_eq!(position.area, Some(area));
        assert_eq!(position.window_id, Some(selected));
    }

    let mut previous = grid.clone();
    previous.right_dividers.clear();
    previous.bottom_dividers.clear();
    let mut app = gpui::TestAppContext::single_with_native_text_system();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|_, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, |view, window, cx| {
            window.activate_window();
            view.grid = previous;
            cx.notify();
        })
        .unwrap();
    app.run_until_parked();
    let location = handle
        .update(&mut app, |view, _, _| {
            let divider = grid
                .right_dividers
                .iter()
                .find(|divider| divider.window_id == selected)
                .unwrap();
            let rect = super::right_divider_bounds(&grid, divider, view.cell_width, line_height);
            let border = px(view.internal_border_width as f32);
            // Update the snapshot before GPUI rebuilds the pointer listeners.
            view.grid = grid;
            point(rect.left() + border + px(1.), rect.top() + border + px(1.))
        })
        .unwrap();
    let mut visual = gpui::VisualTestContext::from_window(handle.into(), &app);
    visual.simulate_mouse_down(location, gpui::MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(location, gpui::MouseButton::Left, Modifiers::none());
    let events: Vec<_> = rx
        .try_iter()
        .filter_map(|event| match event {
            GuiEvent::MouseDown { position, .. } => Some((false, position.area, position.window_id)),
            GuiEvent::MouseUp { position, .. } => Some((true, position.area, position.window_id)),
            _ => None,
        })
        .collect();
    assert_eq!(
        events,
        [
            (false, Some(MouseArea::RightDivider), Some(selected)),
            (true, Some(MouseArea::RightDivider), Some(selected)),
        ]
    );

    visual.simulate_mouse_down(location, gpui::MouseButton::Left, Modifiers::none());
    let moved = point(location.x + px(14.), location.y);
    for _ in 0..2 {
        visual.simulate_mouse_move(moved, Some(gpui::MouseButton::Left), Modifiers::none());
    }
    handle
        .update(&mut app, |view, _, _| {
            let divider = view
                .grid
                .right_dividers
                .iter_mut()
                .find(|divider| divider.window_id == selected)
                .unwrap();
            divider.x_offset += 14;
            divider.right_offset += 14;
        })
        .unwrap();
    visual.simulate_mouse_up(moved, gpui::MouseButton::Left, Modifiers::none());
    let events: Vec<_> = rx.try_iter().collect();
    assert_eq!(
        events.iter().filter(|event| matches!(event, GuiEvent::MouseDragMove { .. })).count(),
        1
    );
    let events: Vec<_> = events
        .into_iter()
        .filter_map(|event| match event {
            GuiEvent::MouseDown { position, .. } => Some((false, position.x)),
            GuiEvent::MouseUp { dragged, position, .. } => Some((dragged, position.x)),
            _ => None,
        })
        .collect();
    assert_eq!(events.len(), 2);
    assert!(!events[0].0);
    assert!(events[1].0);
    assert_eq!(events[0].1, events[1].1);
}

#[test]
fn hovering_nonselected_text_maps_its_window_and_updates_the_native_pointer() {
    let mut i = Interp::new();
    i.eval_str(
        r#"(progn
        (set-frame-parameter nil 'window-system 'ns)
        (set-frame-parameter nil 'menu-bar-lines 0)
        (set-frame-parameter nil 'tool-bar-lines 0)
        (set-frame-parameter nil 'tab-bar-lines 0)
        (set-frame-parameter nil 'vertical-scroll-bars nil)
        (set-frame-size nil 80 12) (set-window-fringes nil 0 0)
        (setq-default mode-line-format nil header-line-format nil tab-line-format nil)
        (switch-to-buffer (get-buffer-create "*ui-pointer-left*"))
        (erase-buffer) (insert (propertize "left text" 'pointer 'arrow)) (goto-char 1)
        (setq qa-ui-pointer-left (selected-window) qa-ui-pointer-right (split-window-right 40))
        (with-current-buffer (get-buffer-create "*ui-pointer-right*")
          (erase-buffer) (insert (propertize "hand" 'pointer 'hand) " plain text") (goto-char 1))
        (set-window-buffer qa-ui-pointer-right "*ui-pointer-right*"))"#,
    )
    .unwrap();
    let frame = i.selected_frame.as_ref().unwrap().clone();
    reflow_frame_windows(&frame, 80, 12);
    let selected = frame.borrow().selected.clone();
    let left = selected.borrow().id;
    let Value::Window(right) = i.eval_str("qa-ui-pointer-right").unwrap() else {
        panic!("right window")
    };
    let right = right.borrow().id;
    let current = i.current_buffer;
    let grid = render_grid_with_mouse_position_cached(&i, 80, 12, None, None);
    let mut app = gpui::TestAppContext::single_with_native_text_system();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|_, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, |view, window, cx| {
            window.activate_window();
            view.grid = grid;
            cx.notify();
        })
        .unwrap();
    app.run_until_parked();
    let cell = handle
        .update(&mut app, |view, _, _| f32::from(view.cell_width))
        .unwrap();
    let mut visual = gpui::VisualTestContext::from_window(handle.into(), &app);
    for (column, expected_window, expected) in [
        (41, right, CursorStyle::PointingHand),
        (47, right, CursorStyle::IBeam),
        (1, left, CursorStyle::Arrow),
    ] {
        rx.try_iter().filter_map(GuiEvent::resolve_mouse_move).for_each(drop);
        let diagnostic = handle
            .update(&mut app, |view, window, _| {
                let point = point(px(cell * column as f32 + 1.0), px(5.0));
                (
                    super::input::mouse_position_for_point_with_cell_width(
                        &view.grid,
                        point,
                        px(cell),
                        window,
                    ),
                    view.grid
                        .input
                        .as_ref()
                        .and_then(|input| input.hit_test_source_range(0, column)),
                )
            })
            .unwrap();
        visual.simulate_mouse_move(
            point(px(cell * column as f32 + 1.0), px(5.0)),
            None,
            Modifiers::none(),
        );
        let position = rx
            .try_iter()
            .filter_map(GuiEvent::resolve_mouse_move)
            .filter_map(|event| match event {
                GuiEvent::MouseMove { position, .. } => position,
                _ => None,
            })
            .last()
            .unwrap_or_else(|| panic!("column {column}: no text hit, cell={cell}, {diagnostic:?}"));
        assert_eq!(position.window_id, Some(expected_window));
        let grid = render_grid_with_mouse_position_cached(&i, 80, 12, None, Some(position));
        handle
            .update(&mut app, |view, _, cx| {
                view.grid = grid;
                cx.notify();
            })
            .unwrap();
        app.run_until_parked();
        assert_eq!(app.active_cursor_style(), expected, "column {column}");
        assert_eq!(i.current_buffer, current);
        assert!(std::rc::Rc::ptr_eq(&selected, &frame.borrow().selected));
    }
}

fn assert_mouse_position_is_relative_to_split_window(split_call: &str) {
    let mut i = Interp::new();
    i.eval_str(&format!(
        r#"(progn
        (set-frame-parameter nil 'window-system 'ns)
        (set-frame-parameter nil 'menu-bar-lines 0)
        (set-frame-parameter nil 'tool-bar-lines 0)
        (set-frame-parameter nil 'tab-bar-lines 0)
        (set-frame-parameter nil 'vertical-scroll-bars nil)
        (set-frame-size nil 80 12) (set-window-fringes nil 0 0)
        (setq-default mode-line-format nil header-line-format nil tab-line-format nil)
        (switch-to-buffer (get-buffer-create "*ui-mouse-left*"))
        (erase-buffer) (insert "left text\nsecond line") (goto-char 1)
        (setq qa-ui-mouse-target ({split_call}))
        (with-current-buffer (get-buffer-create "*ui-mouse-target*")
          (erase-buffer) (insert "target text\nsecond line") (goto-char 1))
        (set-window-buffer qa-ui-mouse-target "*ui-mouse-target*")
        (set-window-fringes qa-ui-mouse-target 0 0)
        (select-window qa-ui-mouse-target))"#
    ))
    .unwrap();
    let frame = i.selected_frame.as_ref().unwrap().clone();
    reflow_frame_windows(&frame, 80, 12);
    let Value::Window(target) = i.eval_str("qa-ui-mouse-target").unwrap() else {
        panic!("split window")
    };
    let target_id = target.borrow().id;
    let grid = render_grid_with_mouse_position_cached(&i, 80, 12, None, None);
    let area = grid
        .window_text_areas
        .iter()
        .find(|area| area.window_id == target_id)
        .unwrap();
    let area_left = area.left;
    let area_top = area.top;

    let mut app = gpui::TestAppContext::single_with_native_text_system();
    let (tx, _rx) = mpsc::channel();
    let handle = app.add_window(|_, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, |view, window, cx| {
            window.activate_window();
            view.grid = grid;
            cx.notify();
        })
        .unwrap();
    app.run_until_parked();
    let (cell, scale_factor, position) = handle
        .update(&mut app, |view, window, _| {
            let cell = f32::from(view.cell_width);
            let scale_factor = window.scale_factor();
            let origin_x = cell * area_left as f32;
            let origin_y = super::grid_row_top(&view.grid, area_top, px(super::LINE_HEIGHT));
            let point = point(px(origin_x + 2.0), origin_y + px(4.0));
            (
                cell,
                scale_factor,
                super::input::mouse_position_for_point_with_cell_width(
                    &view.grid,
                    point,
                    px(cell),
                    window,
                ),
            )
        })
        .unwrap();
    let position = position.unwrap_or_else(|| panic!("no text hit, cell={cell}"));
    assert_eq!(position.window_id, Some(target_id));
    assert_eq!(
        (position.x, position.y),
        (
            super::device_pixels(px(2.0), scale_factor),
            super::device_pixels(px(4.0), scale_factor)
        )
    );
}

#[test]
fn right_split_mouse_position_is_window_relative() {
    assert_mouse_position_is_relative_to_split_window("split-window-right 40");
}

#[test]
fn lower_split_mouse_position_is_window_relative() {
    assert_mouse_position_is_relative_to_split_window("split-window-below 6");
}
