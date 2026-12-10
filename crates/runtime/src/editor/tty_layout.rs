use super::{FrameRef, frame_of, reflow_frame_windows, reflow_frame_windows_with};
use crate::lisp::{Argv, EvalResult, Interp, Value};
use std::{cell::Cell, rc::Rc};

pub(crate) struct MenuItem {
    pub(crate) key: Value,
    pub(crate) label: String,
    pub(crate) column: usize,
    pub(crate) width: usize,
}

impl MenuItem {
    fn contains_column(&self, column: usize) -> bool {
        column >= self.column && column <= self.column + self.width
    }
}

pub(crate) struct DeviceGeometry {
    physical: Cell<(usize, usize)>,
    display: Cell<(usize, usize)>,
}

impl DeviceGeometry {
    pub(crate) fn new(size: (usize, usize)) -> Rc<Self> {
        Rc::new(Self { physical: Cell::new(size), display: Cell::new(size) })
    }

    pub(crate) fn display_size(&self, physical: (usize, usize)) -> (usize, usize) {
        if self.physical.replace(physical) != physical {
            self.display.set(physical);
        }
        self.display.get()
    }
}

pub(crate) struct Layout {
    pub(crate) menu_lines: usize,
    pub(crate) tab_lines: usize,
    pub(crate) menu: Vec<MenuItem>,
    pub(crate) device: Rc<DeviceGeometry>,
    pub(crate) resize_deferred: bool,
    pub(crate) resizing_minibuffer: bool,
    pub(crate) physical_size: (usize, usize),
}

impl Layout {
    pub(crate) fn visible_rows(&self, height: usize) -> (usize, usize) {
        // Leave room for a two-line text window and the minibuffer.
        let available = height.saturating_sub(3);
        let menu = self.menu_lines.min(available);
        (menu, self.tab_lines.min(available - menu))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Bar {
    Menu,
    Tab,
}

impl Bar {
    fn parameter(self) -> &'static str {
        match self {
            Self::Menu => "menu-bar-lines",
            Self::Tab => "tab-bar-lines",
        }
    }
}

pub(crate) fn initialize(
    i: &mut Interp,
    frame: &FrameRef,
    device: Rc<DeviceGeometry>,
    show_menu: bool,
    show_tabs: bool,
) {
    let physical_size = device.physical.get();
    frame.borrow_mut().tty_layout = Some(Layout {
        menu_lines: 0,
        tab_lines: 0,
        menu: Vec::new(),
        device,
        resize_deferred: false,
        resizing_minibuffer: false,
        physical_size,
    });
    for (bar, shown) in [(Bar::Menu, show_menu), (Bar::Tab, show_tabs)] {
        let parameter = i.q(bar.parameter());
        let value = crate::lisp::eval::plist_lookup(&frame.borrow().params, parameter)
            .unwrap_or(Value::Int(i128::from(shown)));
        set_bar_lines(i, frame, bar, &value);
    }
}

pub(crate) fn sync_physical_size(i: &mut Interp, frame: &FrameRef, physical: (usize, usize)) -> bool {
    let previous_width = {
        let mut frame = frame.borrow_mut();
        if let Some(layout) = &mut frame.tty_layout {
            layout.device.display_size(physical);
            let previous = std::mem::replace(&mut layout.physical_size, physical);
            if previous == physical {
                return false;
            }
            previous.0
        } else {
            if (frame.width, frame.height) == physical {
                return false;
            }
            frame.width
        }
    };
    reflow_frame_windows_with(frame, physical.0, physical.1, Some(i));
    if frame.borrow().tty_layout.is_some()
        && i.selected_frame.as_ref().is_some_and(|selected| Rc::ptr_eq(selected, frame))
        && let Some(minibuffer) = i.active_minibuffer()
    {
        if physical.0 > previous_width {
            let mut window = minibuffer.borrow_mut();
            if !window.suspend_hscroll {
                // Reconsider the automatic offset with the extra columns.
                // Explicitly requested minimum scrolling still applies.
                window.hscroll = window.min_hscroll;
            }
        }
        crate::frontend::update_tty_echo_area_after_resize(i);
    }
    true
}

pub(crate) fn resize(
    i: &Interp,
    frame: &FrameRef,
    width: Option<i128>,
    text_height: Option<i128>,
    pretend: bool,
) -> bool {
    let (before, after, device) = {
        let frame = frame.borrow();
        let Some(layout) = &frame.tty_layout else {
            return false;
        };
        let width = width.map_or(frame.width, |value| usize::try_from(value.max(1)).unwrap_or(usize::MAX));
        let height = text_height.map_or(frame.height, |value| {
            usize::try_from(value.max(2)).unwrap_or(usize::MAX).saturating_add(frame.text_margin)
        });
        ((frame.width, frame.height), (width, height), layout.device.clone())
    };
    if !pretend && super::frame_parameter_value(i, frame, "parent-frame").is_nil() {
        let reported = device.display.get();
        device.display.set((
            if before.0 == after.0 { reported.0 } else { after.0 },
            if before.1 == after.1 { reported.1 } else { after.1 },
        ));
    }
    reflow_frame_windows(frame, after.0, after.1);
    true
}

pub(crate) fn physical_size(frame: &FrameRef) -> Option<(usize, usize)> {
    frame.borrow().tty_layout.as_ref().map(|layout| layout.device.physical.get())
}

pub(crate) fn set_bar_lines(i: &mut Interp, frame: &FrameRef, bar: Bar, value: &Value) {
    let requested = value.int().and_then(|lines| i32::try_from(lines).ok()).unwrap_or(0);
    let lines = match bar {
        Bar::Menu => usize::from(
            requested > 0 && super::frame_parameter_value(i, frame, "parent-frame").is_nil(),
        ),
        Bar::Tab => requested.max(0) as usize,
    };
    let parameter = Value::Sym(i.q(bar.parameter()));
    let (width, height, added_rows) = {
        let mut frame = frame.borrow_mut();
        let height = frame.height;
        let Some(layout) = &mut frame.tty_layout else {
            return;
        };
        let (old_menu, old_tabs) = layout.visible_rows(height);
        match bar {
            Bar::Menu => {
                layout.menu_lines = lines;
                if lines == 0 {
                    layout.menu.clear();
                }
            }
            Bar::Tab => layout.tab_lines = lines,
        }
        let (menu, tabs) = layout.visible_rows(height);
        frame.params = crate::lisp::eval::plist_put_front(
            &frame.params,
            &parameter,
            Value::Int(lines as i128),
        );
        (frame.width, height, (menu + tabs).saturating_sub(old_menu + old_tabs))
    };
    if added_rows > 0 && let Some(minibuffer) = frame.borrow().separate_minibuffer() {
        let mut minibuffer = minibuffer.borrow_mut();
        minibuffer.height = minibuffer.height.saturating_sub(added_rows).max(1);
    }
    reflow_frame_windows(frame, width, height);
    if i.selected_frame.as_ref().is_some_and(|selected| Rc::ptr_eq(selected, frame)) {
        crate::frontend::update_tty_echo_area(i);
    }
}

pub(crate) fn menu_at_position(i: &mut Interp, args: Argv) -> EvalResult {
    let frame = frame_of(i, &super::arg(&args, 2))?;
    let frame = frame.borrow();
    let Some(column) = args[0].int().and_then(|column| usize::try_from(column).ok()) else {
        return Ok(Value::Nil);
    };
    let Some(layout) = &frame.tty_layout else {
        return Ok(Value::Nil);
    };
    if frame.dead || layout.menu_lines == 0 || args[1].int() != Some(0) {
        return Ok(Value::Nil);
    }
    let menu_item = layout
        .menu
        .iter()
        .find(|item| item.contains_column(column));
    Ok(menu_item.map_or(Value::Nil, |item| item.key.clone()))
}

pub(crate) fn adjacent_menu_column(frame: &super::Frame, column: i128, right: bool) -> Option<usize> {
    let column = usize::try_from(column).ok()?;
    let menu = &frame.tty_layout.as_ref()?.menu;
    let current = menu.iter().position(|item| item.contains_column(column))?;
    let target = if right { current + 1 } else { current + menu.len() - 1 };
    Some(menu[target % menu.len()].column)
}
