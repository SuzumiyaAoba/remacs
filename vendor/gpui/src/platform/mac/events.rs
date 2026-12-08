use crate::{
    Capslock, KeyDownEvent, KeyUpEvent, Keystroke, ModifierKey, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, NavigationDirection, Pixels, PlatformInput, ScrollDelta, ScrollWheelEvent,
    TouchPhase,
    platform::mac::{
        LMGetKbdType, TISCopyCurrentKeyboardLayoutInputSource, TISGetInputSourceProperty,
        UCKeyTranslate, kTISPropertyUnicodeKeyLayoutData, ns_string_to_string,
    },
    point, px,
};
use cocoa::{
    appkit::{
        NSBeginFunctionKey, NSDeleteFunctionKey, NSDownArrowFunctionKey, NSEndFunctionKey,
        NSEvent, NSEventModifierFlags, NSEventPhase, NSEventType,
        NSHelpFunctionKey as NS_HELP_FUNCTION_KEY, NSHomeFunctionKey,
        NSInsertFunctionKey as NS_INSERT_FUNCTION_KEY, NSLeftArrowFunctionKey,
        NSPageDownFunctionKey,
        NSPageUpFunctionKey, NSRightArrowFunctionKey, NSUpArrowFunctionKey,
    },
    base::{YES, id},
};
use core_foundation::data::{CFDataGetBytePtr, CFDataRef};
use core_graphics::event::CGKeyCode;
use objc::{msg_send, sel, sel_impl};
use std::{borrow::Cow, ffi::c_void};

const BACKSPACE_KEY: u16 = 0x7f;
const SPACE_KEY: u16 = b' ' as u16;
const ENTER_KEY: u16 = 0x0d;
const NUMPAD_ENTER_KEY: u16 = 0x03;
pub(crate) const ESCAPE_KEY: u16 = 0x1b;
const TAB_KEY: u16 = 0x09;
const SHIFT_TAB_KEY: u16 = 0x19;

// Apple virtual key codes preserve keypad identity when the character
// reported by AppKit looks like a digit or a navigation key.
fn keypad_key_name(key_code: CGKeyCode, first_char: Option<u16>) -> Option<&'static str> {
    match key_code {
        0x41 => Some(if first_char == Some(NSDeleteFunctionKey) {
            "kp-delete"
        } else {
            "kp-decimal"
        }),
        0x43 => Some("kp-multiply"),
        0x45 => Some("kp-add"),
        0x47 => Some("kp-begin"),
        0x4b => Some("kp-divide"),
        0x4c => Some("kp-enter"),
        0x4e => Some("kp-subtract"),
        0x51 => Some("kp-equal"),
        0x52 => Some(if matches!(first_char, Some(NS_INSERT_FUNCTION_KEY | NS_HELP_FUNCTION_KEY)) {
            "kp-insert"
        } else {
            "kp-0"
        }),
        0x53 => Some(if first_char == Some(NSEndFunctionKey) {
            "kp-end"
        } else {
            "kp-1"
        }),
        0x54 => Some(if first_char == Some(NSDownArrowFunctionKey) {
            "kp-down"
        } else {
            "kp-2"
        }),
        0x55 => Some(if first_char == Some(NSPageDownFunctionKey) {
            "kp-next"
        } else {
            "kp-3"
        }),
        0x56 => Some(if first_char == Some(NSLeftArrowFunctionKey) {
            "kp-left"
        } else {
            "kp-4"
        }),
        0x57 => Some(if first_char == Some(NSBeginFunctionKey) {
            "kp-begin"
        } else {
            "kp-5"
        }),
        0x58 => Some(if first_char == Some(NSRightArrowFunctionKey) {
            "kp-right"
        } else {
            "kp-6"
        }),
        0x59 => Some(if first_char == Some(NSHomeFunctionKey) {
            "kp-home"
        } else {
            "kp-7"
        }),
        0x5b => Some(if first_char == Some(NSUpArrowFunctionKey) {
            "kp-up"
        } else {
            "kp-8"
        }),
        0x5c => Some(if first_char == Some(NSPageUpFunctionKey) {
            "kp-prior"
        } else {
            "kp-9"
        }),
        0x5f => Some("kp-separator"),
        _ => None,
    }
}

pub fn key_to_native(key: &str) -> Cow<'_, str> {
    use cocoa::appkit::*;
    let code = match key {
        "space" => SPACE_KEY,
        "backspace" => BACKSPACE_KEY,
        "escape" => ESCAPE_KEY,
        "up" => NSUpArrowFunctionKey,
        "down" => NSDownArrowFunctionKey,
        "left" => NSLeftArrowFunctionKey,
        "right" => NSRightArrowFunctionKey,
        "pageup" => NSPageUpFunctionKey,
        "pagedown" => NSPageDownFunctionKey,
        "home" => NSHomeFunctionKey,
        "begin" => NSBeginFunctionKey,
        "end" => NSEndFunctionKey,
        "delete" => NSDeleteFunctionKey,
        "deletechar" => NSDeleteCharFunctionKey,
        "deleteline" => NSDeleteLineFunctionKey,
        "insert" => NSInsertFunctionKey,
        "insertchar" => NSInsertCharFunctionKey,
        "insertline" => NSInsertLineFunctionKey,
        "help" => NSHelpFunctionKey,
        "undo" => NSUndoFunctionKey,
        "redo" => NSRedoFunctionKey,
        "find" => NSFindFunctionKey,
        "execute" => NSExecuteFunctionKey,
        "pause" => NSPauseFunctionKey,
        "Scroll_Lock" | "scroll_lock" => NSScrollLockFunctionKey,
        "print" => NSPrintFunctionKey,
        "select" => NSSelectFunctionKey,
        "break" => NSBreakFunctionKey,
        "reset" => NSResetFunctionKey,
        "stop" => NSStopFunctionKey,
        "sys-req" => NSSysReqFunctionKey,
        "clear" => NSClearLineFunctionKey,
        "menu" => NSMenuFunctionKey,
        "f1" => NSF1FunctionKey,
        "f2" => NSF2FunctionKey,
        "f3" => NSF3FunctionKey,
        "f4" => NSF4FunctionKey,
        "f5" => NSF5FunctionKey,
        "f6" => NSF6FunctionKey,
        "f7" => NSF7FunctionKey,
        "f8" => NSF8FunctionKey,
        "f9" => NSF9FunctionKey,
        "f10" => NSF10FunctionKey,
        "f11" => NSF11FunctionKey,
        "f12" => NSF12FunctionKey,
        "f13" => NSF13FunctionKey,
        "f14" => NSF14FunctionKey,
        "f15" => NSF15FunctionKey,
        "f16" => NSF16FunctionKey,
        "f17" => NSF17FunctionKey,
        "f18" => NSF18FunctionKey,
        "f19" => NSF19FunctionKey,
        "f20" => NSF20FunctionKey,
        "f21" => NSF21FunctionKey,
        "f22" => NSF22FunctionKey,
        "f23" => NSF23FunctionKey,
        "f24" => NSF24FunctionKey,
        "f25" => NSF25FunctionKey,
        "f26" => NSF26FunctionKey,
        "f27" => NSF27FunctionKey,
        "f28" => NSF28FunctionKey,
        "f29" => NSF29FunctionKey,
        "f30" => NSF30FunctionKey,
        "f31" => NSF31FunctionKey,
        "f32" => NSF32FunctionKey,
        "f33" => NSF33FunctionKey,
        "f34" => NSF34FunctionKey,
        "f35" => NSF35FunctionKey,
        _ => return Cow::Borrowed(key),
    };
    Cow::Owned(String::from_utf16(&[code]).unwrap())
}

unsafe fn read_modifiers(native_event: id) -> Modifiers {
    unsafe {
        let modifiers = native_event.modifierFlags();
        let control = modifiers.contains(NSEventModifierFlags::NSControlKeyMask);
        let alt = modifiers.contains(NSEventModifierFlags::NSAlternateKeyMask);
        let shift = modifiers.contains(NSEventModifierFlags::NSShiftKeyMask);
        let command = modifiers.contains(NSEventModifierFlags::NSCommandKeyMask);
        let function = modifiers.contains(NSEventModifierFlags::NSFunctionKeyMask);

        Modifiers {
            control,
            alt,
            shift,
            platform: command,
            function,
            hyper: false,
        }
    }
}

impl PlatformInput {
    pub(crate) unsafe fn from_native(
        native_event: id,
        window_height: Option<Pixels>,
    ) -> Option<Self> {
        unsafe {
            let event_type = native_event.eventType();

            // Filter out event types that aren't in the NSEventType enum.
            // See https://github.com/servo/cocoa-rs/issues/155#issuecomment-323482792 for details.
            match event_type as u64 {
                0 | 21 | 32 | 33 | 35 | 36 | 37 => {
                    return None;
                }
                _ => {}
            }

            match event_type {
                NSEventType::NSFlagsChanged => {
                    let flags = native_event.modifierFlags().bits();
                    let (changed_modifier, changed_modifier_is_down) =
                        match native_event.keyCode() {
                            59 => (Some(ModifierKey::LeftControl), Some(flags & 0x000001 != 0)),
                            62 => (Some(ModifierKey::RightControl), Some(flags & 0x002000 != 0)),
                            58 => (Some(ModifierKey::LeftAlt), Some(flags & 0x000020 != 0)),
                            61 => (Some(ModifierKey::RightAlt), Some(flags & 0x000040 != 0)),
                            55 => (Some(ModifierKey::LeftCommand), Some(flags & 0x000008 != 0)),
                            54 => (Some(ModifierKey::RightCommand), Some(flags & 0x000010 != 0)),
                            _ => (None, None),
                        };
                    Some(Self::ModifiersChanged(ModifiersChangedEvent {
                        modifiers: read_modifiers(native_event),
                        changed_modifier,
                        changed_modifier_is_down,
                        capslock: Capslock {
                            on: native_event
                                .modifierFlags()
                                .contains(NSEventModifierFlags::NSAlphaShiftKeyMask),
                        },
                    }))
                }
                NSEventType::NSKeyDown => Some(Self::KeyDown(KeyDownEvent {
                    keystroke: parse_keystroke(native_event),
                    is_held: native_event.isARepeat() == YES,
                })),
                NSEventType::NSKeyUp => Some(Self::KeyUp(KeyUpEvent {
                    keystroke: parse_keystroke(native_event),
                })),
                NSEventType::NSLeftMouseDown
                | NSEventType::NSRightMouseDown
                | NSEventType::NSOtherMouseDown => {
                    let button = match native_event.buttonNumber() {
                        0 => MouseButton::Left,
                        1 => MouseButton::Right,
                        2 => MouseButton::Middle,
                        3 => MouseButton::Navigate(NavigationDirection::Back),
                        4 => MouseButton::Navigate(NavigationDirection::Forward),
                        // Other mouse buttons aren't tracked currently
                        _ => return None,
                    };
                    window_height.map(|window_height| {
                        Self::MouseDown(MouseDownEvent {
                            button,
                            position: point(
                                px(native_event.locationInWindow().x as f32),
                                // MacOS screen coordinates are relative to bottom left
                                window_height - px(native_event.locationInWindow().y as f32),
                            ),
                            modifiers: read_modifiers(native_event),
                            click_count: native_event.clickCount() as usize,
                            first_mouse: false,
                        })
                    })
                }
                NSEventType::NSLeftMouseUp
                | NSEventType::NSRightMouseUp
                | NSEventType::NSOtherMouseUp => {
                    let button = match native_event.buttonNumber() {
                        0 => MouseButton::Left,
                        1 => MouseButton::Right,
                        2 => MouseButton::Middle,
                        3 => MouseButton::Navigate(NavigationDirection::Back),
                        4 => MouseButton::Navigate(NavigationDirection::Forward),
                        // Other mouse buttons aren't tracked currently
                        _ => return None,
                    };

                    window_height.map(|window_height| {
                        Self::MouseUp(MouseUpEvent {
                            button,
                            position: point(
                                px(native_event.locationInWindow().x as f32),
                                window_height - px(native_event.locationInWindow().y as f32),
                            ),
                            modifiers: read_modifiers(native_event),
                            click_count: native_event.clickCount() as usize,
                        })
                    })
                }
                // Some mice (like Logitech MX Master) send navigation buttons as swipe events
                NSEventType::NSEventTypeSwipe => {
                    let navigation_direction = match native_event.phase() {
                        NSEventPhase::NSEventPhaseEnded => match native_event.deltaX() {
                            x if x > 0.0 => Some(NavigationDirection::Back),
                            x if x < 0.0 => Some(NavigationDirection::Forward),
                            _ => return None,
                        },
                        _ => return None,
                    };

                    match navigation_direction {
                        Some(direction) => window_height.map(|window_height| {
                            Self::MouseDown(MouseDownEvent {
                                button: MouseButton::Navigate(direction),
                                position: point(
                                    px(native_event.locationInWindow().x as f32),
                                    window_height - px(native_event.locationInWindow().y as f32),
                                ),
                                modifiers: read_modifiers(native_event),
                                click_count: 1,
                                first_mouse: false,
                            })
                        }),
                        _ => None,
                    }
                }
                NSEventType::NSScrollWheel => window_height.map(|window_height| {
                    let phase = match native_event.phase() {
                        NSEventPhase::NSEventPhaseMayBegin | NSEventPhase::NSEventPhaseBegan => {
                            TouchPhase::Started
                        }
                        NSEventPhase::NSEventPhaseEnded => TouchPhase::Ended,
                        _ => TouchPhase::Moved,
                    };

                    let raw_data = point(
                        native_event.scrollingDeltaX() as f32,
                        native_event.scrollingDeltaY() as f32,
                    );

                    let delta = if native_event.hasPreciseScrollingDeltas() == YES {
                        ScrollDelta::Pixels(raw_data.map(px))
                    } else {
                        ScrollDelta::Lines(raw_data)
                    };

                    Self::ScrollWheel(ScrollWheelEvent {
                        position: point(
                            px(native_event.locationInWindow().x as f32),
                            window_height - px(native_event.locationInWindow().y as f32),
                        ),
                        delta,
                        touch_phase: phase,
                        modifiers: read_modifiers(native_event),
                    })
                }),
                NSEventType::NSLeftMouseDragged
                | NSEventType::NSRightMouseDragged
                | NSEventType::NSOtherMouseDragged => {
                    let pressed_button = match native_event.buttonNumber() {
                        0 => MouseButton::Left,
                        1 => MouseButton::Right,
                        2 => MouseButton::Middle,
                        3 => MouseButton::Navigate(NavigationDirection::Back),
                        4 => MouseButton::Navigate(NavigationDirection::Forward),
                        // Other mouse buttons aren't tracked currently
                        _ => return None,
                    };

                    window_height.map(|window_height| {
                        Self::MouseMove(MouseMoveEvent {
                            pressed_button: Some(pressed_button),
                            position: point(
                                px(native_event.locationInWindow().x as f32),
                                window_height - px(native_event.locationInWindow().y as f32),
                            ),
                            modifiers: read_modifiers(native_event),
                        })
                    })
                }
                NSEventType::NSMouseMoved => window_height.map(|window_height| {
                    Self::MouseMove(MouseMoveEvent {
                        position: point(
                            px(native_event.locationInWindow().x as f32),
                            window_height - px(native_event.locationInWindow().y as f32),
                        ),
                        pressed_button: None,
                        modifiers: read_modifiers(native_event),
                    })
                }),
                NSEventType::NSMouseExited => window_height.map(|window_height| {
                    Self::MouseExited(MouseExitEvent {
                        position: point(
                            px(native_event.locationInWindow().x as f32),
                            window_height - px(native_event.locationInWindow().y as f32),
                        ),

                        pressed_button: None,
                        modifiers: read_modifiers(native_event),
                    })
                }),
                _ => None,
            }
        }
    }
}

unsafe fn parse_keystroke(native_event: id) -> Keystroke {
    unsafe {
        use cocoa::appkit::*;

        let characters =
            ns_string_to_string(native_event.charactersIgnoringModifiers()).unwrap_or_default();
        let mut key_char = None;
        let mut is_dead_key = false;
        // AppKit's function key constants are single UTF-16 code units.
        // A composed string or a supplementary scalar is ordinary text.
        let mut units = characters.encode_utf16();
        let first_char = units.next().filter(|_| units.next().is_none());
        let modifiers = native_event.modifierFlags();

        let control = modifiers.contains(NSEventModifierFlags::NSControlKeyMask);
        let alt = modifiers.contains(NSEventModifierFlags::NSAlternateKeyMask);
        let mut shift = modifiers.contains(NSEventModifierFlags::NSShiftKeyMask);
        let command = modifiers.contains(NSEventModifierFlags::NSCommandKeyMask);
        let function = modifiers.contains(NSEventModifierFlags::NSFunctionKeyMask)
            && first_char
                .is_none_or(|ch| !(NSUpArrowFunctionKey..=NSModeSwitchFunctionKey).contains(&ch));

        #[allow(non_upper_case_globals)]
        let mut key = match first_char {
            Some(SPACE_KEY) => {
                key_char = Some(" ".to_string());
                "space".to_string()
            }
            Some(TAB_KEY) => {
                key_char = Some("\t".to_string());
                "tab".to_string()
            }
            Some(ENTER_KEY) | Some(NUMPAD_ENTER_KEY) => {
                key_char = Some("\n".to_string());
                "enter".to_string()
            }
            Some(BACKSPACE_KEY) => "backspace".to_string(),
            Some(ESCAPE_KEY) => "escape".to_string(),
            Some(SHIFT_TAB_KEY) => "tab".to_string(),
            Some(NSUpArrowFunctionKey) => "up".to_string(),
            Some(NSDownArrowFunctionKey) => "down".to_string(),
            Some(NSLeftArrowFunctionKey) => "left".to_string(),
            Some(NSRightArrowFunctionKey) => "right".to_string(),
            Some(NSPageUpFunctionKey) => "pageup".to_string(),
            Some(NSPageDownFunctionKey) => "pagedown".to_string(),
            Some(NSHomeFunctionKey) => "home".to_string(),
            Some(NSBeginFunctionKey) => "begin".to_string(),
            Some(NSEndFunctionKey) => "end".to_string(),
            Some(NSDeleteFunctionKey) => "delete".to_string(),
            Some(NSDeleteCharFunctionKey) => "deletechar".to_string(),
            Some(NSDeleteLineFunctionKey) => "deleteline".to_string(),
            Some(NSInsertFunctionKey) => "insert".to_string(),
            Some(NSInsertCharFunctionKey) => "insertchar".to_string(),
            Some(NSInsertLineFunctionKey) => "insertline".to_string(),
            Some(NSHelpFunctionKey) => "help".to_string(),
            Some(NSUndoFunctionKey) => "undo".to_string(),
            Some(NSRedoFunctionKey) => "redo".to_string(),
            Some(NSFindFunctionKey) => "find".to_string(),
            Some(NSExecuteFunctionKey) => "execute".to_string(),
            Some(NSPauseFunctionKey) => "pause".to_string(),
            Some(NSScrollLockFunctionKey) => "Scroll_Lock".to_string(),
            Some(NSPrintFunctionKey) => "print".to_string(),
            Some(NSSelectFunctionKey) => "select".to_string(),
            Some(NSBreakFunctionKey) => "break".to_string(),
            Some(NSResetFunctionKey) => "reset".to_string(),
            Some(NSStopFunctionKey) => "stop".to_string(),
            Some(NSSysReqFunctionKey) => "sys-req".to_string(),
            Some(NSClearLineFunctionKey) => "clear".to_string(),
            Some(NSMenuFunctionKey) => "menu".to_string(),
            Some(NSF1FunctionKey) => "f1".to_string(),
            Some(NSF2FunctionKey) => "f2".to_string(),
            Some(NSF3FunctionKey) => "f3".to_string(),
            Some(NSF4FunctionKey) => "f4".to_string(),
            Some(NSF5FunctionKey) => "f5".to_string(),
            Some(NSF6FunctionKey) => "f6".to_string(),
            Some(NSF7FunctionKey) => "f7".to_string(),
            Some(NSF8FunctionKey) => "f8".to_string(),
            Some(NSF9FunctionKey) => "f9".to_string(),
            Some(NSF10FunctionKey) => "f10".to_string(),
            Some(NSF11FunctionKey) => "f11".to_string(),
            Some(NSF12FunctionKey) => "f12".to_string(),
            Some(NSF13FunctionKey) => "f13".to_string(),
            Some(NSF14FunctionKey) => "f14".to_string(),
            Some(NSF15FunctionKey) => "f15".to_string(),
            Some(NSF16FunctionKey) => "f16".to_string(),
            Some(NSF17FunctionKey) => "f17".to_string(),
            Some(NSF18FunctionKey) => "f18".to_string(),
            Some(NSF19FunctionKey) => "f19".to_string(),
            Some(NSF20FunctionKey) => "f20".to_string(),
            Some(NSF21FunctionKey) => "f21".to_string(),
            Some(NSF22FunctionKey) => "f22".to_string(),
            Some(NSF23FunctionKey) => "f23".to_string(),
            Some(NSF24FunctionKey) => "f24".to_string(),
            Some(NSF25FunctionKey) => "f25".to_string(),
            Some(NSF26FunctionKey) => "f26".to_string(),
            Some(NSF27FunctionKey) => "f27".to_string(),
            Some(NSF28FunctionKey) => "f28".to_string(),
            Some(NSF29FunctionKey) => "f29".to_string(),
            Some(NSF30FunctionKey) => "f30".to_string(),
            Some(NSF31FunctionKey) => "f31".to_string(),
            Some(NSF32FunctionKey) => "f32".to_string(),
            Some(NSF33FunctionKey) => "f33".to_string(),
            Some(NSF34FunctionKey) => "f34".to_string(),
            Some(NSF35FunctionKey) => "f35".to_string(),
            _ => {
                // Cases to test when modifying this:
                //
                //           qwerty key | none | cmd   | cmd-shift
                // * Armenian         s | ս    | cmd-s | cmd-shift-s  (layout is non-ASCII, so we use cmd layout)
                // * Dvorak+QWERTY    s | o    | cmd-s | cmd-shift-s  (layout switches on cmd)
                // * Ukrainian+QWERTY s | с    | cmd-s | cmd-shift-s  (macOS reports cmd-s instead of cmd-S)
                // * Czech            7 | ý    | cmd-ý | cmd-7        (layout has shifted numbers)
                // * Norwegian        7 | 7    | cmd-7 | cmd-/        (macOS reports cmd-shift-7 instead of cmd-/)
                // * Russian          7 | 7    | cmd-7 | cmd-&        (shift-7 is . but when cmd is down, should use cmd layout)
                // * German QWERTZ    ; | ö    | cmd-ö | cmd-Ö        (Zed's shift special case only applies to a-z)
                //
                let mut chars_ignoring_modifiers =
                    chars_for_modified_key(native_event.keyCode(), NO_MOD);
                let mut chars_with_shift =
                    chars_for_modified_key(native_event.keyCode(), SHIFT_MOD);
                let always_use_cmd_layout = always_use_command_layout();

                // Handle Dvorak+QWERTY / Russian / Armenian
                if command || always_use_cmd_layout {
                    let chars_with_cmd = chars_for_modified_key(native_event.keyCode(), CMD_MOD);
                    let chars_with_both =
                        chars_for_modified_key(native_event.keyCode(), CMD_MOD | SHIFT_MOD);

                    // We don't do this in the case that the shifted command key generates
                    // the same character as the unshifted command key (Norwegian, e.g.)
                    if chars_with_both != chars_with_cmd {
                        chars_with_shift = chars_with_both;

                    // Handle edge-case where cmd-shift-s reports cmd-s instead of
                    // cmd-shift-s (Ukrainian, etc.)
                    } else if chars_with_cmd.to_ascii_uppercase() != chars_with_cmd {
                        chars_with_shift = chars_with_cmd.to_ascii_uppercase();
                    }
                    chars_ignoring_modifiers = chars_with_cmd;
                }

                if !control && !command && !function {
                    let mut mods = NO_MOD;
                    if shift {
                        mods |= SHIFT_MOD;
                    }
                    if alt {
                        mods |= OPTION_MOD;
                    }

                    let (text, dead_key) =
                        chars_for_modified_key_and_dead_key(native_event.keyCode(), mods);
                    // The layout describes the physical key. The event can
                    // carry different text, e.g. from an input service.
                    key_char = Some(
                        ns_string_to_string(native_event.characters())
                            .filter(|actual| !actual.is_empty())
                            .unwrap_or(text),
                    );
                    is_dead_key = dead_key;
                }

                if shift
                    && chars_ignoring_modifiers
                        .chars()
                        .all(|c| c.is_ascii_lowercase())
                {
                    chars_ignoring_modifiers
                } else if shift {
                    shift = false;
                    chars_with_shift
                } else {
                    chars_ignoring_modifiers
                }
            }
        };

        if first_char != Some(NSClearLineFunctionKey)
            && let Some(keypad_key) = keypad_key_name(native_event.keyCode(), first_char)
        {
            key = keypad_key.to_string();
            key_char = None;
        }

        // Keep dead keys on AppKit's text-input path so it can retain the
        // composition state and combine them with the next keystroke.
        if is_dead_key {
            key.clear();
            key_char = None;
        }

        Keystroke {
            modifiers: Modifiers {
                control,
                alt,
                shift,
                platform: command,
                function,
                hyper: false,
            },
            key,
            key_char,
        }
    }
}

fn always_use_command_layout() -> bool {
    if chars_for_modified_key(0, NO_MOD).is_ascii() {
        return false;
    }

    chars_for_modified_key(0, CMD_MOD).is_ascii()
}

const NO_MOD: u32 = 0;
const CMD_MOD: u32 = 1;
const SHIFT_MOD: u32 = 2;
const OPTION_MOD: u32 = 8;

fn chars_for_modified_key(code: CGKeyCode, modifiers: u32) -> String {
    chars_for_modified_key_and_dead_key(code, modifiers).0
}

fn chars_for_modified_key_and_dead_key(code: CGKeyCode, modifiers: u32) -> (String, bool) {
    // Values from: https://github.com/phracker/MacOSX-SDKs/blob/master/MacOSX10.6.sdk/System/Library/Frameworks/Carbon.framework/Versions/A/Frameworks/HIToolbox.framework/Versions/A/Headers/Events.h#L126
    // shifted >> 8 for UCKeyTranslate
    const CG_SPACE_KEY: u16 = 49;
    // https://github.com/phracker/MacOSX-SDKs/blob/master/MacOSX10.6.sdk/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/CarbonCore.framework/Versions/A/Headers/UnicodeUtilities.h#L278
    #[allow(non_upper_case_globals)]
    const kUCKeyActionDown: u16 = 0;
    #[allow(non_upper_case_globals)]
    const kUCKeyTranslateNoDeadKeysMask: u32 = 0;

    let keyboard_type = unsafe { LMGetKbdType() as u32 };
    const BUFFER_SIZE: usize = 4;
    let mut dead_key_state = 0;
    let mut buffer: [u16; BUFFER_SIZE] = [0; BUFFER_SIZE];
    let mut buffer_size: usize = 0;

    let keyboard = unsafe { TISCopyCurrentKeyboardLayoutInputSource() };
    if keyboard.is_null() {
        return (String::new(), false);
    }
    let layout_data = unsafe {
        TISGetInputSourceProperty(keyboard, kTISPropertyUnicodeKeyLayoutData as *const c_void)
            as CFDataRef
    };
    if layout_data.is_null() {
        unsafe {
            let _: () = msg_send![keyboard, release];
        }
        return (String::new(), false);
    }
    let keyboard_layout = unsafe { CFDataGetBytePtr(layout_data) };

    unsafe {
        UCKeyTranslate(
            keyboard_layout as *const c_void,
            code,
            kUCKeyActionDown,
            modifiers,
            keyboard_type,
            kUCKeyTranslateNoDeadKeysMask,
            &mut dead_key_state,
            BUFFER_SIZE,
            &mut buffer_size as *mut usize,
            &mut buffer as *mut u16,
        );
        let is_dead_key = dead_key_state != 0;
        if is_dead_key {
            UCKeyTranslate(
                keyboard_layout as *const c_void,
                CG_SPACE_KEY,
                kUCKeyActionDown,
                modifiers,
                keyboard_type,
                kUCKeyTranslateNoDeadKeysMask,
                &mut dead_key_state,
                BUFFER_SIZE,
                &mut buffer_size as *mut usize,
                &mut buffer as *mut u16,
            );
        }
        let _: () = msg_send![keyboard, release];
        (
            String::from_utf16(&buffer[..buffer_size]).unwrap_or_default(),
            is_dead_key,
        )
    }
}

#[cfg(test)]
fn assert_named_function_key(code: u16, name: &str, key_code: u16) {
    use cocoa::{
        base::{NO, nil},
        foundation::{NSPoint, NSString},
    };
    let characters = String::from_utf16(&[code]).unwrap();
    objc::rc::autoreleasepool(|| unsafe {
        for event_type in [NSEventType::NSKeyDown, NSEventType::NSKeyUp] {
            for modified in [false, true] {
                let mut flags = NSEventModifierFlags::NSFunctionKeyMask;
                if modified {
                    flags |= NSEventModifierFlags::NSControlKeyMask
                        | NSEventModifierFlags::NSAlternateKeyMask
                        | NSEventModifierFlags::NSShiftKeyMask
                        | NSEventModifierFlags::NSCommandKeyMask;
                }
                let text = NSString::alloc(nil).init_str(&characters);
                let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode_(
                    nil, event_type, NSPoint::new(0.0, 0.0), flags, 0.0, 0,
                    nil, text, text, NO, key_code,
                );
                let _: () = msg_send![text, release];
                assert_ne!(event, nil);
                let input = PlatformInput::from_native(event, None).unwrap();
                let key = match input {
                    PlatformInput::KeyDown(event) => event.keystroke,
                    PlatformInput::KeyUp(event) => event.keystroke,
                    _ => panic!("expected a keyboard event"),
                };
                assert_eq!(key.key, name);
                assert!(key.key_char.is_none());
                assert!(!key.modifiers.function);
                assert_eq!(key.modifiers.control, modified);
                assert_eq!(key.modifiers.alt, modified);
                assert_eq!(key.modifiers.shift, modified);
                assert_eq!(key.modifiers.platform, modified);
            }
        }
    });
    assert_eq!(key_to_native(name).as_ref(), characters);
}

#[cfg(test)]
mod menu_key_tests {
    use super::*;
    use cocoa::appkit::NSMenuFunctionKey;
    #[test]
    fn menu_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSMenuFunctionKey, "menu", 0);
    }
}

#[cfg(test)]
mod native_text_tests {
    use super::*;
    use cocoa::{
        base::{NO, nil},
        foundation::{NSPoint, NSString},
    };

    #[test]
    fn native_text_can_differ_from_the_physical_key() {
        objc::rc::autoreleasepool(|| unsafe {
            for expected in ["日", "A日B", " 日", "\u{1f702}"] {
                let text = NSString::alloc(nil).init_str(expected);
                let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode_(
                    nil, NSEventType::NSKeyDown, NSPoint::new(0.0, 0.0),
                    NSEventModifierFlags::empty(), 0.0, 0, nil, text, text, NO, 0,
                );
                let key = parse_keystroke(event);
                let _: () = msg_send![text, release];
                assert_eq!(key.key_char.as_deref(), Some(expected));
            }
        });
    }
}

#[cfg(test)]
mod insert_key_tests {
    use super::*;
    #[test]
    fn insert_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NS_INSERT_FUNCTION_KEY, "insert", 0x72);
    }
}

#[cfg(test)]
mod undo_redo_key_tests {
    use super::*;
    use cocoa::appkit::{NSRedoFunctionKey, NSUndoFunctionKey};
    #[test]
    fn undo_redo_function_keys_are_named_non_text_events() {
        assert_named_function_key(NSUndoFunctionKey, "undo", 0);
        assert_named_function_key(NSRedoFunctionKey, "redo", 0);
    }
}

#[cfg(test)]
mod find_key_tests {
    use super::*;
    use cocoa::appkit::NSFindFunctionKey;
    #[test]
    fn find_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSFindFunctionKey, "find", 0);
    }
}

#[cfg(test)]
mod begin_key_tests {
    use super::*;
    #[test]
    fn begin_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSBeginFunctionKey, "begin", 0);
    }
}

#[cfg(test)]
mod help_key_tests {
    use super::*;
    #[test]
    fn help_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NS_HELP_FUNCTION_KEY, "help", 0x72);
    }
}

#[cfg(test)]
mod execute_key_tests {
    use super::*;
    use cocoa::appkit::NSExecuteFunctionKey;
    #[test]
    fn execute_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSExecuteFunctionKey, "execute", 0);
    }
}

#[cfg(test)]
mod pause_key_tests {
    use super::*;
    use cocoa::appkit::NSPauseFunctionKey;
    #[test]
    fn pause_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSPauseFunctionKey, "pause", 0);
    }
}

#[cfg(test)]
mod scroll_lock_key_tests {
    use super::*;
    use cocoa::appkit::NSScrollLockFunctionKey;
    #[test]
    fn scroll_lock_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSScrollLockFunctionKey, "Scroll_Lock", 0);
    }
}

#[cfg(test)]
mod reset_stop_sys_req_key_tests {
    use super::*;
    use cocoa::appkit::{NSResetFunctionKey, NSStopFunctionKey, NSSysReqFunctionKey};
    #[test]
    fn reset_stop_and_sys_req_function_keys_are_named_non_text_events() {
        assert_named_function_key(NSResetFunctionKey, "reset", 0);
        assert_named_function_key(NSStopFunctionKey, "stop", 0);
        assert_named_function_key(NSSysReqFunctionKey, "sys-req", 0);
    }
}

#[cfg(test)]
mod print_key_tests {
    use super::*;
    use cocoa::appkit::NSPrintFunctionKey;
    #[test]
    fn print_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSPrintFunctionKey, "print", 0);
    }
}

#[cfg(test)]
mod select_key_tests {
    use super::*;
    use cocoa::appkit::NSSelectFunctionKey;
    #[test]
    fn select_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSSelectFunctionKey, "select", 0);
    }
}

#[cfg(test)]
mod char_line_key_tests {
    use super::*;
    use cocoa::appkit::{
        NSDeleteCharFunctionKey, NSDeleteLineFunctionKey, NSInsertCharFunctionKey,
        NSInsertLineFunctionKey,
    };
    #[test]
    fn insertchar_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSInsertCharFunctionKey, "insertchar", 0);
    }
    #[test]
    fn insertline_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSInsertLineFunctionKey, "insertline", 0);
    }
    #[test]
    fn deletechar_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSDeleteCharFunctionKey, "deletechar", 0);
    }
    #[test]
    fn deleteline_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSDeleteLineFunctionKey, "deleteline", 0);
    }
}

#[cfg(test)]
mod break_key_tests {
    use super::*;
    use cocoa::appkit::NSBreakFunctionKey;
    #[test]
    fn break_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSBreakFunctionKey, "break", 0);
    }
}

#[cfg(test)]
mod clear_line_key_tests {
    use super::*;
    use cocoa::appkit::NSClearLineFunctionKey;
    #[test]
    fn clear_line_function_key_is_a_named_non_text_event() {
        assert_named_function_key(NSClearLineFunctionKey, "clear", 0);
        assert_named_function_key(NSClearLineFunctionKey, "clear", 0x47);
        assert_named_function_key(NSClearLineFunctionKey, "clear", 0x57);
    }
}
