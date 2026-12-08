//! Monitor bounds for GUI frame/display reporting.

use super::logic::MonitorGeometry;
use gpui::{App, Window};

#[cfg(target_os = "macos")]
struct MouseScreen {
    left: f64,
    top: f64,
}

#[cfg(target_os = "macos")]
impl MouseScreen {
    fn from_appkit_frame(x: f64, y: f64, height: f64) -> Self {
        Self { left: x, top: y + height }
    }

    fn relative_position(&self, x: f64, y: f64) -> (i128, i128) {
        ((x - self.left).round() as i128, (self.top - y).round() as i128)
    }

    fn desktop_position(&self, x: i128, y: i128, primary_height: f64) -> (f64, f64) {
        (self.left + x as f64, primary_height - self.top + y as f64)
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn pointer_coordinates_use_the_selected_screens_top_left() {
    let primary = MouseScreen::from_appkit_frame(0.0, 0.0, 900.0);
    let upper_left = MouseScreen::from_appkit_frame(-1200.0, 900.0, 800.0);
    let lower_right = MouseScreen::from_appkit_frame(1440.0, -600.0, 600.0);

    assert_eq!(upper_left.relative_position(-1170.0, 1660.0), (30, 40));
    assert_eq!(upper_left.desktop_position(30, 40, 900.0), (-1170.0, -760.0));
    assert_eq!(lower_right.relative_position(1470.0, -40.0), (30, 40));
    assert_eq!(lower_right.desktop_position(30, 40, 900.0), (1470.0, 940.0));
    assert_eq!(primary.relative_position(-1170.0, 1660.0), (-1170, -760));
    assert_eq!(primary.desktop_position(-1170, -760, 900.0), (-1170.0, -760.0));
}

#[cfg(target_os = "macos")]
fn native_mouse_screen(window: &Window) -> Option<MouseScreen> {
    use cocoa::appkit::NSScreen;
    use cocoa::base::{id, nil};
    use objc::{msg_send, sel, sel_impl};

    let native = super::appkit_native_window(window)?;
    unsafe {
        let screen: id = msg_send![native, screen];
        if screen == nil {
            return None;
        }
        let frame = NSScreen::frame(screen);
        Some(MouseScreen::from_appkit_frame(
            frame.origin.x,
            frame.origin.y,
            frame.size.height,
        ))
    }
}

#[cfg(target_os = "macos")]
pub(super) fn mouse_absolute_pixel_position(window: &Window) -> Option<(i128, i128)> {
    use cocoa::foundation::NSPoint;
    use objc::{class, msg_send, sel, sel_impl};

    let screen = native_mouse_screen(window)?;
    let point: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
    Some(screen.relative_position(point.x, point.y))
}

#[cfg(not(target_os = "macos"))]
fn monitor_name(display_id: u32) -> String {
    format!("display-{display_id}")
}

#[cfg(target_os = "macos")]
pub(super) fn display_metrics() -> Option<remacs_runtime::frontend::DisplayMetrics> {
    use cocoa::appkit::NSScreen;
    use cocoa::base::{id, nil, BOOL, YES};
    use cocoa::foundation::{NSArray, NSInteger};
    use core_graphics::display::{CGDisplayBounds, CGDisplayScreenSize, CGMainDisplayID};
    use objc::{msg_send, sel, sel_impl};
    use remacs_runtime::frontend::DisplayMetrics;

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        fn NSBitsPerPixelFromDepth(depth: i32) -> NSInteger;
        fn NSColorSpaceFromDepth(depth: i32) -> id;
        static NSDeviceWhiteColorSpace: id;
        static NSCalibratedWhiteColorSpace: id;
    }

    unsafe {
        let screens = NSScreen::screens(nil);
        let count = NSArray::count(screens);
        if count == 0 {
            return None;
        }
        let primary = NSArray::objectAtIndex(screens, 0);
        let first = NSScreen::frame(primary);
        let (mut left, mut bottom) = (first.origin.x, first.origin.y);
        let (mut right, mut top) = (left + first.size.width, bottom + first.size.height);
        for index in 1..count {
            let frame = NSScreen::frame(NSArray::objectAtIndex(screens, index));
            left = left.min(frame.origin.x);
            bottom = bottom.min(frame.origin.y);
            right = right.max(frame.origin.x + frame.size.width);
            top = top.max(frame.origin.y + frame.size.height);
        }
        let width = right - left;
        let height = top - bottom;
        let primary_id = CGMainDisplayID();
        let real_size = CGDisplayScreenSize(primary_id);
        let primary_bounds = CGDisplayBounds(primary_id);
        let depth: i32 = msg_send![primary, depth];
        let space = NSColorSpaceFromDepth(depth);
        let monochrome = if space == nil {
            false
        } else {
            let device_white: BOOL = msg_send![space, isEqualToString: NSDeviceWhiteColorSpace];
            let calibrated_white: BOOL =
                msg_send![space, isEqualToString: NSCalibratedWhiteColorSpace];
            device_white == YES || calibrated_white == YES
        };
        Some(DisplayMetrics {
            pixel_width: width as i128,
            pixel_height: height as i128,
            mm_width: (primary_bounds.size.width > 0.0)
                .then(|| (width * (real_size.width / primary_bounds.size.width)) as i128),
            mm_height: (primary_bounds.size.height > 0.0)
                .then(|| (height * (real_size.height / primary_bounds.size.height)) as i128),
            planes: NSBitsPerPixelFromDepth(depth).max(0) as usize,
            color: !monochrome,
        })
    }
}

#[cfg(target_os = "macos")]
pub(super) fn monitor_geometry(_window: &Window, _cx: &App) -> Vec<MonitorGeometry> {
    appkit_monitor_geometry()
}

#[cfg(target_os = "macos")]
pub(super) fn appkit_monitor_geometry() -> Vec<MonitorGeometry> {
    use cocoa::{
        appkit::NSScreen,
        base::{id, nil},
        foundation::{NSArray, NSDictionary, NSString},
    };
    use core_graphics::display::{CGDirectDisplayID, CGDisplayScreenSize};
    use objc::{msg_send, sel, sel_impl};

    unsafe {
        let screens = NSScreen::screens(nil);
        let count = NSArray::count(screens) as usize;
        let mut monitors = Vec::with_capacity(count);
        if count == 0 {
            return monitors;
        }
        let primary = NSArray::objectAtIndex(screens, 0);
        let primary_height = NSScreen::frame(primary).size.height;
        for index in 0..count {
            let screen = NSArray::objectAtIndex(screens, index as u64);
            let frame = NSScreen::frame(screen);
            let visible = NSScreen::visibleFrame(screen);
            let description = NSScreen::deviceDescription(screen);
            let key = NSString::alloc(nil).init_str("NSScreenNumber");
            let key: id = msg_send![key, autorelease];
            let number = NSDictionary::objectForKey_(description, key);
            if number == nil {
                continue;
            }
            let display: CGDirectDisplayID = msg_send![number, unsignedIntValue];
            let display_id = display;
            let physical_size = CGDisplayScreenSize(display);
            let workarea = [
                visible.origin.x as i128,
                (primary_height - visible.origin.y - visible.size.height) as i128,
                visible.size.width as i128,
                visible.size.height as i128,
            ];
            let localized: objc::runtime::BOOL =
                msg_send![screen, respondsToSelector: sel!(localizedName)];
            let name = if localized == cocoa::base::NO {
                None
            } else {
                super::appkit_string(msg_send![screen, localizedName])
            };
            let name = name.unwrap_or_else(|| {
                let [x, y, width, height] = workarea;
                format!("{width}x{height}@{x},{y}")
            });
            monitors.push(MonitorGeometry {
                display_id,
                name,
                geometry: [
                    frame.origin.x as i128,
                    (primary_height - frame.origin.y - frame.size.height) as i128,
                    frame.size.width as i128,
                    frame.size.height as i128,
                ],
                workarea,
                mm_size: [
                    Some(physical_size.width as i128),
                    Some(physical_size.height as i128),
                ],
                native_origin: [
                    frame.origin.x.round() as i128,
                    frame.origin.y.round() as i128,
                ],
            });
        }
        monitors
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn monitor_geometry(_window: &Window, cx: &App) -> Vec<MonitorGeometry> {
    let monitors: Vec<_> = cx
        .displays()
        .into_iter()
        .map(|display| {
            let bounds = display.bounds();
            let display_id = u32::from(display.id());
            let geometry = [
                f32::from(bounds.origin.x).round() as i128,
                f32::from(bounds.origin.y).round() as i128,
                f32::from(bounds.size.width).round() as i128,
                f32::from(bounds.size.height).round() as i128,
            ];
            MonitorGeometry {
                display_id,
                name: monitor_name(display_id),
                geometry,
                workarea: geometry,
                mm_size: [None, None],
                native_origin: [0, 0],
            }
        })
        .collect();
    monitors
}

pub(super) fn warp_mouse_pointer(
    window: &Window,
    cx: &App,
    x: i128,
    y: i128,
    absolute: bool,
) -> Result<Option<(i128, i128)>, String> {
    #[cfg(target_os = "macos")]
    {
        use cocoa::{appkit::NSScreen, base::nil, foundation::NSArray};
        use core_graphics::{display::CGDisplay, geometry::CGPoint};

        if absolute {
            let screen = native_mouse_screen(window)
                .ok_or_else(|| "GUI frame has no display".to_owned())?;
            let primary_height = unsafe {
                let screens = NSScreen::screens(nil);
                if NSArray::count(screens) == 0 {
                    return Err("GUI has no displays".to_owned());
                }
                NSScreen::frame(NSArray::objectAtIndex(screens, 0)).size.height
            };
            let (x, y) = screen.desktop_position(x, y, primary_height);
            return CGDisplay::warp_mouse_cursor_position(CGPoint::new(x, y))
                .map_err(|error| format!("Unable to move mouse pointer: {error:?}"))
                .map(|()| Some((x.round() as i128, y.round() as i128)));
        }
        let display_id = window
            .display(cx)
            .map(|display| u32::from(display.id()))
            .ok_or_else(|| "GUI frame has no display".to_owned())?;
        let monitor = monitor_geometry(window, cx)
            .into_iter()
            .find(|monitor| monitor.display_id == display_id)
            .ok_or_else(|| "GUI frame display geometry is unavailable".to_owned())?;
        let (global_x, global_y) = {
            let bounds = window.bounds();
            let viewport = window.viewport_size();
            let frame_left = f32::from(bounds.origin.x).round() as i128 + monitor.native_origin[0];
            let frame_top =
                (f32::from(bounds.origin.y).round() as i128).saturating_add(monitor.geometry[1]);
            let content_left_offset = ((f32::from(bounds.size.width) - f32::from(viewport.width))
                / 2.0)
                .max(0.0)
                .round() as i128;
            let content_top_offset = (f32::from(bounds.size.height) - f32::from(viewport.height))
                .max(0.0)
                .round() as i128;
            (
                frame_left
                    .saturating_add(content_left_offset)
                    .saturating_add(x),
                frame_top
                    .saturating_add(content_top_offset)
                    .saturating_add(y),
            )
        };
        CGDisplay::warp_mouse_cursor_position(CGPoint::new(global_x as f64, global_y as f64))
            .map_err(|error| format!("Unable to move mouse pointer: {error:?}"))
            .map(|()| Some((global_x, global_y)))
    }
    #[cfg(target_os = "linux")]
    {
        warp_mouse_pointer_x11(window, cx, x, y, absolute).map(|()| None)
    }
    #[cfg(target_os = "windows")]
    {
        warp_mouse_pointer_windows(window, cx, x, y, absolute).map(|()| None)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (window, cx, x, y, absolute);
        Err("Mouse pointer warping is not supported by this GUI backend".to_owned())
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn pointer_screen_coordinates(
    window: &Window,
    cx: &App,
    x: i128,
    y: i128,
    absolute: bool,
) -> Result<(i128, i128), String> {
    let (x, y) = if absolute {
        let display = window
            .display(cx)
            .ok_or_else(|| "GUI frame has no display".to_owned())?;
        let bounds = display.bounds();
        (
            (f32::from(bounds.origin.x).round() as i128).saturating_add(x),
            (f32::from(bounds.origin.y).round() as i128).saturating_add(y),
        )
    } else {
        let bounds = window.bounds();
        let viewport = window.viewport_size();
        let content_left_offset =
            ((f32::from(bounds.size.width) - f32::from(viewport.width)) / 2.0)
                .max(0.0)
                .round() as i128;
        let content_top_offset = (f32::from(bounds.size.height) - f32::from(viewport.height))
            .max(0.0)
            .round() as i128;
        (
            (f32::from(bounds.origin.x).round() as i128)
                .saturating_add(content_left_offset)
                .saturating_add(x),
            (f32::from(bounds.origin.y).round() as i128)
                .saturating_add(content_top_offset)
                .saturating_add(y),
        )
    };
    let scale_factor = f64::from(window.scale_factor());
    Ok((
        (x as f64 * scale_factor).round() as i128,
        (y as f64 * scale_factor).round() as i128,
    ))
}

#[cfg(target_os = "linux")]
fn warp_mouse_pointer_x11(
    window: &Window,
    cx: &App,
    x: i128,
    y: i128,
    absolute: bool,
) -> Result<(), String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = window
        .window_handle()
        .map_err(|error| format!("Unable to get GUI window handle: {error:?}"))?;
    if !matches!(
        handle.as_raw(),
        RawWindowHandle::Xcb(_) | RawWindowHandle::Xlib(_)
    ) {
        return Err("Mouse pointer warping is unavailable on Wayland".to_owned());
    }

    let (connection, default_screen_num) = xcb::Connection::connect(None)
        .map_err(|error| format!("Unable to connect to the X server: {error}"))?;
    let screen_num = window
        .display(cx)
        .map(|display| u32::from(display.id()) as usize)
        .unwrap_or(default_screen_num as usize);
    let screen = connection
        .get_setup()
        .roots()
        .nth(screen_num)
        .ok_or_else(|| "X11 root window is unavailable".to_owned())?;
    let (x, y) = pointer_screen_coordinates(window, cx, x, y, absolute)?;
    let dst_x = i16::try_from(x).map_err(|_| "X11 mouse X coordinate is out of range")?;
    let dst_y = i16::try_from(y).map_err(|_| "X11 mouse Y coordinate is out of range")?;
    connection
        .send_and_check_request(&xcb::x::WarpPointer {
            src_window: xcb::x::WINDOW_NONE,
            dst_window: screen.root(),
            src_x: 0,
            src_y: 0,
            src_width: 0,
            src_height: 0,
            dst_x,
            dst_y,
        })
        .map_err(|error| format!("Unable to move mouse pointer: {error:?}"))
}

#[cfg(target_os = "windows")]
fn warp_mouse_pointer_windows(
    window: &Window,
    cx: &App,
    x: i128,
    y: i128,
    absolute: bool,
) -> Result<(), String> {
    let (x, y) = pointer_screen_coordinates(window, cx, x, y, absolute)?;
    let x = i32::try_from(x).map_err(|_| "Windows mouse X coordinate is out of range")?;
    let y = i32::try_from(y).map_err(|_| "Windows mouse Y coordinate is out of range")?;
    if unsafe { super::SetCursorPos(x, y) } == 0 {
        return Err(format!(
            "Unable to move mouse pointer: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}
