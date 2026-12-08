//! Macros and commands are resolved on the Lisp thread before reaching AppKit.
use super::{
    keys::{ModifierMapping, appkit_mouse_modifier_bits},
    logic::{FrameEventSender, GuiEvent},
};
use cocoa::{
    appkit::NSEvent,
    base::{NO, id, nil},
    foundation::{NSArray, NSRect, NSSize, NSString},
};
use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    runtime::{BOOL, Class, Object, Sel, YES},
    sel, sel_impl,
};
use remacs_runtime::frontend::{NativeFrameGeometry, PreparedToolBarItem};
use std::{ffi::CStr, sync::OnceLock};

const STATE: &str = "remacsToolbarState";
const IDENTIFIER_PREFIX: &str = "RemacsToolbarItem-";
const ICON_ONLY: usize = 2;
const SMALL: usize = 2;

struct ToolbarState {
    items: Vec<PreparedToolBarItem>,
    events: FrameEventSender,
    modifier_mapping: ModifierMapping,
}

unsafe fn ns_string(text: &str) -> id {
    unsafe { msg_send![NSString::alloc(nil).init_str(text), autorelease] }
}

unsafe fn state(toolbar: &Object) -> &ToolbarState {
    let pointer = unsafe { *toolbar.get_ivar::<usize>(STATE) };
    unsafe { &*(pointer as *const ToolbarState) }
}

extern "C" fn identifiers(toolbar: &Object, _: Sel, _: id) -> id {
    unsafe {
        let identifiers: Vec<id> = (0..state(toolbar).items.len())
            .map(|index| ns_string(&format!("{IDENTIFIER_PREFIX}{index}")))
            .collect();
        msg_send![class!(NSArray), arrayWithObjects: identifiers.as_ptr() count: identifiers.len()]
    }
}

extern "C" fn toolbar_item(toolbar: &Object, _: Sel, _: id, identifier: id, _: BOOL) -> id {
    unsafe {
        let name: *const std::ffi::c_char = msg_send![identifier, UTF8String];
        if name.is_null() {
            return nil;
        }
        let Some(index) = CStr::from_ptr(name)
            .to_str()
            .ok()
            .and_then(|name| name.strip_prefix(IDENTIFIER_PREFIX))
            .and_then(|index| index.parse::<usize>().ok())
        else {
            return nil;
        };
        let Some(button) = state(toolbar).items.get(index) else {
            return nil;
        };
        let item: id = msg_send![class!(NSToolbarItem), alloc];
        let item: id = msg_send![item, initWithItemIdentifier: identifier];
        let item: id = msg_send![item, autorelease];
        let label = ns_string(&button.item.label);
        let _: () = msg_send![item, setLabel:label];
        let _: () = msg_send![item, setPaletteLabel:label];
        if let Some(help) = &button.item.help {
            let _: () = msg_send![item, setToolTip:ns_string(help)];
        }
        if let Some(image) = &button.image
            && let Ok((image, _, _)) = super::view::image_from_grid_source(&image.source, None)
        {
            let data: id = msg_send![class!(NSData),
                dataWithBytes:image.bytes.as_ptr().cast::<std::ffi::c_void>() length:image.bytes.len()];
            let native: id = msg_send![class!(NSImage), alloc];
            let native: id = msg_send![native, initWithData:data];
            if native != nil {
                let _: () = msg_send![item, setImage:native];
                let _: () = msg_send![native, release];
            }
        }
        let enabled: BOOL = if button.item.command_id.is_some() || button.item.command.is_some() {
            YES
        } else {
            NO
        };
        let _: () = msg_send![item, setAutovalidates:NO];
        let _: () = msg_send![item, setEnabled:enabled];
        let _: () = msg_send![item, setTag:index as isize];
        let _: () = msg_send![item, setTarget:toolbar];
        let _: () = msg_send![item, setAction:sel!(remacsToolbarActivated:)];
        item
    }
}

extern "C" fn activate(toolbar: &Object, _: Sel, sender: id) {
    unsafe {
        let index: isize = msg_send![sender, tag];
        let state = state(toolbar);
        let Some(button) = usize::try_from(index)
            .ok()
            .and_then(|index| state.items.get(index))
        else {
            return;
        };
        let event = if let Some(command) = button.item.command_id.clone() {
            let app: id = msg_send![class!(NSApplication), sharedApplication];
            let event: id = msg_send![app, currentEvent];
            let modifiers = appkit_mouse_modifier_bits(event.modifierFlags(), state.modifier_mapping);
            Some(GuiEvent::NativeToolBarCommand { command, modifiers })
        } else {
            button.item.command.clone().map(GuiEvent::MenuCommand)
        };
        if let Some(event) = event {
            let _ = state.events.send(event);
        }
    }
}

extern "C" fn dealloc(toolbar: &Object, _: Sel) {
    unsafe {
        let pointer = *toolbar.get_ivar::<usize>(STATE);
        if pointer != 0 {
            drop(Box::from_raw(pointer as *mut ToolbarState));
        }
        let _: () = msg_send![super(toolbar, class!(NSToolbar)), dealloc];
    }
}

fn toolbar_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| unsafe {
        let mut class = ClassDecl::new("RemacsNativeToolbar", class!(NSToolbar)).unwrap();
        class.add_ivar::<usize>(STATE);
        class.add_method(
            sel!(toolbarDefaultItemIdentifiers:),
            identifiers as extern "C" fn(&Object, Sel, id) -> id,
        );
        class.add_method(
            sel!(toolbarAllowedItemIdentifiers:),
            identifiers as extern "C" fn(&Object, Sel, id) -> id,
        );
        class.add_method(
            sel!(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:),
            toolbar_item as extern "C" fn(&Object, Sel, id, id, BOOL) -> id,
        );
        class.add_method(
            sel!(remacsToolbarActivated:),
            activate as extern "C" fn(&Object, Sel, id),
        );
        class.add_method(sel!(dealloc), dealloc as extern "C" fn(&Object, Sel));
        class.register()
    })
}

pub(super) fn update(
    window: &gpui::Window,
    items: Option<&[PreparedToolBarItem]>,
    events: &FrameEventSender,
    modifier_mapping: ModifierMapping,
    preserve_frame: bool,
) -> bool {
    let Some(window) = super::appkit_native_window(window) else {
        return false;
    };
    unsafe {
        let current: id = msg_send![window, toolbar];
        let managed: BOOL = if current == nil {
            NO
        } else {
            msg_send![current, isKindOfClass:toolbar_class()]
        };
        let Some(items) = items else {
            if managed == YES {
                let frame: Option<NSRect> = preserve_frame.then(|| msg_send![window, frame]);
                let _: () = msg_send![current, setVisible:NO];
                let _: () = msg_send![window, setToolbar:nil];
                if let Some(frame) = frame {
                    super::set_native_frame_rect(window, frame);
                }
            }
            return managed == YES;
        };
        let items = items
            .iter()
            .filter(|item| !item.item.separator)
            .cloned()
            .collect::<Vec<_>>();
        if managed == YES {
            let pointer = *(*current).get_ivar::<usize>(STATE);
            let state = &mut *(pointer as *mut ToolbarState);
            state.modifier_mapping = modifier_mapping;
            if state.items == items {
                return false;
            }
            let new_count = items.len();
            state.items = items;
            let displayed: id = msg_send![current, items];
            let displayed_count: usize = msg_send![displayed, count];
            for index in (0..displayed_count).rev() {
                let _: () = msg_send![current, removeItemAtIndex:index as isize];
            }
            for index in 0..new_count {
                let identifier = ns_string(&format!("{IDENTIFIER_PREFIX}{index}"));
                let _: () = msg_send![current, insertItemWithItemIdentifier: identifier atIndex:index as isize];
            }
        } else {
            let Some(frame_id) = events.frame_id() else {
                return false;
            };
            let identifier = ns_string(&format!("RemacsToolbar-{frame_id}"));
            let toolbar: id = msg_send![toolbar_class(), alloc];
            let toolbar: id = msg_send![toolbar, initWithIdentifier:identifier];
            if toolbar == nil {
                return false;
            }
            let state = Box::new(ToolbarState {
                items,
                events: events.clone(),
                modifier_mapping,
            });
            (*toolbar).set_ivar(STATE, Box::into_raw(state) as usize);
            let _: () = msg_send![toolbar, setDisplayMode:ICON_ONLY];
            let _: () = msg_send![toolbar, setSizeMode:SMALL];
            let _: () = msg_send![toolbar, setAutosavesConfiguration:NO];
            let _: () = msg_send![toolbar, setDelegate:toolbar];
            let _: () = msg_send![window, setToolbar:toolbar];
            let _: () = msg_send![toolbar, setVisible:YES];
            let _: () = msg_send![toolbar, release];
        }
        true
    }
}

pub(super) fn heights(window: &gpui::Window) -> Option<(i128, i128)> {
    let window = super::appkit_native_window(window)?;
    let (_, _, title, tools) = window_rectangles(window);
    Some((title, tools))
}

pub(super) fn frame_geometry(window: &gpui::Window) -> Option<NativeFrameGeometry> {
    let window = super::appkit_native_window(window)?;
    let (outer, viewport, title_bar_height, tool_bar_height) = window_rectangles(window);
    let primary_height = unsafe {
        let screens: id = msg_send![class!(NSScreen), screens];
        if NSArray::count(screens) == 0 {
            return None;
        }
        let primary = NSArray::objectAtIndex(screens, 0);
        let frame: NSRect = msg_send![primary, frame];
        frame.size.height
    };
    let round = |value: f64| value.round() as i128;
    Some(NativeFrameGeometry {
        outer_position: (
            round(outer.origin.x),
            round(primary_height - outer.origin.y - outer.size.height),
        ),
        outer_size: (round(outer.size.width), round(outer.size.height)),
        viewport_size: (round(viewport.width), round(viewport.height)),
        title_bar_height,
        tool_bar_height,
    })
}

fn window_rectangles(window: id) -> (NSRect, NSSize, i128, i128) {
    unsafe {
        let outer: NSRect = msg_send![window, frame];
        let style: usize = msg_send![window, styleMask];
        let no_toolbar: NSRect = msg_send![class!(NSWindow),
            contentRectForFrameRect:outer styleMask:style];
        let content: id = msg_send![window, contentView];
        let inner: NSRect = msg_send![content, frame];
        let toolbar: id = msg_send![window, toolbar];
        let visible: BOOL = if toolbar == nil {
            NO
        } else {
            msg_send![toolbar, isVisible]
        };
        let title_height = (outer.size.height - no_toolbar.size.height)
            .max(0.0)
            .round() as i128;
        let toolbar_height = if visible == YES {
            (no_toolbar.size.height - inner.size.height)
                .max(0.0)
                .round() as i128
        } else {
            0
        };
        (outer, inner.size, title_height, toolbar_height)
    }
}
