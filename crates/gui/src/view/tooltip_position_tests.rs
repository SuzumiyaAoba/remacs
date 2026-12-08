use super::{EditorView, TooltipPlacement, tooltip_placement};
use gpui::{TestAppContext, point, px, size};
use remacs_runtime::frontend::{
    CellColor, CellStyle, Grid, GridTooltip, GridTooltipPosition, GridTooltipRun,
};
use std::sync::mpsc;

#[test]
fn tip_position_uses_viewport_origin_for_pointer_and_absolute_edges() {
    let viewport = size(px(640.0), px(480.0));
    let pointer = point(px(100.0), px(120.0));
    let origin = (-1150, 80);
    assert_eq!(
        tooltip_placement(
            GridTooltipPosition {
                dx: 5,
                dy: -10,
                ..Default::default()
            },
            origin,
            viewport,
            pointer,
        ),
        TooltipPlacement {
            left: Some(px(105.0)),
            right: None,
            top: Some(px(110.0)),
            bottom: None,
        }
    );

    assert_eq!(
        tooltip_placement(
            GridTooltipPosition {
                pointer: Some((-1025, 210)),
                dx: 5,
                dy: -10,
                ..Default::default()
            },
            origin,
            viewport,
            pointer,
        ),
        TooltipPlacement {
            left: Some(px(130.0)),
            right: None,
            top: Some(px(120.0)),
            bottom: None,
        }
    );

    assert_eq!(
        tooltip_placement(
            GridTooltipPosition {
                left: Some(-1000),
                top: Some(300),
                ..Default::default()
            },
            origin,
            viewport,
            pointer,
        ),
        TooltipPlacement {
            left: Some(px(150.0)),
            right: None,
            top: Some(px(220.0)),
            bottom: None,
        }
    );

    assert_eq!(
        tooltip_placement(
            GridTooltipPosition {
                right: Some(-600),
                bottom: Some(500),
                ..Default::default()
            },
            origin,
            viewport,
            pointer,
        ),
        TooltipPlacement {
            left: None,
            right: Some(px(90.0)),
            top: None,
            bottom: Some(px(60.0)),
        }
    );
}

#[test]
fn pointer_tooltip_with_styled_text_fits_near_the_bottom_right_edge() {
    let mut app = TestAppContext::single_with_native_text_system();
    let (tx, _rx) = mpsc::channel();
    let (view, cx) = app.add_window_view(|_, cx| EditorView::new(tx, cx));
    let viewport = cx.update(|window, _| window.viewport_size());
    view.update(cx, |view, cx| {
        let mut grid = Grid::blank(40, 6);
        grid.tooltip = Some(GridTooltip {
            text: "styled tip".to_owned(),
            style: CellStyle {
                fg: Some(CellColor(0, 0, 255)),
                bg: Some(CellColor(255, 255, 0)),
                ..Default::default()
            },
            font_families: Vec::new(),
            max_size: (80, 40),
            runs: vec![GridTooltipRun {
                len: "styled tip".len(),
                style: CellStyle {
                    fg: Some(CellColor(255, 0, 0)),
                    bg: Some(CellColor(255, 255, 0)),
                    bold: true,
                    ..Default::default()
                },
            }],
        });
        let geometry = view.geometry.as_ref().expect("initial viewport geometry");
        grid.tooltip_position = Some(GridTooltipPosition {
            pointer: Some((
                geometry.frame_left + geometry.outer_width - 2,
                geometry.frame_top + geometry.outer_height - 2,
            )),
            ..Default::default()
        });
        view.grid = grid;
        cx.notify();
    });
    cx.run_until_parked();

    let tip = cx.debug_bounds("remacs-explicit-tooltip").expect("painted tooltip");
    assert!(tip.size.width > px(0.0) && tip.size.height > px(0.0));
    assert!(tip.left() >= px(0.0) && tip.top() >= px(0.0));
    assert!(tip.right() <= viewport.width && tip.bottom() <= viewport.height);
}

#[test]
fn wide_pointer_tooltip_wraps_inside_a_narrow_window() {
    let mut app = TestAppContext::single_with_native_text_system();
    let (tx, _rx) = mpsc::channel();
    let (view, cx) = app.add_window_view(|_, cx| EditorView::new(tx, cx));
    let viewport = size(px(200.0), px(160.0));
    cx.simulate_resize(viewport);
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        let mut grid = Grid::blank(20, 8);
        grid.tooltip = Some(GridTooltip {
            text: "Long tooltip text with 日本語 and several words that need to wrap.".into(),
            style: CellStyle::default(),
            font_families: Vec::new(),
            max_size: (80, 40),
            runs: Vec::new(),
        });
        let geometry = view.geometry.as_ref().expect("initial viewport geometry");
        grid.tooltip_position = Some(GridTooltipPosition {
            pointer: Some((
                geometry.frame_left + geometry.outer_width - 2,
                geometry.frame_top + geometry.outer_height - 2,
            )),
            ..Default::default()
        });
        view.grid = grid;
        cx.notify();
    });
    cx.run_until_parked();

    let tip = cx.debug_bounds("remacs-explicit-tooltip").expect("painted tooltip");
    assert!(tip.size.height > px(30.0), "{tip:?}");
    assert!(tip.left() >= px(0.0) && tip.top() >= px(0.0), "{tip:?}");
    assert!(tip.right() <= viewport.width && tip.bottom() <= viewport.height, "{tip:?}");

    let (width_limit, height_limit) = view.update(cx, |view, cx| {
        let geometry = view.geometry.as_ref().unwrap();
        view.grid.tooltip.as_mut().unwrap().max_size = (8, 2);
        view.grid.tooltip_position = Some(GridTooltipPosition {
            left: Some(geometry.frame_left + 10),
            top: Some(geometry.frame_top + 10),
            ..Default::default()
        });
        cx.notify();
        (view.cell_width * 8.0, view.line_height * 2.0)
    });
    cx.run_until_parked();

    let tip = cx.debug_bounds("remacs-explicit-tooltip").expect("painted tooltip");
    // GPUI rounds the painted bounds to physical pixels.
    assert!(
        tip.size.width <= width_limit + px(1.0) && tip.size.height <= height_limit + px(1.0),
        "{tip:?}; expected limits {width_limit:?} × {height_limit:?}"
    );
}
