use super::{EditorView, GuiEvent};
use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent, point, px};
use remacs_runtime::{
    editor::CHAR_SHIFT,
    frontend::{CellStyle, Grid, GridTabBarItem, GridTabBarRow, MouseArea, MouseObject, render_grid_with_input_cached},
    lisp::Interp,
};
use std::sync::mpsc;

#[test]
fn adjacent_tab_clicks_follow_native_face_glyph_boundaries() {
    let mut app = gpui::TestAppContext::single_with_native_text_system();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|_, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, |view, window, cx| {
            window.activate_window();
            view.set_internal_border_width(3);
            let mut grid = Grid::blank(32, 5);
            grid.rows = vec![" ".repeat(32); 5];
            grid.rows[0] = "WWWWWW iiiiii                   ".into();
            grid.default_style.font_height = Some(140);
            grid.row_heights = vec![38, 19, 19, 19, 19];
            grid.char_attrs[0] = grid.rows[0]
                .chars()
                .enumerate()
                .map(|(index, _)| {
                    if index < 6 {
                        CellStyle {
                            font_width: Some(125),
                            font_height: Some(280),
                            ..Default::default()
                        }
                    } else if (7..13).contains(&index) {
                        CellStyle {
                            font_width: Some(75),
                            font_height: Some(140),
                            ..Default::default()
                        }
                    } else {
                        CellStyle::default()
                    }
                })
                .collect();
            grid.tab_bar_items = vec![
                GridTabBarItem {
                    row: 0,
                    left: 0,
                    width: 6,
                    byte_range: Some((0, 6)),
                    command: "tab-bar-select-tab".into(),
                    command_id: None,
                    argument: Some(1),
                },
                GridTabBarItem {
                    row: 0,
                    left: 7,
                    width: 6,
                    byte_range: Some((7, 13)),
                    command: "tab-bar-select-tab".into(),
                    command_id: None,
                    argument: Some(2),
                },
            ];
            view.grid = grid;
            cx.notify();
        })
        .unwrap();
    app.run_until_parked();
    let (regions, cell) = handle
        .update(&mut app, |view, _, _| {
            (
                view.tab_hit_regions.borrow().clone(),
                f32::from(view.cell_width),
            )
        })
        .unwrap();
    assert_eq!(regions.len(), 2);
    assert!(
        f32::from(regions[0].bounds.right()) > 6.0 * cell + 2.0,
        "first tab must extend beyond its old cell hit box"
    );
    assert!(regions[1].bounds.left() > regions[0].bounds.right());
    let mut visual = gpui::VisualTestContext::from_window(handle.into(), &app);
    for (index, region) in regions.iter().enumerate() {
        visual.simulate_click(
            point(
                px(3.0) + region.bounds.right() - px(0.25),
                px(3.0) + region.bounds.size.height / 2.0,
            ),
            Modifiers::none(),
        );
        let events: Vec<_> = rx
            .try_iter()
            .filter_map(|event| match event {
                GuiEvent::CommandArgs { command, args } => Some((command, args)),
                _ => None,
            })
            .collect();
        assert_eq!(
            events,
            vec![("tab-bar-select-tab".into(), vec![index as i128 + 1])]
        );
    }
    let gap = (regions[0].bounds.right() + regions[1].bounds.left()) / 2.0;
    visual.simulate_click(
        point(px(3.0) + gap, px(3.0) + regions[0].bounds.size.height / 2.0),
        Modifiers::none(),
    );
    assert!(
        !rx.try_iter()
            .any(|event| matches!(event, GuiEvent::CommandArgs { .. }))
    );
}

#[test]
fn middle_click_on_tab_closes_that_tab() {
    let mut app = gpui::TestAppContext::single();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|_, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, |view, window, cx| {
            window.activate_window();
            view.set_internal_border_width(3);
            let mut grid = Grid::blank(32, 5);
            grid.rows = vec![" ".repeat(32); 5];
            grid.rows[0] = "Second tab                    ".into();
            grid.tab_bar_items.push(GridTabBarItem {
                row: 0,
                left: 0,
                width: 7,
                byte_range: Some((0, 7)),
                command: "tab-bar-select-tab".into(),
                command_id: None,
                argument: Some(2),
            });
            view.grid = grid;
            cx.notify();
        })
        .unwrap();
    app.run_until_parked();

    let bounds = handle
        .update(&mut app, |view, _, _| {
            view.tab_hit_regions.borrow()[0].bounds
        })
        .unwrap();
    let position = point(
        px(3.0) + bounds.right() - px(0.25),
        px(3.0) + bounds.size.height / 2.0,
    );
    let mut visual = gpui::VisualTestContext::from_window(handle.into(), &app);
    visual.simulate_mouse_down(position, MouseButton::Middle, Modifiers::none());
    visual.simulate_mouse_up(position, MouseButton::Middle, Modifiers::none());

    let commands: Vec<_> = rx
        .try_iter()
        .filter_map(|event| match event {
            GuiEvent::CommandArgs { command, args } => Some((command, args)),
            _ => None,
        })
        .collect();
    assert_eq!(commands, vec![("tab-bar-close-tab".into(), vec![2])]);
}

#[test]
fn dragging_a_tab_to_another_tab_reorders_it() {
    let mut app = gpui::TestAppContext::single_with_native_text_system();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|_, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, |view, window, cx| {
            window.activate_window();
            view.set_internal_border_width(3);
            let mut grid = Grid::blank(32, 5);
            grid.rows = vec![" ".repeat(32); 5];
            grid.rows[0] = "First     Second     Third   ".into();
            grid.tab_bar_items = [
                (0, 5, 1),
                (10, 6, 2),
                (21, 5, 3),
            ]
            .into_iter()
            .map(|(left, width, tab)| GridTabBarItem {
                row: 0,
                left,
                width,
                byte_range: None,
                command: "tab-bar-select-tab".into(),
                command_id: None,
                argument: Some(tab),
            })
            .collect();
            view.grid = grid;
            cx.notify();
        })
        .unwrap();
    app.run_until_parked();

    let positions = handle
        .update(&mut app, |view, _, _| {
            view.tab_hit_regions
                .borrow()
                .iter()
                .map(|item| item.bounds.center() + point(px(3.0), px(3.0)))
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(positions.len(), 3, "cell ranges must create tab hit regions");

    let mut visual = gpui::VisualTestContext::from_window(handle.into(), &app);
    visual.simulate_mouse_down(positions[0], MouseButton::Left, Modifiers::none());
    assert!(rx.try_iter().any(|event| matches!(
        event, GuiEvent::CommandArgs { command, args }
            if command == "tab-bar-select-tab" && args == [1]
    )));
    visual.simulate_mouse_move(positions[2], Some(MouseButton::Left), Modifiers::none());
    visual.simulate_mouse_up(positions[2], MouseButton::Left, Modifiers::none());

    let commands: Vec<_> = rx
        .try_iter()
        .filter_map(|event| match event {
            GuiEvent::CommandArgs { command, args } => Some((command, args)),
            _ => None,
        })
        .collect();
    assert_eq!(
        commands,
        vec![("tab-bar-move-tab-to".into(), vec![3, 1])]
    );
}

#[test]
fn wheel_on_tab_dispatches_tab_navigation_and_shift_moves_tabs() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(wheel_on_tab_dispatches_tab_navigation_and_shift_moves_tabs_inner)
        .unwrap()
        .join()
        .unwrap();
}

fn wheel_on_tab_dispatches_tab_navigation_and_shift_moves_tabs_inner() {
    let mut interp = Interp::new();
    interp
        .eval_str(
            "(progn (set-frame-parameter nil 'window-system 'ns) \
             (set-frame-parameter nil 'menu-bar-lines 0) \
             (set-frame-parameter nil 'tool-bar-lines 0) \
             (set-frame-parameter nil 'tab-bar-lines 1))",
        )
        .unwrap();
    let mut grid = render_grid_with_input_cached(&interp, 32, 5, None);
    grid.rows[0] = "Second tab                    ".into();
    grid.tab_bar_items.clear();
    grid.tab_bar_items.push(GridTabBarItem {
        row: 0,
        left: 0,
        width: 7,
        byte_range: Some((0, 7)),
        command: "tab-bar-select-tab".into(),
        command_id: None,
        argument: Some(2),
    });
    if grid.tab_bar_rows.is_empty() {
        grid.tab_bar_rows.push(GridTabBarRow {
            row: 0,
            positions: Vec::new(),
            image_positions: Vec::new(),
        });
    }

    let mut app = gpui::TestAppContext::single();
    let (tx, rx) = mpsc::channel();
    let handle = app.add_window(|_, cx| EditorView::new(tx, cx));
    handle
        .update(&mut app, move |view, window, cx| {
            window.activate_window();
            view.set_internal_border_width(3);
            view.grid = grid;
            cx.notify();
        })
        .unwrap();
    app.run_until_parked();

    let bounds = handle
        .update(&mut app, |view, _, _| {
            view.tab_hit_regions.borrow()[0].bounds
        })
        .unwrap();
    let position = point(
        px(3.0) + bounds.right() - px(0.25),
        px(3.0) + bounds.size.height / 2.0,
    );
    let mut visual = gpui::VisualTestContext::from_window(handle.into(), &app);
    for (delta, modifiers) in [
        (point(0.0, -1.0), Modifiers::none()),
        (point(0.0, 1.0), Modifiers::none()),
        (
            point(0.0, -1.0),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        (
            point(0.0, 1.0),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
    ] {
        visual.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Lines(delta),
            modifiers,
            ..Default::default()
        });
    }

    let events: Vec<_> = rx
        .try_iter()
        .filter_map(|event| match event {
            GuiEvent::Scroll {
                delta,
                horizontal,
                pixel_delta,
                modifiers,
                position,
            } => Some((delta, horizontal, pixel_delta, modifiers, position.area)),
            _ => None,
        })
        .collect();
    assert_eq!(events.len(), 4);
    assert_eq!(
        events.iter().map(|(delta, ..)| *delta).collect::<Vec<_>>(),
        vec![1.0, -1.0, 1.0, -1.0]
    );
    assert_eq!(
        events.iter().map(|(_, _, _, modifiers, _)| *modifiers).collect::<Vec<_>>(),
        vec![0, 0, CHAR_SHIFT, CHAR_SHIFT]
    );
    assert!(events
        .iter()
        .all(|(_, horizontal, pixels, _, area)| !horizontal
            && pixels.is_none()
            && *area == Some(MouseArea::TabBar)));

    visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
    let positions: Vec<_> = rx.try_iter().filter_map(|event| match event {
        GuiEvent::MouseDown { position, .. } | GuiEvent::MouseUp { position, .. } => Some(position),
        _ => None,
    }).collect();
    assert_eq!(positions.len(), 2);
    for position in positions {
        assert_eq!(position.area, Some(MouseArea::TabBar));
        assert_eq!(position.object, Some(MouseObject::TabBarItem { number: 2, close: false }));
    }
}
