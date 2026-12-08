//! GPUI frontend. The evaluator lives on a separate logic thread.
use gpui::*;
use remacs_runtime::frontend::{FontSelection, FrameVisibility, QuitRequest};
use std::collections::{HashMap, HashSet};
use std::io;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
#[cfg(target_os = "macos")]
mod accessibility;
#[cfg(any(target_os = "linux", target_os = "windows", test))]
mod accessibility_tree;
#[cfg(target_os = "macos")]
mod applescript;
#[cfg(target_os = "macos")]
mod fonts;
#[cfg(target_os = "macos")]
use cocoa::appkit::{
    NSFilenamesPboardType, NSPasteboard, NSPasteboardTypeHTML,
    NSPasteboardTypeMultipleTextSelection, NSPasteboardTypePDF, NSPasteboardTypePNG,
    NSPasteboardTypeRTF, NSPasteboardTypeRTFD, NSPasteboardTypeString,
    NSPasteboardTypeTabularText, NSPasteboardTypeTIFF, NSStringPboardType, NSURLPboardType,
};
#[cfg(target_os = "macos")]
use cocoa::base::{NO, id, nil};
#[cfg(target_os = "macos")]
use cocoa::foundation::{NSArray, NSInteger, NSPoint, NSRect, NSSize, NSString, NSUInteger};
#[cfg(target_os = "macos")]
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    fn NSBeep();
    fn NSPerformService(service_name: id, pasteboard: id) -> objc::runtime::BOOL;
}
#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBeep(u_type: u32) -> i32;
    fn SetCursorPos(x: i32, y: i32) -> i32;
    fn GetWindowLongW(hwnd: *mut std::ffi::c_void, index: i32) -> i32;
    fn SetWindowLongW(hwnd: *mut std::ffi::c_void, index: i32, value: i32) -> i32;
    fn SetWindowPos(
        hwnd: *mut std::ffi::c_void,
        insert_after: *mut std::ffi::c_void,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> i32;
}
#[cfg(target_os = "macos")]
use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    runtime::{
        BOOL, Class, Imp, Method, Object, Sel, YES, class_getInstanceMethod,
        method_setImplementation, object_getClass,
    },
    sel, sel_impl,
};
mod dialog_items;
mod dialogs;
mod file_dialog;
mod frame_visibility;
use frame_visibility::{apply_frame_visibility, apply_initial_frame_visibility, native_visibility};

mod keys;
mod logic;
mod monitor;
#[cfg(target_os = "macos")]
mod native_toolbar;
mod view;
#[cfg(target_os = "macos")]
mod xwidget;
use dialog_items::dialog_prompt_items;
#[cfg(test)]
use dialogs::dialog_prompt_buttons;
use dialogs::dialog_prompt_level;
use logic::{
    ClipboardRequest, ClipboardTarget, FrameIconType, FramePosition, FrameSizeSpec, FrameSnapshot,
    GuiEvent, GuiRequest, start_logic_with_native_window,
};
use view::{EditorView, build_managed_editor_view};

const MIN_FRAME_COLUMNS: usize = 10;
const DEFAULT_FRAME_ICON_PNG: &[u8] =
    include_bytes!("../../../etc/images/icons/hicolor/32x32/apps/emacs.png");

fn native_frame_icon(icon_type: Option<&FrameIconType>) -> Option<WindowIcon> {
    match icon_type {
        None => None,
        Some(FrameIconType::Default) => Some(WindowIcon::Png(DEFAULT_FRAME_ICON_PNG.to_vec())),
        Some(FrameIconType::Bitmap(path)) => {
            let path = if let Some(relative) = path.strip_prefix("~/") {
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .map(|home| home.join(relative))
                    .unwrap_or_else(|| std::path::PathBuf::from(path))
            } else {
                std::path::PathBuf::from(path)
            };
            std::fs::read(path).ok().map(WindowIcon::Xbm)
        }
    }
}

fn read_host_selection(app: &App, target: ClipboardTarget) -> Result<Option<String>, String> {
    let item = match target {
        ClipboardTarget::Clipboard => app.read_from_clipboard(),
        ClipboardTarget::Primary => {
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            {
                app.read_from_primary()
            }
            #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
            {
                return Err("PRIMARY selection is unavailable".to_owned());
            }
        }
    };
    Ok(item.and_then(|item| item.text()))
}

fn write_host_selection(app: &App, target: ClipboardTarget, text: String) -> Result<(), String> {
    let item = ClipboardItem::new_string(text);
    match target {
        ClipboardTarget::Clipboard => app.write_to_clipboard(item),
        ClipboardTarget::Primary => {
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            {
                app.write_to_primary(item);
            }
            #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
            {
                return Err("PRIMARY selection is unavailable".to_owned());
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn native_clipboard_change_count() -> Option<u64> {
    let pasteboard = unsafe { NSPasteboard::generalPasteboard(nil) };
    let count: NSInteger = unsafe { msg_send![pasteboard, changeCount] };
    u64::try_from(count).ok()
}

#[cfg(not(target_os = "macos"))]
fn native_clipboard_change_count() -> Option<u64> {
    None
}

#[cfg(target_os = "macos")]
fn native_clipboard_info() -> Option<remacs_runtime::frontend::ClipboardInfo> {
    let pasteboard = unsafe { NSPasteboard::generalPasteboard(nil) };
    let types: id = unsafe { msg_send![pasteboard, types] };
    let count: usize = unsafe { msg_send![types, count] };
    let mappings = unsafe {
        [
            (NSPasteboardTypeString, "STRING"),
            (NSStringPboardType, "STRING"),
            (NSPasteboardTypePDF, "application/pdf"),
            (NSPasteboardTypeTIFF, "image/tiff"),
            (NSPasteboardTypePNG, "image/png"),
            (NSPasteboardTypeRTF, "application/rtf"),
            (NSPasteboardTypeRTFD, "application/rtfd"),
            (NSPasteboardTypeHTML, "text/html"),
            (NSPasteboardTypeTabularText, "text/plain"),
            (NSPasteboardTypeMultipleTextSelection, "text/plain"),
            (NSFilenamesPboardType, "text/plain"),
            (NSURLPboardType, "text/plain"),
        ]
    };
    let mut targets = Vec::new();
    for index in 0..count {
        let native_type: id = unsafe { msg_send![types, objectAtIndex: index] };
        for (native_target, target) in mappings {
            let matches: BOOL = unsafe { msg_send![native_type, isEqualToString: native_target] };
            if matches == YES {
                if !targets.iter().any(|existing| existing == target) {
                    targets.push(target.to_owned());
                }
                break;
            }
        }
    }
    Some(remacs_runtime::frontend::ClipboardInfo {
        has_data: count > 0,
        targets,
    })
}

#[cfg(not(target_os = "macos"))]
fn native_clipboard_info() -> Option<remacs_runtime::frontend::ClipboardInfo> {
    None
}

fn write_host_clipboard_with_change_count(
    app: &App,
    text: String,
) -> Result<Option<u64>, String> {
    write_host_selection(app, ClipboardTarget::Clipboard, text)?;
    Ok(native_clipboard_change_count())
}

fn clear_host_clipboard_if_change_count(app: &mut App, expected: u64) -> Result<(), String> {
    if native_clipboard_change_count() == Some(expected) {
        clear_host_clipboard(app)?;
    }
    Ok(())
}

fn clear_host_clipboard(_app: &mut App) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let pasteboard = unsafe { NSPasteboard::generalPasteboard(nil) };
        unsafe {
            pasteboard.clearContents();
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        write_host_selection(_app, ClipboardTarget::Clipboard, String::new())
    }
}

#[cfg(target_os = "macos")]
static GPUI_CAN_BECOME_KEY_ORIGINALS: OnceLock<Mutex<HashMap<usize, usize>>> = OnceLock::new();
#[cfg(target_os = "macos")]
struct UniquePasteboardRelease(id);

#[cfg(target_os = "macos")]
impl Drop for UniquePasteboardRelease {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![self.0, releaseGlobally];
        }
    }
}

#[cfg(target_os = "macos")]
static NO_ACCEPT_FOCUS_ASSOCIATED_KEY: u8 = 0;
#[cfg(target_os = "windows")]
static ORIGINAL_WINDOW_EX_STYLES: OnceLock<
    Mutex<HashMap<isize, NativeWindowExStyleOverrides>>,
> = OnceLock::new();
#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
struct NativeWindowExStyleOverrides {
    original_ex_style: i32,
    original_style: i32,
    skip_taskbar: bool,
    no_accept_focus: bool,
    undecorated: bool,
}
#[cfg(target_os = "linux")]
static ORIGINAL_X11_WM_HINTS: OnceLock<Mutex<HashMap<u32, Option<Vec<u32>>>>> =
    OnceLock::new();
#[cfg(target_os = "macos")]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn objc_getAssociatedObject(object: id, key: *const std::ffi::c_void) -> id;
    fn objc_setAssociatedObject(object: id, key: *const std::ffi::c_void, value: id, policy: usize);
}

#[cfg(target_os = "macos")]
fn perform_ns_service(service: &str, send: Option<&str>) -> Result<Option<String>, String> {
    let service_name: id =
        unsafe { msg_send![NSString::alloc(nil).init_str(service), autorelease] };
    let pasteboard = unsafe { NSPasteboard::pasteboardWithUniqueName(nil) };
    if pasteboard == nil {
        return Err("Unable to create a service pasteboard".to_owned());
    }
    let _pasteboard_release = UniquePasteboardRelease(pasteboard);

    let send_types =
        unsafe { NSArray::arrayWithObjects(nil, &[NSPasteboardTypeString, NSStringPboardType]) };
    if let Some(send) = send {
        let send: id = unsafe { msg_send![NSString::alloc(nil).init_str(send), autorelease] };
        unsafe {
            pasteboard.declareTypes_owner(send_types, nil);
            pasteboard.setString_forType(send, NSPasteboardTypeString);
            pasteboard.setString_forType(send, NSStringPboardType);
        }
    } else {
        unsafe {
            pasteboard.clearContents();
        }
    }

    if unsafe { NSPerformService(service_name, pasteboard) } == NO {
        return Err("service not available".to_owned());
    }
    if unsafe { NSArray::count(pasteboard.types()) } == 0 {
        return Ok(Some(String::new()));
    }

    let return_type = unsafe { pasteboard.availableTypeFromArray(send_types) };
    if return_type == nil {
        return Ok(None);
    }
    let string = unsafe { pasteboard.stringForType(return_type) };
    if let Some(text) = appkit_string(string) {
        return Ok(Some(text));
    }
    let data = unsafe { pasteboard.dataForType(return_type) };
    if data == nil {
        return Ok(None);
    }
    let bytes: *const u8 = unsafe { msg_send![data, bytes] };
    let length: usize = unsafe { msg_send![data, length] };
    if bytes.is_null() {
        return Ok(None);
    }
    let bytes = unsafe { std::slice::from_raw_parts(bytes, length) };
    Ok(String::from_utf8(bytes.to_vec()).ok())
}

/// Launch the gpui front-end. `files` are visited via `find-file`
/// once the evaluator boots on the logic thread.
#[cfg(target_os = "macos")]
static DOCK_ATTENTION_REQUEST_ID: Mutex<NSInteger> = Mutex::new(-1);

#[cfg(target_os = "macos")]
static NATIVE_SERVICE_EVENT_SENDER: Mutex<Option<std::sync::mpsc::Sender<GuiEvent>>> =
    Mutex::new(None);
#[cfg(target_os = "macos")]
static NATIVE_SERVICE_PROVIDER_CLASS: OnceLock<usize> = OnceLock::new();
#[cfg(target_os = "macos")]
static NATIVE_SERVICE_PROVIDER: Mutex<usize> = Mutex::new(0);

#[cfg(target_os = "macos")]
fn native_service_provider_class() -> &'static Class {
    let class = *NATIVE_SERVICE_PROVIDER_CLASS.get_or_init(|| {
        let mut declaration = ClassDecl::new("RemacsNativeServiceProvider", class!(NSObject))
            .expect("RemacsNativeServiceProvider must be registered once");
        unsafe {
            declaration.add_method(
                sel!(requestService:userData:error:),
                receive_native_service as extern "C" fn(&Object, Sel, id, id, *mut Object),
            );
        }
        declaration.register() as *const Class as usize
    });
    unsafe { &*(class as *const Class) }
}

#[cfg(target_os = "macos")]
fn appkit_string(value: id) -> Option<String> {
    if value == nil {
        return None;
    }
    const NS_UTF8_STRING_ENCODING: NSUInteger = 4;

    let bytes = unsafe { NSString::UTF8String(value) as *const u8 };
    if bytes.is_null() {
        return None;
    }
    let length: usize =
        unsafe { msg_send![value, lengthOfBytesUsingEncoding: NS_UTF8_STRING_ENCODING] };
    let bytes = unsafe { std::slice::from_raw_parts(bytes, length) };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(target_os = "macos")]
fn appkit_default_fixed_pitch_font() -> Option<(String, f64)> {
    let font: id = unsafe { msg_send![class!(NSFont), userFixedPitchFontOfSize: -1.0_f64] };
    if font == nil {
        return None;
    }
    let name: id = unsafe { msg_send![font, fontName] };
    // GNU takes the fixed-pitch font's name, then opens it at size zero
    // to let the native font driver choose its default size.
    let opened: id = unsafe { msg_send![class!(NSFont), fontWithName: name size: 0.0_f64] };
    if opened == nil {
        return None;
    }
    let family = appkit_string(unsafe { msg_send![opened, familyName] })?;
    let size: f64 = unsafe { msg_send![opened, pointSize] };
    (size.is_finite() && size > 0.0).then_some((family, size))
}

#[cfg(target_os = "macos")]
fn service_pasteboard_text(pasteboard: id) -> Option<String> {
    if pasteboard == nil {
        return None;
    }
    let types =
        unsafe { NSArray::arrayWithObjects(nil, &[NSPasteboardTypeString, NSStringPboardType]) };
    let pasteboard_type: id = unsafe { msg_send![pasteboard, availableTypeFromArray: types] };
    if pasteboard_type == nil {
        return None;
    }
    let string: id = unsafe { msg_send![pasteboard, stringForType: pasteboard_type] };
    if let Some(text) = appkit_string(string) {
        return Some(text);
    }
    let data: id = unsafe { msg_send![pasteboard, dataForType: pasteboard_type] };
    if data == nil {
        return None;
    }
    let bytes: *const u8 = unsafe { msg_send![data, bytes] };
    let length: usize = unsafe { msg_send![data, length] };
    if bytes.is_null() {
        return None;
    }
    String::from_utf8(unsafe { std::slice::from_raw_parts(bytes, length) }.to_vec()).ok()
}

#[cfg(target_os = "macos")]
extern "C" fn receive_native_service(
    _this: &Object,
    _cmd: Sel,
    pasteboard: id,
    user_data: id,
    _error: *mut Object,
) {
    let Some(name) = appkit_string(user_data) else {
        return;
    };
    let argument = service_pasteboard_text(pasteboard).unwrap_or_default();
    let sender = NATIVE_SERVICE_EVENT_SENDER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    if let Some(sender) = sender {
        let _ = sender.send(GuiEvent::NativeService { name, argument });
    }
}

#[cfg(target_os = "macos")]
fn register_native_service_provider(
    event_tx: std::sync::mpsc::Sender<GuiEvent>,
) -> Result<(), String> {
    *NATIVE_SERVICE_EVENT_SENDER
        .lock()
        .map_err(|_| "Unable to access macOS Services state".to_owned())? = Some(event_tx);
    let app: id = unsafe { msg_send![class!(NSApplication), sharedApplication] };
    if app == nil {
        return Err("NSApplication is unavailable".to_owned());
    }
    let provider = {
        let mut provider = NATIVE_SERVICE_PROVIDER
            .lock()
            .map_err(|_| "Unable to access macOS Services provider".to_owned())?;
        if *provider == 0 {
            let class = native_service_provider_class();
            let allocated: id = unsafe { msg_send![class, alloc] };
            let instance: id = unsafe { msg_send![allocated, init] };
            if instance == nil {
                return Err("Unable to create the macOS Services provider".to_owned());
            }
            *provider = instance as usize;
        }
        *provider as id
    };
    unsafe {
        let _: () = msg_send![app, setServicesProvider: provider];
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn set_dock_badge(badge: Option<&str>) -> Result<(), String> {
    let app: id = unsafe { msg_send![class!(NSApplication), sharedApplication] };
    let dock: id = unsafe { msg_send![app, dockTile] };
    if dock == nil {
        return Ok(());
    }
    let badge: id = badge.map_or(nil, |badge| unsafe {
        // GNU passes this through a C string, so content after NUL is ignored.
        let badge = badge.split('\0').next().unwrap_or_default();
        msg_send![NSString::alloc(nil).init_str(badge), autorelease]
    });
    unsafe {
        let _: () = msg_send![dock, setBadgeLabel: badge];
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn set_dock_progress(progress: Option<f64>) -> Result<(), String> {
    let app: id = unsafe { msg_send![class!(NSApplication), sharedApplication] };
    let dock: id = unsafe { msg_send![app, dockTile] };
    if dock == nil {
        return Ok(());
    }
    let content: id = unsafe { msg_send![dock, contentView] };
    let mut indicator: id = nil;
    if content != nil {
        let subviews: id = unsafe { msg_send![content, subviews] };
        let count: usize = unsafe { msg_send![subviews, count] };
        if count > 0 {
            let last: id = unsafe { msg_send![subviews, lastObject] };
            let is_indicator: BOOL =
                unsafe { msg_send![last, isKindOfClass: class!(NSLevelIndicator)] };
            if is_indicator == YES {
                indicator = last;
            }
        }
    }
    let content: id = if content == nil {
        let image_view: id = unsafe { msg_send![class!(NSImageView), alloc] };
        let image_view: id = unsafe { msg_send![image_view, init] };
        let icon: id = unsafe { msg_send![app, applicationIconImage] };
        unsafe {
            let _: () = msg_send![image_view, setImage: icon];
            let _: () = msg_send![dock, setContentView: image_view];
            let _: id = msg_send![image_view, autorelease];
        }
        image_view
    } else {
        content
    };
    if indicator == nil {
        let icon: id = unsafe { msg_send![app, applicationIconImage] };
        let size: NSSize = unsafe { msg_send![icon, size] };
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(size.width, 0.10 * size.height),
        );
        let allocated: id = unsafe { msg_send![class!(NSLevelIndicator), alloc] };
        indicator = unsafe { msg_send![allocated, initWithFrame: frame] };
        unsafe {
            let _: () = msg_send![indicator, setWantsLayer: YES];
            let _: () = msg_send![indicator, setEnabled: NO];
            let _: () = msg_send![indicator, setLevelIndicatorStyle: 1usize];
            let accent: id = msg_send![class!(NSColor), controlAccentColor];
            let _: () = msg_send![indicator, setFillColor: accent];
            let _: () = msg_send![indicator, setMinValue: 0.0_f64];
            let _: () = msg_send![indicator, setMaxValue: 1.0_f64];
            let _: () = msg_send![content, addSubview: indicator];
            let _: id = msg_send![indicator, autorelease];
        }
    }
    let value = progress.filter(|value| value.is_finite() && (0.0..=1.0).contains(value));
    unsafe {
        let _: () = msg_send![indicator, setDoubleValue: value.unwrap_or(0.0)];
        let _: () = msg_send![indicator, setHidden: if value.is_some() { NO } else { YES }];
        let _: () = msg_send![dock, display];
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn request_dock_user_attention(
    urgency: Option<remacs_runtime::frontend::UserAttentionUrgency>,
) -> Result<(), String> {
    let app: id = unsafe { msg_send![class!(NSApplication), sharedApplication] };
    if app == nil {
        return Ok(());
    }
    let mut request = DOCK_ATTENTION_REQUEST_ID
        .lock()
        .map_err(|_| "Unable to access Dock attention state".to_owned())?;
    if *request != -1 {
        unsafe {
            let _: () = msg_send![app, cancelUserAttentionRequest: *request];
        }
        *request = -1;
    }
    if let Some(urgency) = urgency {
        let kind = match urgency {
            remacs_runtime::frontend::UserAttentionUrgency::Critical => 0,
            remacs_runtime::frontend::UserAttentionUrgency::Informational => 10,
        };
        *request = unsafe { msg_send![app, requestUserAttention: kind] };
    }
    Ok(())
}

pub fn run_gui(files: &[String]) -> io::Result<()> {
    run_gui_with_dump(files, None, &[])
}

#[derive(Default)]
struct PendingNativeRequests {
    gui: Option<GuiRequest>,
    clipboard: Option<ClipboardRequest>,
    clipboard_ready: Option<Arc<std::sync::atomic::AtomicBool>>,
}

fn wait_for_native_request(
    gui: &smol::channel::Receiver<GuiRequest>,
    clipboard: &smol::channel::Receiver<ClipboardRequest>,
) -> Option<PendingNativeRequests> {
    enum Request {
        Gui(GuiRequest),
        Clipboard(ClipboardRequest),
    }
    smol::block_on(async {
        let mut pending = PendingNativeRequests::default();
        loop {
            let request =
                smol::future::race(async { gui.recv().await.ok().map(Request::Gui) }, async {
                    clipboard.recv().await.ok().map(Request::Clipboard)
                })
                .await?;
            match request {
                Request::Gui(GuiRequest::FrameSnapshots(mailbox))
                    if !mailbox.has_frames_or_clear() => {}
                Request::Gui(GuiRequest::Bell { .. }) => {}
                Request::Clipboard(ClipboardRequest::Ready(ready)) => {
                    pending.clipboard_ready = Some(ready);
                }
                Request::Gui(request) => {
                    pending.gui = Some(request);
                    return Some(pending);
                }
                Request::Clipboard(request) => {
                    pending.clipboard = Some(request);
                    return Some(pending);
                }
            }
        }
    })
}

#[cfg(target_os = "macos")]
fn launch_document_path(path: &std::path::Path) -> std::path::PathBuf {
    path.canonicalize()
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_owned())
}

#[cfg(target_os = "macos")]
fn is_duplicate_launch_document(
    arguments: &HashSet<std::path::PathBuf>,
    file: &gpui::OpenFileRequest,
) -> bool {
    // An explicit line is part of the document request, even if argv
    // also asks to visit the same file.
    file.line.is_none()
        && !arguments.is_empty()
        && arguments.contains(&launch_document_path(&file.path))
}

pub fn run_gui_with_dump(
    files: &[String],
    dump_file: Option<&str>,
    arguments: &[String],
) -> io::Result<()> {
    let daemon = remacs_runtime::lifecycle::daemon::is_active();
    let (
        event_tx,
        quit_request,
        gui_requests,
        clipboard_requests,
        initial_frame_size,
        logic_thread,
    ) = start_logic_with_native_window(
        files.to_vec(),
        dump_file.map(str::to_owned),
        arguments.to_vec(),
    )?;
    // Keep the main thread available for AppKit without opening a window
    // or registering a foreground application during headless startup.
    let pending_native = if daemon {
        let Some(pending) = wait_for_native_request(&gui_requests, &clipboard_requests) else {
            return join_logic(logic_thread);
        };
        pending
    } else {
        PendingNativeRequests::default()
    };
    // Use explicit runtime dimensions from the user's frame alists before
    // opening the native window. The first frame snapshot corrects this
    // estimate using actual font metrics.
    let initial_window_size = initial_frame_size
        .filter(|frame| frame.has_size_parameter)
        .map(|frame| {
            size(
                px(frame.width.max(10) as f32 * 8.0),
                px(frame.height.max(3) as f32 * 19.0),
            )
        })
        .unwrap_or(size(px(960.0), px(640.0)));
    let initial_no_accept_focus = initial_frame_size.is_some_and(|frame| frame.no_accept_focus);
    let initial_undecorated = initial_frame_size.is_some_and(|frame| frame.undecorated);
    let initial_minimum_cells = initial_frame_size
        .map(|frame| (frame.min_width, frame.min_height))
        .unwrap_or((None, None));
    let initial_skip_taskbar = initial_frame_size.is_some_and(|frame| frame.skip_taskbar);
    let initial_sticky = initial_frame_size.is_some_and(|frame| frame.sticky);
    let initial_shaded = initial_frame_size.is_some_and(|frame| frame.shaded);
    let initial_min_size = initial_frame_size
        .and_then(|frame| {
            frame_minimum_size(
                frame.min_width,
                frame.min_height,
                8.0,
                19.0,
                frame.internal_border_width as f32 * 2.0,
            )
        })
        .or_else(|| frame_minimum_size(None, None, 8.0, 19.0, 0.0));

    let open_error = Arc::new(Mutex::new(None));
    let app_open_error = Arc::clone(&open_error);
    let application = Application::new();
    let open_file_tx = event_tx.clone();
    // AppKit also delivers argv operands (including --eval and -l values)
    // as document requests during launch. Emacs processes argv in order
    // on the logic thread. Finder requests after launch are independent.
    #[cfg(target_os = "macos")]
    let launch_paths = std::rc::Rc::new(std::cell::RefCell::new(
        std::env::args_os()
            .skip(1)
            .map(|arg| launch_document_path(arg.as_ref()))
            .collect::<HashSet<_>>(),
    ));
    #[cfg(target_os = "macos")]
    let open_launch_paths = launch_paths.clone();
    application.on_open_files(move |files| {
        let files = files.into_iter();
        #[cfg(target_os = "macos")]
        let files = files.filter(|file| {
            let arguments = open_launch_paths.borrow();
            !is_duplicate_launch_document(&arguments, file)
        });
        let files: Vec<_> = files
            .map(|file| (file.path.to_string_lossy().into_owned(), file.line))
            .collect();
        if !files.is_empty() {
            let _ = open_file_tx.send(GuiEvent::OpenFiles(files));
        }
    });
    application.run(move |cx: &mut App| {
        #[cfg(target_os = "macos")]
        launch_paths.borrow_mut().clear();
        #[cfg(target_os = "macos")]
        register_power_off_listener(event_tx.clone(), quit_request.clone());
        #[cfg(target_os = "macos")]
        register_system_sleep_listener(event_tx.clone());
        #[cfg(target_os = "macos")]
        if let Err(error) = register_native_service_provider(event_tx.clone()) {
            eprintln!("remacs: macOS Services input unavailable: {error}");
        }
        let default_initial_bounds = Bounds::centered(None, initial_window_size, cx);
        let initial_window_bounds = initial_frame_size
            .filter(|frame| frame.has_position_parameter)
            .and_then(|frame| {
                let display = cx.primary_display()?;
                let origin = frame_position_for_bounds(
                    frame.left,
                    frame.top,
                    display.bounds(),
                    initial_window_size,
                    false,
                    default_initial_bounds.origin,
                );
                Some(Bounds::new(origin, initial_window_size))
            })
            .unwrap_or(default_initial_bounds);
        cx.spawn(async move |cx| {
            if let Some(ready) = pending_native.clipboard_ready {
                ready.store(true, std::sync::atomic::Ordering::Release);
            }
            let mut first_request = pending_native.clipboard;
            loop {
                let request = match first_request.take() {
                    Some(request) => request,
                    None => match clipboard_requests.recv().await {
                        Ok(request) => request,
                        Err(_) => break,
                    },
                };
                match request {
                    ClipboardRequest::Ready(ready) => {
                        ready.store(true, std::sync::atomic::Ordering::Release);
                    }
                    ClipboardRequest::Read(target, reply) => {
                        let result = cx
                            .update(|app| read_host_selection(app, target))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                    ClipboardRequest::Write(target, text, reply) => {
                        let result = cx
                            .update(|app| write_host_selection(app, target, text))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        if let Some(reply) = reply {
                            let _ = reply.send(result);
                        }
                    }
                    ClipboardRequest::Clear(reply) => {
                        let result = cx
                            .update(clear_host_clipboard)
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        if let Some(reply) = reply {
                            let _ = reply.send(result);
                        }
                    }
                    ClipboardRequest::ReadInfo(reply) => {
                        let result = cx
                            .update(|_| Ok::<_, String>(native_clipboard_info()))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                    ClipboardRequest::ReadChangeCount(reply) => {
                        let result = cx
                            .update(|_| Ok::<_, String>(native_clipboard_change_count()))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                    ClipboardRequest::WriteWithChangeCount(text, reply) => {
                        let result = cx
                            .update(|app| write_host_clipboard_with_change_count(app, text))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                    ClipboardRequest::ClearIfChangeCount(expected, reply) => {
                        let result = cx
                            .update(|app| clear_host_clipboard_if_change_count(app, expected))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                }
            }
        })
        .detach();
        if !daemon {
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        }
        let primary_window = if daemon {
            None
        } else {
            match cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(initial_window_bounds)),
                    // Startup arguments can change no-focus-on-map after the
                    // initial geometry snapshot. Defer activation until the first
                    // post-startup frame snapshot supplies the final parameter.
                    focus: false,
                    window_min_size: initial_min_size,
                    position_specified: initial_frame_size
                        .is_some_and(|frame| frame.has_position_parameter),
                    user_position: initial_frame_size.is_some_and(|frame| frame.user_position),
                    size_specified: initial_frame_size.is_some_and(|frame| frame.has_size_parameter),
                    user_size: initial_frame_size.is_some_and(|frame| frame.user_size),
                    override_redirect: initial_frame_size
                        .is_some_and(|frame| frame.override_redirect),
                    ..Default::default()
                },
                |window, cx| {
                    set_native_no_accept_focus(window, initial_no_accept_focus);
                    set_native_undecorated(window, initial_undecorated);
                    update_native_skip_taskbar(window, initial_skip_taskbar);
                    update_native_sticky(window, initial_sticky);
                    update_native_shaded(window, initial_shaded);
                    update_native_minimum_size(window, initial_min_size);
                    cx.new(|cx| {
                        let mut view = build_managed_editor_view(
                            window,
                            cx,
                            event_tx.clone(),
                            quit_request.clone(),
                            // The logic thread needs this view's measured geometry
                            // before it can run startup Lisp and publish a grid.
                            initial_frame_size.map(|frame| frame.frame_id),
                            None,
                            false,
                            initial_no_accept_focus,
                        );
                        view.set_minimum_cells(initial_minimum_cells.0, initial_minimum_cells.1);
                        view
                    })
                },
            ) {
                Ok(window) => {
                    // Startup Lisp waits for the viewport. An inactive window
                    // can have valid bounds before AppKit gives it a paint.
                    let _ = window.update(cx, |view, window, cx| {
                        view.report_initial_geometry(window, cx);
                    });
                    Some(window)
                }
                Err(error) => {
                    let message = format!("remacs: cannot open window: {error}");
                    eprintln!("{message}");
                    *app_open_error.lock().unwrap() = Some(message);
                    cx.quit();
                    return;
                }
            }
        };

        cx.spawn(async move |cx| {
            let mut windows = HashMap::<usize, WindowHandle<EditorView>>::new();
            let mut frame_parents = HashMap::<usize, Option<usize>>::new();
            let mut frame_keep_ratios = HashMap::<usize, ChildFrameKeepRatioState>::new();
            let mut window_modes = HashMap::<usize, Option<String>>::new();
            let mut window_icon_types = HashMap::<usize, Option<FrameIconType>>::new();
            let mut window_icon_positions = HashMap::<usize, Option<(i32, i32)>>::new();
            let mut frame_behaviors = HashMap::<usize, (bool, bool, Option<String>, bool)>::new();
            let mut frame_focus_on_map = HashMap::<usize, bool>::new();
            let mut frame_skip_taskbar = HashMap::<usize, bool>::new();
            let mut frame_sticky = HashMap::<usize, bool>::new();
            let mut frame_shaded = HashMap::<usize, bool>::new();
            let mut frame_undecorated = HashMap::<usize, bool>::new();
            let mut window_backgrounds = HashMap::<usize, WindowBackgroundAppearance>::new();
            let mut window_titlebars = HashMap::<usize, (bool, bool)>::new();
            let mut window_appearances = HashMap::<usize, Option<WindowAppearance>>::new();
            let mut window_represented_files = HashMap::<usize, Option<String>>::new();
            let mut frame_visibilities = HashMap::<usize, FrameVisibility>::new();
            let mut native_visibility_requests =
                HashMap::<usize, (FrameVisibility, std::time::Instant)>::new();
            let mut pending_frame_orders = HashMap::<usize, bool>::new();
            let mut primary_window = primary_window;
            let mut first_request = pending_native.gui;
            loop {
                let request = match first_request.take() {
                    Some(request) => request,
                    None => match gui_requests.recv().await {
                        Ok(request) => request,
                        Err(_) => break,
                    },
                };
                match request {
                    GuiRequest::OpenDisplay { reply } => {
                        let _ = reply.send(());
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::DisplayMetrics { reply } => {
                        let _ = reply.send(monitor::display_metrics());
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::DisplayMonitors { reply } => {
                        let initial = initial_frame_size.zip(primary_window)
                            .map(|(frame, handle)| (frame.frame_id, handle));
                        let mut frames = windows.iter().map(|(id, handle)| (*id, *handle))
                            .chain(initial)
                            .filter_map(|(frame_id, handle)| {
                                let display = handle
                                    .update(cx, |_view, window, cx| window.display(cx)
                                        .map(|display| u32::from(display.id())))
                                    .ok().flatten()?;
                                Some((frame_id, display))
                            }).collect::<Vec<_>>();
                        frames.sort_unstable_by_key(|(id, _)| *id);
                        let _ = reply.send(remacs_runtime::frontend::DisplayMonitors {
                            monitors: monitor::appkit_monitor_geometry(),
                            frames,
                        });
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::Xwidget { widget, operation, reply } => {
                        let _ = reply.send(xwidget::request(widget, operation, &event_tx));
                    }
                    GuiRequest::FrameSnapshots(mailbox) => {
                        let Some(snapshots) = mailbox.take_latest() else {
                            continue;
                        };
                        let live_frames: HashSet<_> =
                            snapshots.iter().map(|snapshot| snapshot.frame_id).collect();
                        frame_visibilities.retain(|frame_id, _| live_frames.contains(frame_id));
                        pending_frame_orders.retain(|frame_id, _| live_frames.contains(frame_id));
                        frame_keep_ratios.retain(|frame_id, _| live_frames.contains(frame_id));
                        window_icon_types.retain(|frame_id, _| live_frames.contains(frame_id));
                        window_icon_positions.retain(|frame_id, _| live_frames.contains(frame_id));
                        let snapshots = frame_snapshots_parent_first(snapshots);
                        let mut native_window_changed = HashSet::new();
                        for mut snapshot in snapshots {
                            let frame_id = snapshot.frame_id;
                            snapshot.visibility = frame_snapshot_visibility(
                                frame_id,
                                snapshot.visibility,
                                &mut frame_visibilities,
                            );
                            let visibility = snapshot.visibility;
                            let grid = snapshot.grid.clone();
                            let icon_position = snapshot.icon_left.zip(snapshot.icon_top).and_then(
                                |(left, top)| {
                                    Some((i32::try_from(left).ok()?, i32::try_from(top).ok()?))
                                },
                            );
                            let update_icon_position = match window_icon_positions.get(&frame_id) {
                                Some(previous) => previous != &icon_position,
                                None => icon_position.is_some(),
                            };
                            window_icon_positions.insert(frame_id, icon_position);
                            let update_icon_type =
                                window_icon_types.get(&frame_id) != Some(&snapshot.icon_type);
                            window_icon_types.insert(frame_id, snapshot.icon_type.clone());
                            let image_cache_entries = snapshot.image_cache_entries.clone();
                            let image_cache_size = snapshot.image_cache_size.clone();
                            let modifier_mapping = snapshot.modifier_mapping;
                            let alpha_active = snapshot.alpha_active;
                            let alpha_inactive = snapshot.alpha_inactive;
                            let alpha_background = snapshot.alpha_background;
                            let borders_respect_alpha_background =
                                snapshot.borders_respect_alpha_background;
                            let internal_border_width = snapshot.internal_border_width;
                            let background_appearance = frame_background_appearance(&snapshot);
                            let ns_appearance = snapshot.ns_appearance;
                            let represented_file = snapshot.represented_file.clone().unwrap_or_else(|| {
                                window_represented_files.get(&frame_id).cloned().unwrap_or_default()
                            });
                            let document_edited = snapshot.document_edited;
                            let titlebar_appearance = (
                                snapshot.parent_frame.is_none() && !snapshot.undecorated,
                                snapshot.ns_transparent_titlebar,
                            );
                            let fullscreen = snapshot.fullscreen.clone();
                            let frame_size = (snapshot.width, snapshot.height);
                            let frame_drag_parameters = (
                                snapshot.drag_with_header_line,
                                snapshot.drag_with_mode_line,
                                snapshot.drag_internal_border,
                            );
                            let frame_width_size = snapshot.width_size;
                            let frame_height_size = snapshot.height_size;
                            let native_viewport_managed = snapshot.native_viewport_managed;
                            let viewport_generation = snapshot.viewport_generation;
                            #[cfg(target_os = "macos")]
                            let native_tool_bar = snapshot.native_tool_bar.clone();
                            let frame_left = snapshot.left;
                            let frame_top = snapshot.top;
                            let no_accept_focus = snapshot.no_accept_focus;
                            let focus_on_map = !snapshot.no_focus_on_map && !no_accept_focus;
                            frame_focus_on_map.insert(frame_id, focus_on_map);
                            let skip_taskbar = snapshot.skip_taskbar;
                            let skip_taskbar_changed =
                                frame_skip_taskbar.get(&frame_id) != Some(&skip_taskbar);
                            frame_skip_taskbar.insert(frame_id, skip_taskbar);
                            let sticky = snapshot.sticky;
                            let sticky_changed = frame_sticky.get(&frame_id) != Some(&sticky);
                            frame_sticky.insert(frame_id, sticky);
                            let shaded = snapshot.shaded;
                            let shaded_changed = frame_shaded.get(&frame_id) != Some(&shaded);
                            frame_shaded.insert(frame_id, shaded);
                            let undecorated = snapshot.undecorated;
                            let undecorated_changed =
                                frame_undecorated.get(&frame_id) != Some(&undecorated);
                            frame_undecorated.insert(frame_id, undecorated);
                            let minimum_cells = (snapshot.min_width, snapshot.min_height);
                            let parent_bounds = snapshot
                                .parent_frame
                                .and_then(|parent| windows.get(&parent))
                                .and_then(|parent| {
                                    parent
                                        .update(cx, |_view, window, _cx| window.bounds())
                                        .ok()
                                });
                            let behavior = (
                                snapshot.auto_raise,
                                snapshot.auto_lower,
                                snapshot.z_group.clone(),
                                snapshot.parent_frame.is_some(),
                            );
                            let parent_window_changed = snapshot
                                .parent_frame
                                .is_some_and(|parent| native_window_changed.contains(&parent));
                            let parent_changed =
                                frame_parents.get(&frame_id) != Some(&snapshot.parent_frame);
                            if parent_changed || parent_window_changed || !snapshot.keep_ratio {
                                frame_keep_ratios.remove(&frame_id);
                            }
                            if windows.contains_key(&frame_id)
                                && (parent_changed || parent_window_changed)
                            {
                                native_window_changed.insert(frame_id);
                                if let Some(handle) = windows.remove(&frame_id) {
                                    let _ = handle.update(cx, |_view, window, _cx| {
                                        update_native_skip_taskbar(window, false);
                                        set_native_no_accept_focus(window, false);
                                        set_native_undecorated(window, false);
                                        window.remove_window();
                                    });
                                }
                            }
                            if let Some(handle) = windows.get(&frame_id).copied() {
                                let update_window_mode =
                                    window_modes.get(&frame_id) != Some(&fullscreen);
                                let requested_fullscreen = fullscreen.clone();
                                #[cfg(target_os = "macos")]
                                let preserve_toolbar_frame = native_tool_bar.is_none()
                                    && matches!(
                                        (window_modes.get(&frame_id).and_then(Option::as_deref),
                                         requested_fullscreen.as_deref()),
                                        (Some("fullheight"), None)
                                            | (Some("maximized"), Some("fullwidth"))
                                    );
                                let requested_parent_bounds = parent_bounds;
                                let keep_ratio_parameters =
                                    FrameGeometryParameters::from_snapshot(&snapshot);
                                let mut ratio_state = snapshot
                                    .keep_ratio
                                    .then(|| frame_keep_ratios.get(&frame_id).copied())
                                    .flatten();
                                if let Some(mut state) = ratio_state {
                                    if state.parameters != keep_ratio_parameters {
                                        if state.ignore_parameter_feedback {
                                            state.parameters = keep_ratio_parameters;
                                            state.ignore_parameter_feedback = false;
                                            ratio_state = Some(state);
                                        } else {
                                            ratio_state = None;
                                        }
                                    }
                                }
                                let parent_ratio_changed = ratio_state.is_some_and(|state| {
                                    requested_parent_bounds
                                        .is_some_and(|parent| parent != state.parent_bounds)
                                });
                                let update_behavior =
                                    frame_behaviors.get(&frame_id) != Some(&behavior);
                                let update_background =
                                    window_backgrounds.get(&frame_id) != Some(&background_appearance);
                                let update_titlebar =
                                    window_titlebars.get(&frame_id) != Some(&titlebar_appearance);
                                let update_appearance =
                                    window_appearances.get(&frame_id) != Some(&ns_appearance);
                                let update_represented_file =
                                    window_represented_files.get(&frame_id)
                                        != Some(&represented_file);
                                let requested_behavior = behavior.clone();
                                let requested_represented_file = represented_file.clone();
                                let requested_icon_name = snapshot.icon_name.clone();
                                let requested_icon_type = snapshot.icon_type.clone();
                                let requested_icon_position = icon_position;
                                let child_bounds = handle.update(cx, move |view, window, cx| {
                                    view.set_image_cache_metrics(
                                        image_cache_entries,
                                        image_cache_size,
                                    );
                                    view.set_frame_drag_parameters(
                                        frame_drag_parameters.0,
                                        frame_drag_parameters.1,
                                        frame_drag_parameters.2,
                                    );
                                    if skip_taskbar_changed {
                                        update_native_skip_taskbar(window, skip_taskbar);
                                    }
                                    if sticky_changed {
                                        update_native_sticky(window, sticky);
                                    }
                                    if shaded_changed {
                                        update_native_shaded(window, shaded);
                                    }
                                    if undecorated_changed {
                                        set_native_undecorated(window, undecorated);
                                    }
                                    let minimum_size_changed =
                                        view.set_minimum_cells(minimum_cells.0, minimum_cells.1);
                                    let modifier_mapping_changed =
                                        view.set_modifier_mapping(modifier_mapping);
                                    let internal_border_changed =
                                        view.set_internal_border_width(internal_border_width);
                                    let alpha_background_changed =
                                        view.set_alpha_background(alpha_background);
                                    let borders_respect_alpha_background_changed = view
                                        .set_borders_respect_alpha_background(
                                            borders_respect_alpha_background,
                                        );
                                    if view.set_no_accept_focus(window, no_accept_focus) {
                                        set_native_no_accept_focus(window, no_accept_focus);
                                    }
                                    if update_appearance {
                                        window.set_window_appearance(ns_appearance);
                                    }
                                    let appearance_changed = view.set_appearance(window.appearance());
                                    if update_represented_file {
                                        window.set_represented_file(requested_represented_file);
                                    }
                                    view.set_document_edited(window, document_edited);
                                    if view.grid != grid || grid.blink_cursor {
                                        view.set_grid(grid, window);
                                        cx.notify();
                                    } else if modifier_mapping_changed
                                        || minimum_size_changed
                                        || internal_border_changed
                                        || alpha_background_changed
                                        || borders_respect_alpha_background_changed
                                        || appearance_changed
                                    {
                                        cx.notify();
                                    }
                                    view.set_icon_name(requested_icon_name, window);
                                    if update_icon_position {
                                        window.set_icon_position(requested_icon_position);
                                    }
                                    if update_icon_type {
                                        window.set_icon(native_frame_icon(
                                            requested_icon_type.as_ref(),
                                        ));
                                    }
                                    if let Some(opacity) = frame_opacity(
                                        alpha_active,
                                        alpha_inactive,
                                        window.is_window_active(),
                                    ) {
                                        window.set_opacity(opacity);
                                    }
                                    if update_background {
                                        window.set_background_appearance(background_appearance);
                                    }
                                    if update_titlebar {
                                        window.set_titlebar_appearance(
                                            titlebar_appearance.0,
                                            titlebar_appearance.1,
                                        );
                                    }
                                    #[cfg(target_os = "macos")]
                                    let preserved_toolbar_frame = view.set_native_tool_bar(
                                        window, native_tool_bar.as_deref(), preserve_toolbar_frame, cx,
                                    );
                                    #[cfg(not(target_os = "macos"))]
                                    let preserved_toolbar_frame = false;
                                    if requested_fullscreen.is_none() {
                                        if let (Some(state), Some(parent_bounds)) =
                                            (ratio_state, requested_parent_bounds)
                                        {
                                            apply_child_frame_ratio_bounds(
                                                window,
                                                cx,
                                                parent_bounds,
                                                state.ratio,
                                            );
                                        } else {
                                            apply_frame_snapshot_bounds(
                                                view,
                                                window,
                                                cx,
                                                frame_size.0,
                                                frame_size.1,
                                                frame_width_size,
                                                frame_height_size,
                                                native_viewport_managed,
                                                viewport_generation,
                                                internal_border_width,
                                                frame_left,
                                                frame_top,
                                                requested_parent_bounds,
                                            );
                                        }
                                    }
                                    if update_window_mode {
                                        apply_frame_window_state(
                                            view,
                                            window,
                                            requested_fullscreen.as_deref(),
                                            preserved_toolbar_frame,
                                            cx,
                                        );
                                    }
                                    if update_behavior {
                                        view.set_frame_behavior(
                                            requested_behavior.0,
                                            requested_behavior.1,
                                        );
                                        set_frame_z_group_window(
                                            window,
                                            requested_behavior.2.as_deref(),
                                            requested_behavior.3,
                                        );
                                    }
                                    window.bounds()
                                });
                                if snapshot.keep_ratio {
                                    if let Some(parent_bounds) = requested_parent_bounds {
                                        let state = ratio_state.map(|mut state| {
                                            state.parameters = keep_ratio_parameters;
                                            state.parent_bounds = parent_bounds;
                                            state.ignore_parameter_feedback = parent_ratio_changed;
                                            state
                                        });
                                        let state = state.or_else(|| {
                                            child_bounds.ok().and_then(|child_bounds| {
                                                child_frame_ratio(child_bounds, parent_bounds).map(
                                                    |ratio| ChildFrameKeepRatioState {
                                                        parameters: keep_ratio_parameters,
                                                        ratio,
                                                        parent_bounds,
                                                        ignore_parameter_feedback: false,
                                                    },
                                                )
                                            })
                                        });
                                        if let Some(state) = state {
                                            frame_keep_ratios.insert(frame_id, state);
                                        }
                                    }
                                }
                                window_modes.insert(frame_id, fullscreen);
                                frame_behaviors.insert(frame_id, behavior);
                                window_backgrounds.insert(frame_id, background_appearance);
                                window_titlebars.insert(frame_id, titlebar_appearance);
                                window_appearances.insert(frame_id, ns_appearance);
                                window_represented_files.insert(frame_id, represented_file);
                                frame_parents.insert(frame_id, snapshot.parent_frame);
                                continue;
                            }
                            if let Some(handle) = primary_window.take() {
                                let initial_fullscreen = fullscreen.clone();
                                let initial_behavior = behavior.clone();
                                let initial_modifier_mapping = modifier_mapping;
                                let initial_internal_border_width = internal_border_width;
                                let initial_alpha_active = alpha_active;
                                let initial_alpha_inactive = alpha_inactive;
                                let initial_alpha_background = alpha_background;
                                let initial_background_appearance = background_appearance;
                                let initial_ns_appearance = ns_appearance;
                                let initial_represented_file = represented_file.clone();
                                let represented_file_for_window = represented_file.clone();
                                let initial_icon_name = snapshot.icon_name.clone();
                                let initial_icon_type = snapshot.icon_type.clone();
                                let update_initial_icon_type = update_icon_type;
                                let initial_icon_position = icon_position;
                                let update_initial_icon_position = update_icon_position;
                                let initial_titlebar_appearance = titlebar_appearance;
                                let initial_image_cache_entries = image_cache_entries.clone();
                                let initial_image_cache_size = image_cache_size.clone();
                                let initial_left = frame_left;
                                let initial_top = frame_top;
                                let _ = handle.update(cx, move |view, window, cx| {
                                    view.set_frame_id(frame_id);
                                    view.update_outer_window_id(window);
                                    view.set_image_cache_metrics(
                                        initial_image_cache_entries,
                                        initial_image_cache_size,
                                    );
                                    view.set_frame_drag_parameters(
                                        frame_drag_parameters.0,
                                        frame_drag_parameters.1,
                                        frame_drag_parameters.2,
                                    );
                                    view.set_grid(grid, window);
                                    view.set_icon_name(initial_icon_name, window);
                                    if update_initial_icon_position {
                                        window.set_icon_position(initial_icon_position);
                                    }
                                    if update_initial_icon_type {
                                        window.set_icon(native_frame_icon(
                                            initial_icon_type.as_ref(),
                                        ));
                                    }
                                    if skip_taskbar_changed {
                                        update_native_skip_taskbar(window, skip_taskbar);
                                    }
                                    if sticky_changed {
                                        update_native_sticky(window, sticky);
                                    }
                                    if shaded_changed {
                                        update_native_shaded(window, shaded);
                                    }
                                    if undecorated_changed {
                                        set_native_undecorated(window, undecorated);
                                    }
                                    view.set_modifier_mapping(initial_modifier_mapping);
                                    view.set_internal_border_width(initial_internal_border_width);
                                    view.set_borders_respect_alpha_background(
                                        borders_respect_alpha_background,
                                    );
                                    view.apply_minimum_cells(
                                        window,
                                        minimum_cells.0,
                                        minimum_cells.1,
                                    );
                                    view.set_alpha_background(initial_alpha_background);
                                    if let Some(opacity) = frame_opacity(
                                        initial_alpha_active,
                                        initial_alpha_inactive,
                                        window.is_window_active(),
                                    ) {
                                        window.set_opacity(opacity);
                                    }
                                    window.set_background_appearance(
                                        initial_background_appearance,
                                    );
                                    window.set_titlebar_appearance(
                                        initial_titlebar_appearance.0,
                                        initial_titlebar_appearance.1,
                                    );
                                    #[cfg(target_os = "macos")]
                                    view.set_native_tool_bar(window, native_tool_bar.as_deref(), false, cx);
                                    window.set_window_appearance(initial_ns_appearance);
                                    view.set_appearance(window.appearance());
                                    window.set_represented_file(represented_file_for_window);
                                    view.set_document_edited(window, document_edited);
                                    let initialize_zoom = cfg!(target_os = "macos")
                                        && zoom_frame_axes(initial_fullscreen.as_deref()) != (false, false);
                                    if initial_fullscreen.is_none() || initialize_zoom {
                                        apply_frame_snapshot_bounds(
                                            view,
                                            window,
                                            cx,
                                            frame_size.0,
                                            frame_size.1,
                                            frame_width_size,
                                            frame_height_size,
                                            native_viewport_managed,
                                            viewport_generation,
                                            internal_border_width,
                                            initial_left,
                                            initial_top,
                                            None,
                                        );
                                    }
                                    cx.notify();
                                    apply_frame_window_state(
                                        view,
                                        window,
                                        initial_fullscreen.as_deref(),
                                        false,
                                        cx,
                                    );
                                    view.set_frame_behavior(
                                        initial_behavior.0,
                                        initial_behavior.1,
                                    );
                                    set_frame_z_group_window(
                                        window,
                                        initial_behavior.2.as_deref(),
                                        initial_behavior.3,
                                    );
                                    view.focus_on_map(window, focus_on_map);
                                    apply_initial_frame_visibility(window, visibility, focus_on_map);
                                });
                                apply_pending_frame_order(
                                    frame_id,
                                    &handle,
                                    &mut pending_frame_orders,
                                    cx,
                                );
                                window_modes.insert(frame_id, fullscreen);
                                frame_behaviors.insert(frame_id, behavior);
                                window_backgrounds.insert(frame_id, initial_background_appearance);
                                window_titlebars.insert(frame_id, initial_titlebar_appearance);
                                window_appearances.insert(frame_id, initial_ns_appearance);
                                window_represented_files
                                    .insert(frame_id, initial_represented_file);
                                windows.insert(frame_id, handle);
                                frame_parents.insert(frame_id, snapshot.parent_frame);
                                native_window_changed.insert(frame_id);
                                continue;
                            }

                            let options = frame_window_options(&snapshot, &windows, cx);
                            let modifier_mapping = snapshot.modifier_mapping;
                            let alpha_active = snapshot.alpha_active;
                            let alpha_inactive = snapshot.alpha_inactive;
                            let alpha_background = snapshot.alpha_background;
                            let background_appearance = frame_background_appearance(&snapshot);
                            let ns_appearance = snapshot.ns_appearance;
                            let represented_file_for_window = represented_file.clone();
                            let icon_name_for_window = snapshot.icon_name.clone();
                            let icon_type_for_window = snapshot.icon_type.clone();
                            let icon_position_for_window = icon_position;
                            #[cfg(target_os = "macos")]
                            let initial_fullscreen = fullscreen.clone();
                            let titlebar_appearance = (
                                snapshot.parent_frame.is_none() && !snapshot.undecorated,
                                snapshot.ns_transparent_titlebar,
                            );
                            let event_tx = event_tx.clone();
                            let quit_request = quit_request.clone();
                            let image_cache_entries = image_cache_entries.clone();
                            let image_cache_size = image_cache_size.clone();
                            let handle = match cx.open_window(options, move |window, app| {
                                set_native_no_accept_focus(window, no_accept_focus);
                                set_native_undecorated(window, undecorated);
                                update_native_skip_taskbar(window, skip_taskbar);
                                update_native_sticky(window, sticky);
                                update_native_shaded(window, shaded);
                                if let Some(opacity) = frame_opacity(
                                    alpha_active,
                                    alpha_inactive,
                                    window.is_window_active(),
                                ) {
                                    window.set_opacity(opacity);
                                }
                                window.set_background_appearance(background_appearance);
                                window.set_titlebar_appearance(
                                    titlebar_appearance.0,
                                    titlebar_appearance.1,
                                );
                                window.set_window_appearance(ns_appearance);
                                window.set_represented_file(represented_file_for_window);
                                window.set_icon(native_frame_icon(icon_type_for_window.as_ref()));
                                if let Some(position) = icon_position_for_window {
                                    window.set_icon_position(Some(position));
                                }
                                let window_appearance = window.appearance();
                                app.new(|cx| {
                                    let mut view = build_managed_editor_view(
                                        window,
                                        cx,
                                        event_tx,
                                        quit_request,
                                        Some(frame_id),
                                        Some(grid),
                                        focus_on_map && visibility == FrameVisibility::Visible,
                                        no_accept_focus,
                                    );
                                    view.set_icon_name(icon_name_for_window, window);
                                    view.set_document_edited(window, document_edited);
                                    view.update_outer_window_id(window);
                                    view.set_minimum_cells(minimum_cells.0, minimum_cells.1);
                                    view.set_frame_drag_parameters(
                                        frame_drag_parameters.0,
                                        frame_drag_parameters.1,
                                        frame_drag_parameters.2,
                                    );
                                    view.set_modifier_mapping(modifier_mapping);
                                    #[cfg(target_os = "macos")]
                                    view.set_native_tool_bar(window, native_tool_bar.as_deref(), false, cx);
                                    #[cfg(target_os = "macos")]
                                    if zoom_frame_axes(initial_fullscreen.as_deref()) != (false, false) {
                                        apply_frame_window_state(
                                            &mut view, window, initial_fullscreen.as_deref(), false, cx,
                                        );
                                    }
                                    view.set_alpha_background(alpha_background);
                                    view.set_borders_respect_alpha_background(
                                        borders_respect_alpha_background,
                                    );
                                    view.set_appearance(window_appearance);
                                    view.set_image_cache_metrics(
                                        image_cache_entries,
                                        image_cache_size,
                                    );
                                    view
                                })
                            }) {
                                Ok(handle) => handle,
                                Err(error) => {
                                    eprintln!("remacs: cannot open frame window: {error}");
                                    continue;
                                }
                            };
                            window_modes.insert(frame_id, snapshot.fullscreen.clone());
                            frame_behaviors.insert(frame_id, behavior.clone());
                            window_backgrounds.insert(frame_id, background_appearance);
                            window_titlebars.insert(frame_id, titlebar_appearance);
                            window_appearances.insert(frame_id, ns_appearance);
                            window_represented_files.insert(frame_id, represented_file);
                            let child_bounds = handle.update(cx, move |view, window, _cx| {
                                view.set_frame_behavior(behavior.0, behavior.1);
                                set_frame_z_group_window(
                                    window,
                                    behavior.2.as_deref(),
                                    behavior.3,
                                );
                                apply_initial_frame_visibility(window, visibility, focus_on_map);
                                window.bounds()
                            });
                            #[cfg(target_os = "macos")]
                            if daemon
                                && focus_on_map
                                && visibility == FrameVisibility::Visible
                                && snapshot.parent_frame.is_none()
                                && !windows.keys().any(|id| {
                                    frame_visibilities.get(id) == Some(&FrameVisibility::Visible)
                                })
                            {
                                // A daemon may have started without becoming the
                                // active application. Ordering its first frame
                                // alone does not bring it onto the active Space.
                                let _ = cx.update(|app| {
                                    unhide_native_application();
                                    app.activate(true);
                                });
                            }
                            apply_pending_frame_order(
                                frame_id,
                                &handle,
                                &mut pending_frame_orders,
                                cx,
                            );
                            windows.insert(frame_id, handle);
                            frame_parents.insert(frame_id, snapshot.parent_frame);
                            if snapshot.keep_ratio
                                && let (Some(parent_bounds), Ok(child_bounds)) =
                                    (parent_bounds, child_bounds)
                                && let Some(ratio) = child_frame_ratio(child_bounds, parent_bounds)
                            {
                                frame_keep_ratios.insert(
                                    frame_id,
                                    ChildFrameKeepRatioState {
                                        parameters: FrameGeometryParameters::from_snapshot(&snapshot),
                                        ratio,
                                        parent_bounds,
                                        ignore_parameter_feedback: false,
                                    },
                                );
                            }
                            native_window_changed.insert(frame_id);
                        }
                        let removed: Vec<_> = windows
                            .keys()
                            .filter(|frame_id| !live_frames.contains(frame_id))
                            .copied()
                            .collect();
                        for frame_id in removed {
                            #[cfg(target_os = "macos")]
                            xwidget::frame_closed(frame_id);
                            if let Some(handle) = windows.remove(&frame_id) {
                                let _ = handle.update(cx, |_view, window, _cx| {
                                    update_native_skip_taskbar(window, false);
                                    set_native_no_accept_focus(window, false);
                                    set_native_undecorated(window, false);
                                    update_native_minimum_size(window, None);
                                    window.remove_window();
                                });
                            }
                            window_modes.remove(&frame_id);
                            frame_parents.remove(&frame_id);
                            frame_keep_ratios.remove(&frame_id);
                            window_icon_types.remove(&frame_id);
                            window_icon_positions.remove(&frame_id);
                            frame_behaviors.remove(&frame_id);
                            frame_focus_on_map.remove(&frame_id);
                            frame_skip_taskbar.remove(&frame_id);
                            frame_sticky.remove(&frame_id);
                            frame_shaded.remove(&frame_id);
                            frame_undecorated.remove(&frame_id);
                            window_backgrounds.remove(&frame_id);
                            window_titlebars.remove(&frame_id);
                            window_appearances.remove(&frame_id);
                            window_represented_files.remove(&frame_id);
                            frame_visibilities.remove(&frame_id);
                            native_visibility_requests.remove(&frame_id);
                        }
                        let stack = cx.update(|app| app.window_stack()).ok().flatten();
                        for (frame_id, handle) in &windows {
                            let any_window: AnyWindowHandle = (*handle).into();
                            let visibility = handle
                                .update(cx, |_view, window, _cx| {
                                    native_frame_visibility(window)
                                })
                                .ok()
                                .or_else(|| {
                                    stack.as_ref().map(|stack| {
                                        if stack.contains(&any_window) {
                                            FrameVisibility::Visible
                                        } else {
                                            FrameVisibility::Hidden
                                        }
                                    })
                                });
                            let Some(visibility) = visibility else {
                                continue;
                            };
                            if let Some((requested, deadline)) =
                                native_visibility_requests.get(frame_id)
                            {
                                // AppKit can report the old state while animating
                                // a minimize or restore. Keep the explicit
                                // request authoritative until it settles.
                                if visibility != *requested && std::time::Instant::now() < *deadline
                                {
                                    continue;
                                }
                                native_visibility_requests.remove(frame_id);
                            }
                            if frame_visibilities.get(frame_id) != Some(&visibility) {
                                frame_visibilities.insert(*frame_id, visibility);
                                let _ = event_tx.send(GuiEvent::FrameVisibility {
                                    frame_id: *frame_id,
                                    visibility,
                                });
                            }
                        }
                    }
                    GuiRequest::FrameReady { frame_id, reply } => {
                        let _ = reply.send(Ok(windows.contains_key(&frame_id)));
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::NativeFrameGeometry { frame_id, reply } => {
                        let geometry = windows.get(&frame_id).copied().and_then(|handle| {
                            handle.update(cx, |_, window, _| native_toolbar::frame_geometry(window))
                                .ok().flatten()
                        });
                        let _ = reply.send(geometry);
                    }
                    GuiRequest::CurrentMousePosition { frame_id, relative_to_frame, reply } => {
                        let position = windows
                            .get(&frame_id)
                            .copied()
                            .and_then(|handle| {
                                handle
                                    .update(cx, |view, window, _cx| {
                                        if relative_to_frame {
                                            let point = window.native_mouse_position();
                                            Some((
                                                f32::from(point.x).round() as i128,
                                                f32::from(point.y).round() as i128,
                                            ))
                                        } else {
                                            view.current_mouse_absolute_pixel_position(window)
                                        }
                                    })
                                    .ok()
                                    .flatten()
                            });
                        let _ = reply.send(position);
                    }
                    GuiRequest::Prompt {
                        frame_id,
                        message,
                        detail,
                        header,
                        items,
                        reply,
                    } => {
                        let buttons = dialog_prompt_items(&items);
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            match (*handle).update(cx, |_view, window, cx| {
                                window.prompt(
                                    dialog_prompt_level(header),
                                    &message,
                                    detail.as_deref(),
                                    &buttons,
                                    cx,
                                )
                            }) {
                                Ok(response) => Ok(response.await.ok()),
                                Err(error) => Err(error.to_string()),
                            }
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::FrameVisibility { frame_id, visibility } => {
                        frame_visibilities.insert(frame_id, visibility);
                        let focus_on_map = frame_focus_on_map
                            .get(&frame_id)
                            .copied()
                            .unwrap_or(true);
                        if let Some(handle) = windows.get(&frame_id).copied() {
                            native_visibility_requests.insert(
                                frame_id,
                                (
                                    visibility,
                                    std::time::Instant::now() + std::time::Duration::from_secs(1),
                                ),
                            );
                            let _ = handle.update(cx, |_view, window, _cx| {
                                apply_frame_visibility(window, visibility, focus_on_map);
                            });
                        }
                    }
                    GuiRequest::FrameOrder { frame_id, raise } => {
                        request_frame_order(
                            frame_id,
                            raise,
                            &windows,
                            &mut pending_frame_orders,
                            cx,
                        );
                    }
                    GuiRequest::FrameRestack {
                        frame_id,
                        relative_to,
                        above,
                        reply,
                    } => {
                        let result = match (
                            windows.get(&frame_id).copied(),
                            windows.get(&relative_to).copied(),
                        ) {
                            (Some(frame), Some(sibling)) if frame_id != relative_to => frame
                                .update(cx, move |_view, frame_window, frame_cx| {
                                    sibling.update(frame_cx, |_view, sibling_window, _| {
                                        frame_window
                                            .restack_relative_to(sibling_window, above)
                                    })
                                })
                                .map_err(|error| error.to_string())
                                .and_then(|result| result.map_err(|error| error.to_string()))
                                .and_then(|result| result.map_err(|error| error.to_string())),
                            (Some(_), Some(_)) => Ok(()),
                            _ => Err("GUI frame window is not available".to_owned()),
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::SendItems {
                        frame_id,
                        items,
                        reply,
                    } => {
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle
                                .update(cx, move |_view, window, _cx| {
                                    show_native_share_picker(
                                        window,
                                        &items,
                                        _view.share_picker_anchor(),
                                    )
                                })
                                .map_err(|error| error.to_string())
                                .and_then(|result| result)
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::FrameListZOrder { reply } => {
                        let result = cx
                            .update(|app| app.window_stack())
                            .map_err(|error| error.to_string())
                            .and_then(|stack| {
                                stack.ok_or_else(|| {
                                    "GUI platform does not provide frame stacking order".to_owned()
                                })
                            })
                            .map(|stack| {
                                stack
                                    .into_iter()
                                    .filter_map(|window| {
                                        windows.iter().find_map(|(frame_id, handle)| {
                                            let any_window: AnyWindowHandle = (*handle).into();
                                            (any_window == window).then_some(*frame_id)
                                        })
                                    })
                                    .collect()
                            });
                        let _ = reply.send(result);
                    }
                    GuiRequest::WarpPointer {
                        frame_id,
                        x,
                        y,
                        absolute,
                        reply,
                    } => {
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle
                                .update(cx, |_view, window, cx| {
                                    monitor::warp_mouse_pointer(window, cx, x, y, absolute)
                                })
                                .map_err(|error| error.to_string())
                                .and_then(|result| result)
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::Bell { frame_id, visible } => {
                        if visible {
                            let handle = frame_id
                                .and_then(|frame_id| windows.get(&frame_id).copied())
                                .or_else(|| windows.values().next().copied());
                            if handle
                                .and_then(|handle| {
                                    handle
                                        .update(cx, |view, window, cx| {
                                            view.flash_bell(window, cx)
                                        })
                                        .ok()
                                })
                                .is_none()
                            {
                                ring_native_bell();
                            }
                        } else {
                            ring_native_bell();
                        }
                    }
                    GuiRequest::ColorPanel { frame_id, reply } => {
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle
                                .update(cx, |_view, window, _cx| {
                                    show_native_color_panel(Some(window))
                                })
                                .map_err(|error| error.to_string())
                                .and_then(|result| result)
                        } else {
                            // The shared panel can open while a new frame is
                            // still waiting for its first native snapshot.
                            show_native_color_panel(None)
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::FontFamilyList { frame_id, reply } => {
                        let handle = windows
                            .get(&frame_id)
                            .copied()
                            .or_else(|| windows.values().next().copied())
                            .or(primary_window);
                        let result = if let Some(handle) = handle {
                            handle
                                .update(cx, |_view, window, _cx| {
                                    window.text_system().all_font_names()
                                })
                                .map_err(|error| error.to_string())
                        } else {
                            Ok(Vec::new())
                        };
                        let _ = reply.send(result);
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::DefaultFixedPitchFont { reply } => {
                        let _ = reply.send(appkit_default_fixed_pitch_font());
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::FontFaces { family, reply } => {
                        let _ = reply.send(fonts::font_faces(family.as_deref()));
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::FontCoverage { name, character, reply } => {
                        let _ = reply.send(fonts::font_has_char(&name, character));
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::FontGlyphs { name, size, characters, reply } => {
                        let _ = reply.send(fonts::font_glyphs(&name, size, &characters));
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::FontVariations { name, character, reply } => {
                        let _ = reply.send(fonts::font_variation_glyphs(&name, character));
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::ShapeFontGlyphs { name, size, characters, reply } => {
                        let _ = reply.send(fonts::shape_font_glyphs(&name, size, &characters));
                    }
                    GuiRequest::FontInfo {
                        frame_id,
                        name,
                        reply,
                    } => {
                        let handle = windows.get(&frame_id).copied().or(primary_window);
                        let result = if let Some(handle) = handle {
                            handle
                                .update(cx, move |view, window, _cx| {
                                    view::font_info(&view.grid, window, &name)
                                })
                                .map_err(|error| error.to_string())
                        } else {
                            #[cfg(target_os = "macos")]
                            {
                                // A daemon can query an installed font before
                                // the new frame's first native snapshot.
                                Ok(fonts::font_info(&name, 0.0))
                            }
                            #[cfg(not(target_os = "macos"))]
                            {
                                Err(format!("GUI frame {frame_id} is not open"))
                            }
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::ResolveFontAt {
                        frame_id,
                        style,
                        reply,
                    } => {
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle
                                .update(cx, move |view, window, _cx| {
                                    view::resolve_font_at(window, &style, &view.grid)
                                })
                                .map_err(|error| error.to_string())
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::GlyphAdvances {
                        frame_id, glyphs, family_alternatives, fontset_fallbacks, reply,
                    } => {
                        let handle = windows.get(&frame_id).copied().or(primary_window);
                        let result = if let Some(handle) = handle {
                            handle.update(cx, |view, window, _cx| {
                                view::glyph_advances(&view.grid, window, &glyphs, &family_alternatives, &fontset_fallbacks)
                            }).map_err(|error| error.to_string())
                        } else {
                            Ok(Vec::new())
                        };
                        let _ = reply.send(result);
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::NativeFontAt { frame_id, style, character, fallbacks, reply } => {
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle.update(cx, |view, window, _cx| {
                                view::native_font_at(window, &style, character, &fallbacks, &view.grid)
                            }).map_err(|error| error.to_string())
                        } else {
                            let default = appkit_default_fixed_pitch_font();
                            let size = style.height.map(|height| f64::from(f32::from(view::face_font_size(height))))
                                .or_else(|| default.as_ref().map(|(_, size)| *size))
                                .unwrap_or(0.0);
                            let requested = style.family.as_deref().and_then(|family| {
                                let alias = fonts::font_family_alias(family);
                                fonts::opened_font_at(alias.as_deref().unwrap_or(family), size,
                                    &style, character, &fallbacks)
                            });
                            Ok(requested.or_else(|| default.and_then(|(family, _)| {
                                fonts::opened_font_at(&family, size, &style, character, &fallbacks)
                            })))
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::ImageInfo {
                        max_image_size,
                        frame_id,
                        source,
                        index,
                        reply,
                    } => {
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle
                                .update(cx, move |_view, window, app| {
                                    let limit = max_image_size.map(|limit| {
                                        view::gpui_image_size_limit(limit).resolve(window)
                                    });
                                    view::inspect_image_source(&source, index, limit, app)
                                })
                                .map_err(|error| error.to_string())
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::FlushImage {
                        frame_ids,
                        source,
                        reply,
                    } => {
                        let mut result = Ok(());
                        for frame_id in frame_ids {
                            let Some(handle) = windows.get(&frame_id).copied() else {
                                result = Err(format!("GUI frame {frame_id} is not open"));
                                break;
                            };
                            let source = source.clone();
                            if let Err(error) = handle
                                .update(cx, move |view, _window, view_cx| {
                                    view::flush_image_source(view, &source, view_cx)
                                })
                                .map_err(|error| error.to_string())
                            {
                                result = Err(error);
                                break;
                            }
                        }
                        let _ = reply.send(result);
                    }
                    GuiRequest::ClearImageCache {
                        frame_ids,
                        filename,
                        reply,
                    } => {
                        let frame_ids = frame_ids.unwrap_or_else(|| windows.keys().copied().collect());
                        let mut result = Ok(());
                        for frame_id in frame_ids {
                            let Some(handle) = windows.get(&frame_id).copied() else {
                                result = Err(format!("GUI frame {frame_id} is not open"));
                                break;
                            };
                            let filename = filename.clone();
                            if let Err(error) = handle
                                .update(cx, move |view, _window, view_cx| {
                                    view::clear_image_cache(view, filename.as_deref(), view_cx)
                                })
                                .map_err(|error| error.to_string())
                            {
                                result = Err(error);
                                break;
                            }
                        }
                        let _ = reply.send(result);
                    }
                    GuiRequest::ReconsiderFrameFonts { frame_id, reply } => {
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle
                                .update(cx, |_view, window, cx| {
                                    view::refresh_font_family_names_cache(window);
                                    cx.notify();
                                })
                                .map_err(|error| error.to_string())
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = reply.send(result);
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::FontSelection {
                        frame_id,
                        current,
                        reply,
                    } => {
                        let activate_frame = windows.contains_key(&frame_id);
                        let handle = windows
                            .get(&frame_id)
                            .copied()
                            .or_else(|| windows.values().next().copied())
                            .or(primary_window);
                        let result = if let Some(handle) = handle {
                            handle
                                .update(cx, move |_view, window, _cx| {
                                    let mut current = current;
                                    current.family =
                                        view::font_family(window, Some(current.family.clone()));
                                    show_native_font_panel(window, &current, activate_frame)
                                })
                                .map_err(|error| error.to_string())
                                .and_then(|result| result)
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::AboutPanel {
                        version,
                        reply,
                    } => {
                        // About is application-wide; the selected frame may
                        // still be waiting for its first native snapshot.
                        let result = show_native_about_panel(&version);
                        let _ = reply.send(result);
                    }
                    GuiRequest::CharacterPalette { frame_id, reply } => {
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle
                                .update(cx, |_view, window, _cx| {
                                    show_native_character_palette(window)
                                })
                                .map_err(|error| error.to_string())
                                .and_then(|result| result)
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::HideApp { hide, reply } => {
                        let result = cx
                            .update(|app| {
                                if hide {
                                    app.hide();
                                } else {
                                    app.activate(false);
                                }
                            })
                            .map_err(|error| error.to_string());
                        let _ = reply.send(result);
                    }
                    GuiRequest::ActivateUnhideApp {
                        frame_id,
                        bring_frame_to_front,
                        reply,
                    } => {
                        let result = cx
                            .update(|app| {
                                #[cfg(target_os = "macos")]
                                unhide_native_application();
                                app.activate(true);
                            })
                            .map_err(|error| error.to_string())
                            .and_then(|()| {
                                if bring_frame_to_front {
                                    if let Some(frame_id) = frame_id {
                                        let handle = windows.get(&frame_id).copied().ok_or_else(|| {
                                            format!("GUI frame {frame_id} is not open")
                                        })?;
                                        handle
                                            .update(cx, |view, window, _cx| {
                                                view.focus_on_map(window, true);
                                                window.activate_window();
                                            })
                                            .map_err(|error| error.to_string())
                                    } else {
                                        Ok(())
                                    }
                                } else {
                                    Ok(())
                                }
                            });
                        let _ = reply.send(result);
                    }
                    GuiRequest::UnhideApp { reply } => {
                        let result = cx
                            .update(|app| {
                                #[cfg(target_os = "macos")]
                                {
                                    let _ = app;
                                    unhide_native_application();
                                }
                                #[cfg(not(target_os = "macos"))]
                                app.activate(false);
                            })
                            .map_err(|error| error.to_string());
                        let _ = reply.send(result);
                    }
                    GuiRequest::HideOtherApps(reply) => {
                        let result = cx
                            .update(|app| app.hide_other_apps())
                            .map_err(|error| error.to_string());
                        let _ = reply.send(result);
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::AppleScript { script, reply } => {
                        let result = cx
                            .update(|_app| applescript::execute(&script))
                            .unwrap_or_else(|error| Err(error.to_string()));
                        let _ = reply.send(result);
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::PerformService {
                        service,
                        send,
                        reply,
                    } => {
                        let result = cx
                            .update(|_app| perform_ns_service(&service, send.as_deref()))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::DockBadge { badge, reply } => {
                        let result = cx
                            .update(|_app| set_dock_badge(badge.as_deref()))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::DockProgress { progress, reply } => {
                        let result = cx
                            .update(|_app| set_dock_progress(progress))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                    #[cfg(target_os = "macos")]
                    GuiRequest::UserAttention { urgency, reply } => {
                        let result = cx
                            .update(|_app| request_dock_user_attention(urgency))
                            .map_err(|error| error.to_string())
                            .and_then(|result| result);
                        let _ = reply.send(result);
                    }
                    GuiRequest::FileDialog {
                        frame_id,
                        prompt,
                        directory,
                        must_match,
                        initial,
                        directory_only,
                        reply,
                    } => {
                        let options = file_dialog::path_prompt_options(
                            prompt,
                            directory.clone(),
                            initial.clone(),
                            directory_only,
                        );
                        let save_directory = directory
                            .as_deref()
                            .filter(|directory| !directory.is_empty())
                            .map(std::path::PathBuf::from)
                            .unwrap_or_else(|| std::path::PathBuf::from("."));
                        let owner: Option<AnyWindowHandle> = frame_id
                            .and_then(|frame_id| windows.get(&frame_id).copied())
                            .map(Into::into);
                        let result = if file_dialog::should_prompt_for_new_path(
                            must_match,
                            directory_only,
                        ) {
                            match cx.update(|app| {
                                app.prompt_for_new_path_for_window(
                                    &save_directory,
                                    initial.as_deref(),
                                    owner,
                                )
                            }) {
                                Ok(response) => match response.await {
                                    Ok(Ok(Some(path))) => {
                                        Ok(Some(path))
                                    }
                                    Ok(Ok(None)) => Ok(None),
                                    Ok(Err(error)) => Err(error.to_string()),
                                    Err(error) => Err(error.to_string()),
                                },
                                Err(error) => Err(error.to_string()),
                            }
                        } else {
                            match cx.update(|app| {
                                app.prompt_for_paths_for_window(options, owner)
                            }) {
                                Ok(response) => match response.await {
                                    Ok(Ok(Some(paths))) => Ok(paths.into_iter().next()),
                                    Ok(Ok(None)) => Ok(None),
                                    Ok(Err(error)) => Err(error.to_string()),
                                    Err(error) => Err(error.to_string()),
                                },
                                Err(error) => Err(error.to_string()),
                            }
                        };
                        let _ = reply.send(result);
                    }
                    GuiRequest::BeginDrag {
                        frame_id,
                        text,
                        paths,
                        action,
                        return_frame_mode,
                        allow_same_frame,
                        follow_tooltip,
                        tooltip,
                        started,
                        completed,
                    } => {
                        let operation = match action {
                            remacs_runtime::frontend::DragAction::Copy => {
                                ExternalDragOperation::Copy
                            }
                            remacs_runtime::frontend::DragAction::Move => {
                                ExternalDragOperation::Move
                            }
                            remacs_runtime::frontend::DragAction::Link => {
                                ExternalDragOperation::Link
                            }
                            remacs_runtime::frontend::DragAction::Private => {
                                ExternalDragOperation::Generic
                            }
                        };
                        let return_frame_mode = match return_frame_mode {
                            remacs_runtime::frontend::DragReturnFrameMode::Never => {
                                gpui::DragReturnFrameMode::Never
                            }
                            remacs_runtime::frontend::DragReturnFrameMode::Now => {
                                gpui::DragReturnFrameMode::Now
                            }
                            remacs_runtime::frontend::DragReturnFrameMode::Eventually => {
                                gpui::DragReturnFrameMode::Eventually
                            }
                        };
                        let result = if let Some(handle) = windows.get(&frame_id).copied() {
                            handle
                                .update(cx, move |view, window, cx| {
                                    view.set_follow_tooltip_drag(follow_tooltip);
                                    cx.notify();
                                    let result = window.begin_drag_session(
                                        text,
                                        paths,
                                        operation,
                                        return_frame_mode,
                                        allow_same_frame,
                                        follow_tooltip,
                                        tooltip,
                                        move |outcome| {
                                            let result = match outcome {
                                                DragSessionOutcome::Operation(None) => {
                                                    remacs_runtime::frontend::DragResult::Cancelled
                                                }
                                                DragSessionOutcome::Operation(Some(operation)) => {
                                                    let action = match operation {
                                                        ExternalDragOperation::Copy => {
                                                            remacs_runtime::frontend::DragAction::Copy
                                                        }
                                                        ExternalDragOperation::Move => {
                                                            remacs_runtime::frontend::DragAction::Move
                                                        }
                                                        ExternalDragOperation::Link => {
                                                            remacs_runtime::frontend::DragAction::Link
                                                        }
                                                        ExternalDragOperation::Generic => {
                                                            remacs_runtime::frontend::DragAction::Private
                                                        }
                                                    };
                                                    remacs_runtime::frontend::DragResult::Action(
                                                        action,
                                                    )
                                                }
                                                DragSessionOutcome::ReturnFrame(frame_id) => {
                                                    remacs_runtime::frontend::DragResult::ReturnFrame(
                                                        frame_id,
                                                    )
                                                }
                                            };
                                            let _ = completed.send(result);
                                        },
                                    );
                                    if result.is_err() && follow_tooltip {
                                        view.set_follow_tooltip_drag(false);
                                        cx.notify();
                                    }
                                    result
                                })
                                .map_err(|error| error.to_string())
                                .and_then(|result| result)
                        } else {
                            Err(format!("GUI frame {frame_id} is not open"))
                        };
                        let _ = started.send(result);
                    }
                    GuiRequest::EndDrag { frame_id } => {
                        if let Some(handle) = windows.get(&frame_id).copied() {
                            let _ = handle.update(cx, |view, _window, cx| {
                                view.set_follow_tooltip_drag(false);
                                cx.notify();
                            });
                        }
                    }
                }
            }
            let _ = cx.update(|app| app.quit());
        })
        .detach();
    });
    if let Some(message) = open_error.lock().unwrap().take() {
        return Err(io::Error::new(io::ErrorKind::Other, message));
    }
    join_logic(logic_thread)
}

fn join_logic(logic_thread: std::thread::JoinHandle<io::Result<()>>) -> io::Result<()> {
    match logic_thread.join() {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

fn frame_minimum_size(
    min_width: Option<usize>,
    min_height: Option<usize>,
    cell_width: f32,
    line_height: f32,
    border: f32,
) -> Option<Size<Pixels>> {
    let columns = min_width
        .unwrap_or(MIN_FRAME_COLUMNS)
        .max(MIN_FRAME_COLUMNS);
    let rows = min_height.unwrap_or(3).max(3);
    Some(size(
        px((columns as f32 * cell_width.max(1.0) + border).ceil()),
        px((rows as f32 * line_height.max(1.0) + border).ceil()),
    ))
}

fn frame_pixel_size(
    width: usize,
    height: usize,
    grid: &remacs_runtime::frontend::Grid,
    cell_width: Pixels,
    line_height: Pixels,
    internal_border_width: usize,
) -> Size<Pixels> {
    let default_line_height = grid.default_line_height.max(1);
    let default_row_adjustment = grid
        .default_row_height
        .saturating_sub(default_line_height);
    let default_row_height = line_height + px(default_row_adjustment as f32);
    let pixel_height = (0..height.max(3))
        .map(|row| view::grid_row_height(grid, row, default_row_height))
        .fold(px(0.0), |total, row_height| total + row_height);
    let border = px(internal_border_width as f32 * 2.0);
    size(
        (cell_width * width.max(10) as f32).max(px(80.0)) + border,
        pixel_height.max(px(57.0)) + border,
    )
}

fn frame_size_dimension(
    spec: Option<FrameSizeSpec>,
    default: Pixels,
    workarea: Option<Pixels>,
    border: Pixels,
) -> Pixels {
    match spec {
        Some(FrameSizeSpec::NativePixels(pixels)) => px(pixels as f32),
        Some(FrameSizeSpec::TextPixels(pixels)) => px(pixels as f32) + border,
        Some(FrameSizeSpec::Ratio(ratio)) => workarea
            .map(|available| available * ratio as f32 + border)
            .unwrap_or(default),
        None => default,
    }
}

fn frame_snapshots_parent_first(mut snapshots: Vec<FrameSnapshot>) -> Vec<FrameSnapshot> {
    let mut ordered = Vec::with_capacity(snapshots.len());
    while !snapshots.is_empty() {
        let pending: HashSet<_> = snapshots.iter().map(|snapshot| snapshot.frame_id).collect();
        let mut next = Vec::new();
        let mut made_progress = false;
        for snapshot in snapshots {
            if snapshot
                .parent_frame
                .is_some_and(|parent| pending.contains(&parent))
            {
                next.push(snapshot);
            } else {
                ordered.push(snapshot);
                made_progress = true;
            }
        }
        if !made_progress {
            ordered.extend(next);
            break;
        }
        snapshots = next;
    }
    ordered
}

fn frame_window_options(
    frame: &FrameSnapshot,
    windows: &HashMap<usize, WindowHandle<EditorView>>,
    cx: &mut AsyncApp,
) -> WindowOptions {
    let child = frame.parent_frame.is_some();
    let internal_border = frame.internal_border_width as f32 * 2.0;
    let base_window = frame
        .parent_frame
        .and_then(|parent| windows.get(&parent))
        .or_else(|| {
            frame
                .primary_frame_id
                .and_then(|primary| windows.get(&primary))
        });
    let cell_metrics = base_window.and_then(|base| {
        base.update(cx, |_view, window, _cx| {
            let (_, _, cell_width, line_height) = view::frame_font_metrics(&frame.grid, window);
            (cell_width, line_height)
        })
        .ok()
    });
    let (cell_width, line_height) = cell_metrics.unwrap_or((
        px(8.0),
        px(frame.grid.default_line_height.max(1) as f32),
    ));
    let reference_bounds =
        base_window.and_then(|base| base.update(cx, |_view, window, _cx| window.bounds()).ok());
    let parent_bounds = frame.parent_frame.and_then(|parent| {
        windows
            .get(&parent)
            .and_then(|window| window.update(cx, |_view, window, _cx| window.bounds()).ok())
    });
    let workarea_bounds = base_window
        .and_then(|base| {
            base.update(cx, |_view, window, cx| {
                window.display(cx).map(|display| display.bounds())
            })
            .ok()
            .flatten()
        })
        .or_else(|| {
            cx.update(|cx| cx.primary_display().map(|display| display.bounds()))
                .ok()
                .flatten()
        });
    let workarea_size = frame
        .workarea_size
        .map(|(width, height)| size(px(width as f32), px(height as f32)))
        .or_else(|| workarea_bounds.map(|bounds| bounds.size));
    let default_content_size = frame_pixel_size(
        frame.width,
        frame.height,
        &frame.grid,
        cell_width,
        line_height,
        frame.internal_border_width,
    );
    let content_size = size(
        frame_size_dimension(
            frame.width_size,
            default_content_size.width,
            workarea_size.map(|size| size.width),
            px(internal_border),
        ),
        frame_size_dimension(
            frame.height_size,
            default_content_size.height,
            workarea_size.map(|size| size.height),
            px(internal_border),
        ),
    );
    let window_min_size = frame_minimum_size(
        frame.min_width,
        frame.min_height,
        f32::from(cell_width),
        f32::from(line_height),
        internal_border,
    );
    #[cfg(target_os = "macos")]
    let parent_window = frame.parent_frame.and_then(|parent| {
        windows.get(&parent).and_then(|handle| {
            handle
                .update(cx, |_view, window, _cx| {
                    raw_window_handle::HasWindowHandle::window_handle(window)
                        .ok()
                        .map(|handle| handle.as_raw())
                })
                .ok()
                .flatten()
        })
    });
    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows"
    ))]
    let parent_window_handle = frame
        .parent_frame
        .and_then(|parent| windows.get(&parent).copied().map(Into::into));
    let has_position = frame.left.is_some() || frame.top.is_some();
    let parameter_position = if !has_position {
        None
    } else if child {
        let area = parent_bounds.or(reference_bounds).unwrap_or_else(|| {
            Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0)))
        });
        let default_origin = point(
            area.origin.x + px((f32::from(area.size.width) - f32::from(content_size.width)) / 2.0),
            area.origin.y + px((f32::from(area.size.height) - f32::from(content_size.height)) / 2.0),
        );
        let position = frame_position_for_bounds(
            frame.left,
            frame.top,
            area,
            content_size,
            true,
            default_origin,
        );
        let display_id = base_window
            .and_then(|base| {
                base.update(cx, |_view, window, cx| {
                    window.display(cx).map(|display| u32::from(display.id()))
                })
                .ok()
            })
            .flatten();
        Some((position, display_id))
    } else {
        let default_origin = reference_bounds
            .map(|bounds| bounds.origin + point(px(36.0), px(36.0)))
            .unwrap_or(point(px(80.0), px(80.0)));
        let left = frame.left.unwrap_or(FramePosition::Pixels(
            f32::from(default_origin.x).round() as i128,
        ));
        let top = frame.top.unwrap_or(FramePosition::Pixels(
            f32::from(default_origin.y).round() as i128,
        ));
        base_window
            .and_then(|base| {
                base.update(cx, |_view, window, cx| {
                    frame_position_in_window(
                        Some(left),
                        Some(top),
                        None,
                        content_size,
                        window,
                        cx,
                    )
                })
                .ok()
            })
            .or_else(|| {
                cx.update(|cx| {
                    cx.primary_display().map(|display| {
                        let bounds = display.bounds();
                        (
                            frame_position_point(left, top, bounds, content_size, false),
                            Some(u32::from(display.id())),
                        )
                    })
                })
                .ok()
                .flatten()
            })
            .or_else(|| {
                let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0)));
                Some((frame_position_point(left, top, bounds, content_size, false), None))
            })
    };
    let bounds = if child {
        let area = parent_bounds.or(reference_bounds).unwrap_or_else(|| {
            Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0)))
        });
        let default_origin = point(
            area.origin.x + px((f32::from(area.size.width) - f32::from(content_size.width)) / 2.0),
            area.origin.y + px((f32::from(area.size.height) - f32::from(content_size.height)) / 2.0),
        );
        Bounds::new(
            parameter_position
                .map(|(position, _)| position)
                .unwrap_or(default_origin),
            content_size,
        )
    } else if let Some((position, _)) = parameter_position {
        Bounds::new(position, content_size)
    } else if let Some(reference_bounds) = reference_bounds {
        Bounds::new(
            reference_bounds.origin + point(px(36.0), px(36.0)),
            content_size,
        )
    } else {
        Bounds::new(point(px(80.0), px(80.0)), content_size)
    };
    let display_id = parameter_position.and_then(|(_, display_id)| display_id);
    #[cfg(not(target_os = "macos"))]
    let display_id = if child {
        display_id
    } else {
        cx.update(|cx| {
            display_for_frame_bounds(
                bounds,
                cx.displays()
                    .into_iter()
                    .map(|display| (u32::from(display.id()), display.bounds())),
                display_id,
            )
        })
        .unwrap_or(display_id)
    };
    #[cfg(target_os = "macos")]
    let window_bounds = if frame.fullscreen.as_deref() == Some("fullboth") {
        WindowBounds::Fullscreen(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    #[cfg(not(target_os = "macos"))]
    let window_bounds = match frame.fullscreen.as_deref() {
        Some("maximized") => WindowBounds::Maximized(bounds),
        Some("fullboth") => WindowBounds::Fullscreen(bounds),
        Some(mode @ ("fullwidth" | "fullheight")) => {
            let display_bounds = cx
                .update(|cx| {
                    display_id
                        .and_then(|id| cx.find_display(DisplayId::from(id)))
                        .or_else(|| cx.primary_display())
                        .map(|display| display.bounds())
                })
                .ok()
                .flatten();
            let partial_bounds = display_bounds
                .and_then(|display_bounds| {
                    partial_frame_window_geometry(mode, bounds, bounds.size, display_bounds)
                })
                .map(|(bounds, _)| bounds)
                .unwrap_or(bounds);
            WindowBounds::Windowed(partial_bounds)
        }
        _ => WindowBounds::Windowed(bounds),
    };
    WindowOptions {
        window_bounds: Some(window_bounds),
        window_min_size,
        position_specified: has_position,
        user_position: frame.user_position,
        size_specified: frame.width_size.is_some() || frame.height_size.is_some(),
        user_size: frame.user_size,
        override_redirect: frame.override_redirect,
        window_background: frame_background_appearance(frame),
        display_id: display_id.map(DisplayId::from),
        kind: if child {
            WindowKind::Floating
        } else {
            WindowKind::Normal
        },
        #[cfg(target_os = "macos")]
        parent_window,
        #[cfg(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "windows"
        ))]
        parent_window_handle,
        window_decorations: (child || frame.undecorated).then_some(WindowDecorations::Client),
        titlebar: if child || frame.undecorated {
            None
        } else {
            Some(TitlebarOptions {
                title: Some(frame.name.clone().into()),
                titlebar_appears_transparent: frame.ns_transparent_titlebar,
                ..Default::default()
            })
        },
        // Apply mapping focus after installing the native focus/behavior hooks.
        focus: false,
        show: frame.visibility == FrameVisibility::Visible,
        is_movable: !child || frame.drag_with_header_line || frame.drag_with_mode_line,
        is_resizable: !child || frame.drag_internal_border,
        is_minimizable: !child,
        ..Default::default()
    }
}

fn frame_background_appearance(frame: &FrameSnapshot) -> WindowBackgroundAppearance {
    if frame.alpha_background < 100
        || frame.alpha_active.is_some_and(|alpha| alpha < 100)
        || frame.alpha_inactive.is_some_and(|alpha| alpha < 100)
    {
        WindowBackgroundAppearance::Transparent
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

fn frame_opacity(
    alpha_active: Option<u8>,
    alpha_inactive: Option<u8>,
    active: bool,
) -> Option<f32> {
    (if active { alpha_active } else { alpha_inactive })
        .map(|alpha| f32::from(alpha) / 100.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameGeometryParameters {
    width: usize,
    height: usize,
    width_size: Option<FrameSizeSpec>,
    height_size: Option<FrameSizeSpec>,
    left: Option<FramePosition>,
    top: Option<FramePosition>,
}

impl FrameGeometryParameters {
    fn from_snapshot(frame: &FrameSnapshot) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            width_size: frame.width_size,
            height_size: frame.height_size,
            left: frame.left,
            top: frame.top,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ChildFrameRatio {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

#[derive(Clone, Copy, Debug)]
struct ChildFrameKeepRatioState {
    parameters: FrameGeometryParameters,
    ratio: ChildFrameRatio,
    parent_bounds: Bounds<Pixels>,
    ignore_parameter_feedback: bool,
}

fn child_frame_ratio(
    child_bounds: Bounds<Pixels>,
    parent_bounds: Bounds<Pixels>,
) -> Option<ChildFrameRatio> {
    let parent_width = f32::from(parent_bounds.size.width);
    let parent_height = f32::from(parent_bounds.size.height);
    (parent_width > 0.0 && parent_height > 0.0).then(|| ChildFrameRatio {
        left: f32::from(child_bounds.origin.x - parent_bounds.origin.x) / parent_width,
        top: f32::from(child_bounds.origin.y - parent_bounds.origin.y) / parent_height,
        width: f32::from(child_bounds.size.width) / parent_width,
        height: f32::from(child_bounds.size.height) / parent_height,
    })
}

fn child_frame_bounds_for_ratio(
    parent_bounds: Bounds<Pixels>,
    ratio: ChildFrameRatio,
) -> Bounds<Pixels> {
    Bounds::new(
        point(
            parent_bounds.origin.x + parent_bounds.size.width * ratio.left,
            parent_bounds.origin.y + parent_bounds.size.height * ratio.top,
        ),
        size(
            parent_bounds.size.width * ratio.width,
            parent_bounds.size.height * ratio.height,
        ),
    )
}

fn apply_child_frame_ratio_bounds(
    window: &mut Window,
    cx: &mut Context<EditorView>,
    parent_bounds: Bounds<Pixels>,
    ratio: ChildFrameRatio,
) {
    let desired_bounds = child_frame_bounds_for_ratio(parent_bounds, ratio);
    let current_bounds = window.bounds();
    let viewport = window.viewport_size();
    let horizontal_chrome =
        (f32::from(current_bounds.size.width) - f32::from(viewport.width)).max(0.0);
    let vertical_chrome =
        (f32::from(current_bounds.size.height) - f32::from(viewport.height)).max(0.0);
    let desired_viewport = size(
        px((f32::from(desired_bounds.size.width) - horizontal_chrome).max(1.0)),
        px((f32::from(desired_bounds.size.height) - vertical_chrome).max(1.0)),
    );
    if (f32::from(viewport.width) - f32::from(desired_viewport.width)).abs() >= 1.0
        || (f32::from(viewport.height) - f32::from(desired_viewport.height)).abs() >= 1.0
    {
        window.resize(desired_viewport);
    }
    if current_bounds.origin != desired_bounds.origin {
        let display_id = window.display(cx).map(|display| u32::from(display.id()));
        window.set_position(desired_bounds.origin, display_id);
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn display_for_frame_bounds(
    bounds: Bounds<Pixels>,
    displays: impl IntoIterator<Item = (u32, Bounds<Pixels>)>,
    fallback: Option<u32>,
) -> Option<u32> {
    // Windows validates initial bounds against the monitor containing their
    // center.  Right/bottom edges belong to the adjacent display.
    let center = bounds.center();
    displays
        .into_iter()
        .find(|(_, display)| {
            center.x >= display.origin.x
                && center.x < display.origin.x + display.size.width
                && center.y >= display.origin.y
                && center.y < display.origin.y + display.size.height
        })
        .map(|(id, _)| id)
        .or(fallback)
}

fn frame_position_in_window(
    left: Option<FramePosition>,
    top: Option<FramePosition>,
    parent_bounds: Option<&Bounds<Pixels>>,
    frame_size: Size<Pixels>,
    window: &Window,
    cx: &App,
) -> (Point<Pixels>, Option<u32>) {
    let current_origin = window.bounds().origin;
    if let Some(parent_bounds) = parent_bounds {
        return (
            frame_position_for_bounds(
                left,
                top,
                *parent_bounds,
                frame_size,
                true,
                current_origin,
            ),
            window.display(cx).map(|display| u32::from(display.id())),
        );
    }
    let monitors = monitor::monitor_geometry(window, cx);
    let display_id = window
        .display(cx)
        .or_else(|| cx.primary_display())
        .map(|display| u32::from(display.id()));
    let current_monitor = display_id
        .and_then(|display_id| {
            monitors
                .iter()
                .find(|monitor| monitor.display_id == display_id)
        })
        .or_else(|| monitors.first());
    #[cfg(target_os = "macos")]
    let (current_origin, positioning_monitor) = {
        let origin = current_monitor.map_or(current_origin, |monitor| {
            current_origin
                + point(
                    px(monitor.native_origin[0] as f32),
                    px(monitor.geometry[1] as f32),
                )
        });
        (origin, monitors.first().or(current_monitor))
    };
    #[cfg(not(target_os = "macos"))]
    let positioning_monitor = current_monitor;
    let area_bounds = positioning_monitor
        .map(|monitor| {
            Bounds::new(
                point(
                    px(monitor.geometry[0] as f32),
                    px(monitor.geometry[1] as f32),
                ),
                size(
                    px(monitor.geometry[2] as f32),
                    px(monitor.geometry[3] as f32),
                ),
            )
        })
        .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0))));
    let position = frame_position_for_bounds(
        left,
        top,
        area_bounds,
        frame_size,
        false,
        current_origin,
    );
    #[cfg(target_os = "macos")]
    {
        let monitor = monitors
            .iter()
            .find(|monitor| {
                let [x, y, width, height] = monitor.geometry;
                position.x >= px(x as f32)
                    && position.x < px(x.saturating_add(width) as f32)
                    && position.y >= px(y as f32)
                    && position.y < px(y.saturating_add(height) as f32)
            })
            .or(current_monitor);
        if let Some(monitor) = monitor {
            return (
                point(
                    position.x - px(monitor.native_origin[0] as f32),
                    position.y - px(monitor.geometry[1] as f32),
                ),
                Some(monitor.display_id),
            );
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        return (position, display_id);
    }
    #[cfg(target_os = "macos")]
    (position, display_id)
}

fn frame_position_point(
    left: FramePosition,
    top: FramePosition,
    area_bounds: Bounds<Pixels>,
    frame_size: Size<Pixels>,
    relative_to_area: bool,
) -> Point<Pixels> {
    point(
        frame_position_coordinate(
            left,
            area_bounds.origin.x,
            area_bounds.size.width,
            frame_size.width,
            relative_to_area,
        ),
        frame_position_coordinate(
            top,
            area_bounds.origin.y,
            area_bounds.size.height,
            frame_size.height,
            relative_to_area,
        ),
    )
}

fn frame_position_for_bounds(
    left: Option<FramePosition>,
    top: Option<FramePosition>,
    area_bounds: Bounds<Pixels>,
    frame_size: Size<Pixels>,
    relative_to_area: bool,
    default_origin: Point<Pixels>,
) -> Point<Pixels> {
    point(
        left.map(|position| {
            frame_position_coordinate(
                position,
                area_bounds.origin.x,
                area_bounds.size.width,
                frame_size.width,
                relative_to_area,
            )
        })
        .unwrap_or(default_origin.x),
        top.map(|position| {
            frame_position_coordinate(
                position,
                area_bounds.origin.y,
                area_bounds.size.height,
                frame_size.height,
                relative_to_area,
            )
        })
        .unwrap_or(default_origin.y),
    )
}

fn frame_position_coordinate(
    coordinate: FramePosition,
    area_origin: Pixels,
    area_extent: Pixels,
    frame_extent: Pixels,
    relative_to_area: bool,
) -> Pixels {
    match coordinate {
        FramePosition::Pixels(value) if value < 0 => {
            area_origin + area_extent + px(value as f32) - frame_extent
        }
        FramePosition::Pixels(value) if relative_to_area => area_origin + px(value as f32),
        FramePosition::Pixels(value) => px(value as f32),
        FramePosition::Ratio(ratio) => area_origin + area_extent * ratio as f32,
        FramePosition::FromStart(offset) => area_origin + px(offset as f32),
        FramePosition::FromEnd(offset) => {
            area_origin + area_extent - px(offset as f32) - frame_extent
        }
    }
}

#[cfg(test)]
mod frame_position_coordinate_tests {
    use super::{FramePosition, frame_position_coordinate, frame_position_for_bounds};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn negative_coordinates_place_the_frame_from_the_right_or_bottom_edge() {
        assert_eq!(
            frame_position_coordinate(
                FramePosition::Pixels(-20),
                px(0.0),
                px(1920.0),
                px(500.0),
                false,
            ),
            px(1400.0)
        );
        assert_eq!(
            frame_position_coordinate(
                FramePosition::Pixels(-30),
                px(0.0),
                px(1080.0),
                px(400.0),
                false,
            ),
            px(650.0)
        );
        assert_eq!(
            frame_position_coordinate(
                FramePosition::Pixels(-20),
                px(100.0),
                px(600.0),
                px(200.0),
                true,
            ),
            px(480.0)
        );
        assert_eq!(
            frame_position_coordinate(
                FramePosition::Pixels(20),
                px(100.0),
                px(600.0),
                px(200.0),
                true,
            ),
            px(120.0)
        );
    }

    #[test]
    fn fractional_and_relative_coordinates_use_display_edges() {
        assert_eq!(
            frame_position_coordinate(
                FramePosition::Ratio(0.5),
                px(100.0),
                px(800.0),
                px(200.0),
                false,
            ),
            px(500.0)
        );
        assert_eq!(
            frame_position_coordinate(
                FramePosition::FromStart(60.0),
                px(100.0),
                px(800.0),
                px(200.0),
                false,
            ),
            px(160.0)
        );
        assert_eq!(
            frame_position_coordinate(
                FramePosition::FromEnd(30.0),
                px(100.0),
                px(800.0),
                px(200.0),
                false,
            ),
            px(670.0)
        );
    }

    #[test]
    fn an_unspecified_axis_keeps_the_existing_window_position() {
        let area = Bounds::new(point(px(100.0), px(200.0)), size(px(800.0), px(600.0)));
        assert_eq!(
            frame_position_for_bounds(
                Some(FramePosition::Ratio(0.5)),
                None,
                area,
                size(px(200.0), px(100.0)),
                false,
                point(px(350.0), px(410.0)),
            ),
            point(px(500.0), px(410.0))
        );
    }
}

fn apply_frame_snapshot_bounds(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
    width: usize,
    height: usize,
    width_size: Option<FrameSizeSpec>,
    height_size: Option<FrameSizeSpec>,
    native_viewport_managed: bool,
    viewport_generation: Option<u64>,
    internal_border_width: usize,
    left: Option<FramePosition>,
    top: Option<FramePosition>,
    parent_bounds: Option<Bounds<Pixels>>,
) {
    let font_size_request = if native_viewport_managed {
        None
    } else {
        view.take_frame_font_size_request()
    };
    let size_changed = view.needs_frame_size_update(
        width,
        height,
        font_size_request == Some(true),
    );
    let resize_for_font_change = font_size_request == Some(false);
    let requested_content_size = if width_size.is_some() || height_size.is_some() {
        let (_, _, cell_width, line_height) = view::frame_font_metrics(&view.grid, window);
        let default_size = frame_pixel_size(
            width,
            height,
            &view.grid,
            cell_width,
            line_height,
            internal_border_width,
        );
        let workarea = window.display(cx).map(|display| display.bounds().size);
        let border = px(internal_border_width as f32 * 2.0);
        let desired = size(
            frame_size_dimension(
                width_size,
                default_size.width,
                workarea.map(|size| size.width),
                border,
            ),
            frame_size_dimension(
                height_size,
                default_size.height,
                workarea.map(|size| size.height),
                border,
            ),
        );
        #[cfg(target_os = "macos")]
        let applied = viewport_generation.is_some_and(|generation| {
            view.apply_native_viewport(window, desired, generation, cx)
        });
        #[cfg(not(target_os = "macos"))]
        let applied = {
            let _ = viewport_generation;
            false
        };
        let current = window.viewport_size();
        if applied {
            Some(current)
        } else {
            if (f32::from(current.width) - f32::from(desired.width)).abs() >= 1.0
                || (f32::from(current.height) - f32::from(desired.height)).abs() >= 1.0
            {
                window.resize(desired);
            }
            Some(desired)
        }
    } else if !native_viewport_managed {
        (size_changed || resize_for_font_change).then(|| view.resize_to_cells(width, height, window))
    } else {
        None
    };
    let bounds = window.bounds();
    let edge_relative = [left, top].into_iter().any(|position| match position {
        Some(FramePosition::Pixels(offset)) => offset < 0,
        Some(FramePosition::FromEnd(_)) => true,
        _ => false,
    });
    let expected_content_size = requested_content_size.or_else(|| {
        (edge_relative && !native_viewport_managed)
            .then(|| view.content_size_for_cells(width, height, window))
    });
    let frame_size = expected_content_size.map_or(bounds.size, |requested| {
        let viewport = window.viewport_size();
        let width = requested.width + (bounds.size.width - viewport.width).max(px(0.0));
        let height = requested.height + (bounds.size.height - viewport.height).max(px(0.0));
        #[cfg(target_os = "macos")]
        let (width, height) = (px(f32::from(width).ceil()), px(f32::from(height).ceil()));
        size(width, height)
    });
    let position_changed =
        view.needs_frame_position_update(left, top, parent_bounds.as_ref(), frame_size);
    if position_changed && (left.is_some() || top.is_some()) {
        let (position, display_id) =
            frame_position_in_window(left, top, parent_bounds.as_ref(), frame_size, window, cx);
        let current_display_id = window.display(cx).map(|display| u32::from(display.id()));
        if bounds.origin != position || current_display_id != display_id {
            window.set_position(position, display_id);
        }
    }
}

fn zoom_frame_axes(fullscreen: Option<&str>) -> (bool, bool) {
    match fullscreen {
        Some("maximized") => (true, true),
        Some("fullwidth") => (true, false),
        Some("fullheight") => (false, true),
        _ => (false, false),
    }
}

fn apply_frame_window_state(
    view: &mut EditorView,
    window: &mut Window,
    fullscreen: Option<&str>,
    preserve_frame: bool,
    cx: &mut App,
) {
    #[cfg(target_os = "macos")]
    if fullscreen == Some("fullboth") {
        if view.native_frame_zoom.is_some() {
            apply_native_frame_zoom(window, &mut view.native_frame_zoom, None, false, cx);
        }
    } else if apply_native_frame_zoom(
        window, &mut view.native_frame_zoom, fullscreen, preserve_frame, cx,
    ) {
        return;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (view, preserve_frame);

    match fullscreen {
        Some("maximized") => {
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            if !window.is_maximized() {
                window.zoom_window();
            }
        }
        Some("fullboth") => {
            if window.is_maximized() {
                window.zoom_window();
            }
            if !window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        Some(mode @ ("fullwidth" | "fullheight")) => {
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            if window.is_maximized() {
                window.zoom_window();
            }
            if let Some(display) = window.display(cx).or_else(|| cx.primary_display()) {
                let current_bounds = window.bounds();
                let content_size = window.viewport_size();
                if let Some((bounds, content_size)) = partial_frame_window_geometry(
                    mode,
                    current_bounds,
                    content_size,
                    display.bounds(),
                ) {
                    window.resize(content_size);
                    window.set_position(bounds.origin, Some(u32::from(display.id())));
                }
            }
        }
        _ => {
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
            if window.is_maximized() {
                window.zoom_window();
            }
        }
    }
}

fn partial_frame_window_geometry(
    mode: &str,
    current_bounds: Bounds<Pixels>,
    content_size: Size<Pixels>,
    display_bounds: Bounds<Pixels>,
) -> Option<(Bounds<Pixels>, Size<Pixels>)> {
    let horizontal_chrome =
        (f32::from(current_bounds.size.width) - f32::from(content_size.width)).max(0.0);
    let vertical_chrome =
        (f32::from(current_bounds.size.height) - f32::from(content_size.height)).max(0.0);
    let bounds = match mode {
        "fullwidth" => Bounds::new(
            point(display_bounds.origin.x, current_bounds.origin.y),
            size(display_bounds.size.width, current_bounds.size.height),
        ),
        "fullheight" => Bounds::new(
            point(current_bounds.origin.x, display_bounds.origin.y),
            size(current_bounds.size.width, display_bounds.size.height),
        ),
        _ => return None,
    };
    let content_size = size(
        px((f32::from(bounds.size.width) - horizontal_chrome).max(1.0)),
        px((f32::from(bounds.size.height) - vertical_chrome).max(1.0)),
    );
    Some((bounds, content_size))
}

#[cfg(test)]
mod partial_fullscreen_tests {
    use super::partial_frame_window_geometry;
    use gpui::{Bounds, point, px, size};

    #[test]
    fn fullwidth_expands_only_width_and_preserves_content_height() {
        let current = Bounds::new(point(px(100.0), px(200.0)), size(px(420.0), px(330.0)));
        let display = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));

        assert_eq!(
            partial_frame_window_geometry(
                "fullwidth",
                current,
                size(px(400.0), px(300.0)),
                display
            ),
            Some((
                Bounds::new(point(px(0.0), px(200.0)), size(px(1920.0), px(330.0))),
                size(px(1900.0), px(300.0)),
            ))
        );
    }

    #[test]
    fn fullheight_expands_only_height_and_preserves_content_width() {
        let current = Bounds::new(point(px(100.0), px(200.0)), size(px(420.0), px(330.0)));
        let display = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));

        assert_eq!(
            partial_frame_window_geometry(
                "fullheight",
                current,
                size(px(400.0), px(300.0)),
                display
            ),
            Some((
                Bounds::new(point(px(100.0), px(0.0)), size(px(420.0), px(1080.0))),
                size(px(400.0), px(1050.0)),
            ))
        );
    }

    #[test]
    fn other_modes_do_not_produce_partial_geometry() {
        let current = Bounds::new(point(px(100.0), px(200.0)), size(px(420.0), px(330.0)));
        let display = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));

        assert_eq!(
            partial_frame_window_geometry("fullboth", current, current.size, display),
            None
        );
    }
}

fn native_frame_visibility(window: &Window) -> FrameVisibility {
    native_visibility(window.is_visible(), window.is_minimized())
}

#[cfg(target_os = "macos")]
fn register_power_off_listener(
    event_tx: std::sync::mpsc::Sender<GuiEvent>,
    quit_request: Arc<QuitRequest>,
) {
    let workspace: id = unsafe { msg_send![class!(NSWorkspace), sharedWorkspace] };
    let notification_center: id = unsafe { msg_send![workspace, notificationCenter] };
    let name = unsafe { NSString::alloc(nil).init_str("NSWorkspaceWillPowerOffNotification") };
    let handler = block::ConcreteBlock::new(move |_notification: id| {
        quit_request.request_power_off();
        let _ = event_tx.send(GuiEvent::PowerOff);
    })
    .copy();
    let _: id = unsafe {
        msg_send![notification_center, addObserverForName:name object:nil queue:nil usingBlock:handler]
    };
}

#[cfg(target_os = "macos")]
fn register_system_sleep_listener(event_tx: std::sync::mpsc::Sender<GuiEvent>) {
    let workspace: id = unsafe { msg_send![class!(NSWorkspace), sharedWorkspace] };
    let notification_center: id = unsafe { msg_send![workspace, notificationCenter] };

    let will_sleep_name =
        unsafe { NSString::alloc(nil).init_str("NSWorkspaceWillSleepNotification") };
    let will_sleep_tx = event_tx.clone();
    let will_sleep = block::ConcreteBlock::new(move |_notification: id| {
        let _ = will_sleep_tx.send(GuiEvent::SystemSleep { sleeping: true });
    })
    .copy();
    let _: id = unsafe {
        msg_send![notification_center, addObserverForName:will_sleep_name
            object:nil queue:nil usingBlock:will_sleep]
    };

    let did_wake_name = unsafe { NSString::alloc(nil).init_str("NSWorkspaceDidWakeNotification") };
    let did_wake = block::ConcreteBlock::new(move |_notification: id| {
        let _ = event_tx.send(GuiEvent::SystemSleep { sleeping: false });
    })
    .copy();
    let _: id = unsafe {
        msg_send![notification_center, addObserverForName:did_wake_name
            object:nil queue:nil usingBlock:did_wake]
    };
}

fn raise_frame_window(window: &Window) {
    window.raise_window();
}

fn lower_frame_window(window: &Window) {
    window.lower_window();
}

fn frame_snapshot_visibility(
    frame_id: usize,
    snapshot_visibility: FrameVisibility,
    frame_visibilities: &mut HashMap<usize, FrameVisibility>,
) -> FrameVisibility {
    // Snapshots initialize visibility. Once a frame has a native state or an
    // explicit request, later snapshots can only echo it and may be stale
    // even after a snapshot with the correct state has arrived.
    *frame_visibilities.entry(frame_id).or_insert(snapshot_visibility)
}

fn apply_frame_order(window: &Window, raise: bool) {
    if raise {
        raise_frame_window(window);
    } else {
        lower_frame_window(window);
    }
}

fn request_frame_order<T: Render + 'static>(
    frame_id: usize,
    raise: bool,
    windows: &HashMap<usize, WindowHandle<T>>,
    pending: &mut HashMap<usize, bool>,
    cx: &mut AsyncApp,
) {
    if let Some(handle) = windows.get(&frame_id).copied() {
        pending.remove(&frame_id);
        let _ = handle.update(cx, move |_view, window, _cx| apply_frame_order(window, raise));
    } else {
        pending.insert(frame_id, raise);
    }
}

fn apply_pending_frame_order<T: Render + 'static>(
    frame_id: usize,
    handle: &WindowHandle<T>,
    pending: &mut HashMap<usize, bool>,
    cx: &mut AsyncApp,
) {
    if let Some(raise) = pending.remove(&frame_id) {
        let _ = handle.update(cx, move |_view, window, _cx| apply_frame_order(window, raise));
    }
}

fn set_frame_z_group_window(window: &Window, z_group: Option<&str>, child: bool) {
    #[cfg(target_os = "macos")]
    if let Some(native_window) = appkit_native_window(window) {
        let level = mac_frame_window_level(z_group, child);
        unsafe {
            let _: () = msg_send![native_window, setLevel: level];
            match z_group {
                Some("above") => {
                    let _: () = msg_send![native_window, orderFront: nil];
                }
                Some("below") => {
                    let _: () = msg_send![native_window, orderBack: nil];
                }
                _ => {}
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    match z_group {
        Some("above") => window.set_always_on_top(true),
        Some("below") => {
            window.set_always_on_top(false);
            lower_frame_window(window);
        }
        _ => {
            window.set_always_on_top(false);
            let _ = child;
        }
    }
}

#[cfg(target_os = "macos")]
fn mac_frame_window_level(z_group: Option<&str>, _child: bool) -> NSInteger {
    match z_group {
        Some("above") => 3,
        // Keep `orderFront:` within the below group, behind normal windows.
        Some("below") => -1,
        _ => 0,
    }
}

#[cfg(all(test, target_os = "macos"))]
mod mac_frame_window_level_tests {
    use super::mac_frame_window_level;

    #[test]
    fn child_frames_without_a_z_group_stay_below_modal_panels_and_menus() {
        assert_eq!(mac_frame_window_level(None, true), 0);
        assert_eq!(mac_frame_window_level(None, false), 0);
        assert_eq!(mac_frame_window_level(Some("above"), true), 3);
        assert_eq!(mac_frame_window_level(Some("below"), true), -1);
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn gpui_can_become_key_window(this: &Object, selector: Sel) -> BOOL {
    let associated_key = std::ptr::addr_of!(NO_ACCEPT_FOCUS_ASSOCIATED_KEY).cast();
    let no_accept_focus =
        unsafe { !objc_getAssociatedObject(this as *const Object as id, associated_key).is_null() };
    if no_accept_focus {
        return NO;
    }

    let class = unsafe { object_getClass(this as *const Object) } as usize;
    let original = GPUI_CAN_BECOME_KEY_ORIGINALS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
        .get(&class)
        .copied();
    if let Some(original) = original {
        let original: unsafe extern "C" fn(&Object, Sel) -> BOOL =
            unsafe { std::mem::transmute(original) };
        unsafe { original(this, selector) }
    } else {
        YES
    }
}

#[cfg(target_os = "macos")]
fn install_gpui_no_accept_focus_hooks() {
    // GPUI 0.2.2 overrides canBecomeKeyWindow to always return YES. Preserve
    // that implementation for ordinary windows, and gate only the GPUI
    // window instances carrying Remacs' no-accept-focus frame parameter.
    let originals = GPUI_CAN_BECOME_KEY_ORIGINALS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut originals = originals.lock().unwrap();
    for class_name in ["GPUIWindow", "GPUIPanel"] {
        let Some(class) = Class::get(class_name) else {
            continue;
        };
        let class = class as *const Class;
        let class_id = class as usize;
        if originals.contains_key(&class_id) {
            continue;
        }
        let method = unsafe { class_getInstanceMethod(class, sel!(canBecomeKeyWindow)) };
        if method.is_null() {
            continue;
        }
        let implementation: unsafe extern "C" fn(&Object, Sel) -> BOOL = gpui_can_become_key_window;
        let implementation: Imp = unsafe { std::mem::transmute(implementation) };
        let original = unsafe { method_setImplementation(method as *mut Method, implementation) };
        originals.insert(class_id, original as usize);
    }
}

#[cfg(target_os = "macos")]
fn set_native_no_accept_focus(window: &Window, no_accept_focus: bool) {
    let Some(native_window) = appkit_native_window(window) else {
        return;
    };
    install_gpui_no_accept_focus_hooks();
    let associated_key = std::ptr::addr_of!(NO_ACCEPT_FOCUS_ASSOCIATED_KEY).cast();
    let marker = if no_accept_focus {
        class!(NSObject) as *const Class as *mut Object
    } else {
        nil
    };
    unsafe {
        objc_setAssociatedObject(native_window, associated_key, marker, 0);
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn set_native_no_accept_focus(_window: &Window, _no_accept_focus: bool) {}

fn update_native_skip_taskbar(window: &Window, skip_taskbar: bool) {
    if let Err(error) = set_native_skip_taskbar(window, skip_taskbar) {
        eprintln!("remacs: failed to set skip-taskbar: {error}");
    }
}

fn update_native_sticky(window: &Window, sticky: bool) {
    if let Err(error) = set_native_sticky(window, sticky) {
        eprintln!("remacs: failed to set sticky: {error}");
    }
}

fn update_native_shaded(window: &Window, shaded: bool) {
    if let Err(error) = set_native_shaded(window, shaded) {
        eprintln!("remacs: failed to set shaded: {error}");
    }
}

fn update_native_minimum_size(window: &Window, minimum_size: Option<Size<Pixels>>) {
    window.set_minimum_size(minimum_size);
}

#[cfg(target_os = "macos")]
fn set_native_sticky(window: &Window, sticky: bool) -> Result<(), String> {
    let Some(native_window) = appkit_native_window(window) else {
        return Err("native frame window is unavailable".to_owned());
    };
    const CAN_JOIN_ALL_SPACES: usize = 1 << 0;
    let behavior: usize = unsafe { msg_send![native_window, collectionBehavior] };
    let behavior = if sticky {
        behavior | CAN_JOIN_ALL_SPACES
    } else {
        behavior & !CAN_JOIN_ALL_SPACES
    };
    unsafe {
        let _: () = msg_send![native_window, setCollectionBehavior: behavior];
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn set_native_skip_taskbar(window: &Window, skip_taskbar: bool) -> Result<(), String> {
    update_native_window_ex_style(window, Some(skip_taskbar), None, None)
}

#[cfg(target_os = "windows")]
fn update_native_window_ex_style(
    window: &Window,
    skip_taskbar: Option<bool>,
    no_accept_focus: Option<bool>,
    undecorated: Option<bool>,
) -> Result<(), String> {
    use raw_window_handle::RawWindowHandle;

    const GWL_STYLE: i32 = -16;
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: i32 = 0x0000_0080;
    const WS_EX_APPWINDOW: i32 = 0x0004_0000;
    const WS_EX_NOACTIVATE: i32 = 0x0800_0000;
    const WS_CAPTION: i32 = 0x00C0_0000;
    const WS_THICKFRAME: i32 = 0x0004_0000;
    const WS_SYSMENU: i32 = 0x0008_0000;
    const WS_MINIMIZEBOX: i32 = 0x0002_0000;
    const WS_MAXIMIZEBOX: i32 = 0x0001_0000;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;

    let handle = raw_window_handle::HasWindowHandle::window_handle(window)
        .map_err(|error| error.to_string())?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Ok(());
    };
    let hwnd = handle.hwnd.get() as *mut std::ffi::c_void;
    let hwnd_id = handle.hwnd.get();
    let current_style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
    let current_ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
    let (target_style, target_ex_style) = {
        let mut styles = ORIGINAL_WINDOW_EX_STYLES
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap();
        if !styles.contains_key(&hwnd_id)
            && !skip_taskbar.unwrap_or(false)
            && !no_accept_focus.unwrap_or(false)
            && !undecorated.unwrap_or(false)
        {
            return Ok(());
        }
        let state = styles.entry(hwnd_id).or_insert(NativeWindowExStyleOverrides {
            original_ex_style: current_ex_style,
            original_style: current_style,
            skip_taskbar: false,
            no_accept_focus: false,
            undecorated: false,
        });
        if let Some(skip_taskbar) = skip_taskbar {
            state.skip_taskbar = skip_taskbar;
        }
        if let Some(no_accept_focus) = no_accept_focus {
            state.no_accept_focus = no_accept_focus;
        }
        if let Some(undecorated) = undecorated {
            state.undecorated = undecorated;
        }
        let mut target_ex_style = state.original_ex_style;
        let mut target_style = state.original_style;
        if state.skip_taskbar {
            target_ex_style = (target_ex_style | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
        }
        if state.no_accept_focus {
            target_ex_style |= WS_EX_NOACTIVATE;
        }
        if state.undecorated {
            target_style &= !(WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX);
        }
        if !state.skip_taskbar && !state.no_accept_focus && !state.undecorated {
            styles.remove(&hwnd_id);
        }
        (target_style, target_ex_style)
    };
    if target_style != current_style || target_ex_style != current_ex_style {
        unsafe {
            SetWindowLongW(hwnd, GWL_STYLE, target_style);
            SetWindowLongW(hwnd, GWL_EXSTYLE, target_ex_style);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn set_native_no_accept_focus(window: &Window, no_accept_focus: bool) {
    if let Err(error) = update_native_window_ex_style(window, None, Some(no_accept_focus), None) {
        eprintln!("remacs: failed to set no-accept-focus: {error}");
    }
}

#[cfg(target_os = "windows")]
fn set_native_undecorated(window: &Window, undecorated: bool) {
    if let Err(error) = update_native_window_ex_style(window, None, None, Some(undecorated)) {
        eprintln!("remacs: failed to set undecorated frame: {error}");
    }
}

#[cfg(not(target_os = "windows"))]
fn set_native_undecorated(_window: &Window, _undecorated: bool) {}

#[cfg(target_os = "linux")]
struct XcbWindowContext {
    connection: xcb::Connection,
    root: xcb::x::Window,
    window: xcb::x::Window,
}

#[cfg(target_os = "linux")]
fn xcb_window_context(window: &Window) -> Result<Option<XcbWindowContext>, String> {
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

    let display = window.display_handle().map_err(|error| error.to_string())?;
    let RawDisplayHandle::Xcb(display) = display.as_raw() else {
        // XCB requests are only available for the X11 display backend.
        return Ok(None);
    };
    let Some(raw_connection) = display.connection else {
        return Ok(None);
    };
    let handle = window.window_handle().map_err(|error| error.to_string())?;
    let RawWindowHandle::Xcb(handle) = handle.as_raw() else {
        return Ok(None);
    };
    let connection = unsafe {
        xcb::Connection::from_raw_conn_and_extensions_no_drop(
            raw_connection.as_ptr().cast(),
            &[],
            &[],
        )
    };
    let screen_index =
        usize::try_from(display.screen).map_err(|_| "invalid X11 screen number".to_owned())?;
    let root = connection
        .get_setup()
        .roots()
        .nth(screen_index)
        .ok_or_else(|| "X11 screen is unavailable".to_owned())?
        .root();
    Ok(Some(XcbWindowContext {
        connection,
        root,
        window: xcb::x::Window::new(handle.window.get()),
    }))
}

#[cfg(target_os = "linux")]
fn set_native_no_accept_focus(window: &Window, no_accept_focus: bool) {
    use xcb::Xid;

    let result = (|| -> Result<(), String> {
        let Some(context) = xcb_window_context(window)? else {
            // Wayland does not expose a client request to make a toplevel
            // ignore pointer focus. X11 honors the ICCCM WM_HINTS input flag.
            return Ok(());
        };
        const INPUT_HINT: u32 = 1;
        const WM_HINTS_WORDS: usize = 9;
        let wm_hints = xcb::x::Atom::new(35);
        let window_id = context.window.resource_id();
        let mut originals = ORIGINAL_X11_WM_HINTS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap();

        if no_accept_focus {
            let original = if let Some(original) = originals.get(&window_id) {
                original.clone()
            } else {
                let cookie = context.connection.send_request(&xcb::x::GetProperty {
                    delete: false,
                    window: context.window,
                    property: wm_hints,
                    r#type: wm_hints,
                    long_offset: 0,
                    long_length: WM_HINTS_WORDS as u32,
                });
                let value = context
                    .connection
                    .wait_for_reply(cookie)
                    .map_err(|error| error.to_string())?
                    .value::<u32>()
                    .collect::<Vec<_>>();
                let original = (!value.is_empty()).then_some(value);
                originals.insert(window_id, original.clone());
                original
            };
            let mut hints = original.unwrap_or_default();
            hints.resize(WM_HINTS_WORDS, 0);
            hints[0] |= INPUT_HINT;
            hints[1] = 0;
            let cookie = context
                .connection
                .send_request_checked(&xcb::x::ChangeProperty {
                    mode: xcb::x::PropMode::Replace,
                    window: context.window,
                    property: wm_hints,
                    r#type: wm_hints,
                    data: &hints,
                });
            context
                .connection
                .check_request(cookie)
                .map_err(|error| error.to_string())?;
        } else if let Some(original) = originals.remove(&window_id) {
            if let Some(hints) = original {
                let cookie = context
                    .connection
                    .send_request_checked(&xcb::x::ChangeProperty {
                        mode: xcb::x::PropMode::Replace,
                        window: context.window,
                        property: wm_hints,
                        r#type: wm_hints,
                        data: &hints,
                    });
                context
                    .connection
                    .check_request(cookie)
                    .map_err(|error| error.to_string())?;
            } else {
                let cookie = context.connection.send_request_checked(&xcb::x::DeleteProperty {
                    window: context.window,
                    property: wm_hints,
                });
                context
                    .connection
                    .check_request(cookie)
                    .map_err(|error| error.to_string())?;
            }
        }
        context
            .connection
            .flush()
            .map_err(|error| error.to_string())
    })();
    if let Err(error) = result {
        eprintln!("remacs: failed to set no-accept-focus: {error}");
    }
}

#[cfg(target_os = "linux")]
fn xcb_intern_atom(
    connection: &xcb::Connection,
    name: &'static [u8],
) -> Result<xcb::x::Atom, String> {
    let cookie = connection.send_request(&xcb::x::InternAtom {
        only_if_exists: false,
        name,
    });
    connection
        .wait_for_reply(cookie)
        .map(|reply| reply.atom())
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "linux")]
fn xcb_send_client_message(
    context: &XcbWindowContext,
    message_type: xcb::x::Atom,
    data: [u32; 5],
) -> Result<(), String> {
    let event = xcb::x::ClientMessageEvent::new(
        context.window,
        message_type,
        xcb::x::ClientMessageData::Data32(data),
    );
    let cookie = context.connection.send_request_checked(&xcb::x::SendEvent {
        propagate: false,
        destination: xcb::x::SendEventDest::Window(context.root),
        event_mask: xcb::x::EventMask::SUBSTRUCTURE_REDIRECT
            | xcb::x::EventMask::SUBSTRUCTURE_NOTIFY,
        event: &event,
    });
    context
        .connection
        .check_request(cookie)
        .map_err(|error| error.to_string())?;
    context
        .connection
        .flush()
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "linux")]
fn set_native_skip_taskbar(window: &Window, skip_taskbar: bool) -> Result<(), String> {
    use xcb::Xid;

    let Some(context) = xcb_window_context(window)? else {
        return Ok(());
    };
    let net_wm_state = xcb_intern_atom(&context.connection, b"_NET_WM_STATE")?;
    let skip_taskbar_atom = xcb_intern_atom(&context.connection, b"_NET_WM_STATE_SKIP_TASKBAR")?;
    // Keep the taskbar hint independent from the workspace pager hint.
    let data = [
        if skip_taskbar { 1 } else { 0 },
        skip_taskbar_atom.resource_id(),
        0,
        1,
        0,
    ];
    xcb_send_client_message(&context, net_wm_state, data)
}

#[cfg(target_os = "linux")]
fn set_native_sticky(window: &Window, sticky: bool) -> Result<(), String> {
    use xcb::Xid;

    let Some(context) = xcb_window_context(window)? else {
        return Ok(());
    };
    // EWMH sticky state pins a window to the viewport, while the desktop
    // property places it on every virtual desktop.
    let net_wm_state = xcb_intern_atom(&context.connection, b"_NET_WM_STATE")?;
    let sticky_atom = xcb_intern_atom(&context.connection, b"_NET_WM_STATE_STICKY")?;
    xcb_send_client_message(
        &context,
        net_wm_state,
        [
            if sticky { 1 } else { 0 },
            sticky_atom.resource_id(),
            0,
            1,
            0,
        ],
    )?;

    let net_wm_desktop = xcb_intern_atom(&context.connection, b"_NET_WM_DESKTOP")?;
    let desktop = if sticky {
        u32::MAX
    } else {
        let current_desktop = xcb_intern_atom(&context.connection, b"_NET_CURRENT_DESKTOP")?;
        let cookie = context.connection.send_request(&xcb::x::GetProperty {
            delete: false,
            window: context.root,
            property: current_desktop,
            r#type: xcb::x::ATOM_CARDINAL,
            long_offset: 0,
            long_length: 1,
        });
        context
            .connection
            .wait_for_reply(cookie)
            .map_err(|error| error.to_string())?
            .value::<u32>()
            .next()
            .unwrap_or(0)
    };
    xcb_send_client_message(&context, net_wm_desktop, [desktop, 1, 0, 0, 0])
}

#[cfg(target_os = "linux")]
fn set_native_shaded(window: &Window, shaded: bool) -> Result<(), String> {
    use xcb::Xid;

    let Some(context) = xcb_window_context(window)? else {
        return Ok(());
    };
    let net_wm_state = xcb_intern_atom(&context.connection, b"_NET_WM_STATE")?;
    let shaded_atom = xcb_intern_atom(&context.connection, b"_NET_WM_STATE_SHADED")?;
    xcb_send_client_message(
        &context,
        net_wm_state,
        [
            if shaded { 1 } else { 0 },
            shaded_atom.resource_id(),
            0,
            1,
            0,
        ],
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn set_native_sticky(_window: &Window, _sticky: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn set_native_shaded(_window: &Window, _shaded: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn set_native_skip_taskbar(_window: &Window, _skip_taskbar: bool) -> Result<(), String> {
    // macOS has a per-application Dock item rather than a per-window taskbar item.
    Ok(())
}

#[cfg(target_os = "macos")]
fn appkit_native_view(window: &Window) -> Option<id> {
    let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
    let raw_window_handle::RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    let view = handle.ns_view.as_ptr() as id;
    (!view.is_null()).then_some(view)
}

#[cfg(target_os = "macos")]
fn appkit_native_window(window: &Window) -> Option<id> {
    let view = appkit_native_view(window)?;
    unsafe {
        let native_window: id = msg_send![view, window];
        (!native_window.is_null()).then_some(native_window)
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
struct NativeFrameZoom {
    unzoomed: NSRect,
    axes: (bool, bool),
}

#[cfg(target_os = "macos")]
fn apply_native_frame_zoom(
    window: &mut Window,
    zoom: &mut Option<NativeFrameZoom>,
    fullscreen: Option<&str>,
    preserve_frame: bool,
    cx: &mut App,
) -> bool {
    let axes = zoom_frame_axes(fullscreen);
    if preserve_frame {
        *zoom = zoom.filter(|_| axes != (false, false)).map(|state| NativeFrameZoom {
            axes,
            ..state
        });
        return true;
    }
    if window.is_fullscreen() || zoom.is_none() && axes == (false, false) {
        return false;
    }
    if zoom.is_none() && axes == (true, true) && window.is_maximized() {
        // The native window may already have zoomed before the Lisp parameter changed.
        return true;
    }
    let Some(native) = appkit_native_window(window) else {
        return false;
    };
    unsafe {
        let mut screen: id = msg_send![native, screen];
        if screen == nil {
            screen = msg_send![class!(NSScreen), mainScreen];
        }
        if screen == nil {
            return false;
        }
        let workarea: NSRect = msg_send![screen, visibleFrame];
        let mut target: NSRect = msg_send![native, frame];
        let NativeFrameZoom { mut unzoomed, axes: previous } = zoom.unwrap_or(NativeFrameZoom {
            unzoomed: target,
            axes: (false, false),
        });
        if !previous.0 {
            unzoomed.origin.x = target.origin.x;
            unzoomed.size.width = target.size.width;
        }
        if !previous.1 {
            unzoomed.origin.y = target.origin.y;
            unzoomed.size.height = target.size.height;
        }
        let horizontal = if axes.0 { workarea } else { unzoomed };
        let vertical = if axes.1 { workarea } else { unzoomed };
        target.origin = NSPoint::new(horizontal.origin.x, vertical.origin.y);
        target.size = NSSize::new(horizontal.size.width, vertical.size.height);
        *zoom = (axes != (false, false)).then_some(NativeFrameZoom { axes, unzoomed });
        set_native_frame_rect(native, target);
    }
    window.refresh_native_bounds(cx);
    true
}

#[cfg(target_os = "macos")]
fn resize_native_frame_viewport(window: &mut Window, size: Size<Pixels>, cx: &mut App) -> bool {
    let Some(native) = appkit_native_window(window) else {
        return false;
    };
    unsafe {
        let current: NSRect = msg_send![native, frame];
        let content = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(size.width.to_f64(), size.height.to_f64()),
        );
        let mut target: NSRect = msg_send![native, frameRectForContentRect: content];
        // Changing the size alone keeps the top-left corner in place.
        target.origin.x = current.origin.x;
        target.origin.y = current.origin.y + current.size.height - target.size.height;
        set_native_frame_rect(native, target);
    }
    window.refresh_native_bounds(cx);
    true
}

#[cfg(target_os = "macos")]
fn set_native_frame_rect(native: id, target: NSRect) {
    unsafe {
        // AppKit uses the interactive increments when it constrains a
        // frame to a screen. Programmatic requests use exact pixel units.
        let increments: NSSize = msg_send![native, contentResizeIncrements];
        let use_pixel_increments = increments.width != 1.0 || increments.height != 1.0;
        if use_pixel_increments {
            let _: () = msg_send![native, setContentResizeIncrements:NSSize::new(1.0, 1.0)];
        }
        let _: () = msg_send![native, setFrame:target display:NO];
        if use_pixel_increments {
            let _: () = msg_send![native, setContentResizeIncrements:increments];
        }
    }
}

#[cfg(target_os = "macos")]
fn show_native_share_picker(
    window: &Window,
    items: &[String],
    anchor: Option<(f32, f32, f32)>,
) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    let view = appkit_native_view(window)
        .ok_or_else(|| "native frame view is unavailable".to_owned())?;
    let bounds: NSRect = unsafe { msg_send![view, bounds] };
    let flipped: objc::runtime::BOOL = unsafe { msg_send![view, isFlipped] };
    if view == nil {
        return Err("native frame view is unavailable".to_owned());
    }
    window.activate_window();

    let file_manager: id = unsafe { msg_send![class!(NSFileManager), defaultManager] };
    let mut share_items = Vec::with_capacity(items.len());
    for item in items {
        let ns_item: id = unsafe { NSString::alloc(nil).init_str(item) };
        let ns_item: id = unsafe { msg_send![ns_item, autorelease] };
        let exists: objc::runtime::BOOL =
            unsafe { msg_send![file_manager, fileExistsAtPath: ns_item] };
        let share_item = if exists == YES {
            let url: id = unsafe { msg_send![class!(NSURL), fileURLWithPath: ns_item] };
            if url == nil {
                return Err(format!("unable to create a file URL for {item:?}"));
            }
            url
        } else {
            ns_item
        };
        share_items.push(share_item);
    }
    let share_items = unsafe { NSArray::arrayWithObjects(nil, &share_items) };
    if share_items == nil {
        return Err("unable to create sharing items".to_owned());
    }

    let rect = anchor.map_or_else(
        || NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
        |(x, y, height)| {
            let y = if flipped == YES {
                y
            } else {
                (bounds.size.height as f32) - y - height
            };
            NSRect::new(
                NSPoint::new(x as f64, y as f64),
                NSSize::new(2.0, height.max(2.0) as f64),
            )
        },
    );
    unsafe {
        let picker: id = msg_send![class!(NSSharingServicePicker), alloc];
        let picker: id = msg_send![picker, initWithItems: share_items];
        if picker == nil {
            return Err("unable to create the macOS sharing picker".to_owned());
        }
        let _: () = msg_send![
            picker,
            showRelativeToRect: rect
            ofView: view
            preferredEdge: 3usize
        ];
        let _: id = msg_send![picker, autorelease];
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn show_native_share_picker(
    _window: &Window,
    _items: &[String],
    _anchor: Option<(f32, f32, f32)>,
) -> Result<(), String> {
    Err("the macOS sharing picker is unavailable".to_owned())
}

fn show_native_color_panel(window: Option<&Window>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(window) = window {
            appkit_native_window(window)
                .ok_or_else(|| "native frame window is unavailable".to_owned())?;
            window.activate_window();
        }
        unsafe {
            let panel: id = msg_send![class!(NSColorPanel), sharedColorPanel];
            if panel.is_null() {
                return Err("NSColorPanel could not be created".to_owned());
            }
            let _: () = msg_send![panel, makeKeyAndOrderFront: nil];
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        Err("NS color panel is available only on macOS".to_owned())
    }
}

#[cfg(target_os = "macos")]
static FONT_PANEL_RESULT: Mutex<Option<Option<FontSelection>>> = Mutex::new(None);
#[cfg(target_os = "macos")]
static FONT_PANEL_RESPONDER_CLASS: OnceLock<usize> = OnceLock::new();

#[cfg(target_os = "macos")]
fn font_panel_responder_class() -> &'static Class {
    // NSFontManager sends changeFont: through the first-responder chain.
    let class = *FONT_PANEL_RESPONDER_CLASS.get_or_init(|| {
        let mut declaration = ClassDecl::new("RemacsFontPanelResponder", class!(NSView))
            .expect("RemacsFontPanelResponder must be registered once");
        unsafe {
            declaration.add_method(
                sel!(acceptsFirstResponder),
                font_panel_accepts_first_responder as extern "C" fn(&Object, Sel) -> BOOL,
            );
            declaration.add_method(
                sel!(changeFont:),
                font_panel_change_font as extern "C" fn(&Object, Sel, id),
            );
            declaration.add_method(
                sel!(windowWillClose:),
                font_panel_window_will_close as extern "C" fn(&Object, Sel, id),
            );
        }
        declaration.register() as *const Class as usize
    });
    unsafe { &*(class as *const Class) }
}

#[cfg(target_os = "macos")]
extern "C" fn font_panel_accepts_first_responder(_this: &Object, _cmd: Sel) -> BOOL {
    YES
}

#[cfg(target_os = "macos")]
extern "C" fn font_panel_change_font(_this: &Object, _cmd: Sel, sender: id) {
    use std::ffi::CStr;

    let result = if sender == nil {
        None
    } else {
        unsafe {
            let selected: id = msg_send![sender, selectedFont];
            let converted: id = msg_send![sender, convertFont: selected];
            let family: id = msg_send![converted, familyName];
            if family == nil {
                None
            } else {
                let bytes = NSString::UTF8String(family);
                (!bytes.is_null()).then(|| {
                    let traits: usize = msg_send![sender, traitsOfFont: converted];
                    let native_weight: isize = msg_send![sender, weightOfFont: converted];
                    let weight = if traits & 0x2 != 0 {
                        700
                    } else {
                        match native_weight {
                            ..=1 => 100,
                            2 => 200,
                            3 => 300,
                            4..=5 => 400,
                            6 => 500,
                            7 => 600,
                            8 => 700,
                            9 => 800,
                            _ => 900,
                        }
                    };
                    let slant = if traits & 0x1 != 0 {
                        "italic"
                    } else {
                        "normal"
                    };
                    let width = if traits & 0x10 != 0 {
                        "narrow"
                    } else if traits & 0x40 != 0 {
                        "condensed"
                    } else if traits & 0x20 != 0 {
                        "expanded"
                    } else {
                        "normal"
                    };
                    let size: f64 = msg_send![converted, pointSize];
                    FontSelection {
                        family: CStr::from_ptr(bytes).to_string_lossy().into_owned(),
                        size,
                        weight,
                        slant: slant.to_owned(),
                        width: width.to_owned(),
                    }
                })
            }
        }
    };
    let mut selection = FONT_PANEL_RESULT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *selection = Some(result);
}

#[cfg(target_os = "macos")]
extern "C" fn font_panel_window_will_close(_this: &Object, _cmd: Sel, _notification: id) {
    let mut selection = FONT_PANEL_RESULT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if selection.is_none() {
        *selection = Some(None);
    }
    drop(selection);
    unsafe {
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, stopModalWithCode: 0_isize];
    }
}

#[cfg(target_os = "macos")]
fn show_native_font_panel(
    window: &Window,
    current: &FontSelection,
    activate_frame: bool,
) -> Result<Option<FontSelection>, String> {
    // The modal AppKit loop keeps the native Font panel responsive while the
    // logic thread waits for x-select-font to return.
    let native_window = appkit_native_window(window)
        .ok_or_else(|| "native frame window is unavailable".to_owned())?;
    if activate_frame {
        window.activate_window();
    }
    let app: id = unsafe { msg_send![class!(NSApplication), sharedApplication] };
    let manager: id = unsafe { msg_send![class!(NSFontManager), sharedFontManager] };
    let panel: id = unsafe { msg_send![class!(NSFontPanel), sharedFontPanel] };
    if manager == nil || panel == nil {
        return Err("NSFontPanel could not be created".to_owned());
    }

    let font_name: id =
        unsafe { msg_send![NSString::alloc(nil).init_str(&current.family), autorelease] };
    let traits = (if current.slant == "italic" || current.slant == "oblique" {
        0x1usize
    } else {
        0
    }) | (if current.weight >= 700 { 0x2usize } else { 0 })
        | match current.width.as_str() {
            "narrow" => 0x10usize,
            "expanded" => 0x20usize,
            "condensed" => 0x40usize,
            _ => 0,
        };
    let panel_weight: isize = match current.weight {
        0..=200 => 1,
        201..=300 => 3,
        301..=400 => 5,
        401..=500 => 6,
        501..=600 => 7,
        601..=700 => 9,
        701..=800 => 11,
        _ => 13,
    };
    let initial_font: id = unsafe {
        msg_send![
            manager,
            fontWithFamily: font_name
            traits: traits
            weight: panel_weight
            size: current.size
        ]
    };
    if initial_font != nil {
        unsafe {
            let _: () = msg_send![manager, setSelectedFont: initial_font isMultiple: NO];
        }
    }
    unsafe {
        let _: () = msg_send![manager, setAction: sel!(changeFont:)];
        let _: () = msg_send![panel, setWorksWhenModal: YES];
    }

    let responder_class = font_panel_responder_class();
    let responder: id = unsafe { msg_send![responder_class, alloc] };
    let responder: id = unsafe {
        msg_send![responder, initWithFrame: NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(1.0, 1.0),
        )]
    };
    let content: id = unsafe { msg_send![panel, contentView] };
    let previous_first_responder: id = unsafe { msg_send![panel, firstResponder] };
    unsafe {
        let _: () = msg_send![responder, setAlphaValue: 0.0_f64];
        let _: () = msg_send![content, addSubview: responder];
        let _: () = msg_send![panel, setDelegate: responder];
        let _: BOOL = msg_send![panel, makeFirstResponder: responder];
    }
    *FONT_PANEL_RESULT
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = None;
    unsafe {
        let _: () = msg_send![panel, makeKeyAndOrderFront: native_window];
        let _: NSInteger = msg_send![app, runModalForWindow: panel];
        let _: () = msg_send![panel, orderOut: nil];
        let _: () = msg_send![panel, setDelegate: nil];
        let _: BOOL = msg_send![panel, makeFirstResponder: previous_first_responder];
        let _: () = msg_send![responder, removeFromSuperview];
        let _: id = msg_send![responder, autorelease];
    }
    Ok(FONT_PANEL_RESULT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .flatten())
}

fn show_native_character_palette(window: &Window) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        window.activate_window();
        unsafe {
            let app: id = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![app, orderFrontCharacterPalette: nil];
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        Err("Character Viewer is available only on macOS".to_owned())
    }
}

#[cfg(target_os = "macos")]
fn unhide_native_application() {
    unsafe {
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, unhide: app];
    }
}

fn ring_native_bell() {
    #[cfg(target_os = "macos")]
    unsafe {
        NSBeep();
    }
    #[cfg(target_os = "windows")]
    unsafe {
        let _ = MessageBeep(0);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        use std::io::Write;
        let _ = std::io::stderr().write_all(b"\x07");
    }
}

#[cfg(target_os = "macos")]
fn show_native_about_panel(version: &str) -> Result<(), String> {
    unsafe {
        let options: id = msg_send![class!(NSMutableDictionary), dictionary];
        let name_key: id = msg_send![
            NSString::alloc(nil).init_str("ApplicationName"),
            autorelease
        ];
        let name: id = msg_send![NSString::alloc(nil).init_str("Remacs"), autorelease];
        let version_key: id = msg_send![NSString::alloc(nil).init_str("Version"), autorelease];
        let version_value: id = msg_send![NSString::alloc(nil).init_str(version), autorelease];
        let app_version_key: id = msg_send![
            NSString::alloc(nil).init_str("ApplicationVersion"),
            autorelease
        ];
        let app_version: id = msg_send![NSString::alloc(nil).init_str(version), autorelease];
        let _: () = msg_send![options, setObject: name forKey: name_key];
        let _: () = msg_send![options, setObject: version_value forKey: version_key];
        let _: () = msg_send![options, setObject: app_version forKey: app_version_key];
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, orderFrontStandardAboutPanelWithOptions: options];
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn show_native_about_panel(_version: &str) -> Result<(), String> {
    Err("The native About panel is available only on macOS".to_owned())
}

#[cfg(test)]
use keys::{command_keystroke, keystroke_to_code};
#[cfg(test)]
use logic::{ChanIo, start_logic, start_logic_with_dump_for_test};
#[cfg(test)]
use view::build_editor_view;
#[cfg(test)]
mod minimum_tests;
#[cfg(test)]
mod tests;
