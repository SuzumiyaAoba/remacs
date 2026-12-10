//! Logic thread and channel-backed implementation of the common input protocol.
pub(super) use remacs_runtime::frontend::MonitorGeometry;
use remacs_runtime::{
    frontend::{
        AppleScriptResult, ClipboardInfo, DragAction, FontSelection, FrameFontMetrics,
        FrameVisibility, Grid, GridImageSource, GridScrollBarOrientation, InputEvent, KeyIo,
        MonitorAttributeSymbols, MouseArea, MouseButton, MouseInput, MousePosition, MouseWheelDirection,
        NativeMenuCommandId, QuitRequest, fit_text_to_cells_with_tab_width,
        frame_relative_mouse_position, render_frame_grid_with_mouse_position_cached,
        render_grid_with_mouse_position_cached,
    },
    lisp::{Interp, Value},
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    io,
    ops::Range,
    rc::{Rc, Weak},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthChar;

#[cfg(test)]
mod clipboard_tests;
#[cfg(test)]
mod application_visibility_tests;
#[cfg(all(test, target_os = "macos"))]
mod frame_ready_tests;

pub(super) const COLOR_DROP_PREFIX: &str = "\u{1f}remacs-color-drop:";

fn same_mouse_face_position(left: Option<MousePosition>, right: Option<MousePosition>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.buffer_id == right.buffer_id
                && left.buffer_position == right.buffer_position
                && left.window_id == right.window_id
        }
        _ => false,
    }
}

fn cursor_blink_animation_active(grid: &Grid) -> bool {
    if !grid.blink_cursor {
        return false;
    }
    if grid.blink_blinks <= 0 {
        return true;
    }
    let elapsed = grid.blink_elapsed_since_input - grid.blink_delay;
    elapsed < grid.blink_interval.max(0.05) * 2.0 * grid.blink_blinks as f64
}

fn cursor_blink_visible_at(grid: &Grid, elapsed_since_input: f64) -> bool {
    if !grid.blink_cursor {
        return true;
    }
    let elapsed = elapsed_since_input - grid.blink_delay;
    let interval = grid.blink_interval.max(0.05);
    let completed = grid.blink_blinks > 0 && elapsed >= interval * 2.0 * grid.blink_blinks as f64;
    elapsed < 0.0 || completed || (elapsed / interval).floor() as u64 % 2 == 1
}

/// Messages the UI thread sends to the editor logic thread.
pub(super) enum GuiEvent {
    Xwidget(remacs_runtime::frontend::xwidget::XwidgetNotice),
    /// Input emitted by a particular native frame window.
    ForFrame {
        frame_id: usize,
        event: Box<GuiEvent>,
    },
    FrameVisibility {
        frame_id: usize,
        visibility: FrameVisibility,
    },
    FrameFontMetrics {
        frame_id: usize,
        metrics: FrameFontMetrics,
    },
    FrameOuterWindowId {
        frame_id: usize,
        outer_window_id: u32,
    },
    ColorDrop {
        position: Option<MousePosition>,
        color: String,
        background: bool,
    },
    #[cfg(target_os = "macos")]
    NativeService {
        name: String,
        argument: String,
    },
    FrameAppearance {
        frame_id: usize,
        appearance: &'static str,
    },
    FrameFocus {
        frame_id: usize,
        focused: bool,
    },
    SystemSleep {
        sleeping: bool,
    },
    FrameDeleteRequest {
        frame_id: usize,
    },
    PowerOff,
    Key(i128),
    #[cfg(target_os = "macos")]
    AttachedTerminalInput(InputEvent),
    Text(String),
    MenuCommand(String),
    NativeMenuCommand(NativeMenuCommandId),
    NativeToolBarCommand { command: NativeMenuCommandId, modifiers: i128 },
    PopupMenuSelection {
        menu_id: usize,
        index: Option<usize>,
    },
    PopupMenuScroll {
        menu_id: usize,
        delta_lines: f32,
    },
    PopupMenuHover {
        menu_id: usize,
        parent: Option<usize>,
        index: Option<usize>,
    },
    PopupMenuScrollAt {
        menu_id: usize,
        parent: Option<usize>,
        delta_lines: f32,
    },
    CommandArgs {
        command: String,
        args: Vec<i128>,
    },
    ReplaceText {
        range: Range<usize>,
        text: String,
    },
    Drop {
        position: Option<MousePosition>,
        urls: Vec<String>,
        action: String,
    },
    OpenFiles(Vec<(String, Option<usize>)>),
    Resize(usize, usize),
    Geometry(GuiGeometry),
    MouseMovePending(Arc<Mutex<CoalescedMouseMove>>),
    MouseMove {
        frame_id: Option<usize>,
        text_window_id: Option<usize>,
        position: Option<MousePosition>,
        /// Native pixel coordinates in the frontend's global desktop space.
        absolute_position: Option<(i128, i128)>,
        modifiers: i128,
    },
    MouseDragMove {
        position: Option<MousePosition>,
        modifiers: i128,
    },
    MouseDown {
        button: MouseButton,
        click_count: usize,
        modifiers: i128,
        position: MousePosition,
    },
    MouseUp {
        button: MouseButton,
        click_count: usize,
        dragged: bool,
        modifiers: i128,
        position: MousePosition,
    },
    TouchEnd {
        modifiers: i128,
        position: MousePosition,
    },
    Scroll {
        delta: f32,
        horizontal: bool,
        pixel_delta: Option<(i128, i128)>,
        modifiers: i128,
        position: MousePosition,
    },
    ScrollBar {
        window_id: usize,
        orientation: GridScrollBarOrientation,
        offset: usize,
        max_offset: usize,
        text_width: usize,
        mouse: Option<MouseInput>,
    },
}

#[derive(Default)]
pub(super) struct CoalescedMouseMove {
    pending: bool,
    latest: Option<MouseMoveData>,
}

struct MouseMoveData {
    frame_id: Option<usize>,
    text_window_id: Option<usize>,
    position: Option<MousePosition>,
    absolute_position: Option<(i128, i128)>,
    modifiers: i128,
}

impl GuiEvent {
    pub(super) fn resolve_mouse_move(self) -> Option<Self> {
        match self {
            Self::MouseMovePending(batch) => batch.lock().ok()?.take_event(),
            event => Some(event),
        }
    }
}

impl CoalescedMouseMove {
    fn take_event(&mut self) -> Option<GuiEvent> {
        self.pending = false;
        self.latest.take().map(|mouse| GuiEvent::MouseMove {
            frame_id: mouse.frame_id,
            text_window_id: mouse.text_window_id,
            position: mouse.position,
            absolute_position: mouse.absolute_position,
            modifiers: mouse.modifiers,
        })
    }
}

fn discardable_gui_input(event: &GuiEvent) -> bool {
    match event {
        GuiEvent::ForFrame { event, .. } => discardable_gui_input(event),
        #[cfg(target_os = "macos")]
        GuiEvent::AttachedTerminalInput(_) => true,
        GuiEvent::ColorDrop { .. }
        | GuiEvent::Key(_)
        | GuiEvent::Text(_)
        | GuiEvent::MenuCommand(_)
        | GuiEvent::NativeMenuCommand(_)
        | GuiEvent::NativeToolBarCommand { .. }
        | GuiEvent::PopupMenuSelection { .. }
        | GuiEvent::PopupMenuScroll { .. }
        | GuiEvent::PopupMenuHover { .. }
        | GuiEvent::PopupMenuScrollAt { .. }
        | GuiEvent::CommandArgs { .. }
        | GuiEvent::ReplaceText { .. }
        | GuiEvent::Drop { .. }
        | GuiEvent::OpenFiles(_)
        | GuiEvent::MouseMovePending(_)
        | GuiEvent::MouseMove { .. }
        | GuiEvent::MouseDragMove { .. }
        | GuiEvent::MouseDown { .. }
        | GuiEvent::MouseUp { .. }
        | GuiEvent::TouchEnd { .. }
        | GuiEvent::Scroll { .. }
        | GuiEvent::ScrollBar { mouse: None, .. } => true,
        GuiEvent::ScrollBar { mouse: Some(_), .. } => false,
        #[cfg(target_os = "macos")]
        GuiEvent::NativeService { .. } => true,
        GuiEvent::FrameVisibility { .. }
        | GuiEvent::Xwidget(_)
        | GuiEvent::FrameFocus { .. }
        | GuiEvent::FrameAppearance { .. }
        | GuiEvent::FrameOuterWindowId { .. }
        | GuiEvent::SystemSleep { .. }
        | GuiEvent::FrameDeleteRequest { .. }
        | GuiEvent::FrameFontMetrics { .. }
        | GuiEvent::PowerOff
        | GuiEvent::Resize(..)
        | GuiEvent::Geometry(..) => false,
    }
}

fn discard_mouse_move_batch(event: &GuiEvent) {
    if let GuiEvent::MouseMovePending(batch) = event
        && let Ok(mut batch) = batch.lock()
    {
        batch.pending = false;
        batch.latest = None;
    }
}

#[derive(Clone)]
pub(super) struct FrameEventSender {
    sender: Sender<GuiEvent>,
    frame_id: Rc<std::cell::Cell<Option<usize>>>,
    pending_delete_request: Rc<Cell<bool>>,
    quit_request: Option<Arc<QuitRequest>>,
    mouse_move_batch: Rc<RefCell<Option<Arc<Mutex<CoalescedMouseMove>>>>>,
}

impl FrameEventSender {
    pub(super) fn new(
        sender: Sender<GuiEvent>,
        frame_id: Option<usize>,
        quit_request: Option<Arc<QuitRequest>>,
    ) -> Self {
        Self {
            sender,
            frame_id: Rc::new(std::cell::Cell::new(frame_id)),
            pending_delete_request: Rc::new(Cell::new(false)),
            quit_request,
            mouse_move_batch: Rc::new(RefCell::new(None)),
        }
    }

    fn close_mouse_move_batch(&self) {
        self.mouse_move_batch.borrow_mut().take();
    }

    pub(super) fn set_frame_id(&self, frame_id: usize) {
        self.frame_id.set(Some(frame_id));
        if self.pending_delete_request.replace(false) {
            let _ = self.send_delete_request(frame_id);
        }
    }

    pub(super) fn frame_id(&self) -> Option<usize> {
        self.frame_id.get()
    }

    pub(super) fn send_delete_request(
        &self,
        frame_id: usize,
    ) -> Result<(), mpsc::SendError<GuiEvent>> {
        self.close_mouse_move_batch();
        self.sender.send(GuiEvent::FrameDeleteRequest { frame_id })
    }

    pub(super) fn send_delete_request_or_defer(&self) -> Result<(), mpsc::SendError<GuiEvent>> {
        if let Some(frame_id) = self.frame_id() {
            self.send_delete_request(frame_id)
        } else {
            self.pending_delete_request.set(true);
            Ok(())
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn send_frame_appearance(&self, frame_id: usize, appearance: &'static str) {
        self.close_mouse_move_batch();
        let _ = self.sender.send(GuiEvent::FrameAppearance { frame_id, appearance });
    }

    pub(super) fn send_focus_update(
        &self,
        frame_id: usize,
        focused: bool,
    ) -> Result<(), mpsc::SendError<GuiEvent>> {
        self.close_mouse_move_batch();
        self.sender.send(GuiEvent::FrameFocus { frame_id, focused })
    }

    pub(super) fn send_outer_window_id(
        &self,
        frame_id: usize,
        outer_window_id: u32,
    ) -> Result<(), mpsc::SendError<GuiEvent>> {
        self.close_mouse_move_batch();
        self.sender.send(GuiEvent::FrameOuterWindowId { frame_id, outer_window_id })
    }

    pub(super) fn send(&self, event: GuiEvent) -> Result<(), mpsc::SendError<GuiEvent>> {
        self.close_mouse_move_batch();
        if matches!(&event, GuiEvent::Key(7))
            && let Some(quit_request) = &self.quit_request
        {
            quit_request.request();
        }
        let event = match self.frame_id.get() {
            Some(frame_id) => GuiEvent::ForFrame {
                frame_id,
                event: Box::new(event),
            },
            None => event,
        };
        self.sender.send(event)
    }

    pub(super) fn send_mouse_move(
        &self,
        position: Option<MousePosition>,
        absolute_position: Option<(i128, i128)>,
    ) -> Result<(), mpsc::SendError<GuiEvent>> {
        self.send_mouse_move_for_window(position, absolute_position, None, 0)
    }

    pub(super) fn send_mouse_move_for_window(
        &self,
        position: Option<MousePosition>,
        absolute_position: Option<(i128, i128)>,
        text_window_id: Option<usize>,
        modifiers: i128,
    ) -> Result<(), mpsc::SendError<GuiEvent>> {
        let mut notify = false;
        let batch = {
            let mut current = self.mouse_move_batch.borrow_mut();
            let batch = current
                .get_or_insert_with(|| Arc::new(Mutex::new(CoalescedMouseMove::default())))
                .clone();
            let mut batch_state = batch.lock().unwrap();
            batch_state.latest = Some(MouseMoveData {
                frame_id: self.frame_id.get(),
                text_window_id,
                position,
                absolute_position,
                modifiers,
            });
            if !batch_state.pending {
                batch_state.pending = true;
                notify = true;
            }
            drop(batch_state);
            batch
        };
        if notify {
            self.sender.send(GuiEvent::MouseMovePending(batch))
        } else {
            Ok(())
        }
    }

    pub(super) fn send_mouse_drag_move(
        &self,
        position: Option<MousePosition>,
        modifiers: i128,
    ) -> Result<(), mpsc::SendError<GuiEvent>> {
        self.send(GuiEvent::MouseDragMove {
            position,
            modifiers,
        })
    }
}

/// A frame's render snapshot, sent from the logic thread to the GPUI thread.
/// It contains no Lisp objects, keeping the `Interp` on its logic thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FramePosition {
    Pixels(i128),
    Ratio(f64),
    FromStart(f64),
    FromEnd(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FrameSizeSpec {
    NativePixels(usize),
    TextPixels(usize),
    Ratio(f64),
}

fn frame_position_offset(value: &Value) -> Option<f64> {
    match value {
        Value::Int(value) => Some(*value as f64),
        Value::Float(value) if value.is_finite() => Some(**value),
        Value::Cons(cons) => {
            let cons = cons.borrow();
            match (&cons.car, &cons.cdr) {
                (Value::Int(value), Value::Nil) => Some(*value as f64),
                (Value::Float(value), Value::Nil) if value.is_finite() => Some(**value),
                _ => None,
            }
        }
        _ => None,
    }
}

fn frame_position_parameter(
    i: &Interp,
    frame: &remacs_runtime::editor::FrameRef,
    name: &str,
) -> Option<FramePosition> {
    let value = frame_parameter_value(i, frame, name);
    frame_position_from_value(i, &value)
}

fn frame_position_from_value(i: &Interp, value: &Value) -> Option<FramePosition> {
    match value {
        Value::Int(value) => Some(FramePosition::Pixels(*value)),
        Value::Float(value) if value.is_finite() => Some(FramePosition::Ratio(**value)),
        Value::Cons(cons) => {
            let (direction, offset) = {
                let cons = cons.borrow();
                (cons.car.clone(), cons.cdr.clone())
            };
            let Value::Sym(direction) = direction else {
                return None;
            };
            let offset = frame_position_offset(&offset)?;
            match i.symbol_name(direction).as_str() {
                "+" => Some(FramePosition::FromStart(offset)),
                "-" => Some(FramePosition::FromEnd(offset)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn frame_size_from_value(i: &Interp, value: &Value) -> Option<FrameSizeSpec> {
    match value {
        Value::Float(ratio) if ratio.is_finite() && (0.0..=1.0).contains(&**ratio) => {
            Some(FrameSizeSpec::Ratio(**ratio))
        }
        Value::Cons(cons) => {
            let (unit, value) = {
                let cons = cons.borrow();
                (cons.car.clone(), cons.cdr.clone())
            };
            let Value::Sym(unit) = unit else {
                return None;
            };
            let Value::Int(pixels) = value else {
                return None;
            };
            if i.symbol_name(unit) == "text-pixels" {
                usize::try_from(pixels.max(0))
                    .ok()
                    .map(FrameSizeSpec::TextPixels)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn frame_size_parameter(
    i: &Interp,
    frame: &remacs_runtime::editor::FrameRef,
    name: &str,
) -> Option<FrameSizeSpec> {
    let value = frame_parameter_value(i, frame, name);
    frame_size_from_value(i, &value)
}

#[cfg(test)]
mod frame_position_parameter_tests {
    use super::{
        FramePosition, FrameSizeSpec, frame_position_from_value, frame_size_from_value,
    };
    use remacs_runtime::{lisp::Interp, lisp::Value};

    #[test]
    fn parses_fractional_and_edge_relative_frame_positions() {
        let mut interp = Interp::new();
        let ratio = interp.eval_str("0.5").unwrap();
        let from_start = interp.eval_str("'(+ 60)").unwrap();
        let from_end = interp.eval_str("'(- 30)").unwrap();
        let invalid = interp.eval_str("'(left . 30)").unwrap();

        assert_eq!(
            frame_position_from_value(&interp, &ratio),
            Some(FramePosition::Ratio(0.5))
        );
        assert_eq!(
            frame_position_from_value(&interp, &from_start),
            Some(FramePosition::FromStart(60.0))
        );
        assert_eq!(
            frame_position_from_value(&interp, &from_end),
            Some(FramePosition::FromEnd(30.0))
        );
        assert_eq!(
            frame_position_from_value(&interp, &Value::Int(-20)),
            Some(FramePosition::Pixels(-20))
        );
        assert_eq!(frame_position_from_value(&interp, &invalid), None);
    }

    #[test]
    fn parses_ratio_and_text_pixel_frame_sizes() {
        let mut interp = Interp::new();
        let ratio = interp.eval_str("0.5").unwrap();
        let pixels = interp.eval_str("'(text-pixels . 720)").unwrap();
        let invalid = interp.eval_str("'(other-pixels . 720)").unwrap();

        assert_eq!(
            frame_size_from_value(&interp, &ratio),
            Some(FrameSizeSpec::Ratio(0.5))
        );
        assert_eq!(
            frame_size_from_value(&interp, &pixels),
            Some(FrameSizeSpec::TextPixels(720))
        );
        assert_eq!(frame_size_from_value(&interp, &invalid), None);
    }
}

#[derive(Clone)]
pub(super) struct FrameSnapshot {
    pub frame_id: usize,
    pub primary_frame_id: Option<usize>,
    pub image_cache_entries: Arc<Mutex<HashMap<GridImageSource, usize>>>,
    pub image_cache_size: Arc<AtomicUsize>,
    pub name: String,
    pub icon_name: Option<String>,
    pub icon_type: Option<FrameIconType>,
    pub icon_left: Option<i128>,
    pub icon_top: Option<i128>,
    pub parent_frame: Option<usize>,
    pub visibility: FrameVisibility,
    pub modifier_mapping: super::keys::ModifierMapping,
    pub alpha_active: Option<u8>,
    pub alpha_inactive: Option<u8>,
    pub alpha_background: u8,
    pub borders_respect_alpha_background: bool,
    pub width: usize,
    pub height: usize,
    pub width_size: Option<FrameSizeSpec>,
    pub height_size: Option<FrameSizeSpec>,
    pub workarea_size: Option<(usize, usize)>,
    pub native_viewport_managed: bool,
    pub viewport_generation: Option<u64>,
    #[cfg(target_os = "macos")]
    pub native_tool_bar: Option<Vec<remacs_runtime::frontend::PreparedToolBarItem>>,
    pub internal_border_width: usize,
    pub left: Option<FramePosition>,
    pub top: Option<FramePosition>,
    pub user_position: bool,
    pub user_size: bool,
    pub override_redirect: bool,
    pub keep_ratio: bool,
    pub undecorated: bool,
    pub ns_transparent_titlebar: bool,
    pub ns_appearance: Option<gpui::WindowAppearance>,
    /// An absent update keeps the current AppKit proxy file.
    pub represented_file: Option<Option<String>>,
    pub document_edited: Option<bool>,
    pub fullscreen: Option<String>,
    pub auto_raise: bool,
    pub auto_lower: bool,
    pub z_group: Option<String>,
    pub no_accept_focus: bool,
    pub no_focus_on_map: bool,
    pub skip_taskbar: bool,
    pub sticky: bool,
    pub shaded: bool,
    pub min_width: Option<usize>,
    pub min_height: Option<usize>,
    pub drag_with_header_line: bool,
    pub drag_with_mode_line: bool,
    pub drag_internal_border: bool,
    pub grid: Grid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FrameIconType {
    Default,
    Bitmap(String),
}

fn frame_snapshot(
    i: &Interp,
    frame: &remacs_runtime::editor::FrameRef,
    width: usize,
    height: usize,
    primary_frame_id: Option<usize>,
    image_cache_entries: Arc<Mutex<HashMap<GridImageSource, usize>>>,
    workarea_size: Option<(usize, usize)>,
    grid: Grid,
) -> FrameSnapshot {
    let frame_id = frame.borrow().id;
    let parent_frame = match frame_parameter_value(i, frame, "parent-frame") {
        Value::Frame(parent) if !parent.borrow().dead => Some(parent.borrow().id),
        _ => None,
    };
    let name = frame.borrow().name.borrow().to_string();
    let int_param = |name: &str| frame_parameter_value(i, frame, name).int();
    let internal_border_width = int_param("internal-border-width")
        .and_then(|width| usize::try_from(width).ok())
        .unwrap_or(0);
    let (alpha_active, alpha_inactive) = frame_alpha(i, frame);
    let viewport_request = remacs_runtime::editor::ns_frame::viewport_request(frame);
    let alpha_background = frame_alpha_background(i, frame);
    let fullscreen = match frame_parameter_value(i, frame, "fullscreen") {
        Value::Sym(symbol) => Some(i.symbol_name(symbol)),
        _ => None,
    };
    let z_group = match frame_parameter_value(i, frame, "z-group") {
        Value::Sym(symbol) => Some(i.symbol_name(symbol)),
        _ => None,
    };
    FrameSnapshot {
        frame_id,
        primary_frame_id,
        image_cache_entries,
        image_cache_size: i.gui_image_cache_size.clone(),
        name,
        icon_name: match frame_parameter_value(i, frame, "icon-name") {
            Value::Str(icon_name) => Some(icon_name.borrow().to_unicode_lossy()),
            _ => None,
        },
        icon_type: match frame_parameter_value(i, frame, "icon-type") {
            Value::Nil => None,
            Value::Str(path) => Some(FrameIconType::Bitmap(path.borrow().to_unicode_lossy())),
            _ => Some(FrameIconType::Default),
        },
        icon_left: int_param("icon-left"),
        icon_top: int_param("icon-top"),
        parent_frame,
        visibility: remacs_runtime::editor::frame_visibility(i, frame),
        modifier_mapping: super::keys::ModifierMapping::from_interp(i),
        alpha_active,
        alpha_inactive,
        alpha_background,
        borders_respect_alpha_background: frame_parameter_value(
            i,
            frame,
            "borders-respect-alpha-background",
        )
        .truthy(),
        width,
        height,
        width_size: viewport_request
            .map(|request| FrameSizeSpec::NativePixels(request.size.0))
            .or_else(|| frame_size_parameter(i, frame, "width")),
        height_size: viewport_request
            .map(|request| FrameSizeSpec::NativePixels(request.size.1))
            .or_else(|| frame_size_parameter(i, frame, "height")),
        workarea_size,
        native_viewport_managed: remacs_runtime::editor::ns_frame::has_native_layout(frame),
        viewport_generation: viewport_request.map(|request| request.generation),
        #[cfg(target_os = "macos")]
        native_tool_bar: remacs_runtime::editor::ns_frame::native_tool_bar_requested(i, frame)
            .then(|| remacs_runtime::frontend::prepared_tool_bar(i, frame_id).to_vec()),
        internal_border_width,
        left: frame_position_parameter(i, frame, "left"),
        top: frame_position_parameter(i, frame, "top"),
        user_position: frame_parameter_value(i, frame, "user-position").truthy(),
        user_size: frame_parameter_value(i, frame, "user-size").truthy(),
        override_redirect: frame_parameter_value(i, frame, "override-redirect").truthy(),
        keep_ratio: matches!(
            frame_parameter_value(i, frame, "keep-ratio"),
            Value::Sym(symbol) if i.symbol_name(symbol) == "t"
        ),
        undecorated: frame_parameter_value(i, frame, "undecorated").truthy(),
        ns_transparent_titlebar: frame_parameter_value(i, frame, "ns-transparent-titlebar")
            .truthy(),
        ns_appearance: frame_ns_appearance(i, frame),
        represented_file: frame_proxy_file(i, frame),
        document_edited: frame_document_edited(i, frame),
        fullscreen,
        auto_raise: frame_parameter_value(i, frame, "auto-raise").truthy(),
        auto_lower: frame_parameter_value(i, frame, "auto-lower").truthy(),
        z_group,
        no_accept_focus: frame_parameter_value(i, frame, "no-accept-focus").truthy(),
        no_focus_on_map: frame_parameter_value(i, frame, "no-focus-on-map").truthy(),
        skip_taskbar: frame_parameter_value(i, frame, "skip-taskbar").truthy(),
        sticky: frame_parameter_value(i, frame, "sticky").truthy(),
        shaded: frame_parameter_value(i, frame, "shaded").truthy(),
        min_width: frame_minimum(i, frame, "min-width"),
        min_height: frame_minimum(i, frame, "min-height"),
        drag_with_header_line: frame_parameter_value(i, frame, "drag-with-header-line").truthy(),
        drag_with_mode_line: frame_parameter_value(i, frame, "drag-with-mode-line").truthy(),
        drag_internal_border: frame_parameter_value(i, frame, "drag-internal-border").truthy(),
        grid,
    }
}

#[derive(Default)]
struct FrameSnapshotMailboxState {
    latest: Option<Vec<FrameSnapshot>>,
    notification_queued: bool,
}

/// Keeps only the newest frame snapshots while the UI thread is busy.
#[derive(Default)]
pub(super) struct FrameSnapshotMailbox {
    state: Mutex<FrameSnapshotMailboxState>,
}

impl FrameSnapshotMailbox {
    fn publish(
        self: &Arc<Self>,
        sender: &smol::channel::Sender<GuiRequest>,
        snapshots: Vec<FrameSnapshot>,
    ) -> io::Result<()> {
        let (notify, stale_snapshots) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| io::Error::other("frame snapshot mailbox is poisoned"))?;
            let stale_snapshots = state.latest.replace(snapshots);
            let notify = !state.notification_queued;
            state.notification_queued = true;
            (notify, stale_snapshots)
        };
        drop(stale_snapshots);

        if notify
            && sender
                .send_blocking(GuiRequest::FrameSnapshots(self.clone()))
                .is_err()
        {
            if let Ok(mut state) = self.state.lock() {
                state.notification_queued = false;
            }
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "gui window closed",
            ));
        }
        Ok(())
    }

    pub(super) fn take_latest(&self) -> Option<Vec<FrameSnapshot>> {
        let mut state = self.state.lock().ok()?;
        state.notification_queued = false;
        state.latest.take()
    }

    pub(super) fn has_frames_or_clear(&self) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state
            .latest
            .as_ref()
            .is_some_and(|frames| !frames.is_empty())
        {
            return true;
        }
        state.notification_queued = false;
        state.latest = None;
        false
    }
}

#[derive(Clone, Copy)]
pub(super) struct InitialFrameSize {
    pub frame_id: usize,
    pub width: usize,
    pub height: usize,
    pub internal_border_width: usize,
    pub has_size_parameter: bool,
    pub left: Option<FramePosition>,
    pub top: Option<FramePosition>,
    pub has_position_parameter: bool,
    pub user_position: bool,
    pub user_size: bool,
    pub override_redirect: bool,
    pub undecorated: bool,
    pub no_accept_focus: bool,
    pub skip_taskbar: bool,
    pub sticky: bool,
    pub shaded: bool,
    pub min_width: Option<usize>,
    pub min_height: Option<usize>,
}

pub(super) enum GuiRequest {
    OpenDisplay {
        reply: SyncSender<()>,
    },
    #[cfg(target_os = "macos")]
    DisplayMetrics {
        reply: SyncSender<Option<remacs_runtime::frontend::DisplayMetrics>>,
    },
    #[cfg(target_os = "macos")]
    DisplayMonitors {
        reply: SyncSender<remacs_runtime::frontend::DisplayMonitors>,
    },
    #[cfg(target_os = "macos")]
    Xwidget {
        widget: u64,
        operation: remacs_runtime::frontend::xwidget::XwidgetOperation,
        reply: SyncSender<Result<remacs_runtime::frontend::xwidget::XwidgetReply, String>>,
    },
    FrameSnapshots(Arc<FrameSnapshotMailbox>),
    FrameReady {
        frame_id: usize,
        reply: SyncSender<Result<bool, String>>,
    },
    #[cfg(target_os = "macos")]
    NativeFrameGeometry {
        frame_id: usize,
        reply: SyncSender<Option<remacs_runtime::frontend::NativeFrameGeometry>>,
    },
    CurrentMousePosition {
        frame_id: usize,
        relative_to_frame: bool,
        reply: SyncSender<Option<(i128, i128)>>,
    },
    FrameVisibility {
        frame_id: usize,
        visibility: FrameVisibility,
    },
    FrameOrder {
        frame_id: usize,
        raise: bool,
    },
    FrameRestack {
        frame_id: usize,
        relative_to: usize,
        above: bool,
        reply: SyncSender<Result<(), String>>,
    },
    SendItems {
        frame_id: usize,
        items: Vec<String>,
        reply: SyncSender<Result<(), String>>,
    },
    FrameListZOrder {
        reply: SyncSender<Result<Vec<usize>, String>>,
    },
    WarpPointer {
        frame_id: usize,
        x: i128,
        y: i128,
        absolute: bool,
        reply: SyncSender<Result<Option<(i128, i128)>, String>>,
    },
    Bell {
        frame_id: Option<usize>,
        visible: bool,
    },
    ColorPanel {
        frame_id: usize,
        reply: SyncSender<Result<(), String>>,
    },
    FontFamilyList {
        frame_id: usize,
        reply: SyncSender<Result<Vec<String>, String>>,
    },
    #[cfg(target_os = "macos")]
    DefaultFixedPitchFont {
        reply: SyncSender<Option<(String, f64)>>,
    },
    #[cfg(target_os = "macos")]
    FontFaces {
        family: Option<String>,
        reply: SyncSender<Vec<remacs_runtime::frontend::NativeFontFace>>,
    },
    #[cfg(target_os = "macos")]
    FontCoverage {
        name: String,
        character: char,
        reply: SyncSender<Option<bool>>,
    },
    #[cfg(target_os = "macos")]
    FontGlyphs {
        name: String,
        size: f64,
        characters: Vec<u32>,
        reply: SyncSender<Option<Vec<Option<remacs_runtime::frontend::FontGlyph>>>>,
    },
    #[cfg(target_os = "macos")]
    FontVariations {
        name: String,
        character: char,
        reply: SyncSender<Vec<(u32, u16)>>,
    },
    #[cfg(target_os = "macos")]
    ShapeFontGlyphs {
        name: String,
        size: f64,
        characters: Vec<u32>,
        reply: SyncSender<Option<Vec<remacs_runtime::frontend::ShapedFontGlyph>>>,
    },
    FontInfo {
        frame_id: usize,
        name: String,
        reply: SyncSender<Result<Option<remacs_runtime::frontend::FontInfo>, String>>,
    },
    ResolveFontAt {
        frame_id: usize,
        style: remacs_runtime::frontend::FontAtStyle,
        reply: SyncSender<Result<Option<String>, String>>,
    },
    GlyphAdvances {
        frame_id: usize,
        glyphs: Vec<remacs_runtime::frontend::FontGlyphKey>,
        family_alternatives: Vec<Vec<String>>,
        fontset_fallbacks: HashMap<char, Vec<remacs_runtime::frontend::FontsetCandidate>>,
        reply: SyncSender<Result<Vec<Option<u32>>, String>>,
    },
    #[cfg(target_os = "macos")]
    NativeFontAt {
        frame_id: usize,
        style: remacs_runtime::frontend::FontAtStyle,
        character: Option<char>,
        fallbacks: Vec<remacs_runtime::frontend::FontsetCandidate>,
        reply: SyncSender<Result<Option<remacs_runtime::frontend::OpenedFont>, String>>,
    },
    ImageInfo {
        max_image_size: Option<remacs_runtime::frontend::GridImageSizeLimit>,
        frame_id: usize,
        source: remacs_runtime::frontend::GridImageSource,
        index: Option<usize>,
        reply: SyncSender<Result<Option<remacs_runtime::frontend::ImageInfo>, String>>,
    },
    FlushImage {
        frame_ids: Vec<usize>,
        source: remacs_runtime::frontend::GridImageSource,
        reply: SyncSender<Result<(), String>>,
    },
    ClearImageCache {
        frame_ids: Option<Vec<usize>>,
        filename: Option<String>,
        reply: SyncSender<Result<(), String>>,
    },
    ReconsiderFrameFonts {
        frame_id: usize,
        reply: SyncSender<Result<(), String>>,
    },
    #[cfg(target_os = "macos")]
    FontSelection {
        frame_id: usize,
        current: FontSelection,
        reply: SyncSender<Result<Option<FontSelection>, String>>,
    },
    AboutPanel {
        version: String,
        reply: SyncSender<Result<(), String>>,
    },
    CharacterPalette {
        frame_id: usize,
        reply: SyncSender<Result<(), String>>,
    },
    HideApp {
        hide: bool,
        reply: SyncSender<Result<(), String>>,
    },
    ActivateUnhideApp {
        frame_id: Option<usize>,
        bring_frame_to_front: bool,
        reply: SyncSender<Result<(), String>>,
    },
    UnhideApp {
        reply: SyncSender<Result<(), String>>,
    },
    HideOtherApps(SyncSender<Result<(), String>>),
    Prompt {
        frame_id: usize,
        message: String,
        detail: Option<String>,
        header: Option<bool>,
        items: Vec<remacs_runtime::frontend::DialogItem>,
        reply: SyncSender<Result<Option<usize>, String>>,
    },
    FileDialog {
        frame_id: Option<usize>,
        prompt: String,
        directory: Option<String>,
        must_match: bool,
        initial: Option<String>,
        directory_only: bool,
        reply: SyncSender<Result<Option<std::path::PathBuf>, String>>,
    },
    BeginDrag {
        frame_id: usize,
        text: Option<String>,
        paths: Vec<String>,
        action: DragAction,
        return_frame_mode: remacs_runtime::frontend::DragReturnFrameMode,
        allow_same_frame: bool,
        follow_tooltip: bool,
        tooltip: Option<String>,
        started: SyncSender<Result<(), String>>,
        completed: SyncSender<remacs_runtime::frontend::DragResult>,
    },
    EndDrag {
        frame_id: usize,
    },
    #[cfg(target_os = "macos")]
    AppleScript {
        script: String,
        reply: SyncSender<Result<AppleScriptResult, String>>,
    },
    #[cfg(target_os = "macos")]
    PerformService {
        service: String,
        send: Option<String>,
        reply: SyncSender<Result<Option<String>, String>>,
    },
    #[cfg(target_os = "macos")]
    DockBadge {
        badge: Option<String>,
        reply: SyncSender<Result<(), String>>,
    },
    #[cfg(target_os = "macos")]
    DockProgress {
        progress: Option<f64>,
        reply: SyncSender<Result<(), String>>,
    },
    #[cfg(target_os = "macos")]
    UserAttention {
        urgency: Option<remacs_runtime::frontend::UserAttentionUrgency>,
        reply: SyncSender<Result<(), String>>,
    },
}

#[derive(Clone, PartialEq)]
pub(super) struct GuiGeometry {
    pub cols: usize,
    pub rows: usize,
    pub pixel_width: i128,
    pub pixel_height: i128,
    pub outer_width: i128,
    pub outer_height: i128,
    pub char_width: i128,
    pub char_height: i128,
    pub scale_factor: f64,
    pub frame_left: i128,
    pub frame_top: i128,
    /// Pixel offset from the outer frame origin to the content origin.
    pub content_top_offset: i128,
    /// Title and external tool bar heights in AppKit points.
    pub native_bars: Option<(i128, i128)>,
    pub applied_viewport_generation: Option<u64>,
    pub fullscreen_mode: Option<&'static str>,
    pub current_display_id: Option<u32>,
    pub monitors: Vec<MonitorGeometry>,
}

#[derive(Clone, Copy)]
pub(super) struct GeometrySymbols {
    pub pixel_width: remacs_runtime::lisp::value::SymId,
    pub pixel_height: remacs_runtime::lisp::value::SymId,
    pub char_width: remacs_runtime::lisp::value::SymId,
    pub char_height: remacs_runtime::lisp::value::SymId,
    pub grid_cols: remacs_runtime::lisp::value::SymId,
    pub grid_rows: remacs_runtime::lisp::value::SymId,
    pub scale_factor: remacs_runtime::lisp::value::SymId,
    pub frame_left: remacs_runtime::lisp::value::SymId,
    pub frame_top: remacs_runtime::lisp::value::SymId,
    pub monitor_attributes: remacs_runtime::lisp::value::SymId,
    pub monitor: MonitorAttributeSymbols,
    pub frame_geometry: remacs_runtime::lisp::value::SymId,
    pub outer_position: remacs_runtime::lisp::value::SymId,
    pub outer_size: remacs_runtime::lisp::value::SymId,
    pub external_border_size: remacs_runtime::lisp::value::SymId,
    pub title_bar_size: remacs_runtime::lisp::value::SymId,
    pub menu_bar_external: remacs_runtime::lisp::value::SymId,
    pub menu_bar_size: remacs_runtime::lisp::value::SymId,
    pub tool_bar_external: remacs_runtime::lisp::value::SymId,
    pub tool_bar_position: remacs_runtime::lisp::value::SymId,
    pub tool_bar_size: remacs_runtime::lisp::value::SymId,
    pub top: remacs_runtime::lisp::value::SymId,
    pub internal_border_width: remacs_runtime::lisp::value::SymId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClipboardTarget {
    Clipboard,
    Primary,
}

pub(super) enum ClipboardRequest {
    Ready(Arc<AtomicBool>),
    Read(ClipboardTarget, SyncSender<Result<Option<String>, String>>),
    ReadInfo(SyncSender<Result<Option<ClipboardInfo>, String>>),
    Write(
        ClipboardTarget,
        String,
        Option<SyncSender<Result<(), String>>>,
    ),
    ReadChangeCount(SyncSender<Result<Option<u64>, String>>),
    WriteWithChangeCount(String, SyncSender<Result<Option<u64>, String>>),
    Clear(Option<SyncSender<Result<(), String>>>),
    ClearIfChangeCount(u64, SyncSender<Result<(), String>>),
}

#[cfg(test)]
mod dialog_tests;

struct GuiDialogBackend {
    requests: smol::channel::Sender<GuiRequest>,
    quit_request: Arc<QuitRequest>,
}

impl remacs_runtime::frontend::DialogBackend for GuiDialogBackend {
    fn choose(
        &self,
        frame_id: usize,
        message: &str,
        detail: Option<&str>,
        buttons: &[String],
    ) -> Result<Option<usize>, String> {
        self.request_prompt(frame_id, message, detail, buttons, None)
    }

    fn choose_with_header(
        &self,
        frame_id: usize,
        message: &str,
        detail: Option<&str>,
        buttons: &[String],
        header: bool,
    ) -> Result<Option<usize>, String> {
        self.request_prompt(frame_id, message, detail, buttons, Some(header))
    }

    fn choose_with_items(
        &self,
        frame_id: usize,
        message: &str,
        detail: Option<&str>,
        items: &[remacs_runtime::frontend::DialogItem],
        header: bool,
    ) -> Result<Option<usize>, String> {
        self.request_items(frame_id, message, detail, items, Some(header))
    }
}

impl GuiDialogBackend {
    fn request_prompt(
        &self,
        frame_id: usize,
        message: &str,
        detail: Option<&str>,
        buttons: &[String],
        header: Option<bool>,
    ) -> Result<Option<usize>, String> {
        let items: Vec<_> = buttons
            .iter()
            .cloned()
            .map(remacs_runtime::frontend::DialogItem::Button)
            .collect();
        self.request_items(frame_id, message, detail, &items, header)
    }

    fn request_items(
        &self,
        frame_id: usize,
        message: &str,
        detail: Option<&str>,
        items: &[remacs_runtime::frontend::DialogItem],
        header: Option<bool>,
    ) -> Result<Option<usize>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::Prompt {
                frame_id,
                message: message.to_owned(),
                detail: detail.map(str::to_owned),
                header,
                items: items.to_vec(),
                reply,
            })
            .map_err(|_| "GUI dialog service is unavailable".to_owned())?;
        let Some(selected) = receive_dialog_reply(
            &response,
            &self.quit_request,
            "GUI dialog service stopped",
        )? else {
            return Ok(None);
        };
        let selected = selected?;
        Ok(selected.and_then(|index| super::dialog_items::dialog_button_index(items, index)))
    }
}

struct GuiFileDialogBackend {
    requests: smol::channel::Sender<GuiRequest>,
    quit_request: Arc<QuitRequest>,
}

fn receive_dialog_reply<T>(
    response: &mpsc::Receiver<T>,
    quit_request: &QuitRequest,
    stopped_error: &str,
) -> Result<Option<T>, String> {
    loop {
        if quit_request.power_off_pending() {
            return Ok(None);
        }
        match response.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return Ok(Some(result)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(stopped_error.to_owned()),
        }
    }
}

struct GuiDragBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

impl remacs_runtime::frontend::DragBackend for GuiDragBackend {
    fn begin_drag(
        &self,
        frame_id: usize,
        text: Option<&str>,
        paths: &[String],
        action: DragAction,
        return_frame_mode: remacs_runtime::frontend::DragReturnFrameMode,
        allow_same_frame: bool,
        follow_tooltip: bool,
        tooltip: Option<&str>,
    ) -> Result<remacs_runtime::frontend::DragResult, String> {
        let (started, start_response) = mpsc::sync_channel(1);
        let (completed, completion_response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::BeginDrag {
                frame_id,
                text: text.map(str::to_owned),
                paths: paths.to_vec(),
                action,
                return_frame_mode,
                allow_same_frame,
                follow_tooltip,
                tooltip: tooltip.map(str::to_owned),
                started,
                completed,
            })
            .map_err(|_| "GUI drag service is unavailable".to_owned())?;
        start_response
            .recv()
            .map_err(|_| "GUI drag service stopped".to_owned())??;
        let result = completion_response
            .recv()
            .map_err(|_| "GUI drag service stopped".to_owned());
        if follow_tooltip {
            let _ = self
                .requests
                .send_blocking(GuiRequest::EndDrag { frame_id });
        }
        result
    }
}

impl remacs_runtime::frontend::FileDialogBackend for GuiFileDialogBackend {
    fn read_file_name(
        &self,
        prompt: &str,
        directory: Option<&str>,
        must_match: bool,
        initial: Option<&str>,
        directory_only: bool,
    ) -> Result<Option<std::path::PathBuf>, String> {
        self.read_file_name_for_frame(None, prompt, directory, must_match, initial, directory_only)
    }

    fn read_file_name_for_frame(
        &self,
        frame_id: Option<usize>,
        prompt: &str,
        directory: Option<&str>,
        must_match: bool,
        initial: Option<&str>,
        directory_only: bool,
    ) -> Result<Option<std::path::PathBuf>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FileDialog {
                frame_id,
                prompt: prompt.to_owned(),
                directory: directory.map(str::to_owned),
                must_match,
                initial: initial.map(str::to_owned),
                directory_only,
                reply,
            })
            .map_err(|_| "GUI file dialog service is unavailable".to_owned())?;
        match receive_dialog_reply(
            &response,
            &self.quit_request,
            "GUI file dialog service stopped",
        )? {
            Some(result) => result,
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod file_dialog_frame_tests {
    use super::{GuiFileDialogBackend, GuiRequest, receive_dialog_reply};
    use remacs_runtime::frontend::{FileDialogBackend, QuitRequest};
    use std::{sync::Arc, thread, time::Duration};

    #[test]
    fn file_dialog_request_keeps_the_selected_frame_id() {
        let (requests, received) = smol::channel::unbounded();
        let backend = GuiFileDialogBackend {
            requests,
            quit_request: Arc::new(QuitRequest::default()),
        };
        let worker = thread::spawn(move || {
            backend.read_file_name_for_frame(Some(42), "Open", None, false, None, false)
        });

        let GuiRequest::FileDialog {
            frame_id, reply, ..
        } = received.recv_blocking().unwrap()
        else {
            panic!("expected a file dialog request");
        };
        assert_eq!(frame_id, Some(42));
        reply.send(Ok(None)).unwrap();
        assert_eq!(worker.join().unwrap(), Ok(None));
    }

    #[cfg(unix)]
    #[test]
    fn file_dialog_reply_preserves_non_utf8_path_bytes() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

        let (requests, received) = smol::channel::unbounded();
        let backend = GuiFileDialogBackend {
            requests,
            quit_request: Arc::new(QuitRequest::default()),
        };
        let path = PathBuf::from(OsString::from_vec(b"/tmp/remacs-\xff.txt".to_vec()));
        let expected = path.clone();
        let worker = thread::spawn(move || {
            backend.read_file_name_for_frame(Some(42), "Open", None, false, None, false)
        });

        let GuiRequest::FileDialog { reply, .. } = received.recv_blocking().unwrap() else {
            panic!("expected a file dialog request");
        };
        reply.send(Ok(Some(path))).unwrap();
        assert_eq!(worker.join().unwrap(), Ok(Some(expected)));
    }

    #[test]
    fn dialog_reply_wait_is_interrupted_by_power_off() {
        let (_reply, response) =
            std::sync::mpsc::sync_channel::<Result<Option<usize>, String>>(1);
        let quit_request = Arc::new(QuitRequest::default());
        let request = quit_request.clone();
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            request.request_power_off();
        });

        let result = receive_dialog_reply(&response, &quit_request, "stopped").unwrap();
        worker.join().unwrap();
        assert!(result.is_none());
    }
}

struct GuiFrameVisibilityBackend {
    requests: smol::channel::Sender<GuiRequest>,
    frontend: Weak<RefCell<ChanIo>>,
    frame_snapshot_mailbox: Arc<FrameSnapshotMailbox>,
    primary_frame_id: Option<usize>,
    image_cache_entries: Arc<Mutex<HashMap<GridImageSource, usize>>>,
}

impl GuiFrameVisibilityBackend {
    fn new(requests: smol::channel::Sender<GuiRequest>, frontend: &Rc<RefCell<ChanIo>>) -> Self {
        let io = frontend.borrow();
        Self {
            requests,
            frontend: Rc::downgrade(frontend),
            frame_snapshot_mailbox: io.frame_snapshot_mailbox.clone(),
            primary_frame_id: io.primary_frame_id,
            image_cache_entries: io.image_cache_entries.clone(),
        }
    }

    fn native_frame_ready(&self, frame_id: usize) -> Result<bool, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FrameReady { frame_id, reply })
            .map_err(|_| "GUI window service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI window service stopped".to_owned())?
    }

    fn publish_current_frames(&self, i: &Interp) -> Result<(), String> {
        if let Some(frontend) = self.frontend.upgrade()
            && let Ok(mut io) = frontend.try_borrow_mut()
        {
            return io.render(i).map_err(|error| error.to_string());
        }

        // A pre-redisplay Lisp callback may already hold ChanIo's borrow.
        // Publish the same native frame state without borrowing it again.
        let mut snapshots = Vec::new();
        for frame in &i.frames {
            if frame.borrow().dead || !frame_system_is_graphical(i, frame) {
                continue;
            }
            let (width, height) = {
                let frame = frame.borrow();
                (frame.width, frame.height)
            };
            let grid = render_frame_grid_with_mouse_position_cached(
                i, frame, width, height, None, None,
            );
            snapshots.push(frame_snapshot(
                i,
                frame,
                width,
                height,
                self.primary_frame_id,
                self.image_cache_entries.clone(),
                None,
                grid,
            ));
        }
        self.frame_snapshot_mailbox
            .publish(&self.requests, snapshots)
            .map_err(|error| error.to_string())
    }

    fn warp_pointer(
        &self,
        frame_id: usize,
        x: i128,
        y: i128,
        absolute: bool,
    ) -> Result<Option<(i128, i128)>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::WarpPointer {
                frame_id,
                x,
                y,
                absolute,
                reply,
            })
            .map_err(|_| "GUI window service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI window service stopped".to_owned())?
    }

    fn current_mouse_position(
        &self,
        frame_id: usize,
        relative_to_frame: bool,
    ) -> Result<Option<(i128, i128)>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::CurrentMousePosition {
                frame_id,
                relative_to_frame,
                reply,
            })
            .map_err(|_| "GUI window service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI window service stopped".to_owned())
    }
}

impl remacs_runtime::frontend::FrameWindowBackend for GuiFrameVisibilityBackend {
    fn open_display(&self) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::OpenDisplay { reply })
            .map_err(|_| "GUI display service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI display service stopped".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn display_metrics(&self) -> Result<Option<remacs_runtime::frontend::DisplayMetrics>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::DisplayMetrics { reply })
            .map_err(|_| "GUI display service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI display service stopped".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn display_monitors(&self) -> Result<Option<remacs_runtime::frontend::DisplayMonitors>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::DisplayMonitors { reply })
            .map_err(|_| "GUI display service is unavailable".to_owned())?;
        response.recv().map(Some).map_err(|_| "GUI display service stopped".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn frame_geometry(
        &self,
        i: &Interp,
        frame_id: usize,
    ) -> Result<Option<remacs_runtime::frontend::NativeFrameGeometry>, String> {
        self.publish_current_frames(i)?;
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::NativeFrameGeometry { frame_id, reply })
            .map_err(|_| "GUI window service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI window service stopped".to_owned())
    }

    fn prepare_frame(&self, i: &Interp, frame_id: usize) -> Result<(), String> {
        if self.native_frame_ready(frame_id)? {
            return Ok(());
        }
        self.publish_current_frames(i)?;
        if self.native_frame_ready(frame_id)? {
            Ok(())
        } else {
            Err(format!("GUI frame {frame_id} is not open"))
        }
    }

    fn set_visible(&self, frame_id: usize, visible: bool) -> Result<(), String> {
        self.set_visibility(
            frame_id,
            if visible {
                FrameVisibility::Visible
            } else {
                FrameVisibility::Iconified
            },
        )
    }

    fn set_visibility(&self, frame_id: usize, visibility: FrameVisibility) -> Result<(), String> {
        self.requests
            .send_blocking(GuiRequest::FrameVisibility {
                frame_id,
                visibility,
            })
            .map_err(|_| "GUI window service is unavailable".to_owned())
    }

    fn raise(&self, frame_id: usize) -> Result<(), String> {
        self.requests
            .send_blocking(GuiRequest::FrameOrder {
                frame_id,
                raise: true,
            })
            .map_err(|_| "GUI window service is unavailable".to_owned())
    }

    fn lower(&self, frame_id: usize) -> Result<(), String> {
        self.requests
            .send_blocking(GuiRequest::FrameOrder {
                frame_id,
                raise: false,
            })
            .map_err(|_| "GUI window service is unavailable".to_owned())
    }

    fn restack(&self, frame_id: usize, relative_to: usize, above: bool) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FrameRestack {
                frame_id,
                relative_to,
                above,
                reply,
            })
            .map_err(|_| "GUI window service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI window service stopped".to_owned())?
    }

    fn send_items(&self, frame_id: usize, items: Vec<String>) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::SendItems {
                frame_id,
                items,
                reply,
            })
            .map_err(|_| "GUI sharing service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI sharing service stopped".to_owned())?
    }

    fn frame_list_z_order(&self) -> Result<Vec<usize>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FrameListZOrder { reply })
            .map_err(|_| "GUI window service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI window service stopped".to_owned())?
    }

    fn warp_pointer_in_frame(
        &self,
        frame_id: usize,
        x: i128,
        y: i128,
    ) -> Result<Option<(i128, i128)>, String> {
        self.warp_pointer(frame_id, x, y, false)
    }

    fn warp_pointer_absolute(
        &self,
        frame_id: usize,
        x: i128,
        y: i128,
    ) -> Result<Option<(i128, i128)>, String> {
        self.warp_pointer(frame_id, x, y, true)
    }

    fn current_mouse_absolute_pixel_position(
        &self,
        frame_id: usize,
    ) -> Result<Option<(i128, i128)>, String> {
        self.current_mouse_position(frame_id, false)
    }

    fn current_mouse_frame_pixel_position(
        &self,
        frame_id: usize,
    ) -> Result<Option<(i128, i128)>, String> {
        self.current_mouse_position(frame_id, true)
    }
}

struct GuiBellBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

impl remacs_runtime::frontend::BellBackend for GuiBellBackend {
    fn ring_bell(&self, frame_id: Option<usize>, visible: bool) {
        let _ = self
            .requests
            .send_blocking(GuiRequest::Bell { frame_id, visible });
    }
}

struct GuiAboutPanelBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

impl remacs_runtime::frontend::AboutPanelBackend for GuiAboutPanelBackend {
    fn show(&self, _frame_id: usize, version: &str) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::AboutPanel {
                version: version.to_owned(),
                reply,
            })
            .map_err(|_| "GUI About panel service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI About panel service stopped".to_owned())?
    }
}

struct GuiColorPanelBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

struct GuiFontFamilyListBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

impl remacs_runtime::frontend::FontFamilyListBackend for GuiFontFamilyListBackend {
    fn list_families(&self, frame_id: usize) -> Result<Vec<String>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FontFamilyList { frame_id, reply })
            .map_err(|_| "GUI font-family service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI font-family service stopped".to_owned())?
    }

    #[cfg(target_os = "macos")]
    fn default_fixed_pitch_font(&self) -> Result<Option<(String, f64)>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::DefaultFixedPitchFont { reply })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI font service stopped".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn font_faces(
        &self,
        family: Option<&str>,
    ) -> Result<Option<Vec<remacs_runtime::frontend::NativeFontFace>>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FontFaces { family: family.map(str::to_owned), reply })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response.recv().map(Some).map_err(|_| "GUI font service stopped".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn font_has_char(&self, name: &str, character: char) -> Result<Option<bool>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FontCoverage { name: name.to_owned(), character, reply })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI font service stopped".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn font_glyphs(
        &self,
        name: &str,
        size: f64,
        characters: &[u32],
    ) -> Result<Option<Vec<Option<remacs_runtime::frontend::FontGlyph>>>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FontGlyphs {
                name: name.to_owned(),
                size,
                characters: characters.to_vec(),
                reply,
            })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI font service stopped".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn font_variation_glyphs(&self, name: &str, character: char) -> Result<Vec<(u32, u16)>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FontVariations { name: name.to_owned(), character, reply })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI font service stopped".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn shape_font_glyphs(
        &self,
        name: &str,
        size: f64,
        characters: &[u32],
    ) -> Result<Option<Vec<remacs_runtime::frontend::ShapedFontGlyph>>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::ShapeFontGlyphs {
                name: name.to_owned(),
                size,
                characters: characters.to_vec(),
                reply,
            })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI font service stopped".to_owned())
    }

    fn resolve_font_at(
        &self,
        frame_id: usize,
        style: &remacs_runtime::frontend::FontAtStyle,
    ) -> Result<Option<String>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::ResolveFontAt {
                frame_id,
                style: style.clone(),
                reply,
            })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI font service stopped".to_owned())?
    }

    fn glyph_advances(
        &self,
        frame_id: usize,
        glyphs: &[remacs_runtime::frontend::FontGlyphKey],
        family_alternatives: &[Vec<String>],
        fontset_fallbacks: &HashMap<char, Vec<remacs_runtime::frontend::FontsetCandidate>>,
    ) -> Result<Vec<Option<u32>>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::GlyphAdvances {
                frame_id,
                glyphs: glyphs.to_vec(),
                family_alternatives: family_alternatives.to_vec(),
                fontset_fallbacks: fontset_fallbacks.clone(),
                reply,
            })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI font service stopped".to_owned())?
    }

    #[cfg(target_os = "macos")]
    fn native_font_at(
        &self,
        frame_id: usize,
        style: &remacs_runtime::frontend::FontAtStyle,
        character: Option<char>,
        fallbacks: &[remacs_runtime::frontend::FontsetCandidate],
    ) -> Result<Option<remacs_runtime::frontend::OpenedFont>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::NativeFontAt {
                frame_id, style: style.clone(), character, fallbacks: fallbacks.to_vec(), reply,
            })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response.recv().map_err(|_| "GUI font service stopped".to_owned())?
    }

    fn font_info(
        &self,
        frame_id: usize,
        name: &str,
    ) -> Result<Option<remacs_runtime::frontend::FontInfo>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FontInfo {
                frame_id,
                name: name.to_owned(),
                reply,
            })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI font service stopped".to_owned())?
    }

    fn reconsider_frame_fonts(&self, frame_id: usize) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::ReconsiderFrameFonts { frame_id, reply })
            .map_err(|_| "GUI font service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI font service stopped".to_owned())?
    }
}

struct GuiImageBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

#[cfg(target_os = "macos")]
struct GuiXwidgetBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

#[cfg(target_os = "macos")]
impl remacs_runtime::frontend::xwidget::XwidgetBackend for GuiXwidgetBackend {
    fn request(
        &self,
        widget: u64,
        operation: remacs_runtime::frontend::xwidget::XwidgetOperation,
    ) -> Result<remacs_runtime::frontend::xwidget::XwidgetReply, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::Xwidget {
                widget,
                operation,
                reply,
            })
            .map_err(|_| "WebKit service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "WebKit service stopped".to_owned())?
    }
}

impl remacs_runtime::frontend::ImageBackend for GuiImageBackend {
    fn image_info(
        &self,
        frame_id: usize,
        source: remacs_runtime::frontend::GridImageSource,
        index: Option<usize>,
        max_image_size: Option<remacs_runtime::frontend::GridImageSizeLimit>,
    ) -> Result<Option<remacs_runtime::frontend::ImageInfo>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::ImageInfo {
                max_image_size,
                frame_id,
                source,
                index,
                reply,
            })
            .map_err(|_| "GUI image service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI image service stopped".to_owned())?
    }

    fn flush_image(
        &self,
        frame_ids: Vec<usize>,
        source: remacs_runtime::frontend::GridImageSource,
    ) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FlushImage {
                frame_ids,
                source,
                reply,
            })
            .map_err(|_| "GUI image service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI image service stopped".to_owned())?
    }

    fn clear_image_cache(
        &self,
        frame_ids: Option<Vec<usize>>,
        filename: Option<String>,
    ) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::ClearImageCache {
                frame_ids,
                filename,
                reply,
            })
            .map_err(|_| "GUI image service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI image service stopped".to_owned())?
    }
}

#[cfg(target_os = "macos")]
struct GuiFontSelectionBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

#[cfg(target_os = "macos")]
impl remacs_runtime::frontend::FontSelectionBackend for GuiFontSelectionBackend {
    fn select_font(
        &self,
        frame_id: usize,
        current: FontSelection,
    ) -> Result<Option<FontSelection>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::FontSelection {
                frame_id,
                current,
                reply,
            })
            .map_err(|_| "GUI font panel service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI font panel service stopped".to_owned())?
    }
}

impl remacs_runtime::frontend::ColorPanelBackend for GuiColorPanelBackend {
    fn show(&self, frame_id: usize) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::ColorPanel { frame_id, reply })
            .map_err(|_| "GUI color panel service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI color panel service stopped".to_owned())?
    }

    fn show_character_palette(&self, frame_id: usize) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::CharacterPalette { frame_id, reply })
            .map_err(|_| "GUI character palette service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI character palette service stopped".to_owned())?
    }
}

struct GuiApplicationVisibilityBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

impl remacs_runtime::frontend::ApplicationVisibilityBackend for GuiApplicationVisibilityBackend {
    fn hide(&self) -> Result<(), String> {
        self.request_hide(true)
    }

    fn activate(&self) -> Result<(), String> {
        self.request_hide(false)
    }

    fn activate_unhidden(
        &self,
        frame_id: Option<usize>,
        bring_frame_to_front: bool,
    ) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::ActivateUnhideApp {
                frame_id,
                bring_frame_to_front,
                reply,
            })
            .map_err(|_| "GUI application service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI application service stopped".to_owned())?
    }

    fn unhide(&self) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::UnhideApp { reply })
            .map_err(|_| "GUI application service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI application service stopped".to_owned())?
    }

    fn hide_other_apps(&self) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::HideOtherApps(reply))
            .map_err(|_| "GUI application service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI application service stopped".to_owned())?
    }

    #[cfg(target_os = "macos")]
    fn set_dock_badge(&self, badge: Option<&str>) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::DockBadge {
                badge: badge.map(str::to_owned),
                reply,
            })
            .map_err(|_| "GUI Dock service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI Dock service stopped".to_owned())?
    }

    #[cfg(not(target_os = "macos"))]
    fn set_dock_badge(&self, _badge: Option<&str>) -> Result<(), String> {
        Err("macOS Dock support is unavailable".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn set_dock_progress(&self, progress: Option<f64>) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::DockProgress { progress, reply })
            .map_err(|_| "GUI Dock service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI Dock service stopped".to_owned())?
    }

    #[cfg(not(target_os = "macos"))]
    fn set_dock_progress(&self, _progress: Option<f64>) -> Result<(), String> {
        Err("macOS Dock support is unavailable".to_owned())
    }

    #[cfg(target_os = "macos")]
    fn request_user_attention(
        &self,
        urgency: Option<remacs_runtime::frontend::UserAttentionUrgency>,
    ) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::UserAttention { urgency, reply })
            .map_err(|_| "GUI Dock service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI Dock service stopped".to_owned())?
    }

    #[cfg(not(target_os = "macos"))]
    fn request_user_attention(
        &self,
        _urgency: Option<remacs_runtime::frontend::UserAttentionUrgency>,
    ) -> Result<(), String> {
        Err("macOS Dock support is unavailable".to_owned())
    }
}

impl GuiApplicationVisibilityBackend {
    fn request_hide(&self, hide: bool) -> Result<(), String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::HideApp { hide, reply })
            .map_err(|_| "GUI application service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI application service stopped".to_owned())?
    }
}

#[cfg(target_os = "macos")]
struct GuiAppleScriptBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

#[cfg(target_os = "macos")]
impl remacs_runtime::frontend::AppleScriptBackend for GuiAppleScriptBackend {
    fn execute(&self, script: &str) -> Result<AppleScriptResult, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::AppleScript {
                script: script.to_owned(),
                reply,
            })
            .map_err(|_| "GUI AppleScript service is unavailable".to_owned())?;
        let result = response
            .recv()
            .map_err(|_| "GUI AppleScript service stopped".to_owned())?;
        result
    }
}

#[cfg(target_os = "macos")]
struct GuiNativeServiceBackend {
    requests: smol::channel::Sender<GuiRequest>,
}

#[cfg(target_os = "windows")]
struct GuiXResourceBackend;

#[cfg(target_os = "windows")]
impl remacs_runtime::frontend::XResourceBackend for GuiXResourceBackend {
    fn get_string_resource(&self, name: &str, class: &str) -> Result<Option<String>, String> {
        use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

        const KEY: &str = "SOFTWARE\\GNU\\Emacs";
        for root in [CURRENT_USER, LOCAL_MACHINE] {
            if let Ok(key) = root.open(KEY) {
                for candidate in [name, class] {
                    if let Ok(value) = key.get_string(candidate) {
                        return Ok(Some(value));
                    }
                }
            }
        }

        // w32reg.c provides these system-color resources when no user or
        // machine resource overrides them.
        let remacs_default_name = name
            .strip_prefix("remacs.")
            .map(|resource| format!("emacs.{resource}"));
        let system_default = match remacs_default_name.as_deref().unwrap_or(name) {
            "emacs.foreground" => Some("SystemWindowText"),
            "emacs.background" => Some("SystemWindow"),
            "emacs.tooltip.attributeForeground" => Some("SystemInfoText"),
            "emacs.tooltip.attributeBackground" => Some("SystemInfoWindow"),
            "emacs.tool-bar.attributeForeground" | "emacs.tab-bar.attributeForeground" => {
                Some("SystemButtonText")
            }
            "emacs.tool-bar.attributeBackground" | "emacs.tab-bar.attributeBackground" => {
                Some("SystemButtonFace")
            }
            "emacs.menu.attributeForeground" => Some("SystemMenuText"),
            "emacs.menu.attributeBackground" => Some("SystemMenu"),
            "emacs.scroll-bar.attributeForeground" => Some("SystemScrollbar"),
            _ => None,
        };
        Ok(system_default.map(str::to_owned))
    }
}

#[cfg(target_os = "macos")]
impl remacs_runtime::frontend::NativeServiceBackend for GuiNativeServiceBackend {
    fn perform_service(&self, service: &str, send: Option<&str>) -> Result<Option<String>, String> {
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(GuiRequest::PerformService {
                service: service.to_owned(),
                send: send.map(str::to_owned),
                reply,
            })
            .map_err(|_| "GUI Services bridge is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI Services bridge stopped".to_owned())?
    }
}

struct GuiClipboardBackend {
    requests: smol::channel::Sender<ClipboardRequest>,
    ready: Arc<AtomicBool>,
}

impl GuiClipboardBackend {
    fn read(&self, target: ClipboardTarget) -> Result<Option<String>, String> {
        // A startup read must wait for the UI service instead of looking
        // like an empty clipboard.  The frame-size handshake lets the UI
        // start servicing this request while startup Lisp is suspended.
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(ClipboardRequest::Read(target, reply))
            .map_err(|_| "GUI clipboard service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI clipboard service stopped".to_owned())?
    }

    fn write(&self, target: ClipboardTarget, text: String) -> Result<(), String> {
        let ready = self.ready.load(Ordering::Acquire);
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(ClipboardRequest::Write(
                target,
                text,
                ready.then_some(reply),
            ))
            .map_err(|_| "GUI clipboard service is unavailable".to_owned())?;
        if !ready {
            return Ok(());
        }
        response
            .recv()
            .map_err(|_| "GUI clipboard service stopped".to_owned())?
    }
}

impl remacs_runtime::frontend::ClipboardBackend for GuiClipboardBackend {
    fn read_text(&self) -> Result<Option<String>, String> {
        self.read(ClipboardTarget::Clipboard)
    }

    fn write_text(&self, text: String) -> Result<(), String> {
        self.write(ClipboardTarget::Clipboard, text)
    }

    fn clipboard_info(&self) -> Result<Option<ClipboardInfo>, String> {
        if !self.ready.load(Ordering::Acquire) {
            return Ok(None);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(ClipboardRequest::ReadInfo(reply))
            .map_err(|_| "GUI clipboard service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI clipboard service stopped".to_owned())?
    }

    fn clipboard_change_count(&self) -> Result<Option<u64>, String> {
        if !self.ready.load(Ordering::Acquire) {
            return Ok(None);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(ClipboardRequest::ReadChangeCount(reply))
            .map_err(|_| "GUI clipboard service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI clipboard service stopped".to_owned())?
    }

    fn write_text_with_change_count(&self, text: String) -> Result<Option<u64>, String> {
        if !self.ready.load(Ordering::Acquire) {
            self.write(ClipboardTarget::Clipboard, text)?;
            return Ok(None);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(ClipboardRequest::WriteWithChangeCount(text, reply))
            .map_err(|_| "GUI clipboard service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI clipboard service stopped".to_owned())?
    }

    fn clear_text_if_change_count(&self, expected: u64) -> Result<(), String> {
        if !self.ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(ClipboardRequest::ClearIfChangeCount(expected, reply))
            .map_err(|_| "GUI clipboard service is unavailable".to_owned())?;
        response
            .recv()
            .map_err(|_| "GUI clipboard service stopped".to_owned())?
    }

    fn clear_text(&self) -> Result<(), String> {
        let ready = self.ready.load(Ordering::Acquire);
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .send_blocking(ClipboardRequest::Clear(ready.then_some(reply)))
            .map_err(|_| "GUI clipboard service is unavailable".to_owned())?;
        if !ready {
            return Ok(());
        }
        response
            .recv()
            .map_err(|_| "GUI clipboard service stopped".to_owned())?
    }

    fn supports_primary_selection(&self) -> bool {
        cfg!(any(target_os = "linux", target_os = "freebsd"))
    }

    fn read_primary_text(&self) -> Result<Option<String>, String> {
        self.read(ClipboardTarget::Primary)
    }

    fn write_primary_text(&self, text: String) -> Result<(), String> {
        self.write(ClipboardTarget::Primary, text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScrollContext {
    buffer_id: usize,
    window_id: Option<usize>,
    area: Option<MouseArea>,
    mode_line_buffer_name: bool,
    modifiers: i128,
    negative_delta: bool,
    pixel_precise: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ScrollRemainder {
    context: Option<ScrollContext>,
    amount: f32,
}

/// `KeyIo` implementation backed by channels; runs on the logic
/// thread inside `run_editor_with`.
pub(super) struct ChanIo {
    pub(super) events: Receiver<GuiEvent>,
    pub(super) quit_request: Option<Arc<QuitRequest>>,
    pub(super) grids: smol::channel::Sender<Grid>,
    pub(super) legacy_grid_output: bool,
    pub(super) gui_requests: Option<smol::channel::Sender<GuiRequest>>,
    #[cfg(target_os = "macos")]
    attached_terminals: Option<Rc<remacs_cli::terminal::attached::Devices>>,
    /// Keys pushed back via `unread` (unread-command-events).
    pub(super) pending: Vec<i128>,
    /// Non-input events held while `discard_input' drains the channel.
    pending_events: VecDeque<GuiEvent>,
    pub(super) pending_open_files: VecDeque<(String, Option<usize>)>,
    pending_font_metrics: VecDeque<(usize, FrameFontMetrics)>,
    #[cfg(target_os = "macos")]
    pending_native_services: VecDeque<(String, String)>,
    pub(super) cols: usize,
    pub(super) rows: usize,
    /// Last grid sent, so `draw_echo` can patch just the echo row.
    pub(super) last: Option<Grid>,
    /// A resize is not represented by an input event, but still requires
    /// a fresh grid on the next command-loop iteration.
    pub(super) render_requested: bool,
    #[cfg(target_os = "macos")]
    raw_terminal_input: bool,
    #[cfg(target_os = "macos")]
    terminal_character_input: bool,
    #[cfg(target_os = "macos")]
    attached_input_probe: Option<bool>,
    pub(super) geometry: Option<GuiGeometry>,
    frame_sizes: HashMap<usize, (usize, usize)>,
    frame_runtime_sizes: HashMap<usize, (usize, usize)>,
    frame_geometries: HashMap<usize, GuiGeometry>,
    frame_grids: HashMap<usize, Grid>,
    latest_snapshots: Vec<FrameSnapshot>,
    frame_snapshot_mailbox: Arc<FrameSnapshotMailbox>,
    active_frame_id: Option<usize>,
    primary_frame_id: Option<usize>,
    pending_frame_selection: Option<usize>,
    pending_frame_visibility: VecDeque<(usize, FrameVisibility)>,
    pending_frame_fullscreen: VecDeque<(usize, Option<&'static str>)>,
    pending_frame_focus: VecDeque<(usize, bool)>,
    pending_frame_appearance: VecDeque<(usize, &'static str)>,
    pending_frame_moved: VecDeque<(usize, i128, i128)>,
    pending_frame_outer_window_id: VecDeque<(usize, u32)>,
    pending_frame_delete: VecDeque<usize>,
    pending_power_off: bool,
    pending_system_sleep: VecDeque<bool>,
    last_blink_visible: Cell<Option<bool>>,
    pub(super) geometry_symbols: Option<GeometrySymbols>,
    pub(super) mouse_down: Vec<(MouseButton, usize, i128, MousePosition)>,
    mouse_positions: HashMap<usize, MousePosition>,
    mouse_position: Option<MousePosition>,
    /// Last native pointer location in the frontend's global desktop space.
    mouse_absolute_position: Option<(i128, i128)>,
    /// Last frame-local mouse position, including transitions into and out of
    /// the frame content area.
    mouse_frame_position: Option<(Option<usize>, Option<(i128, i128)>, Option<usize>)>,
    /// Fractional scroll units, discarded when the target or event context changes.
    pub(super) scroll_remainders: HashMap<(Option<usize>, Option<usize>, bool), ScrollRemainder>,
    last_input_at: Instant,
    image_cache_entries: Arc<Mutex<HashMap<GridImageSource, usize>>>,
    last_hover_help: Option<HoverHelpState>,
}

#[derive(Clone)]
struct HoverHelpState {
    text: String,
    inhibit_substitution: bool,
    show_help_function: Value,
}

fn echo_tab_width(i: &Interp) -> usize {
    i.intern_soft("tab-width")
        .and_then(|id| {
            i.buffer_local_toplevel_value(id, i.current_buffer)
                .or_else(|| i.default_toplevel_value(id))
        })
        .and_then(|value| match value {
            Value::Int(width) if width > 0 => usize::try_from(width).ok(),
            _ => None,
        })
        .filter(|width| *width > 0)
        .unwrap_or(8)
}

fn echo_char_width(character: char, column: usize, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    match character {
        '\n' | '\r' => 1,
        '\t' => tab_width - column % tab_width,
        _ => UnicodeWidthChar::width(character).unwrap_or(1),
    }
}

fn echo_input_cursor(text: &str, cursor_utf16: usize, tab_width: usize) -> Option<(usize, usize)> {
    let mut utf16 = 0usize;
    let mut characters = 0usize;
    let mut columns = 0usize;
    for character in text.chars() {
        if utf16 == cursor_utf16 {
            return Some((characters, columns));
        }
        let next = utf16.saturating_add(character.len_utf16());
        if next > cursor_utf16 {
            return None;
        }
        columns = columns.saturating_add(echo_char_width(character, columns, tab_width));
        characters += 1;
        utf16 = next;
    }
    (utf16 == cursor_utf16).then_some((characters, columns))
}

fn echo_input_cursor_in_display_text(
    display_text: &str,
    input_text: &str,
    cursor_utf16: usize,
    tab_width: usize,
) -> Option<(usize, usize)> {
    let (input_cursor_character, _) = echo_input_cursor(input_text, cursor_utf16, tab_width)?;
    let input_start = display_text.rfind(input_text)?;
    let cursor_character = display_text[..input_start]
        .chars()
        .count()
        .saturating_add(input_cursor_character);
    let cursor_column = display_text
        .chars()
        .take(cursor_character)
        .fold(0usize, |column, character| {
            column.saturating_add(echo_char_width(character, column, tab_width))
        });
    Some((cursor_character, cursor_column))
}

fn echo_message_end_position(text: &str, width: usize, tab_width: usize) -> (usize, usize) {
    if width == 0 {
        return (0, 0);
    }
    let mut column = 0usize;
    let mut byte_index = 0usize;
    for character in text.chars() {
        if character == '\n' {
            column = 0;
            byte_index = 0;
            continue;
        }
        let mut char_width = echo_char_width(character, column, tab_width);
        if column > 0 && column.saturating_add(char_width) > width {
            column = 0;
            byte_index = 0;
            char_width = echo_char_width(character, column, tab_width);
        }
        byte_index = byte_index.saturating_add(character.len_utf8());
        column = column.saturating_add(char_width);
    }
    (column, byte_index)
}

fn echo_byte_index_for_column(text: &str, target_column: usize, tab_width: usize) -> usize {
    let mut column = 0usize;
    for (byte_index, character) in text.char_indices() {
        if column >= target_column {
            return byte_index;
        }
        let next_column = column.saturating_add(echo_char_width(character, column, tab_width));
        if next_column > target_column {
            return byte_index;
        }
        column = next_column;
    }
    text.len()
}

fn fit_echo_text_at_cursor(
    text: &str,
    width: usize,
    cursor_character: usize,
    cursor_column: usize,
    tab_width: usize,
) -> (String, usize, usize, usize, usize) {
    if width == 0 {
        return (String::new(), 0, 0, 0, 0);
    }
    let scroll_start = cursor_column.saturating_add(1).saturating_sub(width);
    let scroll_end = scroll_start.saturating_add(width);
    let mut rendered = String::new();
    let mut source_column = 0usize;
    let mut rendered_columns = 0usize;
    let mut cursor_index = None;
    let mut preceding_base_visible = false;
    for (index, raw_character) in text.chars().enumerate() {
        if index == cursor_character {
            cursor_index = Some(rendered.len());
        }
        let character = match raw_character {
            '\n' | '\r' => ' ',
            other => other,
        };
        let char_width = echo_char_width(raw_character, source_column, tab_width);
        let char_end = source_column.saturating_add(char_width);
        let visible_start = source_column.max(scroll_start);
        let visible_end = char_end.min(scroll_end);
        if char_width == 0 {
            if preceding_base_visible {
                rendered.push(character);
            }
        } else if visible_end > visible_start {
            let visible_width = visible_end - visible_start;
            let whole_character_visible = raw_character != '\t'
                && raw_character == character
                && visible_start == source_column
                && visible_end == char_end;
            if !whole_character_visible {
                rendered.push_str(&" ".repeat(visible_width));
            } else {
                rendered.push(character);
            }
            preceding_base_visible = whole_character_visible;
            rendered_columns = rendered_columns.saturating_add(visible_width);
        } else {
            preceding_base_visible = false;
        }
        source_column = char_end;
    }
    if cursor_character >= text.chars().count() {
        cursor_index = Some(rendered.len());
    }
    let cursor_column = cursor_column
        .saturating_sub(scroll_start)
        .min(width.saturating_sub(1));
    let visible_bytes = rendered.len();
    let mut cursor_index = cursor_index.unwrap_or(visible_bytes).min(visible_bytes);
    rendered.push_str(&" ".repeat(width.saturating_sub(rendered_columns)));
    if cursor_character >= text.chars().count()
        && cursor_column == width.saturating_sub(1)
        && cursor_index == visible_bytes
    {
        cursor_index = echo_byte_index_for_column(&rendered, cursor_column, tab_width);
    }
    (
        rendered,
        rendered_columns,
        visible_bytes,
        cursor_column,
        cursor_index,
    )
}

#[cfg(test)]
mod echo_hscroll_tests {
    use super::{
        Interp, Value, echo_input_cursor, echo_input_cursor_in_display_text, echo_tab_width,
        fit_echo_text_at_cursor, fit_text_to_cells_with_tab_width,
    };

    #[test]
    fn tabs_follow_the_active_buffer_tab_width() {
        let mut i = Interp::new();
        let tab_width_symbol = i.intern("tab-width");
        let buffer = i.current_buffer;
        i.set_buffer_local_toplevel_value(tab_width_symbol, buffer, Value::Int(4));
        let tab_width = echo_tab_width(&i);
        assert_eq!(tab_width, 4);

        let text = "abc\tX";
        assert_eq!(echo_input_cursor(text, 4, tab_width), Some((4, 4)));
        assert_eq!(
            echo_input_cursor_in_display_text(text, text, 4, tab_width),
            Some((4, 4))
        );
        assert_eq!(
            fit_echo_text_at_cursor(text, 4, 4, 4, tab_width),
            ("bc X".to_string(), 4, 4, 3, 3)
        );
        assert_eq!(
            fit_text_to_cells_with_tab_width(text, 6, tab_width),
            ("abc X ".to_string(), 5, 5)
        );
    }

    #[test]
    fn combining_marks_follow_their_base_across_scroll_edges() {
        let text = "a\u{0301}bbb";
        let (shown, columns, visible_bytes, _, _) =
            fit_echo_text_at_cursor(text, 4, text.chars().count(), 4, 8);
        assert_eq!(shown, "bbb ");
        assert_eq!(columns, 3);
        assert_eq!(visible_bytes, 3);

        let (shown, columns, visible_bytes, _, _) = fit_echo_text_at_cursor(text, 4, 2, 1, 8);
        assert_eq!(shown, text);
        assert_eq!(columns, 4);
        assert_eq!(visible_bytes, text.len());
    }

    #[test]
    fn end_cursor_byte_index_stays_inside_the_last_cell() {
        let (shown, _, visible_bytes, cursor_column, cursor_index) =
            fit_echo_text_at_cursor("abcd", 4, 4, 3, 8);
        assert_eq!(shown, "abcd");
        assert_eq!(visible_bytes, 4);
        assert_eq!(cursor_column, 3);
        assert_eq!(cursor_index, 3);
    }
}

impl GeometrySymbols {
    fn intern(i: &mut Interp) -> GeometrySymbols {
        GeometrySymbols {
            pixel_width: i.intern("pixel-width"),
            pixel_height: i.intern("pixel-height"),
            char_width: i.intern("char-width"),
            char_height: i.intern("char-height"),
            grid_cols: i.intern("grid-cols"),
            grid_rows: i.intern("grid-rows"),
            scale_factor: i.intern("scale-factor"),
            frame_left: i.intern("left"),
            frame_top: i.intern("top"),
            monitor_attributes: i.intern("display-monitor-attributes-list"),
            monitor: MonitorAttributeSymbols::intern(i),
            frame_geometry: i.intern("remacs--frame-geometry"),
            outer_position: i.intern("outer-position"),
            outer_size: i.intern("outer-size"),
            external_border_size: i.intern("external-border-size"),
            title_bar_size: i.intern("title-bar-size"),
            menu_bar_external: i.intern("menu-bar-external"),
            menu_bar_size: i.intern("menu-bar-size"),
            tool_bar_external: i.intern("tool-bar-external"),
            tool_bar_position: i.intern("tool-bar-position"),
            tool_bar_size: i.intern("tool-bar-size"),
            top: i.intern("top"),
            internal_border_width: i.intern("internal-border-width"),
        }
    }
}

fn group_frames_by_display(
    frames: impl IntoIterator<Item = (Option<u32>, Value)>,
) -> HashMap<u32, Vec<Value>> {
    let mut grouped = HashMap::new();
    for (display_id, frame) in frames {
        if let Some(display_id) = display_id {
            grouped.entry(display_id).or_insert_with(Vec::new).push(frame);
        }
    }
    grouped
}

fn monitor_record(
    monitor: &MonitorGeometry,
    frames_by_display: &HashMap<u32, Vec<Value>>,
    keys: GeometrySymbols,
) -> Value {
    let monitor_frames = frames_by_display
        .get(&monitor.display_id)
        .cloned()
        .map(Value::list)
        .unwrap_or(Value::Nil);
    keys.monitor.record(monitor, monitor_frames, cfg!(target_os = "macos").then_some("NS"))
}

#[cfg(test)]
mod monitor_record_tests {
    use super::*;

    fn test_keys() -> GeometrySymbols {
        GeometrySymbols {
            pixel_width: 0,
            pixel_height: 1,
            char_width: 2,
            char_height: 3,
            grid_cols: 4,
            grid_rows: 5,
            scale_factor: 6,
            frame_left: 7,
            frame_top: 8,
            monitor_attributes: 9,
            monitor: MonitorAttributeSymbols {
                name: 10,
                geometry: 11,
                workarea: 12,
                mm_size: 13,
                frames: 14,
                source: 27,
            },
            frame_geometry: 15,
            outer_position: 16,
            outer_size: 17,
            external_border_size: 18,
            title_bar_size: 19,
            menu_bar_external: 20,
            menu_bar_size: 21,
            tool_bar_external: 22,
            tool_bar_position: 23,
            tool_bar_size: 24,
            top: 25,
            internal_border_width: 26,
        }
    }

    #[test]
    fn monitor_record_exposes_its_display_name() {
        let keys = test_keys();
        let monitor = MonitorGeometry {
            display_id: 42,
            name: "display-42".to_owned(),
            geometry: [0, 0, 1920, 1080],
            workarea: [0, 0, 1920, 1040],
            mm_size: [Some(530), Some(300)],
            native_origin: [0, 0],
        };
        let record = monitor_record(&monitor, &HashMap::new(), keys);
        let fields = record.list_to_vec().unwrap();
        let Value::Cons(name_attribute) = &fields[0] else {
            panic!("monitor name attribute")
        };
        let name_attribute = name_attribute.borrow();
        assert!(matches!(&name_attribute.car, Value::Sym(id) if *id == keys.monitor.name));
        let Value::Str(name) = &name_attribute.cdr else {
            panic!("monitor name string")
        };
        assert_eq!(name.borrow().to_unicode_lossy(), "display-42");
    }

    #[test]
    fn monitor_record_lists_only_frames_on_its_display() {
        let keys = test_keys();
        let monitor = MonitorGeometry {
            display_id: 42,
            name: "display-42".to_owned(),
            geometry: [0, 0, 1920, 1080],
            workarea: [0, 0, 1920, 1040],
            mm_size: [Some(530), Some(300)],
            native_origin: [0, 0],
        };
        let frames = group_frames_by_display([
            (Some(41), Value::Int(10)),
            (Some(42), Value::Int(20)),
            (Some(42), Value::Int(21)),
            (None, Value::Int(99)),
        ]);

        let record = monitor_record(&monitor, &frames, keys);
        let attributes = record.list_to_vec().unwrap();
        let Value::Cons(frames_attribute) = &attributes[4] else {
            panic!("monitor frames attribute")
        };
        let frames = frames_attribute.borrow().cdr.list_to_vec().unwrap();
        let frame_ids = frames
            .into_iter()
            .map(|frame| frame.int())
            .collect::<Vec<_>>();
        assert_eq!(frame_ids, vec![Some(20), Some(21)]);
    }
}

fn frame_parameter_value(
    i: &Interp,
    frame: &remacs_runtime::editor::FrameRef,
    name: &str,
) -> Value {
    let Some(symbol) = i.intern_soft(name) else {
        return Value::Nil;
    };
    remacs_runtime::lisp::eval::plist_get_v(&frame.borrow().params, &Value::Sym(symbol))
}

fn native_frame_geometry_alist(
    i: &Interp,
    frame: &remacs_runtime::editor::FrameRef,
    geometry: &GuiGeometry,
    keys: GeometrySymbols,
) -> Value {
    let pair = |left, right| Value::cons(Value::Int(left), Value::Int(right));
    let entry = |key, value| Value::cons(Value::Sym(key), value);
    let internal_border = frame_parameter_value(i, frame, "internal-border-width")
        .int()
        .unwrap_or(0)
        .max(0);
    let tool_bar_lines = frame_parameter_value(i, frame, "tool-bar-lines")
        .int()
        .unwrap_or(0)
        .max(0);
    let (title_bar_height, tool_bar_height) = geometry.native_bars.unwrap_or_else(|| {
        (
            geometry.outer_height.saturating_sub(geometry.pixel_height).max(0),
            tool_bar_lines.saturating_mul(geometry.char_height.max(0)),
        )
    });
    let tool_bar_width = if tool_bar_height > 0 {
        geometry
            .outer_width
            .saturating_sub(2 * internal_border)
            .max(0)
    } else {
        0
    };
    let external_tool_bar = if geometry.native_bars.is_some() {
        Value::from_bool(remacs_runtime::editor::ns_frame::tool_bar_enabled(i, frame))
    } else {
        frame_parameter_value(i, frame, "tool-bar-external")
    };
    let configured_tool_bar_position = frame_parameter_value(i, frame, "tool-bar-position");
    let tool_bar_position = if geometry.native_bars.is_some()
        || configured_tool_bar_position.is_nil() && tool_bar_height > 0
    {
        Value::Sym(keys.top)
    } else {
        configured_tool_bar_position
    };

    Value::list(vec![
        entry(
            keys.outer_position,
            pair(geometry.frame_left, geometry.frame_top),
        ),
        entry(
            keys.outer_size,
            pair(geometry.outer_width, geometry.outer_height),
        ),
        entry(keys.external_border_size, pair(0, 0)),
        entry(keys.title_bar_size, pair(0, title_bar_height)),
        entry(keys.menu_bar_external, Value::Nil),
        entry(keys.menu_bar_size, pair(0, 0)),
        entry(keys.tool_bar_external, external_tool_bar),
        entry(keys.tool_bar_position, tool_bar_position),
        entry(keys.tool_bar_size, pair(tool_bar_width, tool_bar_height)),
        entry(keys.internal_border_width, Value::Int(internal_border)),
    ])
}

fn frame_minimum(
    i: &Interp,
    frame: &remacs_runtime::editor::FrameRef,
    name: &str,
) -> Option<usize> {
    frame_parameter_value(i, frame, name)
        .int()
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
}

fn frame_system_is_graphical(i: &Interp, frame: &remacs_runtime::editor::FrameRef) -> bool {
    match frame_parameter_value(i, frame, "window-system") {
        Value::Sym(system) => matches!(
            i.symbol_name(system).as_str(),
            "x" | "w32" | "ns" | "pgtk" | "haiku" | "android" | "gpui"
        ),
        _ => false,
    }
}

fn alpha_percent(value: &Value) -> Option<i128> {
    match value {
        Value::Int(value) => Some(*value),
        Value::Float(value)
            if value.is_finite() && (0.0..=1.0).contains(&**value) =>
        {
            Some((**value * 100.0).round() as i128)
        }
        _ => None,
    }
}

fn frame_alpha(
    i: &Interp,
    frame: &remacs_runtime::editor::FrameRef,
) -> (Option<u8>, Option<u8>) {
    let lower_limit = i
        .intern_soft("frame-alpha-lower-limit")
        .filter(|symbol| i.bound_p(*symbol))
        .and_then(|symbol| alpha_percent(&i.symbol_value(symbol)))
        .unwrap_or(20)
        .clamp(0, 100);
    let value = frame_parameter_value(i, frame, "alpha");
    let (active, inactive) = match value {
        Value::Cons(pair) => {
            let pair = pair.borrow();
            let active = alpha_percent(&pair.car);
            let inactive_value = match &pair.cdr {
                Value::Cons(tail) => tail.borrow().car.clone(),
                value => value.clone(),
            };
            (active, alpha_percent(&inactive_value))
        }
        value => {
            let value = alpha_percent(&value);
            (value, value)
        }
    };
    let normalize = |value: Option<i128>| {
        value.map(|value| value.clamp(lower_limit, 100) as u8)
    };
    let active = normalize(active);
    let inactive = normalize(inactive);
    (active, inactive)
}

fn frame_alpha_background(i: &Interp, frame: &remacs_runtime::editor::FrameRef) -> u8 {
    alpha_percent(&frame_parameter_value(i, frame, "alpha-background"))
        .map(|value| value.clamp(0, 100) as u8)
        .unwrap_or(100)
}

fn frame_ns_appearance(
    i: &Interp,
    frame: &remacs_runtime::editor::FrameRef,
) -> Option<gpui::WindowAppearance> {
    match frame_parameter_value(i, frame, "ns-appearance") {
        Value::Sym(symbol) => match i.symbol_name(symbol).as_str() {
            "dark" => Some(gpui::WindowAppearance::VibrantDark),
            "light" => Some(gpui::WindowAppearance::Light),
            _ => None,
        },
        _ => None,
    }
}

fn frame_proxy_file(i: &Interp, frame: &remacs_runtime::editor::FrameRef) -> Option<Option<String>> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    if !i
        .intern_soft("ns-use-proxy-icon")
        .is_some_and(|symbol| i.bound_p(symbol) && i.symbol_value(symbol).truthy())
    {
        return Some(None);
    }
    if ["title", "name"]
        .into_iter()
        .any(|parameter| matches!(frame_parameter_value(i, frame, parameter), Value::Str(_)))
    {
        return None;
    }
    let buffer_id = frame.borrow().selected.borrow().buffer;
    let file = i.buffers
        .get(buffer_id)
        .and_then(|buffer| buffer.borrow().file_name.clone())
        .map(|file| file.to_unicode_lossy());
    Some(file)
}

fn frame_document_edited(i: &Interp, frame: &remacs_runtime::editor::FrameRef) -> Option<bool> {
    let window = frame.borrow().selected.clone();
    let window = window.borrow();
    (!window.minibuffer).then(|| {
        i.buffers.get(window.buffer).is_some_and(|buffer| {
            let buffer = buffer.borrow();
            buffer.file_name.is_some() && buffer.is_modified()
        })
    })
}

#[cfg(test)]
mod document_edited_tests {
    use super::frame_document_edited;
    #[cfg(target_os = "macos")]
    use super::frame_proxy_file;
    use remacs_runtime::lisp::Interp;

    #[test]
    fn edited_indicator_tracks_the_selected_file_buffer() {
        let mut i = Interp::new();
        let frame = i.selected_frame.clone().unwrap();
        i.eval_str("(set-buffer-modified-p t)").unwrap();
        assert_eq!(frame_document_edited(&i, &frame), Some(false));

        i.eval_str("(setq buffer-file-name \"/qa-document.txt\")").unwrap();
        assert_eq!(frame_document_edited(&i, &frame), Some(true));

        i.eval_str("(set-buffer-modified-p nil)").unwrap();
        assert_eq!(frame_document_edited(&i, &frame), Some(false));

        let minibuffer = frame.borrow().minibuffer.clone().unwrap();
        frame.borrow_mut().selected = minibuffer;
        assert_eq!(frame_document_edited(&i, &frame), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn explicit_frame_captions_keep_the_current_proxy_file() {
        let mut i = Interp::new();
        let frame = i.selected_frame.clone().unwrap();
        i.eval_str(r#"(setq buffer-file-name "/qa-document.txt" ns-use-proxy-icon t)"#)
            .unwrap();
        let file = Some(Some("/qa-document.txt".to_owned()));
        assert_eq!(frame_proxy_file(&i, &frame), file);

        i.eval_str(r#"(set-frame-parameter nil 'name "Explicit name")"#)
            .unwrap();
        assert_eq!(frame_proxy_file(&i, &frame), None);

        i.eval_str(r#"(modify-frame-parameters nil '((name) (title . "Explicit title")))"#)
            .unwrap();
        assert_eq!(frame_proxy_file(&i, &frame), None);

        i.eval_str("(set-frame-parameter nil 'title nil)").unwrap();
        assert_eq!(frame_proxy_file(&i, &frame), file);
    }
}

impl ChanIo {
    #[cfg(test)]
    pub(super) fn new_for_test(
        events: Receiver<GuiEvent>,
        grids: smol::channel::Sender<Grid>,
    ) -> Self {
        Self {
            events,
            quit_request: None,
            grids,
            legacy_grid_output: true,
            gui_requests: None,
            #[cfg(target_os = "macos")]
            attached_terminals: None,
            pending: Vec::new(),
            pending_events: VecDeque::new(),
            pending_open_files: VecDeque::new(),
            pending_font_metrics: VecDeque::new(),
            #[cfg(target_os = "macos")]
            pending_native_services: VecDeque::new(),
            cols: 80,
            rows: 24,
            last: None,
            render_requested: false,
            #[cfg(target_os = "macos")]
            raw_terminal_input: false,
            #[cfg(target_os = "macos")]
            terminal_character_input: false,
            #[cfg(target_os = "macos")]
            attached_input_probe: None,
            geometry: None,
            frame_sizes: HashMap::new(),
            frame_runtime_sizes: HashMap::new(),
            frame_geometries: HashMap::new(),
            frame_grids: HashMap::new(),
            latest_snapshots: Vec::new(),
            frame_snapshot_mailbox: Arc::new(FrameSnapshotMailbox::default()),
            active_frame_id: None,
            primary_frame_id: None,
            pending_frame_selection: None,
            pending_frame_visibility: VecDeque::new(),
            pending_frame_fullscreen: VecDeque::new(),
            pending_frame_focus: VecDeque::new(),
            pending_frame_appearance: VecDeque::new(),
            pending_frame_moved: VecDeque::new(),
            pending_frame_outer_window_id: VecDeque::new(),
            pending_frame_delete: VecDeque::new(),
            pending_power_off: false,
            pending_system_sleep: VecDeque::new(),
            last_blink_visible: Cell::new(None),
            geometry_symbols: None,
            mouse_down: Vec::new(),
            mouse_positions: HashMap::new(),
            mouse_position: None,
            mouse_absolute_position: None,
            mouse_frame_position: None,
            scroll_remainders: HashMap::new(),
            last_input_at: Instant::now(),
            image_cache_entries: Arc::new(Mutex::new(HashMap::new())),
            last_hover_help: None,
        }
    }

    fn discard_quit_key(&self, key: i128) -> bool {
        key == 7
            && self
                .quit_request
                .as_ref()
                .is_some_and(|request| request.discard_queued_key())
    }

    fn update_mouse_face_position(
        &mut self,
        frame_id: Option<usize>,
        position: Option<MousePosition>,
    ) {
        let changed = if let Some(frame_id) = frame_id {
            let previous = self.mouse_positions.get(&frame_id).copied();
            if same_mouse_face_position(previous, position) {
                false
            } else {
                if let Some(position) = position {
                    self.mouse_positions.insert(frame_id, position);
                } else {
                    self.mouse_positions.remove(&frame_id);
                }
                true
            }
        } else if same_mouse_face_position(self.mouse_position, position) {
            false
        } else {
            self.mouse_position = position;
            true
        };
        self.render_requested |= changed;
    }

    fn receive_event(&mut self, dur: Duration) -> io::Result<Option<GuiEvent>> {
        let started = Instant::now();
        loop {
            let event = if let Some(event) = self.pending_events.pop_front() {
                event
            } else {
                #[cfg(target_os = "macos")]
                if let Some(event) = self
                    .attached_terminals
                    .as_ref()
                    .and_then(|devices| {
                        if self.attached_input_probe.is_some() {
                            devices.poll_ready()
                        } else if self.raw_terminal_input {
                            devices.poll_raw()
                        } else if self.terminal_character_input {
                            devices.poll_character()
                        } else {
                            devices.poll()
                        }
                    })
                {
                    use remacs_cli::terminal::attached::DeviceEvent;
                    match event {
                        DeviceEvent::Input { frame, event } => {
                            self.pending_frame_selection = Some(frame);
                            return Ok(Some(GuiEvent::AttachedTerminalInput(event)));
                        }
                        DeviceEvent::Redraw => {
                            self.render_requested = true;
                            return Ok(None);
                        }
                        DeviceEvent::InputReady => {
                            self.attached_input_probe = Some(true);
                            return Ok(None);
                        }
                        DeviceEvent::Closed { frame } => {
                            return Ok(Some(GuiEvent::FrameDeleteRequest { frame_id: frame }));
                        }
                    }
                }
                let remaining = dur.saturating_sub(started.elapsed());
                #[cfg(target_os = "macos")]
                let wait = if self
                    .attached_terminals
                    .as_ref()
                    .is_some_and(|devices| !devices.is_empty())
                {
                    remaining.min(Duration::from_millis(8))
                } else {
                    remaining
                };
                #[cfg(not(target_os = "macos"))]
                let wait = remaining;
                // A zero timeout still consumes an event already in the
                // channel. The command loop uses this for nonblocking reads.
                match self.events.recv_timeout(wait) {
                    Ok(event) => event,
                    Err(mpsc::RecvTimeoutError::Timeout) if wait < remaining => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "gui window closed",
                        ));
                    }
                }
            };
            if let Some(event) = event.resolve_mouse_move() {
                return Ok(Some(self.unwrap_frame_event(event)));
            }
        }
    }

    fn wait_for_initial_geometry(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut deferred_events = VecDeque::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.pending_events.extend(deferred_events);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "initial GUI window geometry was not reported",
                ));
            }
            let event = if let Some(event) = self.pending_events.pop_front() {
                Some(event)
            } else {
                match self
                    .events
                    .recv_timeout(remaining.min(Duration::from_millis(50)))
                {
                    Ok(event) => Some(event),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        self.pending_events.extend(deferred_events);
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "GUI window closed before reporting initial geometry",
                        ));
                    }
                }
            };
            let Some(event) = event else {
                continue;
            };
            match self.unwrap_frame_event(event) {
                GuiEvent::Resize(cols, rows) => {
                    self.update_size(self.active_frame_id, cols, rows);
                }
                GuiEvent::Geometry(geometry) => {
                    let frame_id = self.active_frame_id;
                    if let Some(frame_id) = frame_id {
                        self.frame_geometries.insert(frame_id, geometry.clone());
                    } else {
                        self.geometry = Some(geometry.clone());
                    }
                    self.update_size(frame_id, geometry.cols, geometry.rows);
                    // The startup geometry is already recorded. Replaying it
                    // would undo a size requested by Lisp during startup.
                    self.pending_events.extend(deferred_events);
                    return Ok(());
                }
                event @ GuiEvent::FrameDeleteRequest { frame_id }
                    if Some(frame_id) == self.primary_frame_id =>
                {
                    deferred_events.push_back(event);
                    self.pending_events.extend(deferred_events);
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "initial GUI window closed before reporting geometry",
                    ));
                }
                GuiEvent::PowerOff => {
                    deferred_events.push_back(GuiEvent::PowerOff);
                    self.pending_events.extend(deferred_events);
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "system requested shutdown before GUI startup completed",
                    ));
                }
                event => deferred_events.push_back(event),
            }
        }
    }

    fn unwrap_frame_event(&mut self, event: GuiEvent) -> GuiEvent {
        match event {
            GuiEvent::ForFrame { frame_id, event } => {
                self.active_frame_id = Some(frame_id);
                if discardable_gui_input(&event) {
                    self.pending_frame_selection = Some(frame_id);
                }
                *event
            }
            event => event,
        }
    }

    fn update_size(&mut self, frame_id: Option<usize>, cols: usize, rows: usize) {
        let size = (cols.max(10), rows.max(3));
        if let Some(frame_id) = frame_id {
            self.frame_sizes.insert(frame_id, size);
            if Some(frame_id) == self.active_frame_id || Some(frame_id) == self.primary_frame_id {
                (self.cols, self.rows) = size;
            }
        } else {
            (self.cols, self.rows) = size;
        }
        self.render_requested = true;
    }

    fn record_frame_focus(&mut self, frame_id: usize, focused: bool) {
        self.pending_frame_focus.push_back((frame_id, focused));
        self.render_requested = true;
        if focused {
            self.active_frame_id = Some(frame_id);
        }
    }

    fn record_frame_geometry(
        &mut self,
        frame_id: usize,
        geometry: &GuiGeometry,
    ) -> Option<GuiGeometry> {
        let previous = self.frame_geometries.insert(frame_id, geometry.clone());
        if previous.as_ref().is_some_and(|previous| {
            previous.fullscreen_mode != geometry.fullscreen_mode
        }) {
            self.pending_frame_fullscreen.push_back((frame_id, geometry.fullscreen_mode));
        }
        previous
    }

    fn frame_parameter_position(&self, frame_id: usize, geometry: &GuiGeometry) -> (i128, i128) {
        let parent_id = self
            .latest_snapshots
            .iter()
            .find(|snapshot| snapshot.frame_id == frame_id)
            .and_then(|snapshot| snapshot.parent_frame);
        let Some(parent) = parent_id.and_then(|id| self.frame_geometries.get(&id)) else {
            return (geometry.frame_left, geometry.frame_top);
        };
        (
            geometry.frame_left.saturating_sub(parent.frame_left),
            geometry.frame_top.saturating_sub(parent.frame_top),
        )
    }

    fn record_mouse_down(
        &mut self,
        button: MouseButton,
        click_count: usize,
        modifiers: i128,
        position: MousePosition,
    ) {
        if let Some(down) = self
            .mouse_down
            .iter_mut()
            .find(|(down_button, _, _, _)| *down_button == button)
        {
            *down = (button, click_count, modifiers, position);
        } else {
            self.mouse_down
                .push((button, click_count, modifiers, position));
        }
    }

    fn mouse_input(
        &mut self,
        button: MouseButton,
        click_count: usize,
        modifiers: i128,
        end: MousePosition,
        dragged: bool,
    ) -> MouseInput {
        let down = self
            .mouse_down
            .iter()
            .position(|(down_button, _, _, _)| *down_button == button)
            .map(|index| self.mouse_down.remove(index));
        let (start, down_click_count, down_modifiers) = down
            .map(|(_, click_count, modifiers, position)| (position, click_count, modifiers))
            .unwrap_or((end, click_count, 0));
        MouseInput {
            button,
            click_count: click_count.max(down_click_count).max(1),
            dragged,
            modifiers: modifiers | down_modifiers,
            start,
            end,
        }
    }

    pub(super) fn send_grid(&mut self, grid: Grid) -> io::Result<()> {
        let changed = cursor_blink_animation_active(&grid) || self.last.as_ref() != Some(&grid);
        if let Some(frame_id) = self.active_frame_id
            && let Some(snapshot) = self
                .latest_snapshots
                .iter_mut()
                .find(|snapshot| snapshot.frame_id == frame_id)
        {
            snapshot.grid = grid.clone();
            self.frame_grids.insert(frame_id, grid.clone());
            if let Some(updates) = &self.gui_requests {
                self.frame_snapshot_mailbox
                    .publish(updates, self.latest_snapshots.clone())?;
            }
        }
        self.last_blink_visible.set(Some(cursor_blink_visible_at(
            &grid,
            grid.blink_elapsed_since_input,
        )));
        self.last = Some(grid.clone());
        if self.legacy_grid_output && changed {
            // Latest-wins: force_send displaces the oldest queued frame
            // when the bounded channel is full.
            self.grids
                .force_send(grid)
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "gui window closed"))?;
        }
        Ok(())
    }

    fn echo_grid(
        mut grid: Grid,
        cols: usize,
        rows: usize,
        text: &str,
        reset_styles: bool,
        use_grid_cursor: bool,
        move_cursor: bool,
        tab_width: usize,
    ) -> Grid {
        if use_grid_cursor && text.chars().any(char::is_control) {
            // The renderer already applied ctl-arrow and kept its row layout.
            // Re-fitting raw input here would discard both transformations.
            return grid;
        }
        let echo_row = rows.saturating_sub(1);
        let selected_cursor = use_grid_cursor
            .then(|| grid.cursors.iter().find(|cursor| cursor.selected).copied())
            .flatten();
        let fallback_cursor_column = use_grid_cursor
            .then(|| grid.cursor.map(|(column, _)| column))
            .flatten();
        let fallback_cursor_index = use_grid_cursor.then_some(grid.cursor_index).flatten();
        let input_cursor = if use_grid_cursor {
            grid.input.as_ref().and_then(|input| {
                echo_input_cursor_in_display_text(
                    text,
                    input.text.as_ref(),
                    input.cursor,
                    tab_width,
                )
            })
        } else {
            None
        };
        let (shown, cursor_column, cursor_index) = match input_cursor {
            Some((cursor_character, cursor_column)) => {
                let (shown, _, _, cursor_column, cursor_index) =
                    fit_echo_text_at_cursor(
                        text,
                        cols,
                        cursor_character,
                        cursor_column,
                        tab_width,
                    );
                (shown, cursor_column, cursor_index)
            }
            None => {
                let (shown, columns, visible_bytes) =
                    fit_text_to_cells_with_tab_width(text, cols, tab_width);
                let cursor_column = selected_cursor
                    .map(|cursor| cursor.column)
                    .or(fallback_cursor_column)
                    .unwrap_or(columns);
                let cursor_index = selected_cursor
                    .map(|cursor| cursor.index)
                    .or(fallback_cursor_index)
                    .unwrap_or(visible_bytes);
                (shown, cursor_column, cursor_index.min(visible_bytes))
            }
        };
        if let Some(last) = grid.rows.last_mut() {
            *last = shown;
        }
        if reset_styles {
            if let Some(last) = grid.attrs.last_mut() {
                last.iter_mut()
                    .for_each(|c| *c = remacs_runtime::frontend::CellStyle::default());
            }
        }
        if let Some(last) = grid.char_attrs.last_mut() {
            let char_count = grid.rows.last().map_or(0, |row| row.chars().count());
            if reset_styles {
                *last = vec![remacs_runtime::frontend::CellStyle::default(); char_count];
            } else {
                last.resize(char_count, remacs_runtime::frontend::CellStyle::default());
                last.truncate(char_count);
            }
        }
        if move_cursor {
            grid.cursors.retain(|cursor| !cursor.selected);
            let cx = cursor_column.min(cols.saturating_sub(1));
            grid.cursor = Some((cx, echo_row));
            grid.cursor_index = Some(cursor_index);
            if let Some(mut cursor) = selected_cursor {
                cursor.row = echo_row;
                cursor.column = cx;
                cursor.index = cursor_index;
                cursor.after_index = None;
                grid.cursors.push(cursor);
            }
        }
        grid
    }
}

impl KeyIo for ChanIo {
    fn popup_should_cancel(&self) -> bool {
        !self.pending_frame_delete.is_empty() || self.pending_power_off
    }
    fn mouse_absolute_pixel_position(&self, i: &Interp) -> Option<(i128, i128)> {
        let (x, y) = self.mouse_absolute_position?;
        let frame_id = i.selected_frame.as_ref().map(|frame| frame.borrow().id)?;
        let geometry = self.frame_geometries.get(&frame_id).or_else(|| {
            (Some(frame_id) == self.primary_frame_id)
                .then(|| self.geometry.as_ref())
                .flatten()
        });
        let display_origin = geometry
            .and_then(|geometry| {
                let display_id = geometry.current_display_id?;
                geometry
                    .monitors
                    .iter()
                    .find(|monitor| monitor.display_id == display_id)
                    .map(|monitor| (monitor.geometry[0], monitor.geometry[1]))
            })
            .unwrap_or((0, 0));
        Some((
            x.saturating_sub(display_origin.0),
            y.saturating_sub(display_origin.1),
        ))
    }

    fn discard_input(&mut self) -> io::Result<()> {
        self.pending.clear();
        self.pending_open_files.clear();
        #[cfg(target_os = "macos")]
        self.pending_native_services.clear();
        #[cfg(target_os = "macos")]
        if let Some(devices) = &self.attached_terminals {
            devices.discard_input();
        }

        let mut retained = VecDeque::new();
        while let Some(event) = self.pending_events.pop_front() {
            if !discardable_gui_input(&event) {
                retained.push_back(event);
            } else {
                discard_mouse_move_batch(&event);
            }
        }
        loop {
            match self.events.try_recv() {
                Ok(event) if !discardable_gui_input(&event) => retained.push_back(event),
                Ok(event) => discard_mouse_move_batch(&event),
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
            }
        }
        self.pending_events = retained;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn poll_raw_terminal_input(&mut self, dur: Duration) -> io::Result<Option<InputEvent>> {
        let previous = std::mem::replace(&mut self.raw_terminal_input, true);
        let result = self.poll_input(dur);
        self.raw_terminal_input = previous;
        result
    }

    #[cfg(target_os = "macos")]
    fn poll_terminal_character(&mut self, dur: Duration) -> io::Result<Option<InputEvent>> {
        let previous = std::mem::replace(&mut self.terminal_character_input, true);
        let result = self.poll_input(dur);
        self.terminal_character_input = previous;
        result
    }

    #[cfg(target_os = "macos")]
    fn poll_wait_input(&mut self, dur: Duration) -> io::Result<(bool, Option<InputEvent>)> {
        self.attached_input_probe = Some(false);
        let result = self.poll_input(dur);
        let ready = self.attached_input_probe.take() == Some(true);
        result.map(|event| (ready, event))
    }

    fn poll_input(&mut self, dur: Duration) -> io::Result<Option<InputEvent>> {
        if let Some(k) = self.pending.pop() {
            self.last_input_at = Instant::now();
            return Ok(Some(InputEvent::Key(k)));
        }
        if let Some(file) = self.pending_open_files.pop_front() {
            self.last_input_at = Instant::now();
            return Ok(Some(InputEvent::OpenFiles(vec![file])));
        }
        if let Some((frame_id, metrics)) = self.pending_font_metrics.pop_front() {
            return Ok(Some(InputEvent::FrameFontMetrics { frame_id, metrics }));
        }
        #[cfg(target_os = "macos")]
        if let Some((name, argument)) = self.pending_native_services.pop_front() {
            self.last_input_at = Instant::now();
            return Ok(Some(InputEvent::NativeService { name, argument }));
        }
        let Some(event) = self.receive_event(dur)? else {
            return Ok(None);
        };
        let result = match event {
            GuiEvent::ForFrame { .. } => unreachable!("frame events are unwrapped"),
            GuiEvent::FrameDeleteRequest { frame_id } => {
                self.scroll_remainders
                    .retain(|(id, _, _), _| *id != Some(frame_id));
                self.pending_frame_delete.push_back(frame_id);
                self.render_requested = true;
                Ok(None)
            }
            GuiEvent::PowerOff => {
                if let Some(request) = &self.quit_request {
                    request.clear_power_off();
                }
                self.pending_power_off = true;
                self.render_requested = true;
                Ok(None)
            }
            GuiEvent::FrameVisibility {
                frame_id,
                visibility,
            } => {
                self.pending_frame_visibility.push_back((frame_id, visibility));
                self.render_requested = true;
                Ok(None)
            }
            GuiEvent::FrameFontMetrics { frame_id, metrics } => {
                Ok(Some(InputEvent::FrameFontMetrics { frame_id, metrics }))
            }
            GuiEvent::FrameOuterWindowId { frame_id, outer_window_id } => {
                Ok(Some(InputEvent::FrameOuterWindowId { frame_id, outer_window_id }))
            }
            GuiEvent::ColorDrop {
                position,
                color,
                background,
            } => Ok(Some(InputEvent::ColorDrop {
                position,
                color,
                background,
            })),
            #[cfg(target_os = "macos")]
            GuiEvent::NativeService { name, argument } => {
                Ok(Some(InputEvent::NativeService { name, argument }))
            }
            GuiEvent::FrameAppearance { frame_id, appearance } => {
                self.pending_frame_appearance.push_back((frame_id, appearance));
                self.render_requested = true;
                Ok(None)
            }
            GuiEvent::FrameFocus { frame_id, focused } => {
                self.record_frame_focus(frame_id, focused);
                Ok(None)
            }
            GuiEvent::SystemSleep { sleeping } => {
                self.pending_system_sleep.push_back(sleeping);
                Ok(None)
            }
            GuiEvent::Xwidget(notice) => Ok(Some(InputEvent::Xwidget(notice))),
            GuiEvent::Key(k) if self.discard_quit_key(k) => Ok(None),
            GuiEvent::Key(k) => Ok(Some(InputEvent::Key(k))),
            #[cfg(target_os = "macos")]
            GuiEvent::AttachedTerminalInput(event) => Ok(Some(event)),
            GuiEvent::Text(text) => Ok(Some(InputEvent::Text(text))),
            GuiEvent::MenuCommand(command) => Ok(Some(InputEvent::Command(command))),
            GuiEvent::NativeMenuCommand(command) => {
                Ok(Some(InputEvent::NativeMenuCommand(command)))
            }
            GuiEvent::NativeToolBarCommand { command, modifiers } => {
                Ok(Some(InputEvent::NativeToolBarCommand { command, modifiers }))
            }
            GuiEvent::PopupMenuSelection { menu_id, index } => {
                Ok(Some(InputEvent::PopupMenuSelection { menu_id, index }))
            }
            GuiEvent::PopupMenuScroll {
                menu_id,
                delta_lines,
            } => Ok(Some(InputEvent::PopupMenuScroll {
                menu_id,
                delta_lines,
            })),
            GuiEvent::PopupMenuHover {
                menu_id,
                parent,
                index,
            } => Ok(Some(InputEvent::PopupMenuHover {
                menu_id,
                parent,
                index,
            })),
            GuiEvent::PopupMenuScrollAt {
                menu_id,
                parent,
                delta_lines,
            } => Ok(Some(InputEvent::PopupMenuScrollAt {
                menu_id,
                parent,
                delta_lines,
            })),
            GuiEvent::CommandArgs { command, args } => {
                Ok(Some(InputEvent::CommandArgs { command, args }))
            }
            GuiEvent::ReplaceText { range, text } => {
                Ok(Some(InputEvent::ReplaceText { range, text }))
            }
            GuiEvent::Drop {
                position,
                urls,
                action,
            } => Ok(Some(InputEvent::Drop {
                position,
                urls,
                action,
            })),
            GuiEvent::OpenFiles(files) => Ok(Some(InputEvent::OpenFiles(files))),
            GuiEvent::Resize(c, r) => {
                self.update_size(self.active_frame_id, c, r);
                Ok(None)
            }
            GuiEvent::Geometry(geometry) => {
                let frame_move = if let Some(frame_id) = self.active_frame_id {
                    let previous = self.record_frame_geometry(frame_id, &geometry);
                    previous
                        .filter(|old| {
                            old.frame_left != geometry.frame_left
                                || old.frame_top != geometry.frame_top
                        })
                        .map(|_| frame_id)
                } else {
                    let previous = self.geometry.replace(geometry.clone());
                    previous
                        .filter(|old| {
                            old.frame_left != geometry.frame_left
                                || old.frame_top != geometry.frame_top
                        })
                        .and(self.active_frame_id)
                };
                self.update_size(self.active_frame_id, geometry.cols, geometry.rows);
                if let Some(frame_id) = frame_move {
                    let (left, top) = self.frame_parameter_position(frame_id, &geometry);
                    Ok(Some(InputEvent::FrameMoved {
                        frame_id,
                        left,
                        top,
                    }))
                } else {
                    Ok(None)
                }
            }
            GuiEvent::MouseMovePending(_) => {
                unreachable!("coalesced mouse moves are expanded by receive_event")
            }
            GuiEvent::MouseMove {
                frame_id,
                text_window_id,
                position,
                absolute_position,
                modifiers,
            } => {
                let geometry = match frame_id {
                    Some(id) => self.frame_geometries.get(&id),
                    None => self.geometry.as_ref(),
                };
                let frame_positions = absolute_position.and_then(|absolute| {
                    let geometry = geometry?;
                    Some(frame_relative_mouse_position(
                        absolute,
                        (geometry.frame_left, geometry.frame_top),
                        geometry.content_top_offset,
                        (geometry.char_width, geometry.char_height),
                    ))
                });
                let frame_pixel_position = frame_positions.map(|(pixels, _)| pixels);
                let frame_position = frame_positions.map(|(_, cells)| cells);
                let frame_position_changed =
                    self.mouse_frame_position != Some((frame_id, frame_position, text_window_id));
                self.mouse_frame_position = Some((frame_id, frame_position, text_window_id));
                let moved = frame_position_changed
                    || absolute_position
                        .is_some_and(|position| self.mouse_absolute_position != Some(position));
                if let Some(position) = absolute_position {
                    self.mouse_absolute_position = Some(position);
                }
                self.update_mouse_face_position(frame_id, position);
                if moved {
                    self.render_requested = true;
                    Ok(Some(InputEvent::MouseMoved {
                        frame_id,
                        text_window_id,
                        frame_position,
                        frame_pixel_position,
                        position,
                        modifiers,
                    }))
                } else {
                    Ok(None)
                }
            }
            GuiEvent::MouseDragMove {
                position,
                modifiers,
            } => Ok(Some(InputEvent::MouseMovement {
                position,
                modifiers,
            })),
            GuiEvent::MouseDown {
                button,
                click_count,
                modifiers,
                position,
            } => {
                self.record_mouse_down(button, click_count, modifiers, position);
                Ok(Some(InputEvent::MouseDown(MouseInput {
                    button,
                    click_count: click_count.max(1),
                    dragged: false,
                    modifiers,
                    start: position,
                    end: position,
                })))
            }
            GuiEvent::MouseUp {
                button,
                click_count,
                dragged,
                modifiers,
                position,
            } => Ok(Some(InputEvent::Mouse(self.mouse_input(
                button,
                click_count,
                modifiers,
                position,
                dragged,
            )))),
            GuiEvent::TouchEnd {
                modifiers,
                position,
            } => Ok(Some(InputEvent::TouchEnd {
                modifiers,
                position,
            })),
            GuiEvent::Scroll {
                delta,
                horizontal,
                pixel_delta,
                modifiers,
                position,
            } => {
                if !delta.is_finite() {
                    return Ok(None);
                }
                let frame_id = self.active_frame_id.or(self.primary_frame_id);
                let context = ScrollContext {
                    buffer_id: position.buffer_id,
                    window_id: position.window_id,
                    area: position.area,
                    mode_line_buffer_name: position.mode_line_buffer_name,
                    modifiers,
                    negative_delta: delta.is_sign_negative(),
                    pixel_precise: pixel_delta.is_some(),
                };
                let remainder = self
                    .scroll_remainders
                    .entry((frame_id, position.window_id, horizontal))
                    .or_default();
                if remainder.context != Some(context) {
                    remainder.context = Some(context);
                    remainder.amount = 0.0;
                }
                let total = remainder.amount + delta;
                let whole = total.trunc();
                remainder.amount = total - whole;
                let line_count = (whole != 0.0).then_some(whole.abs() as usize);
                if line_count.is_none() && pixel_delta.is_none() {
                    Ok(None)
                } else {
                    let negative = if whole == 0.0 {
                        delta.is_sign_negative()
                    } else {
                        whole < 0.0
                    };
                    let direction = match (horizontal, negative) {
                        (false, true) => MouseWheelDirection::Up,
                        (false, false) => MouseWheelDirection::Down,
                        (true, true) => MouseWheelDirection::Left,
                        (true, false) => MouseWheelDirection::Right,
                    };
                    Ok(Some(InputEvent::MouseWheel {
                        direction,
                        modifiers,
                        position,
                        line_count,
                        pixel_delta,
                    }))
                }
            }
            GuiEvent::ScrollBar {
                window_id,
                orientation,
                offset,
                max_offset,
                text_width,
                mouse,
            } => Ok(Some(InputEvent::ScrollBar {
                window_id,
                orientation,
                offset,
                max_offset,
                text_width,
                mouse,
            })),
        };
        if let Ok(Some(input)) = &result {
            if !matches!(input, InputEvent::FrameMoved { .. }) {
                self.last_input_at = Instant::now();
            }
        }
        result
    }

    fn poll_key(&mut self, dur: Duration) -> io::Result<Option<i128>> {
        match self.poll_key_or_mouse(dur)? {
            Some(InputEvent::Key(key)) => Ok(Some(key)),
            Some(InputEvent::OpenFiles(files)) => {
                self.pending_open_files.extend(files);
                Ok(None)
            }
            #[cfg(target_os = "macos")]
            Some(InputEvent::NativeService { name, argument }) => {
                self.pending_native_services.push_back((name, argument));
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn poll_key_or_mouse(&mut self, dur: Duration) -> io::Result<Option<InputEvent>> {
        if let Some(k) = self.pending.pop() {
            return Ok(Some(InputEvent::Key(k)));
        }
        let Some(event) = self.receive_event(dur)? else {
            return Ok(None);
        };
        match event {
            GuiEvent::ForFrame { .. } => unreachable!("frame events are unwrapped"),
            GuiEvent::FrameDeleteRequest { frame_id } => {
                self.pending_frame_delete.push_back(frame_id);
                self.render_requested = true;
                Ok(None)
            }
            GuiEvent::PowerOff => {
                if let Some(request) = &self.quit_request {
                    request.clear_power_off();
                }
                self.pending_power_off = true;
                self.render_requested = true;
                Ok(None)
            }
            GuiEvent::FrameVisibility {
                frame_id,
                visibility,
            } => {
                self.pending_frame_visibility.push_back((frame_id, visibility));
                self.render_requested = true;
                Ok(None)
            }
            GuiEvent::FrameFontMetrics { frame_id, metrics } => {
                self.pending_font_metrics.push_back((frame_id, metrics));
                Ok(None)
            }
            GuiEvent::FrameOuterWindowId { frame_id, outer_window_id } => {
                self.pending_frame_outer_window_id.push_back((frame_id, outer_window_id));
                Ok(None)
            }
            GuiEvent::ColorDrop { .. } => Ok(None),
            GuiEvent::MouseDragMove { .. } => Ok(None),
            #[cfg(target_os = "macos")]
            GuiEvent::NativeService { name, argument } => {
                Ok(Some(InputEvent::NativeService { name, argument }))
            }
            GuiEvent::FrameAppearance { frame_id, appearance } => {
                self.pending_frame_appearance.push_back((frame_id, appearance));
                self.render_requested = true;
                Ok(None)
            }
            GuiEvent::FrameFocus { frame_id, focused } => {
                self.record_frame_focus(frame_id, focused);
                Ok(None)
            }
            GuiEvent::SystemSleep { sleeping } => {
                self.pending_system_sleep.push_back(sleeping);
                Ok(None)
            }
            GuiEvent::Xwidget(notice) => Ok(Some(InputEvent::Xwidget(notice))),
            GuiEvent::Key(k) if self.discard_quit_key(k) => Ok(None),
            GuiEvent::Key(k) => Ok(Some(InputEvent::Key(k))),
            #[cfg(target_os = "macos")]
            GuiEvent::AttachedTerminalInput(event) => Ok(Some(event)),
            GuiEvent::Text(text) if text.chars().any(char::is_control) => {
                Ok(Some(InputEvent::Text(text)))
            }
            GuiEvent::Text(text) => {
                let mut chars = text.chars().map(|ch| ch as i128);
                let first = chars.next();
                self.pending.extend(chars.rev());
                Ok(first.map(InputEvent::Key))
            }
            GuiEvent::MenuCommand(_)
            | GuiEvent::NativeMenuCommand(_)
            | GuiEvent::NativeToolBarCommand { .. } => Ok(None),
            GuiEvent::PopupMenuSelection { menu_id, index } => {
                Ok(Some(InputEvent::PopupMenuSelection { menu_id, index }))
            }
            GuiEvent::PopupMenuScroll {
                menu_id,
                delta_lines,
            } => Ok(Some(InputEvent::PopupMenuScroll {
                menu_id,
                delta_lines,
            })),
            GuiEvent::PopupMenuHover {
                menu_id,
                parent,
                index,
            } => Ok(Some(InputEvent::PopupMenuHover {
                menu_id,
                parent,
                index,
            })),
            GuiEvent::PopupMenuScrollAt {
                menu_id,
                parent,
                delta_lines,
            } => Ok(Some(InputEvent::PopupMenuScrollAt {
                menu_id,
                parent,
                delta_lines,
            })),
            GuiEvent::CommandArgs { .. } => Ok(None),
            GuiEvent::ReplaceText { range, text } if text.chars().any(char::is_control) => {
                Ok(Some(InputEvent::ReplaceText { range, text }))
            }
            GuiEvent::ReplaceText { text, .. } => {
                let mut chars = text.chars().map(|ch| ch as i128);
                let first = chars.next();
                self.pending.extend(chars.rev());
                Ok(first.map(InputEvent::Key))
            }
            GuiEvent::Drop { .. } => Ok(None),
            GuiEvent::OpenFiles(files) => Ok(Some(InputEvent::OpenFiles(files))),
            GuiEvent::Resize(c, r) => {
                self.update_size(self.active_frame_id, c, r);
                Ok(None)
            }
            GuiEvent::Geometry(geometry) => {
                let moved_frame = if let Some(frame_id) = self.active_frame_id {
                    self.record_frame_geometry(frame_id, &geometry)
                        .filter(|old| {
                            old.frame_left != geometry.frame_left
                                || old.frame_top != geometry.frame_top
                        })
                        .map(|_| frame_id)
                } else {
                    self.geometry
                        .replace(geometry.clone())
                        .filter(|old| {
                            old.frame_left != geometry.frame_left
                                || old.frame_top != geometry.frame_top
                        })
                        .and(self.active_frame_id)
                };
                self.update_size(self.active_frame_id, geometry.cols, geometry.rows);
                if let Some(frame_id) = moved_frame {
                    let (left, top) = self.frame_parameter_position(frame_id, &geometry);
                    self.pending_frame_moved.push_back((frame_id, left, top));
                }
                Ok(None)
            }
            GuiEvent::MouseMovePending(_) => {
                unreachable!("coalesced mouse moves are expanded by receive_event")
            }
            GuiEvent::MouseMove {
                frame_id,
                position,
                absolute_position,
                ..
            } => {
                if let Some(position) = absolute_position {
                    self.mouse_absolute_position = Some(position);
                }
                self.update_mouse_face_position(frame_id, position);
                Ok(None)
            }
            GuiEvent::MouseDown {
                button,
                click_count,
                modifiers,
                position,
            } => {
                self.record_mouse_down(button, click_count, modifiers, position);
                Ok(Some(InputEvent::MouseDown(MouseInput {
                    button,
                    click_count: click_count.max(1),
                    dragged: false,
                    modifiers,
                    start: position,
                    end: position,
                })))
            }
            GuiEvent::MouseUp {
                button,
                click_count,
                dragged,
                modifiers,
                position,
            } => Ok(Some(InputEvent::Mouse(self.mouse_input(
                button,
                click_count,
                modifiers,
                position,
                dragged,
            )))),
            GuiEvent::TouchEnd {
                modifiers,
                position,
            } => Ok(Some(InputEvent::TouchEnd {
                modifiers,
                position,
            })),
            GuiEvent::ScrollBar { .. } => Ok(None),
            GuiEvent::Scroll { .. } => Ok(None),
        }
    }

    fn unread(&mut self, k: i128) {
        self.pending.push(k);
    }

    fn run_pre_redisplay_functions(
        &mut self,
        i: &mut Interp,
    ) -> Result<(), remacs_runtime::lisp::error::Flow> {
        let frames = if self.gui_requests.is_some() {
            let mut frames: Vec<_> = i
                .frames
                .iter()
                .filter(|frame| !frame.borrow().dead && frame_system_is_graphical(i, frame))
                .cloned()
                .collect();
            if let Some(selected) = &i.selected_frame
                && !frames.iter().any(|frame| Rc::ptr_eq(frame, selected))
            {
                frames.push(selected.clone());
            }
            frames
        } else {
            i.selected_frame.clone().into_iter().collect()
        };
        for frame in frames {
            let windows = {
                let frame = frame.borrow();
                frame
                    .windows
                    .iter()
                    .chain(frame.separate_minibuffer())
                    .filter(|window| !window.borrow().dead)
                    .cloned()
                    .collect()
            };
            self.run_pre_redisplay_for_windows(i, windows)?;
        }
        Ok(())
    }

    fn dynamic_help_echo_positions(
        &self,
        i: &Interp,
    ) -> Vec<(remacs_runtime::editor::FrameRef, MousePosition)> {
        let selected_id = i.selected_frame.as_ref().map(|frame| frame.borrow().id);
        i.frames
            .iter()
            .filter(|frame| !frame.borrow().dead)
            .filter_map(|frame| {
                let frame_id = frame.borrow().id;
                let position = self
                    .mouse_positions
                    .get(&frame_id)
                    .copied()
                    .or_else(|| {
                        (Some(frame_id) == selected_id)
                            .then_some(self.mouse_position)
                            .flatten()
                    })?;
                Some((frame.clone(), position))
            })
            .collect()
    }

    fn update_hover_help(
        &mut self,
        i: &mut Interp,
    ) -> Result<bool, remacs_runtime::lisp::error::Flow> {
        let selected_id = i.selected_frame.as_ref().map(|frame| frame.borrow().id);
        let target = self
            .dynamic_help_echo_positions(i)
            .into_iter()
            .max_by_key(|(frame, position)| {
                (
                    position.timestamp,
                    Some(frame.borrow().id) == selected_id,
                )
            });
        let help = target.as_ref().and_then(|(frame, position)| {
            self.frame_grids
                .get(&frame.borrow().id)?
                .help_echoes
                .iter()
                .find(|region| {
                    if let Some(source) = &region.source {
                        source.buffer_id == position.buffer_id
                            && Some(source.window_id) == position.window_id
                            && position.buffer_position >= source.start
                            && position.buffer_position < source.end
                    } else {
                        region.row == position.row
                            && position.column >= region.left
                            && position.column < region.left.saturating_add(region.width)
                    }
                })
                .cloned()
        });
        let show_help_function = i
            .intern_soft("show-help-function")
            .map(|symbol| i.symbol_value(symbol))
            .unwrap_or(Value::Nil);
        let Some(help) = help.filter(|_| !show_help_function.is_nil()) else {
            if let Some(previous) = self.last_hover_help.take() {
                remacs_runtime::frontend::dispatch_hover_help(
                    i,
                    &previous.show_help_function,
                    None,
                )?;
                return Ok(true);
            }
            return Ok(false);
        };
        let current = HoverHelpState {
            text: help.text.clone(),
            inhibit_substitution: help.inhibit_substitution,
            show_help_function: show_help_function.clone(),
        };
        if self.last_hover_help.as_ref().is_some_and(|previous| {
            previous.text == current.text
                && previous.inhibit_substitution == current.inhibit_substitution
                && remacs_runtime::lisp::builtins::eq_values(
                    &previous.show_help_function,
                    &current.show_help_function,
                )
        }) {
            return Ok(false);
        }
        if let Some(previous) = &self.last_hover_help {
            remacs_runtime::frontend::dispatch_hover_help(
                i,
                &previous.show_help_function,
                None,
            )?;
        }
        remacs_runtime::frontend::dispatch_hover_help(i, &show_help_function, Some(&help))?;
        self.last_hover_help = Some(current);
        Ok(true)
    }

    fn render(&mut self, i: &Interp) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        if let Some(devices) = &self.attached_terminals {
            devices.render(i);
        }
        if let Some(frame) = i.selected_frame.as_ref() {
            self.active_frame_id = Some(frame.borrow().id);
        }
        if self.primary_frame_id.is_none() {
            self.primary_frame_id = i.frames.first().map(|frame| frame.borrow().id);
        }

        let live_frames: Vec<_> = i
            .frames
            .iter()
            .filter(|frame| {
                !frame.borrow().dead && !remacs_runtime::editor::attached_tty::has_frame(i, frame)
            })
            .cloned()
            .collect();
        let live_ids: std::collections::HashSet<_> =
            live_frames.iter().map(|frame| frame.borrow().id).collect();
        self.frame_sizes.retain(|id, _| live_ids.contains(id));
        self.frame_grids.retain(|id, _| live_ids.contains(id));
        self.frame_runtime_sizes
            .retain(|id, _| live_ids.contains(id));
        self.frame_geometries.retain(|id, _| live_ids.contains(id));
        self.mouse_positions.retain(|id, _| live_ids.contains(id));
        self.scroll_remainders
            .retain(|(frame_id, _, _), _| frame_id.is_none_or(|id| live_ids.contains(&id)));
        let frames_by_display = group_frames_by_display(live_frames.iter().map(|frame| {
            let frame_id = frame.borrow().id;
            let geometry = self.frame_geometries.get(&frame_id).cloned().or_else(|| {
                (Some(frame_id) == self.primary_frame_id)
                    .then(|| self.geometry.clone())
                    .flatten()
            });
            (
                geometry.and_then(|geometry| geometry.current_display_id),
                Value::Frame(frame.clone()),
            )
        }));
        let selected_id = i.selected_frame.as_ref().map(|frame| frame.borrow().id);
        let mut selected_grid = None;
        let mut snapshots = Vec::new();

        for frame in &live_frames {
            let (frame_id, frame_width, frame_height) = {
                let frame = frame.borrow();
                (frame.id, frame.width, frame.height)
            };
            let (mut width, mut height) = *self
                .frame_sizes
                .entry(frame_id)
                .or_insert((frame_width, frame_height));
            if remacs_runtime::editor::ns_frame::requested_viewport(frame).is_some() {
                (width, height) = (frame_width, frame_height);
            } else if (frame_width, frame_height) != (width, height) {
                let graphical = self.gui_requests.is_some() && frame_system_is_graphical(i, frame);
                let last_runtime_size = self
                    .frame_runtime_sizes
                    .get(&frame_id)
                    .copied()
                    .unwrap_or((frame_width, frame_height));
                let runtime_requested_size =
                    graphical && (frame_width, frame_height) != last_runtime_size;
                if runtime_requested_size {
                    // Lisp changed the requested frame size. Keep it as the
                    // target size and let the native window report its actual
                    // cell dimensions through the ordinary resize event.
                    (width, height) = (frame_width, frame_height);
                    self.frame_sizes.insert(frame_id, (width, height));
                }
                remacs_runtime::editor::reflow_frame_windows(frame, width, height);
                if !runtime_requested_size {
                    let mut frame = frame.borrow_mut();
                    frame.width = width;
                    frame.height = height;
                    let mut params = frame.params.clone();
                    if let Some(parameter) = i.intern_soft("width") {
                        params = remacs_runtime::lisp::eval::plist_put_front(
                            &params,
                            &Value::Sym(parameter),
                            Value::Int(width as i128),
                        );
                    }
                    if let Some(parameter) = i.intern_soft("height") {
                        params = remacs_runtime::lisp::eval::plist_put_front(
                            &params,
                            &Value::Sym(parameter),
                            Value::Int(height as i128),
                        );
                    }
                    frame.params = params;
                }
            }
            let runtime_size = {
                let frame = frame.borrow();
                (frame.width, frame.height)
            };
            self.frame_runtime_sizes.insert(frame_id, runtime_size);

            let geometry = self.frame_geometries.get(&frame_id).cloned().or_else(|| {
                (Some(frame_id) == self.primary_frame_id)
                    .then(|| self.geometry.clone())
                    .flatten()
            });
            let workarea_size = geometry.as_ref().and_then(|geometry| {
                let monitor = geometry
                    .monitors
                    .iter()
                    .find(|monitor| Some(monitor.display_id) == geometry.current_display_id)
                    .or_else(|| geometry.monitors.first())?;
                Some((
                    usize::try_from(monitor.workarea[2].max(0)).ok()?,
                    usize::try_from(monitor.workarea[3].max(0)).ok()?,
                ))
            });
            if let (Some(geometry), Some(keys)) = (geometry, self.geometry_symbols) {
                remacs_runtime::editor::ns_frame::mark_viewport_realized(
                    i,
                    frame,
                    (geometry.pixel_width.max(0) as usize, geometry.pixel_height.max(0) as usize),
                    geometry.fullscreen_mode.is_some(),
                    geometry.applied_viewport_generation,
                );
                let monitors = geometry
                    .monitors
                    .iter()
                    .map(|monitor| {
                        monitor_record(monitor, &frames_by_display, keys)
                    })
                    .collect::<Vec<_>>();
                let mut params = frame.borrow().params.clone();
                params = remacs_runtime::lisp::eval::plist_put_front(
                    &params,
                    &Value::Sym(keys.frame_geometry),
                    native_frame_geometry_alist(i, frame, &geometry, keys),
                );
                for (key, value) in [
                    (keys.pixel_width, Value::Int(geometry.pixel_width)),
                    (keys.pixel_height, Value::Int(geometry.pixel_height)),
                    (keys.char_width, Value::Int(geometry.char_width)),
                    (keys.char_height, Value::Int(geometry.char_height)),
                    (keys.grid_cols, Value::Int(geometry.cols as i128)),
                    (keys.grid_rows, Value::Int(geometry.rows as i128)),
                    (keys.scale_factor, Value::float(geometry.scale_factor)),
                    (keys.monitor_attributes, Value::list(monitors)),
                ] {
                    params = remacs_runtime::lisp::eval::plist_put_front(
                        &params,
                        &Value::Sym(key),
                        value,
                    );
                }
                for (name, key, native_position) in [
                    ("left", keys.frame_left, geometry.frame_left),
                    ("top", keys.frame_top, geometry.frame_top),
                ] {
                    let position = frame_parameter_value(i, frame, name);
                    let position = if frame_position_from_value(i, &position).is_some() {
                        position
                    } else {
                        Value::Int(native_position)
                    };
                    params = remacs_runtime::lisp::eval::plist_put_front(
                        &params,
                        &Value::Sym(key),
                        position,
                    );
                }
                frame.borrow_mut().params = params;
            }

            if self.gui_requests.is_some() && frame_system_is_graphical(i, frame) {
                let cached = self
                    .frame_grids
                    .get(&frame_id)
                    .and_then(|grid| grid.input.as_ref());
                let mouse_position = self.mouse_positions.get(&frame_id).copied();
                let mut grid = render_frame_grid_with_mouse_position_cached(
                    i,
                    frame,
                    width,
                    height,
                    cached,
                    mouse_position,
                );
                grid.blink_elapsed_since_input = self.last_input_at.elapsed().as_secs_f64();
                if Some(frame_id) == selected_id {
                    selected_grid = Some(grid.clone());
                }
                self.frame_grids.insert(frame_id, grid.clone());
                snapshots.push(frame_snapshot(
                    i,
                    frame,
                    width,
                    height,
                    self.primary_frame_id,
                    self.image_cache_entries.clone(),
                    workarea_size,
                    grid,
                ));
            }
        }

        self.latest_snapshots = snapshots.clone();
        if let Some(updates) = &self.gui_requests {
            self.frame_snapshot_mailbox.publish(updates, snapshots)?;
        } else {
            if let Ok(mut entries) = self.image_cache_entries.lock() {
                entries.clear();
                i.gui_image_cache_size.store(0, Ordering::Release);
            }
        }

        let grid = match selected_grid {
            Some(grid) => grid,
            None => {
                let cached = self.last.as_ref().and_then(|grid| grid.input.as_ref());
                render_grid_with_mouse_position_cached(
                    i,
                    self.cols,
                    self.rows,
                    cached,
                    self.mouse_position,
                )
            }
        };
        self.send_grid(grid)
    }
    fn render_on_idle(&self) -> bool {
        let Some(grid) = self.last.as_ref() else {
            return false;
        };
        if !cursor_blink_animation_active(grid) {
            return false;
        }
        let visible = cursor_blink_visible_at(grid, self.last_input_at.elapsed().as_secs_f64());
        if self.last_blink_visible.get() == Some(visible) {
            false
        } else {
            self.last_blink_visible.set(Some(visible));
            true
        }
    }

    fn render_idle_animation(&mut self, _i: &mut Interp) -> io::Result<()> {
        let Some(mut grid) = self.last.clone() else {
            return Ok(());
        };
        grid.blink_elapsed_since_input = self.last_input_at.elapsed().as_secs_f64();
        self.send_grid(grid)
    }

    fn take_render_request(&mut self) -> bool {
        std::mem::take(&mut self.render_requested)
    }

    fn take_frame_selection(&mut self) -> Option<usize> {
        self.pending_frame_selection.take()
    }

    fn take_frame_moved(&mut self) -> Option<(usize, i128, i128)> {
        self.pending_frame_moved.pop_front()
    }

    fn take_frame_outer_window_id(&mut self) -> Option<(usize, u32)> {
        self.pending_frame_outer_window_id.pop_front()
    }

    fn take_system_sleep_update(&mut self) -> Option<bool> {
        self.pending_system_sleep.pop_front()
    }

    fn take_frame_visibility_update(&mut self) -> Option<(usize, FrameVisibility)> {
        self.pending_frame_visibility.pop_front()
    }

    fn take_frame_fullscreen_update(&mut self) -> Option<(usize, Option<&'static str>)> {
        self.pending_frame_fullscreen.pop_front()
    }

    fn take_frame_appearance(&mut self) -> Option<(usize, &'static str)> {
        self.pending_frame_appearance.pop_front()
    }

    fn take_frame_focus_update(&mut self) -> Option<(usize, bool)> {
        self.pending_frame_focus.pop_front()
    }

    fn take_frame_delete_request(&mut self) -> Option<usize> {
        self.pending_frame_delete.pop_front()
    }

    fn take_power_off_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_power_off)
    }

    #[cfg(target_os = "macos")]
    fn finish_redisplay(&mut self) -> io::Result<()> {
        if let Some(devices) = &self.attached_terminals {
            devices.finish_redisplay();
        }
        Ok(())
    }

    fn draw_echo(&mut self, text: &str) -> io::Result<()> {
        let grid = self
            .last
            .clone()
            .unwrap_or_else(|| Grid::blank(self.cols, self.rows));
        let grid = Self::echo_grid(grid, self.cols, self.rows, text, true, false, true, 8);
        self.send_grid(grid)
    }

    fn draw_echo_with_state(&mut self, i: &Interp, text: &str) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        if self
            .attached_terminals
            .as_ref()
            .is_some_and(|devices| devices.draw_echo(i, text))
        {
            return Ok(());
        }
        let (cols, rows) = self.size();
        let tab_width = echo_tab_width(i);
        let mut grid = if let Some(frame) = i.selected_frame.as_ref() {
            let frame_id = frame.borrow().id;
            let cached = self
                .frame_grids
                .get(&frame_id)
                .and_then(|grid| grid.input.as_ref());
            render_frame_grid_with_mouse_position_cached(
                i,
                frame,
                cols,
                rows,
                cached,
                self.mouse_positions.get(&frame_id).copied(),
            )
        } else {
            let cached = self.last.as_ref().and_then(|grid| grid.input.as_ref());
            render_grid_with_mouse_position_cached(i, cols, rows, cached, self.mouse_position)
        };
        grid.blink_elapsed_since_input = self.last_input_at.elapsed().as_secs_f64();
        let grid = if i.minibuf_level > 0 {
            // The renderer already laid out the active minibuffer's wrapped
            // rows and placed its cursor at the buffer point.
            grid
        } else {
            Self::echo_grid(grid, cols, rows, text, false, true, true, tab_width)
        };
        self.send_grid(grid)
    }

    fn draw_echo_message_with_state(&mut self, i: &Interp, text: &str) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        if self
            .attached_terminals
            .as_ref()
            .is_some_and(|devices| devices.draw_echo(i, text))
        {
            return Ok(());
        }
        let mut grid = self
            .last
            .clone()
            .unwrap_or_else(|| Grid::blank(self.cols, self.rows));
        let move_cursor = i
            .intern_soft("cursor-in-echo-area")
            .is_some_and(|symbol| i.symbol_value(symbol).truthy());
        if move_cursor {
            let row = grid.rows.len().saturating_sub(1);
            let width = grid.attrs.get(row).map_or(self.cols, Vec::len);
            let (column, index) = echo_message_end_position(text, width, echo_tab_width(i));
            let selected_cursor = grid.cursors.iter().find(|cursor| cursor.selected).copied();
            let column = column.min(width.saturating_sub(1));
            let index = index.min(grid.rows.get(row).map_or(0, String::len));
            grid.cursors.retain(|cursor| !cursor.selected);
            grid.cursor = Some((column, row));
            grid.cursor_index = Some(index);
            if let Some(mut cursor) = selected_cursor {
                cursor.row = row;
                cursor.column = column;
                cursor.index = index;
                cursor.after_index = None;
                grid.cursors.push(cursor);
            }
        }
        self.send_grid(grid)
    }

    fn size(&self) -> (usize, usize) {
        self.active_frame_id
            .and_then(|frame_id| self.frame_sizes.get(&frame_id).copied())
            .unwrap_or((self.cols, self.rows))
    }

    fn frame_pixel_geometry(&self) -> Vec<(usize, i128, i128)> {
        let mut geometry = self
            .frame_geometries
            .iter()
            .map(|(frame_id, geometry)| (*frame_id, geometry.pixel_width, geometry.pixel_height))
            .collect::<Vec<_>>();
        if let (Some(frame_id), Some(primary)) = (self.primary_frame_id, self.geometry.as_ref())
            && !geometry.iter().any(|(id, _, _)| *id == frame_id)
        {
            geometry.push((frame_id, primary.pixel_width, primary.pixel_height));
        }
        geometry
    }
}

/// Translate a gpui keystroke to an Emacs event code, mirroring
/// `key_event_to_code` in the terminal front-end.
/// Spawn the logic thread: build an `Interp`, visit `files`, and
/// run the shared command loop against a channel-backed `KeyIo`.
/// Returns the event sender (UI → logic) and the grid receiver
/// (logic → UI). Exposed separately from `run_gui` so tests can
/// drive the whole loop headlessly.
#[cfg(test)]
pub(super) fn start_logic(
    files: Vec<String>,
) -> io::Result<(Sender<GuiEvent>, smol::channel::Receiver<Grid>)> {
    let (
        events,
        _quit_request,
        grids,
        _gui_requests,
        _clipboard_requests,
        _initial_frame_size,
        _logic_thread,
    ) = start_logic_inner(files, None, Vec::new(), false, true, false, false)?;
    Ok((events, grids))
}

#[cfg(test)]
pub(super) fn start_logic_with_dump_for_test(
    files: Vec<String>,
    dump_file: Option<String>,
    arguments: Vec<String>,
) -> io::Result<(Sender<GuiEvent>, smol::channel::Receiver<Grid>)> {
    let (
        events,
        _quit_request,
        grids,
        _gui_requests,
        _clipboard_requests,
        _initial_frame_size,
        _logic_thread,
    ) = start_logic_inner(files, dump_file, arguments, false, true, false, false)?;
    Ok((events, grids))
}

#[cfg(test)]
mod discard_input_tests {
    use super::*;

    #[test]
    fn discard_input_drops_queued_keys_and_preserves_frame_events() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        events
            .send(GuiEvent::ForFrame {
                frame_id: 7,
                event: Box::new(GuiEvent::Key(120)),
            })
            .unwrap();
        events
            .send(GuiEvent::FrameVisibility {
                frame_id: 7,
                visibility: FrameVisibility::Hidden,
            })
            .unwrap();

        io.discard_input().unwrap();
        assert_eq!(io.pending_events.len(), 1);
        assert!(matches!(
            io.events.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));

        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert_eq!(
            io.take_frame_visibility_update(),
            Some((7, FrameVisibility::Hidden))
        );
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
    }

    #[test]
    fn frame_visibility_updates_are_delivered_in_order() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        let updates = [
            (7, FrameVisibility::Hidden),
            (12, FrameVisibility::Iconified),
            (7, FrameVisibility::Visible),
        ];
        for (frame_id, visibility) in updates {
            events.send(GuiEvent::FrameVisibility { frame_id, visibility }).unwrap();
        }
        for _ in updates {
            assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        }
        for update in updates {
            assert_eq!(io.take_frame_visibility_update(), Some(update));
        }
        assert!(io.take_frame_visibility_update().is_none());
    }


    #[test]
    fn frame_focus_updates_are_delivered_in_order() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        let updates = [(7, true), (7, false), (12, true), (12, false)];
        for (frame_id, focused) in updates {
            events.send(GuiEvent::FrameFocus { frame_id, focused }).unwrap();
        }
        for _ in updates {
            assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        }
        for update in updates {
            assert_eq!(io.take_frame_focus_update(), Some(update));
        }
        assert!(io.take_frame_focus_update().is_none());
    }


    #[test]
    fn frame_delete_requests_are_delivered_in_order() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        for frame_id in [7, 12] {
            events.send(GuiEvent::FrameDeleteRequest { frame_id }).unwrap();
        }
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert!(io.popup_should_cancel());
        assert_eq!(io.take_frame_delete_request(), Some(7));
        assert!(io.popup_should_cancel());
        assert_eq!(io.take_frame_delete_request(), Some(12));
        assert!(!io.popup_should_cancel());
    }


    #[test]
    fn outer_window_ids_retain_their_frames_without_changing_input_focus() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        io.active_frame_id = Some(3);
        for (frame_id, outer_window_id) in [(7, 107), (12, 112)] {
            events.send(GuiEvent::FrameOuterWindowId { frame_id, outer_window_id }).unwrap();
            assert!(io.poll_key(Duration::ZERO).unwrap().is_none());
        }
        assert_eq!(io.take_frame_outer_window_id(), Some((7, 107)));
        assert_eq!(io.take_frame_outer_window_id(), Some((12, 112)));
        assert_eq!(io.take_frame_outer_window_id(), None);
        events.send(GuiEvent::FrameOuterWindowId { frame_id: 7, outer_window_id: 207 }).unwrap();
        assert!(matches!(io.poll_input(Duration::ZERO).unwrap(),
            Some(InputEvent::FrameOuterWindowId { frame_id: 7, outer_window_id: 207 })));
        assert_eq!(io.active_frame_id, Some(3));
        assert!(io.take_frame_selection().is_none());
    }


    #[test]
    fn system_sleep_updates_survive_key_only_polling() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        events.send(GuiEvent::SystemSleep { sleeping: true }).unwrap();
        events.send(GuiEvent::SystemSleep { sleeping: false }).unwrap();

        assert!(io.poll_key(Duration::ZERO).unwrap().is_none());
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert_eq!(io.take_system_sleep_update(), Some(true));
        assert_eq!(io.take_system_sleep_update(), Some(false));
        assert_eq!(io.take_system_sleep_update(), None);
    }


    #[cfg(target_os = "macos")]
    #[test]
    fn modal_service_requests_reach_event_polls_and_survive_key_only_polling() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        let request = || GuiEvent::NativeService {
            name: "open-selection".to_owned(),
            argument: "example".to_owned(),
        };

        events.send(request()).unwrap();
        assert!(matches!(io.poll_key_or_mouse(Duration::ZERO).unwrap(),
            Some(InputEvent::NativeService { name, argument })
                if name == "open-selection" && argument == "example"));
        events.send(request()).unwrap();
        assert!(io.poll_key(Duration::ZERO).unwrap().is_none());
        assert!(matches!(io.poll_input(Duration::ZERO).unwrap(),
            Some(InputEvent::NativeService { name, argument })
                if name == "open-selection" && argument == "example"));
    }

}

#[cfg(test)]
mod frame_font_metrics_event_tests {
    use super::{ChanIo, GuiEvent};
    use remacs_runtime::frontend::{
        FrameFontMetrics, GridScrollBarOrientation, InputEvent, KeyIo,
    };
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn frame_scoped_font_metrics_reach_the_runtime_input_protocol() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        events
            .send(GuiEvent::ForFrame {
                frame_id: 42,
                event: Box::new(GuiEvent::FrameFontMetrics {
                    frame_id: 42,
                    metrics: FrameFontMetrics {
                        signature: 1,
                        default_cell_width_64: 8 * 64,
                        glyph_widths_64: Default::default(),
                        glyph_line_metrics: Default::default(),
                        fontset_revision: 0,
                        opened_fontset_candidates: Vec::new(),
                    },
                }),
            })
            .unwrap();

        assert!(matches!(
            io.poll_input(Duration::ZERO).unwrap(),
            Some(InputEvent::FrameFontMetrics { frame_id: 42, .. })
        ));
    }

    #[test]
    fn scrollbar_text_width_reaches_the_runtime_input_protocol() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        events
            .send(GuiEvent::ScrollBar {
                window_id: 17,
                orientation: GridScrollBarOrientation::Vertical,
                offset: 3,
                max_offset: 24,
                text_width: 61,
                mouse: None,
            })
            .unwrap();

        assert!(matches!(
            io.poll_input(Duration::ZERO).unwrap(),
            Some(InputEvent::ScrollBar {
                text_width: 61,
                ..
            })
        ));
    }

}

#[cfg(all(test, target_os = "macos"))]
mod native_frame_geometry_tests {
    use super::*;

    #[test]
    fn ns_frame_geometry_and_edges_use_gpui_window_bounds() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let mut i = Interp::new();
                i.eval_str(
                    "(set-frame-parameter nil 'window-system 'ns) \
                     (set-frame-parameter nil 'internal-border-width 2)",
                )
                .unwrap();
                i.eval_str("(require 'frame)").unwrap();
                let frame_id = i.selected_frame.as_ref().unwrap().borrow().id;
                let (events, receiver) = mpsc::channel();
                let (grids, _grid_receiver) = smol::channel::unbounded();
                let mut io = ChanIo::new_for_test(receiver, grids);
                io.active_frame_id = Some(frame_id);
                io.primary_frame_id = Some(frame_id);
                io.geometry_symbols = Some(GeometrySymbols::intern(&mut i));
                io.geometry = Some(GuiGeometry {
                    cols: 80,
                    rows: 24,
                    pixel_width: 640,
                    pixel_height: 480,
                    outer_width: 640,
                    outer_height: 500,
                    char_width: 8,
                    char_height: 20,
                    scale_factor: 1.0,
                    frame_left: 10,
                    frame_top: 20,
                    content_top_offset: 20,
                    native_bars: None,
                    applied_viewport_generation: None,
                    fullscreen_mode: None,
                    current_display_id: None,
                    monitors: Vec::new(),
                });

                io.render(&i).unwrap();
                drop(events);

                let frame_type = i.eval_str("(framep-on-display nil)").unwrap();
                assert_eq!(i.prin1_to_string(&frame_type), "ns");
                let geometry = i
                    .eval_str(
                        "(list (cdr (assq 'outer-position (frame-geometry nil))) \
                              (cdr (assq 'outer-size (frame-geometry nil))) \
                              (cdr (assq 'title-bar-size (frame-geometry nil))))",
                    )
                    .unwrap();
                assert_eq!(
                    i.prin1_to_string(&geometry),
                    "((10 . 20) (640 . 500) (0 . 20))"
                );
                let outer_edges = i.eval_str("(frame-edges nil 'outer-edges)").unwrap();
                assert_eq!(i.prin1_to_string(&outer_edges), "(10 20 650 520)");
                let native_edges = i.eval_str("(frame-edges nil)").unwrap();
                assert_eq!(i.prin1_to_string(&native_edges), "(10 40 650 520)");
                let inner_edges = i.eval_str("(frame-edges nil 'inner-edges)").unwrap();
                assert_eq!(i.prin1_to_string(&inner_edges), "(12 42 648 518)");
                let outer_dimensions = i
                    .eval_str("(list (frame-outer-width nil) (frame-outer-height nil))")
                    .unwrap();
                assert_eq!(i.prin1_to_string(&outer_dimensions), "(640 500)");
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

#[cfg(test)]
mod native_fullscreen_state_tests {
    use super::{ChanIo, GuiEvent, GuiGeometry};
    use remacs_runtime::frontend::KeyIo;
    use std::{sync::mpsc, time::Duration};

    fn geometry(fullscreen_mode: Option<&'static str>) -> GuiGeometry {
        GuiGeometry {
            cols: 80,
            rows: 24,
            pixel_width: 640,
            pixel_height: 480,
            outer_width: 640,
            outer_height: 500,
            char_width: 8,
            char_height: 20,
            scale_factor: 1.0,
            frame_left: 10,
            frame_top: 20,
            content_top_offset: 20,
            native_bars: None,
            applied_viewport_generation: None,
            fullscreen_mode,
            current_display_id: None,
            monitors: Vec::new(),
        }
    }

    #[test]
    fn native_fullscreen_and_maximize_changes_are_reported_for_the_frame() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        io.active_frame_id = Some(42);

        events
            .send(GuiEvent::Geometry(geometry(None)))
            .unwrap();
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert_eq!(io.take_frame_fullscreen_update(), None);

        events
            .send(GuiEvent::Geometry(geometry(Some("fullboth"))))
            .unwrap();
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert_eq!(
            io.take_frame_fullscreen_update(),
            Some((42, Some("fullboth")))
        );

        events
            .send(GuiEvent::Geometry(geometry(Some("maximized"))))
            .unwrap();
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert_eq!(
            io.take_frame_fullscreen_update(),
            Some((42, Some("maximized")))
        );

        events
            .send(GuiEvent::Geometry(geometry(Some("fullwidth"))))
            .unwrap();
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert_eq!(io.take_frame_fullscreen_update(), Some((42, Some("fullwidth"))));

        events
            .send(GuiEvent::Geometry(geometry(None)))
            .unwrap();
        assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        assert_eq!(io.take_frame_fullscreen_update(), Some((42, None)));
    }

    #[test]
    fn frame_moves_keep_positions_for_multiple_frames_during_key_polling() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        for (frame_id, left, top) in [(42, 10, 20), (43, 10, 20), (42, 30, 40), (43, 50, 60)] {
            let mut event = geometry(None);
            event.frame_left = left;
            event.frame_top = top;
            events.send(GuiEvent::ForFrame {
                frame_id,
                event: Box::new(GuiEvent::Geometry(event)),
            }).unwrap();
            assert!(io.poll_key(Duration::ZERO).unwrap().is_none());
        }
        assert_eq!(io.take_frame_moved(), Some((42, 30, 40)));
        assert_eq!(io.take_frame_moved(), Some((43, 50, 60)));
        assert_eq!(io.take_frame_moved(), None);
    }

    #[test]
    fn native_fullscreen_updates_keep_transitions_for_multiple_frames() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);
        for (frame_id, mode) in [
            (42, None),
            (43, None),
            (42, Some("fullboth")),
            (43, Some("maximized")),
            (42, None),
        ] {
            events.send(GuiEvent::ForFrame {
                frame_id,
                event: Box::new(GuiEvent::Geometry(geometry(mode))),
            }).unwrap();
            assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
        }
        assert_eq!(io.take_frame_fullscreen_update(), Some((42, Some("fullboth"))));
        assert_eq!(io.take_frame_fullscreen_update(), Some((43, Some("maximized"))));
        assert_eq!(io.take_frame_fullscreen_update(), Some((42, None)));
        assert_eq!(io.take_frame_fullscreen_update(), None);
    }

    #[test]
    fn only_input_events_from_a_frame_select_it() {
        let (events, receiver) = mpsc::channel();
        let (grids, _grid_receiver) = smol::channel::unbounded();
        let mut io = ChanIo::new_for_test(receiver, grids);

        for event in [
            GuiEvent::Geometry(geometry(None)),
            GuiEvent::Resize(80, 24),
        ] {
            events
                .send(GuiEvent::ForFrame {
                    frame_id: 42,
                    event: Box::new(event),
                })
                .unwrap();
            assert!(io.poll_input(Duration::ZERO).unwrap().is_none());
            assert_eq!(io.active_frame_id, Some(42));
            assert_eq!(io.take_frame_selection(), None);
        }

        events
            .send(GuiEvent::ForFrame {
                frame_id: 42,
                event: Box::new(GuiEvent::Key(65)),
            })
            .unwrap();
        assert!(matches!(
            io.poll_input(Duration::ZERO).unwrap(),
            Some(remacs_runtime::frontend::InputEvent::Key(65))
        ));
        assert_eq!(io.take_frame_selection(), Some(42));
    }
}

fn apply_startup_arguments(
    i: &mut Interp,
    files: &[String],
    arguments: &[String],
    gui_startup_identity: Option<&GuiStartupIdentity>,
) -> remacs_runtime::lisp::EvalResult {
    let gui_initialization = gui_startup_identity.is_some();
    let mut startup_arguments = arguments.to_vec();
    let mut files_to_open = files.to_vec();
    for argument_file in remacs_cli::arguments(arguments).filter_map(|argument| match argument {
        remacs_cli::Argument::File(file) => Some(file),
        remacs_cli::Argument::Option { .. } => None,
    }) {
        if let Some(index) = files_to_open.iter().position(|file| file == argument_file) {
            files_to_open.remove(index);
        }
    }
    if !files_to_open.is_empty() {
        let mut index = 0usize;
        let mut has_separator = false;
        while index < startup_arguments.len() {
            let argument = &startup_arguments[index];
            if argument == "--" {
                has_separator = true;
                break;
            }
            index += 1;
            if remacs_cli::takes_operand(argument) && index < startup_arguments.len() {
                index += 1;
            }
        }
        if !has_separator {
            startup_arguments.push("--".to_owned());
        }
        startup_arguments.extend(files_to_open);
    }
    if gui_initialization {
        remacs_cli::startup::run_interactive(i, &startup_arguments)?;
    } else {
        remacs_cli::startup::run(i, &startup_arguments);
    }
    Ok(remacs_runtime::lisp::Value::Nil)
}

#[cfg(test)]
pub(super) fn start_logic_with_frames(
    files: Vec<String>,
    dump_file: Option<String>,
    arguments: Vec<String>,
) -> io::Result<(
    Sender<GuiEvent>,
    Arc<QuitRequest>,
    smol::channel::Receiver<GuiRequest>,
    smol::channel::Receiver<ClipboardRequest>,
    Option<InitialFrameSize>,
    std::thread::JoinHandle<io::Result<()>>,
)> {
    start_logic_with_frames_inner(files, dump_file, arguments, false)
}

pub(super) fn start_logic_with_native_window(
    files: Vec<String>,
    dump_file: Option<String>,
    arguments: Vec<String>,
) -> io::Result<(
    Sender<GuiEvent>,
    Arc<QuitRequest>,
    smol::channel::Receiver<GuiRequest>,
    smol::channel::Receiver<ClipboardRequest>,
    Option<InitialFrameSize>,
    std::thread::JoinHandle<io::Result<()>>,
)> {
    start_logic_with_frames_inner(files, dump_file, arguments, true)
}

fn start_logic_with_frames_inner(
    files: Vec<String>,
    dump_file: Option<String>,
    arguments: Vec<String>,
    wait_for_native_geometry: bool,
) -> io::Result<(
    Sender<GuiEvent>,
    Arc<QuitRequest>,
    smol::channel::Receiver<GuiRequest>,
    smol::channel::Receiver<ClipboardRequest>,
    Option<InitialFrameSize>,
    std::thread::JoinHandle<io::Result<()>>,
)> {
    let (events, quit_request, grids, gui_requests, clipboard, initial_frame_size_rx, logic_thread) =
        start_logic_inner(
            files,
            dump_file,
            arguments,
            true,
            false,
            true,
            wait_for_native_geometry,
        )?;
    drop(grids);
    let initial_frame_size = initial_frame_size_rx
        .recv()
        .map_err(|_| io::Error::other("GUI startup frame size is unavailable"))?;
    Ok((
        events,
        quit_request,
        gui_requests,
        clipboard,
        initial_frame_size,
        logic_thread,
    ))
}

fn start_logic_inner(
    files: Vec<String>,
    dump_file: Option<String>,
    arguments: Vec<String>,
    enable_gui_selections: bool,
    legacy_grid_output: bool,
    enable_gui_requests: bool,
    wait_for_native_geometry: bool,
) -> io::Result<(
    Sender<GuiEvent>,
    Arc<QuitRequest>,
    smol::channel::Receiver<Grid>,
    smol::channel::Receiver<GuiRequest>,
    smol::channel::Receiver<ClipboardRequest>,
    mpsc::Receiver<Option<InitialFrameSize>>,
    std::thread::JoinHandle<io::Result<()>>,
)> {
    let daemon = remacs_runtime::lifecycle::daemon::is_active();
    let wait_for_startup = dump_file.is_some();
    let (startup_tx, startup_rx) = mpsc::channel::<Result<(), String>>();
    let (event_tx, event_rx) = mpsc::channel::<GuiEvent>();
    let quit_request = Arc::new(QuitRequest::default());
    let logic_quit_request = quit_request.clone();
    let (grid_tx, grid_rx) = smol::channel::bounded::<Grid>(1);
    let (gui_requests_tx, gui_requests_rx) = smol::channel::unbounded::<GuiRequest>();
    let (clipboard_tx, clipboard_rx) = smol::channel::unbounded::<ClipboardRequest>();
    let (initial_frame_size_tx, initial_frame_size_rx) = mpsc::sync_channel(1);
    let frame_snapshot_mailbox = Arc::new(FrameSnapshotMailbox::default());
    let clipboard_ready = Arc::new(AtomicBool::new(false));
    clipboard_tx
        .send_blocking(ClipboardRequest::Ready(clipboard_ready.clone()))
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "GUI clipboard channel closed"))?;
    let logic_thread = std::thread::Builder::new()
        .name("remacs-logic".into())
        // Eval/macroexpand recursion needs far more than the default
        // thread stack (see main.rs's headless worker).
        .stack_size(512 * 1024 * 1024)
        .spawn(move || {
            let interpreter =
                remacs_cli::startup::create_interpreter(dump_file.as_deref(), &arguments);
            let mut i = match interpreter {
                Ok(interpreter) => interpreter,
                Err(remacs_runtime::lisp::dump::LoadError::Exit(code)) => {
                    remacs_runtime::lifecycle::exit(code)
                }
                Err(error) => {
                    let _ = startup_tx.send(Err(error.to_string()));
                    let _ = initial_frame_size_tx.send(None);
                    return Err(io::Error::other(error.to_string()));
                }
            };
            i.set_quit_request(Some(logic_quit_request.clone()));
            if enable_gui_selections {
                i.set_clipboard_backend(Some(Rc::new(GuiClipboardBackend {
                    requests: clipboard_tx,
                    ready: clipboard_ready,
                })));
            }
            #[cfg(target_os = "windows")]
            if enable_gui_selections {
                i.set_x_resource_backend(Some(Rc::new(GuiXResourceBackend)));
            }
            let gui_startup_identity =
                (enable_gui_selections && !daemon).then(|| configure_gui_window_system(&mut i));
            if enable_gui_requests {
                #[cfg(target_os = "macos")]
                if let Err(flow) = i.install_xwidget_backend(Rc::new(GuiXwidgetBackend {
                    requests: gui_requests_tx.clone(),
                })) {
                    let message = format!("Cannot initialize WebKit: {flow:?}");
                    let _ = startup_tx.send(Err(message.clone()));
                    return Err(std::io::Error::other(message));
                }
                i.set_bell_backend(Some(Rc::new(GuiBellBackend {
                    requests: gui_requests_tx.clone(),
                })));
                #[cfg(target_os = "macos")]
                i.set_about_panel_backend(Some(Rc::new(GuiAboutPanelBackend {
                    requests: gui_requests_tx.clone(),
                })));
                i.set_dialog_backend(Some(Rc::new(GuiDialogBackend {
                    requests: gui_requests_tx.clone(),
                    quit_request: logic_quit_request.clone(),
                })));
                i.set_file_dialog_backend(Some(Rc::new(GuiFileDialogBackend {
                    requests: gui_requests_tx.clone(),
                    quit_request: logic_quit_request.clone(),
                })));
                i.set_font_family_list_backend(Some(Rc::new(GuiFontFamilyListBackend {
                    requests: gui_requests_tx.clone(),
                })));
                i.set_image_backend(Some(Rc::new(GuiImageBackend {
                    requests: gui_requests_tx.clone(),
                })));
                i.set_color_panel_backend(Some(Rc::new(GuiColorPanelBackend {
                    requests: gui_requests_tx.clone(),
                })));
                #[cfg(target_os = "macos")]
                i.set_font_selection_backend(Some(Rc::new(GuiFontSelectionBackend {
                    requests: gui_requests_tx.clone(),
                })));
                i.set_application_visibility_backend(Some(Rc::new(
                    GuiApplicationVisibilityBackend {
                        requests: gui_requests_tx.clone(),
                    },
                )));
                #[cfg(target_os = "macos")]
                i.set_apple_script_backend(Some(Rc::new(GuiAppleScriptBackend {
                    requests: gui_requests_tx.clone(),
                })));
                #[cfg(target_os = "macos")]
                i.set_native_service_backend(Some(Rc::new(GuiNativeServiceBackend {
                    requests: gui_requests_tx.clone(),
                })));
                #[cfg(target_os = "macos")]
                i.set_drag_backend(Some(Rc::new(GuiDragBackend {
                    requests: gui_requests_tx.clone(),
                })));
            }
            let initial_frame_size = i.selected_frame.as_ref().filter(|_| !daemon).map(|frame| {
                let has_size_parameter = [
                    "initial-frame-alist",
                    "default-frame-alist",
                    "frame-initial-frame-alist",
                ]
                .iter()
                .any(|name| {
                    i.intern_soft(name).is_some_and(|symbol| {
                        let alist = i.symbol_value(symbol);
                        frame_alist_sets_size(&i, &alist)
                    })
                });
                let left = frame_position_parameter(&i, frame, "left");
                let top = frame_position_parameter(&i, frame, "top");
                let frame_state = frame.borrow();
                InitialFrameSize {
                    frame_id: frame_state.id,
                    width: frame_state.width,
                    height: frame_state.height,
                    internal_border_width: frame_minimum(&i, frame, "internal-border-width")
                        .unwrap_or(0),
                    has_size_parameter,
                    left,
                    top,
                    has_position_parameter: left.is_some() || top.is_some(),
                    user_position: frame_parameter_value(&i, frame, "user-position").truthy(),
                    user_size: frame_parameter_value(&i, frame, "user-size").truthy(),
                    override_redirect: frame_parameter_value(&i, frame, "override-redirect")
                        .truthy(),
                    undecorated: frame_parameter_value(&i, frame, "undecorated").truthy(),
                    no_accept_focus: frame_parameter_value(&i, frame, "no-accept-focus").truthy(),
                    skip_taskbar: frame_parameter_value(&i, frame, "skip-taskbar").truthy(),
                    sticky: frame_parameter_value(&i, frame, "sticky").truthy(),
                    shaded: frame_parameter_value(&i, frame, "shaded").truthy(),
                    min_width: frame_minimum(&i, frame, "min-width"),
                    min_height: frame_minimum(&i, frame, "min-height"),
                }
            });
            let _ = initial_frame_size_tx.send(initial_frame_size);
            let selected_frame_id = i.selected_frame.as_ref().map(|frame| frame.borrow().id);
            let mut frame_sizes = HashMap::new();
            if let Some(frame_id) = selected_frame_id {
                if let Some(frame) = &i.selected_frame {
                    let frame = frame.borrow();
                    frame_sizes.insert(frame_id, (frame.width, frame.height));
                }
            }
            #[cfg(target_os = "macos")]
            let attached_terminals = daemon.then(|| {
                let devices = Rc::new(remacs_cli::terminal::attached::Devices::new(
                    i.input_interrupt_mode(),
                ));
                i.set_attached_terminal_backend(devices.clone());
                devices
            });
            let io = ChanIo {
                events: event_rx,
                quit_request: Some(logic_quit_request.clone()),
                grids: grid_tx,
                legacy_grid_output,
                gui_requests: enable_gui_requests.then_some(gui_requests_tx.clone()),
                #[cfg(target_os = "macos")]
                attached_terminals,
                pending: Vec::new(),
                pending_events: VecDeque::new(),
                pending_open_files: VecDeque::new(),
                pending_font_metrics: VecDeque::new(),
                #[cfg(target_os = "macos")]
                pending_native_services: VecDeque::new(),
                cols: 80,
                rows: 24,
                last: None,
                render_requested: false,
                #[cfg(target_os = "macos")]
                raw_terminal_input: false,
                #[cfg(target_os = "macos")]
                terminal_character_input: false,
                #[cfg(target_os = "macos")]
                attached_input_probe: None,
                geometry: None,
                frame_sizes,
                frame_runtime_sizes: HashMap::new(),
                frame_geometries: HashMap::new(),
                frame_grids: HashMap::new(),
                latest_snapshots: Vec::new(),
                frame_snapshot_mailbox: frame_snapshot_mailbox.clone(),
                active_frame_id: selected_frame_id,
                primary_frame_id: selected_frame_id,
                pending_frame_selection: None,
                pending_frame_visibility: VecDeque::new(),
                pending_frame_fullscreen: VecDeque::new(),
                pending_frame_focus: VecDeque::new(),
                pending_frame_appearance: VecDeque::new(),
                pending_frame_moved: VecDeque::new(),
                pending_frame_outer_window_id: VecDeque::new(),
                pending_frame_delete: VecDeque::new(),
                pending_power_off: false,
                pending_system_sleep: VecDeque::new(),
                last_blink_visible: Cell::new(None),
                geometry_symbols: if enable_gui_selections {
                    Some(GeometrySymbols::intern(&mut i))
                } else {
                    None
                },
                mouse_down: Vec::new(),
                mouse_positions: HashMap::new(),
                mouse_position: None,
                mouse_absolute_position: None,
                mouse_frame_position: None,
                scroll_remainders: HashMap::new(),
                last_input_at: Instant::now(),
                image_cache_entries: Arc::new(Mutex::new(HashMap::new())),
                last_hover_help: None,
            };
            let term = Rc::new(RefCell::new(io));
            if enable_gui_requests {
                i.set_frame_window_backend(Some(Rc::new(GuiFrameVisibilityBackend::new(
                    gui_requests_tx,
                    &term,
                ))));
            } else {
                drop(gui_requests_tx);
            }
            remacs_runtime::frontend::install_minibuf_reader(&term, &mut i);
            if enable_gui_requests {
                // For a dump-backed GUI, release the caller after the dump
                // is loaded and the native window can be opened. Startup
                // Lisp may now prompt through the installed reader.
                let _ = startup_tx.send(Ok(()));
            }
            if wait_for_native_geometry && !daemon {
                if let Err(error) = term.borrow_mut().wait_for_initial_geometry() {
                    let message = format!("GUI startup: {error}");
                    let _ = startup_tx.send(Err(message.clone()));
                    return Err(io::Error::new(error.kind(), message));
                }
                let (width, height) = term.borrow().size();
                if let Some(frame) = i.selected_frame.as_ref() {
                    remacs_runtime::editor::reflow_frame_windows(frame, width, height);
                }
            }
            let initial_frame_dimensions = i
                .frames
                .iter()
                .filter_map(|frame| {
                    let frame = frame.borrow();
                    (!frame.dead).then_some((frame.id, (frame.width, frame.height)))
                })
                .collect::<HashMap<_, _>>();
            let startup_frame_sizes = term.borrow().frame_sizes.clone();
            #[cfg(target_os = "macos")]
            let display_startup = if enable_gui_requests
                && dump_file.is_none()
                && (daemon || gui_startup_identity.is_some())
            {
                let first_frame = if daemon {
                    None
                } else {
                    i.selected_frame.clone()
                };
                initialize_ns_display(&mut i, &arguments, first_frame)
            } else if enable_gui_requests
                && gui_startup_identity.is_some()
                && let Some(frame) = i.selected_frame.clone()
            {
                remacs_runtime::editor::ns_frame::initialize_terminal(&mut i, &frame)
            } else {
                Ok(remacs_runtime::lisp::Value::Nil)
            };
            #[cfg(not(target_os = "macos"))]
            let display_startup: remacs_runtime::lisp::EvalResult =
                Ok(remacs_runtime::lisp::Value::Nil);
            let startup = if let Err(error) = display_startup {
                Err(error)
            } else if daemon {
                if let Err(code) = remacs_cli::startup::initialize_daemon(&mut i, &arguments) {
                    return if code == 0 {
                        Ok(())
                    } else {
                        Err(io::Error::other(format!(
                            "daemon startup exited with status {code}"
                        )))
                    };
                }
                remacs_runtime::lifecycle::daemon::install_shutdown_signals()?;
                Ok(remacs_runtime::lisp::Value::Nil)
            } else {
                apply_startup_arguments(&mut i, &files, &arguments, gui_startup_identity.as_ref())
            };
            if let Err(error) = startup {
                use remacs_runtime::lisp::Flow;
                let message = match error {
                    Flow::Exit(_) => {
                        // kill-emacs recorded its status before unwinding.
                        // Closing the UI lets the launcher finish that exit.
                        let _ = startup_tx.send(Ok(()));
                        return Ok(());
                    }
                    Flow::Signal(signal) => format!(
                        "GUI startup: {}",
                        remacs_runtime::lisp::builtins::error_message(&mut i, &signal.condition)
                    ),
                    other => format!("GUI startup: {other:?}"),
                };
                let _ = startup_tx.send(Err(message.clone()));
                return Err(io::Error::other(message));
            }
            let changed_frame_sizes = i
                .frames
                .iter()
                .filter_map(|frame| {
                    let frame = frame.borrow();
                    let size = (frame.width, frame.height);
                    (!frame.dead && initial_frame_dimensions.get(&frame.id).copied() != Some(size))
                        .then_some((frame.id, size.0, size.1))
                })
                .collect::<Vec<_>>();
            {
                let mut term = term.borrow_mut();
                for (frame_id, width, height) in changed_frame_sizes {
                    if startup_frame_sizes.get(&frame_id).copied()
                        == term.frame_sizes.get(&frame_id).copied()
                    {
                        term.update_size(Some(frame_id), width, height);
                    }
                }
            }
            if !enable_gui_requests {
                let _ = startup_tx.send(Ok(()));
            }
            // The GUI request sender drops here → the UI pump quits the app.
            match remacs_runtime::frontend::run_editor_with_shared(term, &mut i) {
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                result => result,
            }
        })
        .map_err(io::Error::other)?;
    if wait_for_startup {
        startup_rx
            .recv()
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
    }
    Ok((
        event_tx,
        quit_request,
        grid_rx,
        gui_requests_rx,
        clipboard_rx,
        initial_frame_size_rx,
        logic_thread,
    ))
}

/// Private token proving GUI identity has been installed before startup actions.
struct GuiStartupIdentity;

#[cfg(target_os = "macos")]
fn initialize_ns_display(
    i: &mut Interp,
    arguments: &[String],
    first_frame: Option<remacs_runtime::editor::FrameRef>,
) -> remacs_runtime::lisp::EvalResult {
    use remacs_runtime::lisp::Value;

    let options = || {
        remacs_cli::arguments(arguments).filter_map(|argument| {
            if let remacs_cli::Argument::Option { name, .. } = argument {
                remacs_cli::normalize_option(name).map(|option| option.name)
            } else {
                None
            }
        })
    };
    let basic = options().any(|name| name == "--basic-display");
    if let Some(frame) = first_frame.as_ref() {
        remacs_runtime::editor::ns_frame::initialize_primary_display(i, frame)?;
        if basic {
            return Ok(Value::Nil);
        }
    }
    let tool_bar = i.intern("tool-bar-mode");
    if let Some(frame) = first_frame {
        i.apply(&Value::Sym(tool_bar), vec![Value::Int(1)])?;
        let set_parameter = Value::Sym(i.intern("set-frame-parameter"));
        let scroll_bars = Value::Sym(i.intern("vertical-scroll-bars"));
        let right = Value::Sym(i.intern("right"));
        i.apply(
            &set_parameter,
            vec![Value::Frame(frame), scroll_bars, right],
        )?;
    } else {
        i.set_symbol_default(tool_bar, Value::t())?;
    }
    if !basic && !options().any(|name| name == "--no-blinking-cursor") {
        let blink = Value::Sym(i.intern("blink-cursor-mode"));
        i.apply(&blink, vec![Value::Int(1)])?;
    }
    Ok(Value::Nil)
}

fn configure_gui_window_system(i: &mut Interp) -> GuiStartupIdentity {
    let window_system = i.intern("window-system");
    let initial_window_system = i.intern("initial-window-system");
    #[cfg(target_os = "macos")]
    let system = "ns";
    #[cfg(target_os = "windows")]
    let system = "w32";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let system = "gpui";
    let value = remacs_runtime::lisp::Value::Sym(i.intern(system));
    let _ = i.set_symbol_default(window_system, value.clone());
    let _ = i.set_symbol_default(initial_window_system, value.clone());
    if let Some(frame) = i.selected_frame.clone() {
        let key = remacs_runtime::lisp::Value::Sym(window_system);
        let params =
            remacs_runtime::lisp::eval::plist_put_front(&frame.borrow().params, &key, value);
        frame.borrow_mut().params = params;
        let update_faces = i.intern("frame-set-background-mode");
        let _ = i.apply(
            &remacs_runtime::lisp::Value::Sym(update_faces),
            vec![remacs_runtime::lisp::Value::Frame(frame)],
        );
    }
    GuiStartupIdentity
}

#[cfg(test)]
mod gui_startup_identity_tests {
    use super::{apply_startup_arguments, configure_gui_window_system};
    use remacs_runtime::lisp::Interp;

    #[test]
    fn command_line_eval_observes_the_configured_gui_window_system() {
        let expected = if cfg!(target_os = "macos") {
            "ns"
        } else if cfg!(target_os = "windows") {
            "w32"
        } else {
            "gpui"
        };

        std::thread::Builder::new()
            .stack_size(512 * 1024 * 1024)
            .spawn(move || {
                let mut interp = Interp::new();
                let gui_startup_identity = configure_gui_window_system(&mut interp);
                apply_startup_arguments(
                    &mut interp,
                    &[],
                    &[
                        "-Q".to_owned(),
                        "--eval".to_owned(),
                        "(setq qa-gui-startup-window-system (window-system))".to_owned(),
                    ],
                    Some(&gui_startup_identity),
                )
                .unwrap();

                let symbol = interp.intern("qa-gui-startup-window-system");
                let observed = interp.symbol_value(symbol);
                assert_eq!(
                    interp.prin1_to_string(&observed).to_unicode_lossy(),
                    expected
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

fn frame_alist_sets_size(i: &Interp, alist: &Value) -> bool {
    let Ok(entries) = alist.list_to_vec() else {
        return false;
    };
    entries.into_iter().any(|entry| {
        let Value::Cons(entry) = entry else {
            return false;
        };
        let (key, value) = {
            let entry = entry.borrow();
            (entry.car.clone(), entry.cdr.clone())
        };
        let Some(key) = i.sym_id(&key) else {
            return false;
        };
        match i.symbol_name(key).as_str() {
            "width" => value.int().is_some_and(|width| width > 0),
            "height" => value.int().is_some_and(|height| height > 1),
            _ => false,
        }
    })
}
