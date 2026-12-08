//! AppKit hosts WebKit in the editor window. All Cocoa objects live on the main thread.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::{OnceLock, mpsc::Sender};

use crate::logic::GuiEvent;
use block::{Block, ConcreteBlock, RcBlock};
use cocoa::appkit::{NSEventModifierFlags as Modifiers, NSEventType, NSModalResponse, NSOpenPanel};
use cocoa::base::{id, nil};
use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};
use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    runtime::{BOOL, Class, Object, Sel, YES},
    sel, sel_impl,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remacs_runtime::frontend::xwidget::{
    XwidgetKey, XwidgetNotice, XwidgetOperation as Op, XwidgetReply as Reply,
    XwidgetScriptValue as Script, XwidgetSearch, XwidgetStatus,
};

// Reference an exported symbol because the remaining API is looked up by class name.
#[link(name = "WebKit", kind = "framework")]
unsafe extern "C" {
    static WKErrorDomain: id;
}

thread_local! {
    static WIDGETS: RefCell<HashMap<u64, WebView>> = RefCell::new(HashMap::new());
}

struct WebView {
    view: id,
    clip: id,
    delegate: id,
    events: Sender<GuiEvent>,
    owner: Option<(usize, usize)>,
    geometry: [i128; 6],
    search: Option<XwidgetSearch>,
}

impl Drop for WebView {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![self.view, setNavigationDelegate: nil];
            let _: () = msg_send![self.view, setUIDelegate: nil];
            let _: () = msg_send![self.view, stopLoading];
            let _: () = msg_send![self.clip, removeFromSuperview];
            let _: () = msg_send![self.view, removeFromSuperview];
            let _: () = msg_send![self.delegate, release];
            let _: () = msg_send![self.view, release];
            let _: () = msg_send![self.clip, release];
        }
    }
}

struct DelegateState {
    widget: u64,
    events: Sender<GuiEvent>,
    sandboxed_urls: RefCell<HashSet<String>>,
    scripts_blocked: Cell<bool>,
}

fn delegate_state(delegate: &Object) -> &DelegateState {
    // The delegate owns this allocation until its dealloc method.
    unsafe { &*(*delegate.get_ivar::<usize>("remacsState") as *const DelegateState) }
}

fn navigation(delegate: &Object, stage: &'static str) {
    let state = delegate_state(delegate);
    let _ = state
        .events
        .send(GuiEvent::Xwidget(XwidgetNotice::LoadChanged {
            widget: state.widget,
            stage,
        }));
}

extern "C" fn started(delegate: &Object, _: Sel, _: id, _: id) {
    navigation(delegate, "load-started");
}

extern "C" fn committed(delegate: &Object, _: Sel, view: id, _: id) {
    let state = delegate_state(delegate);
    let url = unsafe { document_url(msg_send![view, URL]) };
    state
        .scripts_blocked
        .set(state.sandboxed_urls.borrow().contains(&url));
    navigation(delegate, "load-committed");
}

extern "C" fn redirected(delegate: &Object, _: Sel, _: id, _: id) {
    navigation(delegate, "load-redirected");
}

extern "C" fn finished(delegate: &Object, _: Sel, _: id, _: id) {
    navigation(delegate, "load-finished");
}

extern "C" fn failed(delegate: &Object, _: Sel, _: id, _: id, _: id) {
    navigation(delegate, "load-finished");
}

extern "C" fn open_target(_: &Object, _: Sel, view: id, _: id, action: id, _: id) -> id {
    unsafe {
        let frame: id = msg_send![action, targetFrame];
        // A link targeting a new window has no targetFrame. objc's
        // msg_send! constructs a Rust reference to its receiver.
        let main_frame: BOOL = if frame == nil {
            BOOL::from(false)
        } else {
            msg_send![frame, isMainFrame]
        };
        if main_frame != YES {
            let request: id = msg_send![action, request];
            let _: id = msg_send![view, loadRequest: request];
        }
    }
    // GNU's Cocoa frontend keeps new navigation targets in the same view.
    nil
}

extern "C" fn choose_upload(_: &Object, _: Sel, view: id, parameters: id, _: id, handler: id) {
    unsafe {
        let window: id = msg_send![view, window];
        let handler = handler.cast::<Block<(id,), ()>>();
        if window == nil {
            (*handler).call((nil,));
            return;
        }

        let handler = RcBlock::copy(handler);
        let supports_directories: BOOL =
            msg_send![parameters, respondsToSelector: sel!(allowsDirectories)];
        let directories = if supports_directories == YES {
            msg_send![parameters, allowsDirectories]
        } else {
            BOOL::from(false)
        };
        let multiple: BOOL = msg_send![parameters, allowsMultipleSelection];
        let panel = NSOpenPanel::openPanel(nil);
        panel.setCanChooseDirectories_(directories);
        panel.setCanChooseFiles_(BOOL::from(directories != YES));
        panel.setAllowsMultipleSelection_(multiple);
        let finished = ConcreteBlock::new(move |response: NSModalResponse| {
            let urls = if response == NSModalResponse::NSModalResponseOk {
                panel.URLs()
            } else {
                nil
            };
            handler.call((urls,));
        })
        .copy();
        let _: () =
            msg_send![panel, beginSheetModalForWindow: window completionHandler: &*finished];
    }
}

unsafe fn response_header(response: id, name: &str) -> String {
    unsafe {
        let header_fields: id = msg_send![response, allHeaderFields];
        if header_fields == nil {
            return String::new();
        }
        let keys: id = msg_send![header_fields, keyEnumerator];
        loop {
            let key: id = msg_send![keys, nextObject];
            if key == nil {
                return String::new();
            }
            if utf8(key).eq_ignore_ascii_case(name) {
                return utf8(msg_send![header_fields, objectForKey: key]);
            }
        }
    }
}

fn sandbox_blocks_scripts(header: &str) -> bool {
    header.split(',').any(|policy| {
        policy
            .split(';')
            .find_map(|directive| {
                let mut words = directive.split_ascii_whitespace();
                words
                    .next()?
                    .eq_ignore_ascii_case("sandbox")
                    .then(|| !words.any(|word| word.eq_ignore_ascii_case("allow-scripts")))
            })
            .unwrap_or(false)
    })
}

extern "C" fn navigation_response(delegate: &Object, _: Sel, _: id, navigation: id, decision: id) {
    const CANCEL: isize = 0;
    const ALLOW: isize = 1;
    unsafe {
        let handler = &*decision.cast::<Block<(isize,), ()>>();
        let can_show: BOOL = msg_send![navigation, canShowMIMEType];
        let response: id = msg_send![navigation, response];
        let http: BOOL = msg_send![response, isKindOfClass: class!(NSHTTPURLResponse)];
        let attachment = http == YES
            && response_header(response, "Content-Disposition")
                .split(';')
                .next()
                .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"));
        let state = delegate_state(delegate);
        let url: id = msg_send![response, URL];
        if can_show == YES && !attachment {
            let main_frame: BOOL = msg_send![navigation, isForMainFrame];
            if main_frame == YES {
                let key = document_url(url);
                let mut sandboxed_urls = state.sandboxed_urls.borrow_mut();
                if http == YES
                    && sandbox_blocks_scripts(&response_header(response, "Content-Security-Policy"))
                {
                    sandboxed_urls.insert(key);
                } else {
                    sandboxed_urls.remove(&key);
                }
            }
            handler.call((ALLOW,));
            return;
        }
        let notice = XwidgetNotice::DownloadRequested {
            widget: state.widget,
            uri: uri(url),
            mime_type: utf8(msg_send![response, MIMEType]),
            filename: utf8(msg_send![response, suggestedFilename]),
        };
        let events = state.events.clone();
        handler.call((CANCEL,));
        let _ = events.send(GuiEvent::Xwidget(notice));
    }
}

extern "C" fn dealloc(delegate: &mut Object, _: Sel) {
    unsafe {
        let state = *delegate.get_ivar::<usize>("remacsState") as *mut DelegateState;
        if !state.is_null() {
            drop(Box::from_raw(state));
        }
        let _: () = msg_send![super(delegate, class!(NSObject)), dealloc];
    }
}

fn delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| unsafe {
        let mut class = ClassDecl::new("RemacsWebKitNavigationDelegate", class!(NSObject)).unwrap();
        class.add_ivar::<usize>("remacsState");
        type NavigationHandler = extern "C" fn(&Object, Sel, id, id);
        type ErrorHandler = extern "C" fn(&Object, Sel, id, id, id);
        class.add_method(
            sel!(webView:didStartProvisionalNavigation:),
            started as NavigationHandler,
        );
        class.add_method(
            sel!(webView:didCommitNavigation:),
            committed as NavigationHandler,
        );
        class.add_method(
            sel!(webView:didReceiveServerRedirectForProvisionalNavigation:),
            redirected as NavigationHandler,
        );
        class.add_method(
            sel!(webView:didFinishNavigation:),
            finished as NavigationHandler,
        );
        class.add_method(
            sel!(webView:didFailProvisionalNavigation:withError:),
            failed as ErrorHandler,
        );
        class.add_method(
            sel!(webView:didFailNavigation:withError:),
            failed as ErrorHandler,
        );
        class.add_method(
            sel!(webView:decidePolicyForNavigationResponse:decisionHandler:),
            navigation_response as extern "C" fn(&Object, Sel, id, id, id),
        );
        class.add_method(
            sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:),
            open_target as extern "C" fn(&Object, Sel, id, id, id, id) -> id,
        );
        class.add_method(
            sel!(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:),
            choose_upload as extern "C" fn(&Object, Sel, id, id, id, id),
        );
        class.add_method(sel!(dealloc), dealloc as extern "C" fn(&mut Object, Sel));
        class.register()
    })
}

unsafe fn utf8(text: id) -> String {
    if text == nil {
        return String::new();
    }
    unsafe {
        let pointer: *const u8 = msg_send![text, UTF8String];
        let bytes: usize = msg_send![text, lengthOfBytesUsingEncoding: 4usize];
        if pointer.is_null() {
            String::new()
        } else {
            String::from_utf8_lossy(std::slice::from_raw_parts(pointer, bytes)).into_owned()
        }
    }
}

unsafe fn uri(url: id) -> String {
    if url == nil {
        String::new()
    } else {
        unsafe { utf8(msg_send![url, absoluteString]) }
    }
}

unsafe fn document_url(url: id) -> String {
    let mut url = unsafe { uri(url) };
    if let Some(fragment) = url.find('#') {
        url.truncate(fragment);
    }
    url
}

unsafe fn script_value(value: id, depth: usize) -> Script {
    if value == nil || depth >= 128 {
        return Script::Nil;
    }
    unsafe {
        let is_string: BOOL = msg_send![value, isKindOfClass: class!(NSString)];
        if is_string == YES {
            return Script::String(utf8(value));
        }
        let is_number: BOOL = msg_send![value, isKindOfClass: class!(NSNumber)];
        if is_number == YES {
            let typ: *const u8 = msg_send![value, objCType];
            return match *typ {
                b'c' | b'B' => {
                    let boolean: BOOL = msg_send![value, boolValue];
                    Script::Bool(boolean == YES)
                }
                b'f' | b'd' => Script::Float(msg_send![value, doubleValue]),
                _ => Script::Integer(msg_send![value, longLongValue]),
            };
        }
        let is_array: BOOL = msg_send![value, isKindOfClass: class!(NSArray)];
        if is_array == YES {
            let count: usize = msg_send![value, count];
            return Script::Array(
                (0..count)
                    .map(|index| script_value(msg_send![value, objectAtIndex: index], depth + 1))
                    .collect(),
            );
        }
        let is_dict: BOOL = msg_send![value, isKindOfClass: class!(NSDictionary)];
        if is_dict == YES {
            let keys: id = msg_send![value, allKeys];
            let count: usize = msg_send![keys, count];
            return Script::Object(
                (0..count)
                    .map(|index| {
                        let key: id = msg_send![keys, objectAtIndex: index];
                        let item: id = msg_send![value, objectForKey: key];
                        (utf8(key), script_value(item, depth + 1))
                    })
                    .collect(),
            );
        }
    }
    Script::Nil
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn make(
    widget: u64,
    width: u32,
    height: u32,
    related: Option<u64>,
    events: &Sender<GuiEvent>,
) -> Result<Reply, String> {
    unsafe {
        if WKErrorDomain == nil {
            return Err("WebKit is unavailable".into());
        }
        let prior = related
            .and_then(|id| WIDGETS.with(|widgets| widgets.borrow().get(&id).map(|w| w.view)));
        let configuration: id = if let Some(prior) = prior {
            let current: id = msg_send![prior, configuration];
            msg_send![current, copy]
        } else {
            msg_send![class!(WKWebViewConfiguration), new]
        };
        let bounds = rect(0., 0., width.into(), height.into());
        let view: id = msg_send![class!(WKWebView), alloc];
        let view: id = msg_send![view, initWithFrame: bounds configuration: configuration];
        let _: () = msg_send![configuration, release];
        if view == nil {
            return Err("Could not create a WebKit view".into());
        }
        let clip: id = msg_send![class!(NSView), alloc];
        let clip: id = msg_send![clip, initWithFrame: bounds];
        let _: () = msg_send![clip, setWantsLayer: YES];
        let layer: id = msg_send![clip, layer];
        let _: () = msg_send![layer, setMasksToBounds: YES];
        let _: () = msg_send![clip, addSubview: view];
        let delegate: id = msg_send![delegate_class(), new];
        let state = Box::new(DelegateState {
            widget,
            events: events.clone(),
            sandboxed_urls: RefCell::default(),
            scripts_blocked: Cell::default(),
        });
        (*delegate).set_ivar("remacsState", Box::into_raw(state) as usize);
        let _: () = msg_send![view, setNavigationDelegate: delegate];
        let _: () = msg_send![view, setUIDelegate: delegate];
        WIDGETS.with(|widgets| {
            widgets.borrow_mut().insert(
                widget,
                WebView {
                    view,
                    clip,
                    delegate,
                    events: events.clone(),
                    owner: None,
                    geometry: [0; 6],
                    search: None,
                },
            )
        });
    }
    Ok(Reply::Done)
}

fn find(view: id, search: &XwidgetSearch) -> Result<(), String> {
    let class = Class::get("WKFindConfiguration").ok_or("WebKit search is unavailable")?;
    unsafe {
        let configuration: id = msg_send![class, new];
        let _: () =
            msg_send![configuration, setCaseSensitive: BOOL::from(!search.case_insensitive)];
        let _: () = msg_send![configuration, setBackwards: BOOL::from(search.backwards)];
        let _: () = msg_send![configuration, setWraps: BOOL::from(search.wrap)];
        let query = NSString::alloc(nil).init_str(&search.query);
        let done = ConcreteBlock::new(|_: id| {}).copy();
        let _: () = msg_send![view, findString: query withConfiguration: configuration completionHandler: &*done];
        let _: () = msg_send![query, release];
        let _: () = msg_send![configuration, release];
    }
    Ok(())
}

fn key_description(key: XwidgetKey) -> Option<(char, u16)> {
    match key {
        XwidgetKey::Named(name) => Some(match name.as_str() {
            "return" | "kp-enter" => ('\r', 36),
            "tab" => ('\t', 48),
            "backspace" => ('\u{7f}', 51),
            "escape" => ('\u{1b}', 53),
            "space" => (' ', 49),
            "left" => ('\u{f702}', 123),
            "right" => ('\u{f703}', 124),
            "down" => ('\u{f701}', 125),
            "up" => ('\u{f700}', 126),
            "delete" => ('\u{f728}', 117),
            "insert" => ('\u{f727}', 114),
            "home" => ('\u{f729}', 115),
            "end" => ('\u{f72b}', 119),
            "prior" => ('\u{f72c}', 116),
            "next" => ('\u{f72d}', 121),
            _ => {
                const FUNCTION_CODES: [u16; 20] = [
                    122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64,
                    79, 80, 90,
                ];
                let index = name
                    .strip_prefix('f')?
                    .parse::<usize>()
                    .ok()?
                    .checked_sub(1)?;
                let keycode = *FUNCTION_CODES.get(index)?;
                (char::from_u32(0xf704 + index as u32)?, keycode)
            }
        }),
        XwidgetKey::Character(character) => {
            // Position in the standard macOS virtual keycode table.
            const KEYS: &str = "asdfhgzxcv\0bqweryt123465=97-80]ou[ip\rlj'k;\\,/nm.\t `\x7f";
            let character = match character {
                '\u{8}' => '\u{7f}',
                '\n' => '\r',
                _ => character,
            };
            const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
            let key = SHIFTED
                .find(character)
                .map(|index| "`1234567890-=[]\\;',./".as_bytes()[index] as char)
                .unwrap_or_else(|| character.to_ascii_lowercase());
            let keycode = KEYS.find(key).map_or(0, |position| position as u16);
            Some((character, keycode))
        }
    }
}

fn send_key(view: id, key: XwidgetKey, flags: i128) -> Result<(), String> {
    use remacs_runtime::editor::{CHAR_ALT, CHAR_CTL, CHAR_META, CHAR_SHIFT, CHAR_SUPER};
    let Some((character, keycode)) = key_description(key) else {
        return Err("Unsupported named key for WebKit".into());
    };
    let mut modifiers = Modifiers::empty();
    for (bit, modifier) in [
        (CHAR_ALT | CHAR_META, Modifiers::NSAlternateKeyMask),
        (CHAR_CTL, Modifiers::NSControlKeyMask),
        (CHAR_SHIFT, Modifiers::NSShiftKeyMask),
        (CHAR_SUPER, Modifiers::NSCommandKeyMask),
    ] {
        if flags & bit != 0 {
            modifiers.insert(modifier);
        }
    }
    let base = if modifiers.contains(Modifiers::NSShiftKeyMask) {
        character.to_ascii_uppercase()
    } else {
        character
    };
    let character = if modifiers.contains(Modifiers::NSControlKeyMask) && base.is_ascii_alphabetic()
    {
        char::from((base as u8) & 0x1f)
    } else {
        base
    };
    unsafe {
        let window: id = msg_send![view, window];
        let window_number: isize = if window == nil {
            0
        } else {
            msg_send![window, windowNumber]
        };
        let characters = NSString::alloc(nil).init_str(&character.to_string());
        let unmodified = NSString::alloc(nil).init_str(&base.to_string());
        for kind in [NSEventType::NSKeyDown, NSEventType::NSKeyUp] {
            let event: id = msg_send![
                class!(NSEvent), keyEventWithType: kind
                location: NSPoint::new(0.0, 0.0) modifierFlags: modifiers
                timestamp: 0.0f64 windowNumber: window_number context: nil
                characters: characters charactersIgnoringModifiers: unmodified
                isARepeat: BOOL::from(false) keyCode: keycode
            ];
            match kind {
                NSEventType::NSKeyDown => {
                    let _: () = msg_send![view, keyDown: event];
                }
                _ => {
                    let _: () = msg_send![view, keyUp: event];
                }
            }
        }
        let _: () = msg_send![characters, release];
        let _: () = msg_send![unmodified, release];
    }
    Ok(())
}

pub(super) fn request(
    widget: u64,
    operation: Op,
    events: &Sender<GuiEvent>,
) -> Result<Reply, String> {
    let (view, delegate) = match operation {
        Op::Create {
            width,
            height,
            related,
        } => return make(widget, width, height, related, events),
        Op::Close => {
            let removed = WIDGETS.with(|widgets| widgets.borrow_mut().remove(&widget));
            drop(removed);
            return Ok(Reply::Done);
        }
        Op::View(window) => {
            return Ok(Reply::View(WIDGETS.with(|widgets| {
                widgets.borrow().get(&widget).and_then(|view| {
                    view.owner
                        .filter(|(_, current)| *current == window)
                        .map(|_| view.geometry)
                })
            })));
        }
        Op::DeleteView(window) => {
            WIDGETS.with(|widgets| {
                if let Some(view) = widgets.borrow_mut().get_mut(&widget)
                    && view.owner.is_some_and(|(_, current)| current == window)
                {
                    detach(view);
                }
            });
            return Ok(Reply::Done);
        }
        _ => WIDGETS
            .with(|widgets| widgets.borrow().get(&widget).map(|w| (w.view, w.delegate)))
            .ok_or("WebKit widget is no longer live")?,
    };
    unsafe {
        match operation {
            Op::Navigate(text) => {
                let text = NSString::alloc(nil).init_str(&text);
                let url: id = msg_send![class!(NSURL), URLWithString: text];
                let _: () = msg_send![text, release];
                if url == nil {
                    return Err("Invalid URL for WebKit".into());
                }
                let file: BOOL = msg_send![url, isFileURL];
                let _: id = if file == YES {
                    let directory: id = msg_send![url, URLByDeletingLastPathComponent];
                    msg_send![view, loadFileURL: url allowingReadAccessToURL: directory]
                } else {
                    let request: id = msg_send![class!(NSURLRequest), requestWithURL: url];
                    msg_send![view, loadRequest: request]
                };
            }
            Op::Status => {
                return Ok(Reply::Status(XwidgetStatus {
                    uri: uri(msg_send![view, URL]),
                    title: utf8(msg_send![view, title]),
                    progress: msg_send![view, estimatedProgress],
                }));
            }
            Op::History(0) => {
                let _: id = msg_send![view, reload];
            }
            Op::History(offset) => {
                let list: id = msg_send![view, backForwardList];
                let item: id = msg_send![list, itemAtIndex: offset as isize];
                if item != nil {
                    let _: id = msg_send![view, goToBackForwardListItem: item];
                }
            }
            Op::HistoryList(limit) => {
                let list: id = msg_send![view, backForwardList];
                let back: id = msg_send![list, backList];
                let forward: id = msg_send![list, forwardList];
                let back: usize = msg_send![back, count];
                let forward: usize = msg_send![forward, count];
                let limit = limit.unwrap_or(i32::MAX as usize).min(i32::MAX as usize);
                let items = (-(back.min(limit) as i32)..=forward.min(limit) as i32)
                    .filter_map(|offset| {
                        let item: id = msg_send![list, itemAtIndex: offset as isize];
                        if item == nil {
                            return None;
                        }
                        Some((
                            offset,
                            utf8(msg_send![item, title]),
                            uri(msg_send![item, URL]),
                        ))
                    })
                    .collect();
                return Ok(Reply::History(items));
            }
            Op::Zoom(change) => {
                let current: f64 = msg_send![view, magnification];
                let zoom = current + change;
                if zoom.is_finite() && zoom > 0. {
                    let _: () = msg_send![view, setMagnification: zoom];
                }
            }
            Op::Stop => {
                let _: () = msg_send![view, stopLoading];
            }
            Op::Search(search) => {
                find(view, &search)?;
                WIDGETS.with(|widgets| {
                    if let Some(widget) = widgets.borrow_mut().get_mut(&widget) {
                        widget.search = Some(search);
                    }
                });
            }
            Op::SearchAgain { backwards } => {
                let mut search = WIDGETS
                    .with(|widgets| {
                        widgets
                            .borrow()
                            .get(&widget)
                            .and_then(|widget| widget.search.clone())
                    })
                    .ok_or("Widget has no ongoing search operation")?;
                search.backwards = backwards;
                find(view, &search)?;
            }
            Op::FinishSearch => {
                let mut search = WIDGETS
                    .with(|widgets| {
                        widgets
                            .borrow_mut()
                            .get_mut(&widget)
                            .and_then(|widget| widget.search.take())
                    })
                    .ok_or("Widget has no ongoing search operation")?;
                search.query.clear();
                find(view, &search)?;
                // Cocoa's empty find resets search state but leaves the
                // previously highlighted DOM range selected.
                let script =
                    NSString::alloc(nil).init_str("window.getSelection()?.removeAllRanges()");
                let _: () = msg_send![view, evaluateJavaScript: script completionHandler: nil];
                let _: () = msg_send![script, release];
            }
            Op::Key { key, modifiers } => {
                send_key(view, key, modifiers)?;
            }
            Op::Evaluate { script, callback } => {
                if delegate_state(&*delegate).scripts_blocked.get() {
                    return Ok(Reply::ScriptBlocked);
                }
                let script = NSString::alloc(nil).init_str(&script);
                let events = events.clone();
                let done = ConcreteBlock::new(move |result: id, error: id| {
                    if let Some(callback) = callback {
                        let value =
                            (error == nil && result != nil).then(|| script_value(result, 0));
                        let _ = events.send(GuiEvent::Xwidget(XwidgetNotice::ScriptFinished {
                            widget,
                            callback,
                            value,
                        }));
                    }
                })
                .copy();
                let _: () = msg_send![view, evaluateJavaScript: script completionHandler: &*done];
                let _: () = msg_send![script, release];
            }
            Op::Create { .. } | Op::Close | Op::View(_) | Op::DeleteView(_) => unreachable!(),
        }
    }
    Ok(Reply::Done)
}

pub(super) struct Placement {
    pub widget: u64,
    pub window: usize,
    /// Full view and viewport rectangles measured from the upper left corner.
    pub view: [f64; 4],
    pub clip: [f64; 4],
}

fn detach(view: &mut WebView) {
    unsafe {
        let _: () = msg_send![view.clip, removeFromSuperview];
    }
    view.owner = None;
}

pub(super) fn layout(window: &gpui::Window, frame: usize, placements: &[Placement]) {
    WIDGETS.with(|widgets| {
        let mut widgets = widgets.borrow_mut();
        if widgets.is_empty() {
            return;
        }
        let Ok(handle) = HasWindowHandle::window_handle(window) else { return; };
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return; };
        let parent = handle.ns_view.as_ptr().cast::<Object>();
        for (&widget, object) in &mut *widgets {
            let placement = placements.iter().find(|placement| placement.widget == widget);
            let Some(placement) = placement else {
                if object.owner.is_some_and(|(current, _)| current == frame) {
                    detach(object);
                }
                continue;
            };
            if object.owner.is_some_and(|(current, _)| current != frame) && !window.is_window_active() {
                continue;
            }
            let [x, y, width, height] = placement.view;
            let [cx, cy, cw, ch] = placement.clip;
            let geometry = [x, y, cx + cw - x, cy + ch - y, cy - y, cx - x].map(|n| n.round() as i128);
            let owner = Some((frame, placement.window));
            let changed = object.owner != owner || object.geometry != geometry;
            unsafe {
                let flipped: BOOL = msg_send![parent, isFlipped];
                let bounds: NSRect = msg_send![parent, bounds];
                let clip_y = if flipped == YES { cy } else { bounds.size.height - cy - ch };
                let _: () = msg_send![object.clip, setFrame: rect(cx, clip_y, cw, ch)];
                let _: () = msg_send![object.view, setFrame: rect(x - cx, cy + ch - y - height, width, height)];
                if object.owner.is_none_or(|(current, _)| current != frame) {
                    let _: () = msg_send![object.clip, removeFromSuperview];
                    let _: () = msg_send![parent, addSubview: object.clip];
                }
            }
            object.owner = owner;
            object.geometry = geometry;
            if changed {
                let _ = object.events.send(GuiEvent::Xwidget(XwidgetNotice::ViewPlaced {
                    widget, window: placement.window, geometry,
                }));
            }
        }
    });
}

pub(super) fn frame_closed(frame: usize) {
    WIDGETS.with(|widgets| {
        for view in widgets
            .borrow_mut()
            .values_mut()
            .filter(|view| view.owner.is_some_and(|(current, _)| current == frame))
        {
            detach(view);
        }
    });
}
