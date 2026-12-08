//! NextStep (macOS Cocoa) primitives — GNU `nsfns.m'/`nsselect.m'/
//! `nsmenu.m' ports.
//!
//! Native NS functions that require an AppKit terminal continue to
//! report "Window system is not in use or not initialized" when called
//! without one. The GUI front-end supplies clipboard, drag, and AppleScript
//! backends; PRIMARY and SECONDARY remain process-local.
//! Functions that work without a display connection in GNU (font-name
//! conversion, color lists, dock tile operations, sleep assertions,
//! accessibility check) are implemented via dlopen'd AppKit runtime.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::{Interp, S, Subr};
use crate::lisp::EvalResult;
use crate::lisp::error::Flow;
use crate::lisp::value::{Cons, SymId, Value};

// ---------------------------------------------------------------------------
// Objective-C runtime bridge (libobjc + AppKit/Foundation via dynlib)
// ---------------------------------------------------------------------------

type GetClass = unsafe extern "C" fn(*const core::ffi::c_char) -> usize;
type SelName = unsafe extern "C" fn(*const core::ffi::c_char) -> usize;
type MsgId0 = unsafe extern "C" fn(usize, usize) -> usize;
type MsgId1 = unsafe extern "C" fn(usize, usize, usize) -> usize;
type MsgInt0 = unsafe extern "C" fn(usize, usize) -> i64;
#[cfg(target_os = "macos")]
type MsgFileUrl = unsafe extern "C" fn(usize, usize, *const libc::c_char, u8, usize) -> usize;
#[cfg(target_os = "macos")]
type MsgTrash = unsafe extern "C" fn(usize, usize, usize, *mut usize, *mut usize) -> u8;
type MsgFloat0 = unsafe extern "C" fn(usize, usize) -> f64;
type MsgU64_2 = unsafe extern "C" fn(usize, usize, u64, usize) -> usize;
type MsgVoid0 = unsafe extern "C" fn(usize, usize);
type MsgVoid1 = unsafe extern "C" fn(usize, usize, usize);
type MsgVoid2 = unsafe extern "C" fn(usize, usize, usize, usize);
type MsgRange1 = unsafe extern "C" fn(usize, usize, usize) -> NsRange;
type PoolPush = unsafe extern "C" fn() -> usize;
type PoolPop = unsafe extern "C" fn(usize);

#[repr(C)]
#[derive(Clone, Copy)]
struct NsRange {
    location: usize,
    length: usize,
}

pub(crate) struct Objc {
    _lib: libloading::Library,
    _appkit: libloading::Library,
    appkit_version: f64,
    get_class: GetClass,
    sel_name: SelName,
    id0: MsgId0,
    id1: MsgId1,
    int0: MsgInt0,
    #[cfg(target_os = "macos")]
    file_url: MsgFileUrl,
    #[cfg(target_os = "macos")]
    trash: MsgTrash,
    float0: MsgFloat0,
    u64_2: MsgU64_2,
    void0: MsgVoid0,
    void1: MsgVoid1,
    void2: MsgVoid2,
    range1: MsgRange1,
    pool_push: PoolPush,
    pool_pop: PoolPop,
}

unsafe impl Send for Objc {}
unsafe impl Sync for Objc {}

static OBJC: OnceLock<Option<Objc>> = OnceLock::new();

pub(crate) fn ns_appkit_version() -> i128 {
    objc().map_or(0, |appkit| appkit.appkit_version as i128)
}

fn objc() -> Option<&'static Objc> {
    OBJC.get_or_init(|| {
        // The standalone runtime and terminal CLI have no GUI linkage.
        // Loading the framework registers its Objective-C classes with dyld.
        let appkit = unsafe {
            libloading::Library::new("/System/Library/Frameworks/AppKit.framework/AppKit").ok()?
        };
        let lib = crate::lisp::dynlib::open_library(
            "REMACS_OBJC_LIBRARY",
            &[
                "/usr/lib/libobjc.A.dylib",
                "libobjc.A.dylib",
                "libobjc.dylib",
            ],
            "",
            "",
        )?;
        unsafe {
            Some(Objc {
                appkit_version: *crate::lisp::dynlib::sym::<*const f64>(
                    &appkit, b"NSAppKitVersionNumber\0",
                )?,
                _appkit: appkit,
                id0: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                id1: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                int0: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                #[cfg(target_os = "macos")]
                file_url: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                #[cfg(target_os = "macos")]
                trash: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                float0: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                u64_2: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                void0: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                void1: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                void2: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                range1: crate::lisp::dynlib::sym(&lib, b"objc_msgSend\0")?,
                pool_push: crate::lisp::dynlib::sym(&lib, b"objc_autoreleasePoolPush\0")?,
                pool_pop: crate::lisp::dynlib::sym(&lib, b"objc_autoreleasePoolPop\0")?,
                get_class: crate::lisp::dynlib::sym(&lib, b"objc_getClass\0")?,
                sel_name: crate::lisp::dynlib::sym(&lib, b"sel_registerName\0")?,
                _lib: lib,
            })
        }
    })
    .as_ref()
}

pub(crate) fn ns_version_string() -> String {
    let Some(o) = objc() else {
        // ns-win.el reads the numeric prefix when initializing wheel support.
        return "appkit-0.00".to_owned();
    };
    with_pool(o, |o| unsafe {
        let info = (o.id0)(cls(o, "NSProcessInfo"), sel(o, "processInfo"));
        let system = (o.id0)(info, sel(o, "operatingSystemVersionString"));
        format!("appkit-{:.2} {}", o.appkit_version, utf8(o, system))
    })
}

fn cls(o: &Objc, name: &str) -> usize {
    let c = std::ffi::CString::new(name).unwrap();
    unsafe { (o.get_class)(c.as_ptr()) }
}

fn sel(o: &Objc, name: &str) -> usize {
    let c = std::ffi::CString::new(name).unwrap();
    unsafe { (o.sel_name)(c.as_ptr()) }
}

/// `[NSString stringWithUTF8String: S]' → autoreleased id.
fn ns_str(o: &Objc, s: &str) -> usize {
    let prefix = s.split('\0').next().unwrap_or_default();
    let c = std::ffi::CString::new(prefix).expect("prefix before NUL is NUL-free");
    unsafe {
        (o.id1)(
            cls(o, "NSString"),
            sel(o, "stringWithUTF8String:"),
            c.as_ptr() as usize,
        )
    }
}

/// `NSString'/`NSObject' id → Rust String via `UTF8String'.
fn utf8(o: &Objc, obj: usize) -> String {
    if obj == 0 {
        return String::new();
    }
    unsafe {
        let p = (o.id0)(obj, sel(o, "UTF8String"));
        if p == 0 {
            String::new()
        } else {
            std::ffi::CStr::from_ptr(p as *const core::ffi::c_char)
                .to_string_lossy()
                .into_owned()
        }
    }
}

/// Move a filesystem item to the Trash for its volume.
#[cfg(target_os = "macos")]
pub(crate) fn ns_trash_item(path: &std::path::Path, directory: bool) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|error| Error::new(ErrorKind::InvalidInput, error))?;
    let o = objc().ok_or_else(|| Error::other("macOS Trash API is unavailable"))?;
    with_pool(o, |o| unsafe {
        let url = (o.file_url)(
            cls(o, "NSURL"),
            sel(o, "fileURLWithFileSystemRepresentation:isDirectory:relativeToURL:"),
            path.as_ptr(),
            u8::from(directory),
            0,
        );
        if url == 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "Cannot create file URL"));
        }
        let manager = (o.id0)(cls(o, "NSFileManager"), sel(o, "defaultManager"));
        let mut error = 0;
        let trash = sel(o, "trashItemAtURL:resultingItemURL:error:");
        // Foundation can leave the filesystem errno set even when its
        // NSError only carries a localized Cocoa description.
        *libc::__error() = 0;
        let moved = (o.trash)(
            manager,
            trash,
            url,
            std::ptr::null_mut(),
            &mut error,
        );
        let errno = *libc::__error();
        if moved != 0 {
            return Ok(());
        }
        if errno != 0 {
            return Err(Error::from_raw_os_error(errno));
        }
        if error == 0 {
            return Err(Error::other("Cannot move item to the macOS Trash"));
        }
        let key = ns_str(o, "NSUnderlyingError");
        let mut current = error;
        for _ in 0..8 {
            let domain = (o.id0)(current, sel(o, "domain"));
            if utf8(o, domain) == "NSPOSIXErrorDomain" {
                return Err(Error::from_raw_os_error((o.int0)(current, sel(o, "code")) as i32));
            }
            let info = (o.id0)(current, sel(o, "userInfo"));
            current = (o.id1)(info, sel(o, "objectForKey:"), key);
            if current == 0 {
                break;
            }
        }
        let description = (o.id0)(error, sel(o, "localizedDescription"));
        Err(Error::other(utf8(o, description)))
    })
}

/// Wrap BODY in an autorelease pool (GNU creates temporaries the same
/// way when these are callable during dumping).
fn with_pool<R>(o: &Objc, f: impl FnOnce(&Objc) -> R) -> R {
    unsafe {
        let pool = (o.pool_push)();
        let r = f(o);
        (o.pool_pop)(pool);
        r
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn runtime_loads_appkit_without_a_frontend() {
    let objc = objc().expect("macOS AppKit");
    assert_ne!(cls(objc, "NSColorList"), 0);
    let version = ns_version_string();
    let (prefix, system) = version.split_once(' ').unwrap();
    assert!(
        prefix
            .strip_prefix("appkit-")
            .unwrap()
            .parse::<f64>()
            .unwrap()
            > 0.0
    );
    assert!(!system.is_empty());
    let colors = f_ns_list_colors(&mut Interp::vacant(), vec![].into()).unwrap();
    assert!(
        colors
            .list_to_vec()
            .unwrap()
            .iter()
            .any(|color| matches!(color, Value::Str(name) if name.borrow().as_str() == "red"))
    );
}

#[test]
#[cfg(target_os = "macos")]
fn ns_catalog_colors_resolve_to_rgb() {
    let (red, green, blue) = ns_catalog_color_rgb("systemRedColor", None).unwrap();
    assert!(red > green && red > blue);
    assert!(ns_catalog_color_rgb("labelColor", None).is_some());
    assert!(ns_catalog_color_rgb("remacs-no-such-catalog-color", None).is_none());
}

#[test]
#[cfg(target_os = "macos")]
fn ns_catalog_color_appearance_is_scoped_to_each_lookup() {
    let before = ns_catalog_color_rgb("labelColor", None);
    let light = ns_catalog_color_rgb("labelColor", Some("NSAppearanceNameAqua")).unwrap();
    let dark = ns_catalog_color_rgb("labelColor", Some("NSAppearanceNameVibrantDark")).unwrap();
    assert!(light.0 < dark.0);
    assert_eq!(ns_catalog_color_rgb("labelColor", None), before);
    assert_eq!(ns_catalog_color_rgb("labelColor", Some("NSAppearanceNameAqua")), Some(light));
}

/// `[NSApplication sharedApplication]' — creates NSApp on first use,
/// like GNU's `init_process_emacs'.
fn ns_app(o: &Objc) -> usize {
    unsafe { (o.id0)(cls(o, "NSApplication"), sel(o, "sharedApplication")) }
}

// ---------------------------------------------------------------------------
// Accessibility check (pure C — ApplicationServices/HIServices)
// ---------------------------------------------------------------------------

type AxTrusted = unsafe extern "C" fn() -> u8;

static AX: OnceLock<Option<AxTrusted>> = OnceLock::new();

fn ax_trusted() -> Option<AxTrusted> {
    *AX.get_or_init(|| {
        let lib = crate::lisp::dynlib::open_library(
            "REMACS_APPSERVICES_LIBRARY",
            &[
                "/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices",
                "ApplicationServices.framework/ApplicationServices",
            ],
            "",
            "",
        )?;
        let f: Option<AxTrusted> =
            unsafe { crate::lisp::dynlib::sym(&lib, b"AXIsProcessTrusted\0") };
        // Keep the library mapped so the pointer stays valid.
        core::mem::forget(lib);
        f
    })
}

fn f_ns_process_is_accessibility_trusted(_i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let ok = ax_trusted().map(|f| unsafe { f() } != 0).unwrap_or(false);
    Ok(Value::from_bool(ok))
}

// ---------------------------------------------------------------------------
// Pure-string helpers
// ---------------------------------------------------------------------------

/// Convert the family in an XLFD to an AppKit font name. Other names
/// and fontsets (except fontset-startup) are returned unchanged.
fn f_ns_font_name(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let Value::Str(name) = &a[0] else {
        return Err(i.wrong_type_mut("stringp", &a[0]));
    };
    let name = name.borrow();
    let name = name.split('\0').next().unwrap_or_default();
    let Some(fields) = name.strip_prefix("--").or_else(|| name.strip_prefix('-')) else {
        return Ok(a[0].clone());
    };
    if name.contains("fontset") && !name.contains("fontset-startup") {
        return Ok(a[0].clone());
    }
    let family = fields
        .split_once('-')
        .filter(|(foundry, _)| !foundry.is_empty())
        .and_then(|(_, rest)| rest.split('-').next())
        .filter(|family| !family.is_empty());
    let Some(family) = family else {
        return Ok(Value::string("Monaco"));
    };

    // GNU's buffer holds 179 bytes. Stop at a UTF-8 boundary so AppKit
    // always receives a complete character when a long name is truncated.
    let mut out = String::new();
    let mut uppercase = true;
    for ch in family.chars().filter_map(|c| c.unicode()) {
        let decoded = match ch {
            '$' => '-',
            '_' => ' ',
            ch if uppercase => ch.to_ascii_uppercase(),
            ch => ch,
        };
        if out.len() + decoded.len_utf8() > 179 {
            break;
        }
        out.push(decoded);
        uppercase = matches!(ch, '$' | '_');
    }
    Ok(Value::string(out))
}

// ---------------------------------------------------------------------------
// Dock-tile / process activity (real implementations)
// ---------------------------------------------------------------------------

/// The standard Nextstep palette differs from the terminal RGB values.
pub(crate) fn ns_standard_color_rgb(name: &crate::lisp::text::EmacsStr) -> Option<(i64, i64, i64)> {
    const COLORS: &[(&str, i64, i64, i64)] = &[
        ("red", 65535, 9773, 0),
        ("green", 0, 64015, 0),
        ("blue", 1101, 12999, 65535),
        ("cyan", 0, 64974, 65535),
        ("magenta", 65535, 16567, 65535),
        ("yellow", 65497, 64588, 0),
    ];
    COLORS.iter().find_map(|&(color, r, g, b)| {
        name.eq_ignore_ascii_case(color).then_some((r, g, b))
    })
}

pub(crate) fn ns_color_appearance_for_frame(
    i: &Interp,
    frame: &crate::editor::FrameRef,
) -> Option<&'static str> {
    let data = frame.borrow();
    let parameter = |name| {
        i.q_soft(name).map(|key| crate::lisp::eval::plist_get(&data.params, key))
            .unwrap_or(Value::Nil)
    };
    if let Some(symbol) = i.sym_id(&parameter("ns-appearance")) {
        match i.symbol_name(symbol).as_str() {
            "light" => return Some("NSAppearanceNameAqua"),
            "dark" => return Some("NSAppearanceNameVibrantDark"),
            _ => {}
        }
    }
    let native = parameter("remacs--native-ns-appearance");
    let Value::Str(name) = native else { return None };
    let name = name.borrow();
    [
        "NSAppearanceNameAqua",
        "NSAppearanceNameDarkAqua",
        "NSAppearanceNameVibrantLight",
        "NSAppearanceNameVibrantDark",
    ].into_iter().find(|&appearance| *name == appearance)
}

/// Resolve a catalog color using the drawing appearance of its frame.
pub(crate) fn ns_catalog_color_rgb(
    name: &str, appearance: Option<&str>,
) -> Option<(i64, i64, i64)> {
    let o = objc()?;
    with_pool(o, |o| unsafe {
        let class = cls(o, "NSAppearance");
        let appearance = appearance.map_or(0, |name| {
            (o.id1)(class, sel(o, "appearanceNamed:"), ns_str(o, name))
        });
        let previous = if appearance != 0 {
            let previous = (o.id0)(class, sel(o, "currentAppearance"));
            let previous = (o.id0)(previous, sel(o, "retain"));
            (o.void1)(class, sel(o, "setCurrentAppearance:"), appearance);
            Some(previous)
        } else {
            None
        };
        let rgb = resolve_ns_catalog_color(o, name);
        if let Some(previous) = previous {
            (o.void1)(class, sel(o, "setCurrentAppearance:"), previous);
            (o.void0)(previous, sel(o, "release"));
        }
        rgb
    })
}

unsafe fn resolve_ns_catalog_color(o: &Objc, name: &str) -> Option<(i64, i64, i64)> {
    unsafe {
        let key = ns_str(o, name);
        let lists = (o.id0)(cls(o, "NSColorList"), sel(o, "availableColorLists"));
        let space = (o.id0)(cls(o, "NSColorSpace"), sel(o, "sRGBColorSpace"));
        let count = (o.int0)(lists, sel(o, "count"));
        for index in 0..count {
            let list = (o.id1)(lists, sel(o, "objectAtIndex:"), index as usize);
            let color = (o.id1)(list, sel(o, "colorWithKey:"), key);
            if color == 0 {
                continue;
            }
            let rgb = (o.id1)(color, sel(o, "colorUsingColorSpace:"), space);
            if rgb == 0 {
                continue;
            }
            let channel = |selector| {
                ((o.float0)(rgb, sel(o, selector)).clamp(0.0, 1.0) * 65535.0).round() as i64
            };
            return Some((channel("redComponent"), channel("greenComponent"), channel("blueComponent")));
        }
        None
    }
}

fn f_ns_list_colors(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if let Some(v) = a.first() {
        if !v.is_nil() {
            let frame = crate::editor::frame_any(i, v)?;
            if !crate::editor::frame_is_nextstep(i, &frame) {
                return Err(i.error("non-Nextstep frame used in `ns-list-colors'"));
            }
        }
    }
    let Some(o) = objc() else {
        return Err(i.error("Window system is not in use or not initialized"));
    };
    Ok(with_pool(o, |o| {
        let mut list = Value::Nil;
        unsafe {
            let lists = (o.id0)(cls(o, "NSColorList"), sel(o, "availableColorLists"));
            let n = (o.int0)(lists, sel(o, "count"));
            for k in 0..n {
                let clist = (o.id1)(lists, sel(o, "objectAtIndex:"), k as usize);
                if clist == 0 {
                    continue;
                }
                let lname = (o.id0)(clist, sel(o, "name"));
                let len = (o.int0)(lname, sel(o, "length"));
                // GNU: include when name < 7 chars or starts "PANTONE".
                let pantone = ns_str(o, "PANTONE");
                let range = (o.range1)(lname, sel(o, "rangeOfString:"), pantone);
                if !(len < 7 || range.location == 0) {
                    continue;
                }
                let keys = (o.id0)(clist, sel(o, "allKeys"));
                let nk = (o.int0)(keys, sel(o, "count"));
                // GNU pushes `reverseObjectEnumerator' order → result is
                // forward allKeys order.
                for j in (0..nk).rev() {
                    let key = (o.id1)(keys, sel(o, "objectAtIndex:"), j as usize);
                    list = Value::cons(Value::string(utf8(o, key)), list);
                }
            }
        }
        list
    }))
}

fn f_ns_badge(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !a[0].is_nil() {
        if !matches!(a[0], Value::Str(_)) {
            return Err(i.wrong_type_mut("stringp", &a[0]));
        }
    }
    if !ns_window_system_in_use(i) {
        return Ok(Value::Nil);
    }
    let Some(backend) = i.application_visibility_backend.clone() else {
        return Ok(Value::Nil);
    };
    let badge = match &a[0] {
        Value::Str(string) => Some(string.borrow().to_unicode_lossy()),
        _ => None,
    };
    backend
        .set_dock_badge(badge.as_deref())
        .map_err(|message| i.error(message))?;
    Ok(Value::Nil)
}

fn f_ns_request_user_attention(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !ns_window_system_in_use(i) {
        return Ok(Value::Nil);
    }
    let Some(backend) = i.application_visibility_backend.clone() else {
        return Ok(Value::Nil);
    };
    let urgency = match &a[0] {
        Value::Sym(symbol) => match i.symbol_name(*symbol).as_str() {
            "critical" => Some(crate::frontend::UserAttentionUrgency::Critical),
            "informational" => Some(crate::frontend::UserAttentionUrgency::Informational),
            _ => None,
        },
        _ => None,
    };
    backend
        .request_user_attention(urgency)
        .map_err(|message| i.error(message))?;
    Ok(Value::Nil)
}

/// Sleep-block tokens → NSProcessInfo activity objects.
static SLEEP_MAP: OnceLock<std::sync::Mutex<HashMap<u64, usize>>> = OnceLock::new();
static SLEEP_ID: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
const NS_ACTIVITY_USER_INITIATED: u64 = 0x00FF_FFFF;
const NS_ACTIVITY_IDLE_DISPLAY_SLEEP_DISABLED: u64 = 1u64 << 40;

fn sleep_map() -> &'static std::sync::Mutex<HashMap<u64, usize>> {
    SLEEP_MAP.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn f_ns_block_system_sleep(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let why = match &a[0] {
        Value::Nil => None,
        Value::Str(s) => Some(s.borrow().clone()),
        _ => return Err(i.wrong_type_mut("stringp", &a[0])),
    };
    let Some(o) = objc() else {
        return Ok(Value::Nil);
    };
    let token = with_pool(o, |o| unsafe {
        let pi = (o.id0)(cls(o, "NSProcessInfo"), sel(o, "processInfo"));
        if pi == 0 {
            return 0usize;
        }
        // NSActivityUserInitiated includes NSActivityIdleSystemSleepDisabled.
        let mut opts = NS_ACTIVITY_USER_INITIATED;
        if a[1].is_nil() {
            opts |= NS_ACTIVITY_IDLE_DISPLAY_SLEEP_DISABLED;
        }
        let reason = ns_str(
            o,
            &why.as_deref()
                .map(|s| s.to_unicode_lossy())
                .unwrap_or_else(|| "Emacs".into()),
        );
        let act = (o.u64_2)(pi, sel(o, "beginActivityWithOptions:reason:"), opts, reason);
        // The activity object is autoreleased; keep it alive past the
        // pool pop so `endActivity:' can use it later.
        if act != 0 {
            (o.id0)(act, sel(o, "retain"))
        } else {
            0
        }
    });
    if token == 0 {
        return Ok(Value::Nil);
    }
    let mut guard = SLEEP_ID.lock().unwrap();
    *guard += 1;
    sleep_map().lock().unwrap().insert(*guard, token);
    Ok(Value::Int(*guard as i128))
}

fn f_ns_unblock_system_sleep(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let tok = match &a[0] {
        Value::Int(n) if (0..=crate::lisp::value::FIXNUM_MAX).contains(n) => *n as u64,
        _ => return Err(i.wrong_type_mut("wholenump", &a[0])),
    };
    let Some(o) = objc() else {
        return Ok(Value::Nil);
    };
    let act = sleep_map().lock().unwrap().remove(&tok);
    match act {
        Some(id) => {
            with_pool(o, |o| unsafe {
                let pi = (o.id0)(cls(o, "NSProcessInfo"), sel(o, "processInfo"));
                (o.void1)(pi, sel(o, "endActivity:"), id);
                (o.void0)(id, sel(o, "release"));
            });
            Ok(Value::t())
        }
        None => Ok(Value::Nil),
    }
}

fn f_ns_progress_indicator(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !ns_window_system_in_use(i) {
        return Ok(Value::Nil);
    }
    let progress = match &a[0] {
        Value::Float(value) if (0.0..=1.0).contains(&**value) => Some(**value),
        _ => None,
    };
    let Some(backend) = i.application_visibility_backend.clone() else {
        return Ok(Value::Nil);
    };
    backend
        .set_dock_progress(progress)
        .map_err(|message| i.error(message))?;
    Ok(Value::Nil)
}

// ---------------------------------------------------------------------------
// Window-system-gated functions (GNU `check_window_system' parity)
// ---------------------------------------------------------------------------

/// GNU `check_window_system (NULL)' with no ns terminal:
/// `error ("Window system is not in use or not initialized")'.
fn winsys(i: &mut Interp) -> Flow {
    i.error("Window system is not in use or not initialized")
}

macro_rules! winsys_fn {
    ($f:ident) => {
        fn $f(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
            Err(winsys(i))
        }
    };
}

fn ns_frame_parameter(i: &Interp, frame: &crate::editor::FrameRef, name: &str) -> Value {
    let Some(symbol) = i.q_soft(name) else {
        return Value::Nil;
    };
    let params = frame.borrow().params.clone();
    crate::lisp::eval::plist_get(&params, symbol)
}

fn ns_geometry_entry(i: &mut Interp, name: &str, value: Value) -> Value {
    Value::cons(Value::Sym(i.q(name)), value)
}

fn ns_native_frame_geometry_value(
    i: &mut Interp,
    frame: &crate::editor::FrameRef,
    metrics: crate::frontend::NativeFrameGeometry,
) -> Value {
    let internal_border = crate::editor::frame_internal_border_width(i, frame) as i128;
    let tool_width = if metrics.tool_bar_height > 0 {
        metrics.outer_size.0.saturating_sub(internal_border.saturating_mul(2)).max(0)
    } else {
        0
    };
    let top = Value::Sym(i.q("top"));
    let tools = Value::from_bool(crate::editor::ns_frame::tool_bar_enabled(i, frame));
    let pair = |(left, right)| Value::cons(Value::Int(left), Value::Int(right));
    Value::list(vec![
        ns_geometry_entry(i, "outer-position", pair(metrics.outer_position)),
        ns_geometry_entry(i, "outer-size", pair(metrics.outer_size)),
        ns_geometry_entry(i, "external-border-size", pair((0, 0))),
        ns_geometry_entry(i, "title-bar-size", pair((0, metrics.title_bar_height))),
        ns_geometry_entry(i, "menu-bar-external", Value::Nil),
        ns_geometry_entry(i, "menu-bar-size", pair((0, 0))),
        ns_geometry_entry(i, "tool-bar-external", tools),
        ns_geometry_entry(i, "tool-bar-position", top),
        ns_geometry_entry(i, "tool-bar-size", pair((tool_width, metrics.tool_bar_height))),
        ns_geometry_entry(i, "internal-border-width", Value::Int(internal_border)),
    ])
}

fn ns_frame_geometry_value(i: &mut Interp, frame: &crate::editor::FrameRef) -> Value {
    let key = i.q("remacs--frame-geometry");
    let mut saved_geometry = {
        let params = frame.borrow().params.clone();
        crate::lisp::eval::plist_get(&params, key)
    };
    if crate::editor::ns_frame::has_native_layout(frame) {
        let toolbar = crate::editor::ns_frame::tool_bar_enabled(i, frame);
        let toolbar_changed =
            ns_geometry_attribute(i, &saved_geometry, "tool-bar-external").truthy() != toolbar;
        let full_screen = matches!(ns_frame_parameter(i, frame, "fullscreen"),
            Value::Sym(mode) if matches!(i.symbol_name(mode).as_str(), "fullscreen" | "fullboth"));
        let (_, tools_height) =
            ns_geometry_pair(&ns_geometry_attribute(i, &saved_geometry, "tool-bar-size"));
        let toolbar_layout_changed = !full_screen
            && (tools_height > 0) != crate::editor::ns_frame::native_tool_bar_requested(i, frame);
        if (saved_geometry.is_nil() || toolbar_changed || toolbar_layout_changed)
            && let Some(backend) = i.frame_window_backend.clone()
        {
            let frame_id = frame.borrow().id;
            if let Ok(Some(metrics)) = backend.frame_geometry(i, frame_id) {
                saved_geometry = ns_native_frame_geometry_value(i, frame, metrics);
                let update_viewport = crate::editor::ns_frame::requested_viewport(frame).is_none();
                let mut frame = frame.borrow_mut();
                frame.params = crate::lisp::eval::plist_put_front(
                    &frame.params, &Value::Sym(key), saved_geometry.clone(),
                );
                if update_viewport {
                    for (name, pixels) in [
                        ("pixel-width", metrics.viewport_size.0),
                        ("pixel-height", metrics.viewport_size.1),
                    ] {
                        frame.params = crate::lisp::eval::plist_put_front(
                            &frame.params, &Value::Sym(i.q(name)), Value::Int(pixels),
                        );
                    }
                }
            }
        }
        if let Some((width, height)) = crate::editor::ns_frame::requested_viewport(frame)
            && !saved_geometry.is_nil()
        {
            let pair = |name| ns_geometry_pair(&ns_geometry_attribute(i, &saved_geometry, name));
            let (_, title_bar_height) = pair("title-bar-size");
            let (_, tool_bar_height) = pair("tool-bar-size");
            let outer_position = pair("outer-position");
            let viewport = (width as i128, height as i128);
            // Lisp sees the requested native size as soon as the request
            // is made, even while AppKit still has the resize queued.
            let metrics = crate::frontend::NativeFrameGeometry {
                outer_position,
                outer_size: (viewport.0, viewport.1 + title_bar_height + tool_bar_height),
                viewport_size: viewport,
                title_bar_height,
                tool_bar_height,
            };
            return ns_native_frame_geometry_value(i, frame, metrics);
        }
    }
    if !saved_geometry.is_nil() {
        return saved_geometry;
    }

    // Before the first GUI redisplay, report the frame parameters we have
    // and mark decoration sizes as unavailable.
    let outer_left = crate::editor::frame_pixel_left(i, frame);
    let outer_top = crate::editor::frame_pixel_top(i, frame);
    let outer_width = crate::editor::frame_pixel_width(i, frame) as i128;
    let outer_height = crate::editor::frame_pixel_height(i, frame) as i128;
    let internal_border = crate::editor::frame_internal_border_width(i, frame) as i128;
    let tool_bar_lines = ns_frame_parameter(i, frame, "tool-bar-lines")
        .int()
        .unwrap_or(0)
        .max(0);
    let tool_bar_height =
        tool_bar_lines.saturating_mul(crate::editor::frame_char_height(i, frame) as i128);
    let tool_bar_width = if tool_bar_height > 0 {
        outer_width
            .saturating_sub(internal_border.saturating_mul(2))
            .max(0)
    } else {
        0
    };
    let external_tool_bar = ns_frame_parameter(i, frame, "tool-bar-external");
    let configured_tool_bar_position = ns_frame_parameter(i, frame, "tool-bar-position");
    let tool_bar_position = if configured_tool_bar_position.is_nil() && tool_bar_height > 0 {
        Value::Sym(i.q("top"))
    } else {
        configured_tool_bar_position
    };
    let pair = |left, right| Value::cons(Value::Int(left), Value::Int(right));
    Value::list(vec![
        ns_geometry_entry(i, "outer-position", pair(outer_left, outer_top)),
        ns_geometry_entry(i, "outer-size", pair(outer_width, outer_height)),
        ns_geometry_entry(i, "external-border-size", pair(0, 0)),
        ns_geometry_entry(i, "title-bar-size", pair(0, 0)),
        ns_geometry_entry(i, "menu-bar-external", Value::Nil),
        ns_geometry_entry(i, "menu-bar-size", pair(0, 0)),
        ns_geometry_entry(i, "tool-bar-external", external_tool_bar),
        ns_geometry_entry(i, "tool-bar-position", tool_bar_position),
        ns_geometry_entry(i, "tool-bar-size", pair(tool_bar_width, tool_bar_height)),
        ns_geometry_entry(i, "internal-border-width", Value::Int(internal_border)),
    ])
}

fn ns_geometry_attribute(i: &Interp, geometry: &Value, name: &str) -> Value {
    let Some(key) = i.q_soft(name) else {
        return Value::Nil;
    };
    let mut tail = geometry.clone();
    while let Value::Cons(cell) = tail {
        let (entry, next) = {
            let cell = cell.borrow();
            (cell.car.clone(), cell.cdr.clone())
        };
        if let Value::Cons(pair) = entry {
            let pair = pair.borrow();
            if matches!(&pair.car, Value::Sym(symbol) if *symbol == key) {
                return pair.cdr.clone();
            }
        }
        tail = next;
    }
    Value::Nil
}

fn ns_geometry_pair(value: &Value) -> (i128, i128) {
    if let Value::Cons(pair) = value {
        let pair = pair.borrow();
        (pair.car.int().unwrap_or(0), pair.cdr.int().unwrap_or(0))
    } else {
        (0, 0)
    }
}

fn f_ns_frame_edges(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame_arg = a.first().cloned().unwrap_or(Value::Nil);
    let frame = crate::editor::frame_live(i, &frame_arg)?;
    if !cfg!(target_os = "macos") || !crate::editor::frame_is_nextstep(i, &frame) {
        return Err(winsys(i));
    }
    let geometry = ns_frame_geometry_value(i, &frame);
    let (outer_left, outer_top) =
        ns_geometry_pair(&ns_geometry_attribute(i, &geometry, "outer-position"));
    let (outer_width, outer_height) =
        ns_geometry_pair(&ns_geometry_attribute(i, &geometry, "outer-size"));
    let (border_width, border_height) =
        ns_geometry_pair(&ns_geometry_attribute(i, &geometry, "external-border-size"));
    let (_, title_bar_height) =
        ns_geometry_pair(&ns_geometry_attribute(i, &geometry, "title-bar-size"));
    let (_, tool_bar_height) =
        ns_geometry_pair(&ns_geometry_attribute(i, &geometry, "tool-bar-size"));
    let internal_border = ns_geometry_attribute(i, &geometry, "internal-border-width")
        .int()
        .unwrap_or(0);

    let native_left = outer_left.saturating_add(border_width);
    let native_top = outer_top
        .saturating_add(border_height)
        .saturating_add(title_bar_height);
    let native_right = outer_left
        .saturating_add(outer_width)
        .saturating_sub(border_width);
    let native_bottom = outer_top
        .saturating_add(outer_height)
        .saturating_sub(border_height);
    let outer_edges = {
        let key = i.q("outer-edges");
        matches!(a.get(1), Some(Value::Sym(symbol)) if *symbol == key)
    };
    let inner_edges = {
        let key = i.q("inner-edges");
        matches!(a.get(1), Some(Value::Sym(symbol)) if *symbol == key)
    };
    if outer_edges {
        return Ok(Value::list(vec![
            Value::Int(outer_left),
            Value::Int(outer_top),
            Value::Int(outer_left.saturating_add(outer_width)),
            Value::Int(outer_top.saturating_add(outer_height)),
        ]));
    }
    if inner_edges {
        return Ok(Value::list(vec![
            Value::Int(native_left.saturating_add(internal_border)),
            Value::Int(
                native_top
                    .saturating_add(tool_bar_height)
                    .saturating_add(internal_border),
            ),
            Value::Int(native_right.saturating_sub(internal_border)),
            Value::Int(native_bottom.saturating_sub(internal_border)),
        ]));
    }
    Ok(Value::list(vec![
        Value::Int(native_left),
        Value::Int(native_top),
        Value::Int(native_right),
        Value::Int(native_bottom),
    ]))
}

fn f_ns_frame_geometry(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame_arg = a.first().cloned().unwrap_or(Value::Nil);
    let frame = crate::editor::frame_live(i, &frame_arg)?;
    if !cfg!(target_os = "macos") || !crate::editor::frame_is_nextstep(i, &frame) {
        return Err(winsys(i));
    }
    Ok(ns_frame_geometry_value(i, &frame))
}

fn ns_window_system_in_use(i: &Interp) -> bool {
    cfg!(target_os = "macos")
        && i.selected_frame.as_ref().is_some_and(|frame| {
            !frame.borrow().dead && crate::editor::frame_is_graphical(i, frame)
        })
}

pub(super) fn f_ns_get_resource(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !ns_window_system_in_use(i) {
        return Err(winsys(i));
    }
    let Value::Str(name) = &a[1] else {
        return Err(i.wrong_type_mut("stringp", &a[1]));
    };
    let Some(o) = objc() else {
        return Err(winsys(i));
    };
    let name = name.borrow().to_unicode_lossy();
    let value = with_pool(o, |o| unsafe {
        let defaults = (o.id0)(cls(o, "NSUserDefaults"), sel(o, "standardUserDefaults"));
        if defaults == 0 {
            return None;
        }
        let key = ns_str(o, &name);
        let object = (o.id1)(defaults, sel(o, "objectForKey:"), key);
        if object == 0 {
            None
        } else {
            let description = (o.id0)(object, sel(o, "description"));
            Some(utf8(o, description))
        }
    });
    Ok(value.map(Value::string).unwrap_or(Value::Nil))
}

fn f_ns_set_resource(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !ns_window_system_in_use(i) {
        return Err(winsys(i));
    }
    let Value::Str(name) = &a[1] else {
        return Err(i.wrong_type_mut("stringp", &a[1]));
    };
    let name = name.borrow().to_unicode_lossy();
    let value = match &a[2] {
        Value::Nil => None,
        Value::Str(value) => Some(value.borrow().to_unicode_lossy()),
        other => return Err(i.wrong_type_mut("stringp", other)),
    };
    let Some(o) = objc() else {
        return Err(winsys(i));
    };
    let result = with_pool(o, |o| unsafe {
        let defaults = (o.id0)(cls(o, "NSUserDefaults"), sel(o, "standardUserDefaults"));
        if defaults == 0 {
            return Err("NSUserDefaults is unavailable".to_owned());
        }
        let key = ns_str(o, &name);
        if let Some(value) = &value {
            let value = ns_str(o, value);
            (o.void2)(defaults, sel(o, "setObject:forKey:"), value, key);
        } else {
            (o.void1)(defaults, sel(o, "removeObjectForKey:"), key);
        }
        Ok(())
    });
    result.map_err(|message| i.error(message))?;
    Ok(Value::Nil)
}

fn f_ns_emacs_info_panel(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let Some(backend) = i.about_panel_backend.clone() else {
        return Err(winsys(i));
    };
    let Some(frame) = i
        .selected_frame
        .clone()
        .filter(|frame| !frame.borrow().dead)
    else {
        return Err(winsys(i));
    };
    let frame_id = frame.borrow().id;
    let version = i
        .q_soft("emacs-version")
        .filter(|symbol| i.bound_p(*symbol))
        .map(|symbol| {
            i.princ_to_string(&i.symbol_value(symbol))
                .to_unicode_lossy()
        })
        .unwrap_or_else(|| "31.1".to_owned());
    backend
        .show(frame_id, &version)
        .map_err(|error| i.error(format!("Native About panel failed: {error}")))?;
    Ok(Value::Nil)
}

fn f_ns_mouse_absolute_pixel_position(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let Some(frame) = i
        .selected_frame
        .clone()
        .filter(|frame| !frame.borrow().dead)
    else {
        return Err(winsys(i));
    };
    if !cfg!(target_os = "macos") || !crate::editor::frame_is_graphical(i, &frame) {
        return Err(winsys(i));
    }
    let frame_id = frame.borrow().id;
    let current_position = i.frame_window_backend.clone().and_then(|backend| {
        backend
            .current_mouse_absolute_pixel_position(frame_id)
            .ok()
            .flatten()
    });
    let (x, y) = current_position.unwrap_or((0, 0));
    Ok(Value::Cons(Cons::new(Value::Int(x), Value::Int(y))))
}

fn f_ns_set_mouse_absolute_pixel_position(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let Some(frame) = i
        .selected_frame
        .clone()
        .filter(|frame| !frame.borrow().dead)
    else {
        return Err(winsys(i));
    };
    if !cfg!(target_os = "macos") {
        return Err(winsys(i));
    }
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Ok(Value::Nil);
    }
    let x = super::misc::mouse_coordinate(i, &a[0])?;
    let y = super::misc::mouse_coordinate(i, &a[1])?;
    super::misc::warp_mouse_absolute(i, &frame, x, y)?;
    Ok(Value::Nil)
}

fn f_ns_hide_emacs(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !cfg!(target_os = "macos") {
        return Err(winsys(i));
    }
    let Some(backend) = i.application_visibility_backend.clone() else {
        return Err(winsys(i));
    };
    let activate = i.q("activate");
    let activate_front = i.q("activate-front");
    let front_frame = matches!(&a[0], Value::Sym(symbol) if *symbol == activate_front);
    let activate_unhidden =
        front_frame || matches!(&a[0], Value::Sym(symbol) if *symbol == activate);
    let frame_id = i
        .selected_frame
        .as_ref()
        .filter(|frame| crate::editor::frame_is_graphical(i, frame))
        .map(|frame| frame.borrow().id);
    if front_frame
        && cfg!(target_os = "macos")
        && let (Some(frame_id), Some(frame_window_backend)) =
            (frame_id, i.frame_window_backend.clone())
    {
        frame_window_backend
            .prepare_frame(i, frame_id)
            .map_err(|error| i.error(format!("Application visibility failed: {error}")))?;
    }
    let result = if activate_unhidden {
        backend.activate_unhidden(frame_id, front_frame)
    } else if a[0].truthy() {
        backend.hide()
    } else {
        backend.unhide()
    };
    result.map_err(|error| i.error(format!("Application visibility failed: {error}")))?;
    Ok(Value::Nil)
}

fn f_ns_hide_others(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    if !cfg!(target_os = "macos") {
        return Err(winsys(i));
    }
    let Some(backend) = i.application_visibility_backend.clone() else {
        return Err(winsys(i));
    };
    backend
        .hide_other_apps()
        .map_err(|error| i.error(format!("Hiding other applications failed: {error}")))?;
    Ok(Value::Nil)
}

fn f_ns_read_file_name(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    fn optional_string(i: &mut Interp, value: Option<&Value>) -> Result<Option<String>, Flow> {
        match value {
            None | Some(Value::Nil) => Ok(None),
            Some(value) => super::want_string(i, value).map(|text| Some(text.to_unicode_lossy())),
        }
    }

    if !ns_window_system_in_use(i) {
        return Err(winsys(i));
    }
    let prompt = super::want_string(i, &a[0])?.to_unicode_lossy();
    let directory = optional_string(i, a.get(1))?;
    let must_match = a.get(2).is_some_and(Value::truthy);
    let initial = optional_string(i, a.get(3))?;
    let directory_only = a.get(4).is_some_and(Value::truthy);
    let frame_id = i.selected_frame.as_ref().map(|frame| frame.borrow().id);
    let Some(backend) = i.file_dialog_backend.clone() else {
        return Err(winsys(i));
    };
    let selected = backend
        .read_file_name_for_frame(
            frame_id,
            &prompt,
            directory.as_deref(),
            must_match,
            initial.as_deref(),
            directory_only,
        )
        .map_err(|error| i.error(format!("File dialog failed: {error}")))?;
    Ok(selected
        .map(|path| {
            Value::string(crate::lisp::text::EmacsText::from_os_str(path.as_os_str()))
        })
        .unwrap_or(Value::Nil))
}

fn f_ns_popup_color_panel(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !ns_window_system_in_use(i) {
        return Err(winsys(i));
    }
    let frame = crate::editor::frame_live(i, &a.first().cloned().unwrap_or(Value::Nil))?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(winsys(i));
    }
    let Some(backend) = i.color_panel_backend.clone() else {
        return Err(winsys(i));
    };
    backend
        .show(frame.borrow().id)
        .map_err(|error| i.error(format!("Color panel failed: {error}")))?;
    Ok(Value::Nil)
}

fn f_ns_show_character_palette(i: &mut Interp, _a: crate::lisp::Argv) -> EvalResult {
    let Some(frame) = i.selected_frame.clone() else {
        return Err(winsys(i));
    };
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(winsys(i));
    }
    let Some(backend) = i.color_panel_backend.clone() else {
        return Err(winsys(i));
    };
    let frame_id = frame.borrow().id;
    if cfg!(target_os = "macos")
        && let Some(frame_window_backend) = i.frame_window_backend.clone()
    {
        frame_window_backend
            .prepare_frame(i, frame_id)
            .map_err(|error| i.error(format!("Character palette failed: {error}")))?;
    }
    backend
        .show_character_palette(frame_id)
        .map_err(|error| i.error(format!("Character palette failed: {error}")))?;
    Ok(Value::Nil)
}

fn selection_symbol(i: &mut Interp, value: &Value) -> Result<SymId, Flow> {
    match value {
        Value::Nil => Ok(i.q("PRIMARY")),
        Value::Sym(symbol) => Ok(*symbol),
        other => Err(i.wrong_type_mut("symbolp", other)),
    }
}

fn selection_data_text(value: &Value) -> Option<String> {
    match value {
        Value::Str(text) => Some(text.borrow().to_unicode_lossy()),
        _ => None,
    }
}

fn require_selection_backend(
    i: &mut Interp,
) -> Result<std::rc::Rc<dyn crate::frontend::ClipboardBackend>, Flow> {
    i.clipboard_backend.clone().ok_or_else(|| winsys(i))
}

enum HostSelection {
    Clipboard,
    Primary,
}

impl HostSelection {
    fn for_symbol(
        i: &mut Interp,
        backend: &dyn crate::frontend::ClipboardBackend,
        selection: SymId,
    ) -> Option<Self> {
        if selection == i.q("CLIPBOARD") {
            Some(Self::Clipboard)
        } else if selection == i.q("PRIMARY") && backend.supports_primary_selection() {
            Some(Self::Primary)
        } else {
            None
        }
    }

    fn read(
        &self,
        backend: &dyn crate::frontend::ClipboardBackend,
    ) -> Result<Option<String>, String> {
        match self {
            Self::Clipboard => backend.read_text(),
            Self::Primary => backend.read_primary_text(),
        }
    }

    fn write(
        &self,
        backend: &dyn crate::frontend::ClipboardBackend,
        text: String,
    ) -> Result<(), String> {
        match self {
            Self::Clipboard => backend.write_text(text),
            Self::Primary => backend.write_primary_text(text),
        }
    }
}

fn f_ns_own_selection_internal(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let backend = require_selection_backend(i)?;
    let selection = selection_symbol(i, &a[0])?;
    let value = a[1].clone();
    let change_count = if let Some(host) = HostSelection::for_symbol(i, backend.as_ref(), selection)
        && let Some(text) = selection_data_text(&value)
    {
        if matches!(&host, HostSelection::Clipboard) {
            backend
                .write_text_with_change_count(text)
                .map_err(|error| i.error(format!("Clipboard write failed: {error}")))?
        } else {
            host.write(backend.as_ref(), text)
                .map_err(|error| i.error(format!("Clipboard write failed: {error}")))?;
            None
        }
    } else {
        None
    };
    if let Some(change_count) = change_count {
        i.nsgui_selection_change_counts
            .insert(selection, change_count);
    } else {
        i.nsgui_selection_change_counts.remove(&selection);
    }
    i.nsgui_selections.insert(selection, value.clone());
    Ok(value)
}

fn f_ns_disown_selection_internal(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let backend = require_selection_backend(i)?;
    let selection = selection_symbol(i, &a[0])?;
    let change_count = i.nsgui_selection_change_counts.get(&selection).copied();
    if let Some(host) = HostSelection::for_symbol(i, backend.as_ref(), selection) {
        if matches!(&host, HostSelection::Clipboard) {
            if let Some(change_count) = change_count {
                backend
                    .clear_text_if_change_count(change_count)
                    .map_err(|error| i.error(format!("Clipboard write failed: {error}")))?;
            } else if let Some(owned_text) = i
                .nsgui_selections
                .get(&selection)
                .and_then(selection_data_text)
            {
                let current = host
                    .read(backend.as_ref())
                    .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?;
                if current.as_deref() == Some(owned_text.as_str()) {
                    if matches!(&host, HostSelection::Clipboard) {
                        backend
                            .clear_text()
                            .map_err(|error| i.error(format!("Clipboard write failed: {error}")))?;
                    } else {
                        host.write(backend.as_ref(), String::new())
                            .map_err(|error| i.error(format!("Clipboard write failed: {error}")))?;
                    }
                }
            }
        } else if let Some(owned_text) = i
            .nsgui_selections
            .get(&selection)
            .and_then(selection_data_text)
        {
            let current = host
                .read(backend.as_ref())
                .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?;
            if current.as_deref() == Some(owned_text.as_str()) {
                host.write(backend.as_ref(), String::new())
                    .map_err(|error| i.error(format!("Clipboard write failed: {error}")))?;
            }
        }
    }
    i.nsgui_selection_change_counts.remove(&selection);
    i.nsgui_selections.remove(&selection);
    Ok(Value::Nil)
}

fn f_ns_get_selection(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let backend = require_selection_backend(i)?;
    let selection = selection_symbol(i, &a[0])?;
    let target = match &a[1] {
        Value::Sym(target) => *target,
        other => return Err(i.wrong_type_mut("symbolp", other)),
    };
    let target_name = i.symbol_name(target);
    if target_name == "TIMESTAMP" {
        return Ok(Value::Nil);
    }
    if target_name == "TARGETS" {
        if matches!(
            HostSelection::for_symbol(i, backend.as_ref(), selection),
            Some(HostSelection::Clipboard)
        ) && let Some(info) = backend
            .clipboard_info()
            .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?
        {
            let mut targets = vec![target];
            for name in info.targets {
                let target = i.q(&name);
                if !targets.contains(&target) {
                    targets.push(target);
                }
            }
            return Ok(Value::vector(
                targets.into_iter().map(Value::Sym).collect(),
            ));
        }
        let string = i.q("STRING");
        return Ok(Value::vector(vec![Value::Sym(string)]));
    }
    if !matches!(target_name.as_str(), "STRING" | "TEXT" | "UTF8_STRING") {
        return Ok(Value::Nil);
    }
    if nsgui_selection_is_owned(i, selection, backend.as_ref())? {
        return Ok(i
            .nsgui_selections
            .get(&selection)
            .cloned()
            .unwrap_or(Value::Nil));
    }
    if let Some(host) = HostSelection::for_symbol(i, backend.as_ref(), selection) {
        let text = host
            .read(backend.as_ref())
            .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?;
        return Ok(text.map(Value::string).unwrap_or(Value::Nil));
    }
    Ok(i.nsgui_selections
        .get(&selection)
        .and_then(selection_data_text)
        .map(Value::string)
        .unwrap_or(Value::Nil))
}

fn f_ns_selection_exists_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let Some(backend) = i.clipboard_backend.clone() else {
        return Ok(Value::Nil);
    };
    let selection = selection_symbol(i, a.first().unwrap_or(&Value::Nil))?;
    let exists = if let Some(host) = HostSelection::for_symbol(i, backend.as_ref(), selection) {
        if matches!(&host, HostSelection::Clipboard) {
            if let Some(info) = backend
                .clipboard_info()
                .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?
            {
                info.has_data
            } else {
                host.read(backend.as_ref())
                    .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?
                    .is_some()
            }
        } else {
            host.read(backend.as_ref())
                .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?
                .is_some()
        }
    } else {
        i.nsgui_selections.contains_key(&selection)
    };
    Ok(Value::from_bool(exists))
}

fn nsgui_selection_is_owned(
    i: &mut Interp,
    selection: SymId,
    backend: &dyn crate::frontend::ClipboardBackend,
) -> Result<bool, Flow> {
    let owns = if let Some(host) = HostSelection::for_symbol(i, backend, selection) {
        if matches!(&host, HostSelection::Clipboard)
            && let Some(expected) = i.nsgui_selection_change_counts.get(&selection).copied()
        {
            backend
                .clipboard_change_count()
                .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?
                .is_some_and(|current| current == expected)
        } else {
            let selected = i
                .nsgui_selections
                .get(&selection)
                .and_then(selection_data_text);
            match selected {
                Some(selected) => host
                    .read(backend)
                    .map_err(|error| i.error(format!("Clipboard read failed: {error}")))?
                    .is_some_and(|current| current == selected),
                None => false,
            }
        }
    } else {
        i.nsgui_selections.contains_key(&selection)
    };
    Ok(owns)
}

fn f_ns_selection_owner_p(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let backend = require_selection_backend(i)?;
    let selection = selection_symbol(i, a.first().unwrap_or(&Value::Nil))?;
    let owns = nsgui_selection_is_owned(i, selection, backend.as_ref())?;
    Ok(Value::from_bool(owns))
}

/// `ns-send-items': GNU nsselect.m CHECK_LISTs ITEMS and checks each
/// element is a string ("Element not a string") before the
/// window-system check is reached.
fn f_ns_send_items(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let mut cur = a[0].clone();
    let mut items = Vec::new();
    loop {
        match cur {
            Value::Nil => break,
            Value::Cons(c) => {
                let (car, cdr) = {
                    let cb = c.borrow();
                    (cb.car.clone(), cb.cdr.clone())
                };
                if let Value::Str(item) = &car {
                    items.push(item.borrow().to_unicode_lossy());
                } else {
                    let err = i.q("error");
                    return Err(
                        i.signal_data(err, vec![Value::string("Element not a string"), car])
                    );
                }
                cur = cdr;
            }
            other => return Err(i.wrong_type_mut("listp", &other)),
        }
    }
    if !ns_window_system_in_use(i) {
        return Err(winsys(i));
    }
    if items.is_empty() {
        return Ok(Value::Nil);
    }
    let frame_id = i
        .selected_frame
        .as_ref()
        .filter(|frame| crate::editor::frame_is_nextstep(i, frame))
        .map(|frame| frame.borrow().id)
        .ok_or_else(|| winsys(i))?;
    let Some(backend) = i.frame_window_backend.clone() else {
        return Err(winsys(i));
    };
    backend
        .prepare_frame(i, frame_id)
        .and_then(|()| backend.send_items(frame_id, items))
        .map_err(|error| i.error(format!("Sharing items failed: {error}")))?;
    Ok(Value::Nil)
}

/// `ns-frame-restack': GNU nsfns.m decodes FRAME1 then FRAME2 with
/// decode_live_frame, then hits check_window_system.
fn f_ns_frame_restack(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame1 = crate::editor::frame_live(i, &a[0])?;
    let frame2 = crate::editor::frame_live(i, &a[1])?;
    if !crate::editor::frame_is_nextstep(i, &frame1)
        || !crate::editor::frame_is_nextstep(i, &frame2)
    {
        return Err(winsys(i));
    }
    let frame1_id = frame1.borrow().id;
    let frame2_id = frame2.borrow().id;
    let Some(backend) = i.frame_window_backend.clone() else {
        return Err(winsys(i));
    };
    backend
        .prepare_frame(i, frame1_id)
        .and_then(|()| backend.prepare_frame(i, frame2_id))
        .and_then(|()| backend.restack(frame1_id, frame2_id, a.get(2).is_some_and(Value::truthy)))
        .map_err(|error| i.error(format!("Unable to restack NS frames: {error}")))?;
    Ok(Value::Nil)
}

fn f_ns_set_auto_hide_menu_bar(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    const AUTO_HIDE_MENU_BAR: usize = 1 << 2;
    let Some(o) = objc() else {
        return Err(winsys(i));
    };
    let app = ns_app(o);
    if app == 0 {
        return Err(winsys(i));
    }
    let current = unsafe { (o.int0)(app, sel(o, "presentationOptions")) as usize };
    let options = if a[0].truthy() {
        current | AUTO_HIDE_MENU_BAR
    } else {
        current & !AUTO_HIDE_MENU_BAR
    };
    unsafe {
        (o.void1)(app, sel(o, "setPresentationOptions:"), options);
    }
    Ok(Value::Nil)
}

/// `ns-begin-drag': GNU nsselect.m rejects a nil PBOARD first, then decodes
/// the frame and waits for the host drag session to complete.
fn decode_file_drag_path(path: &str) -> Result<String, String> {
    let path = if let Some(uri) = path.strip_prefix("file://") {
        if uri.starts_with('/') {
            uri
        } else if let Some(uri) = uri.strip_prefix("localhost/") {
            return decode_file_drag_path(&format!("file:///{uri}"));
        } else {
            return Err("File drag URI has a non-local host".to_owned());
        }
    } else {
        return Ok(path.to_owned());
    };

    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
        {
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Ok(String::from_utf8_lossy(&decoded).into_owned())
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn file_drag_paths(i: &mut Interp, value: &Value) -> Result<Vec<String>, Flow> {
    let entries = match value {
        Value::Str(_) => vec![value.clone()],
        Value::Nil => Vec::new(),
        _ => value
            .list_to_vec()
            .map_err(|_| i.wrong_type_mut("listp", value))?,
    };
    entries
        .iter()
        .map(|entry| {
            let path = super::want_string(i, entry)?.to_unicode_lossy();
            decode_file_drag_path(&path).map_err(|error| i.error(error))
        })
        .collect()
}

fn f_ns_begin_drag(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if a[1].is_nil() {
        return Err(i.error("Empty pasteboard"));
    }
    let frame = crate::editor::frame_live(i, &a[0])?;
    if !crate::editor::frame_is_graphical(i, &frame) {
        return Err(i.error("Window system frame should be used"));
    }
    let Some(backend) = i.drag_backend.clone() else {
        return Err(winsys(i));
    };

    let entries = a[1]
        .list_to_vec()
        .map_err(|_| i.wrong_type_mut("listp", &a[1]))?;
    let mut text = None;
    let mut files = Vec::new();
    for entry in entries {
        let Value::Cons(entry) = entry else {
            continue;
        };
        let (kind, value) = {
            let entry = entry.borrow();
            (entry.car.clone(), entry.cdr.clone())
        };
        if matches!(&kind, Value::Sym(symbol) if i.symbol_name(*symbol).as_str() == "string") {
            text = Some(super::want_string(i, &value)?.to_unicode_lossy());
        } else if matches!(&kind, Value::Sym(symbol) if i.symbol_name(*symbol).as_str() == "file") {
            files.extend(file_drag_paths(i, &value)?);
        }
    }
    if files.is_empty() && text.is_none() {
        return Ok(Value::Nil);
    }
    let action = match a.get(2) {
        None | Some(Value::Nil) => crate::frontend::DragAction::Copy,
        Some(Value::Sym(symbol)) => match i.symbol_name(*symbol).as_str() {
            "XdndActionCopy" => crate::frontend::DragAction::Copy,
            "XdndActionMove" => crate::frontend::DragAction::Move,
            "XdndActionLink" => crate::frontend::DragAction::Link,
            "XdndActionPrivate" => crate::frontend::DragAction::Private,
            _ => return Err(i.error("Invalid drag action")),
        },
        Some(value) => return Err(i.wrong_type_mut("symbolp", value)),
    };
    let return_frame = match a.get(3) {
        Some(Value::Sym(symbol)) if i.symbol_name(*symbol).as_str() == "now" => {
            crate::frontend::DragReturnFrameMode::Now
        }
        Some(value) if !value.is_nil() => crate::frontend::DragReturnFrameMode::Eventually,
        _ => crate::frontend::DragReturnFrameMode::Never,
    };
    let allow_same_frame = a.get(4).is_some_and(|value| !value.is_nil());
    let follow_tooltip = a.get(5).is_some_and(|value| !value.is_nil());
    let tooltip = if follow_tooltip {
        i.gui_tip.as_ref().map(|tooltip| tooltip.text.clone())
    } else {
        None
    };
    let result = backend
        .begin_drag(
            frame.borrow().id,
            text.as_deref(),
            &files,
            action,
            return_frame,
            allow_same_frame,
            follow_tooltip,
            tooltip.as_deref(),
        )
        .map_err(|error| i.error(format!("Drag and drop failed: {error}")))?;
    if follow_tooltip {
        crate::lisp::builtins::misc::clear_gui_tip(i)?;
    }
    let result = match result {
        crate::frontend::DragResult::Cancelled => Value::Nil,
        crate::frontend::DragResult::ReturnFrame(frame_id)
            if return_frame != crate::frontend::DragReturnFrameMode::Never =>
        {
            i.frames
                .iter()
                .find(|frame| frame.borrow().id == frame_id)
                .cloned()
                .map(Value::Frame)
                .unwrap_or(Value::Nil)
        }
        crate::frontend::DragResult::ReturnFrame(_) => Value::Nil,
        crate::frontend::DragResult::Action(crate::frontend::DragAction::Copy) => {
            Value::Sym(i.q("XdndActionCopy"))
        }
        crate::frontend::DragResult::Action(crate::frontend::DragAction::Move) => {
            Value::Sym(i.q("XdndActionMove"))
        }
        crate::frontend::DragResult::Action(crate::frontend::DragAction::Link) => {
            Value::Sym(i.q("XdndActionLink"))
        }
        crate::frontend::DragResult::Action(crate::frontend::DragAction::Private) => {
            Value::Sym(i.q("XdndActionPrivate"))
        }
    };
    Ok(result)
}
// f_ns_do_applescript defined below — GNU CHECK_STRINGs SCRIPT first.
winsys_fn!(f_x_apply_session_resources);

/// `ns-perform-service': GNU checks SERVICE is a string *before*
/// `check_window_system'.
fn f_ns_perform_service(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let Value::Str(service) = &a[0] else {
        return Err(i.wrong_type_mut("stringp", &a[0]));
    };
    if !ns_window_system_in_use(i) {
        return Err(winsys(i));
    }
    let send = match &a[1] {
        Value::Nil => None,
        Value::Str(send) => Some(send.borrow().to_unicode_lossy()),
        other => return Err(i.wrong_type_mut("stringp", other)),
    };
    let Some(backend) = i.native_service_backend.clone() else {
        return Err(winsys(i));
    };
    let service = service.borrow().to_unicode_lossy();
    match backend.perform_service(&service, send.as_deref()) {
        Ok(Some(result)) => Ok(Value::string(result)),
        Ok(None) => Ok(Value::Nil),
        Err(message) if message == "service not available" => {
            let quit = i.q("quit");
            Err(i.signal_data(quit, vec![Value::string(message)]))
        }
        Err(message) => Err(i.error(message)),
    }
}

/// `ns-do-applescript': GNU CHECK_STRINGs SCRIPT *before*
/// `check_window_system' (nsfns.m order), same as ns-perform-service.
fn f_ns_do_applescript(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    if !matches!(a[0], Value::Str(_)) {
        return Err(i.wrong_type_mut("stringp", &a[0]));
    }
    let Some(backend) = i.apple_script_backend.clone() else {
        return Err(winsys(i));
    };
    let Value::Str(script) = &a[0] else {
        unreachable!();
    };
    let script = script.borrow().to_unicode_lossy();
    let result = backend
        .execute(&script)
        .map_err(|error| i.error(format!("AppleScript failed: {error}")))?;
    Ok(match result {
        crate::frontend::AppleScriptResult::Nil => Value::Nil,
        crate::frontend::AppleScriptResult::String(value) => Value::string(value),
        crate::frontend::AppleScriptResult::Integer(value) => Value::Int(value),
        crate::frontend::AppleScriptResult::Other => Value::t(),
    })
}

// ---------------------------------------------------------------------------
// Native frame ordering and window-system queries
// ---------------------------------------------------------------------------

fn frame_parent(frame: &crate::editor::FrameRef, parent_key: &Value) -> Option<crate::editor::FrameRef> {
    match crate::lisp::eval::plist_get_v(&frame.borrow().params, parent_key) {
        Value::Frame(parent) => Some(parent),
        _ => None,
    }
}

fn frame_is_child_of(
    frame: &crate::editor::FrameRef,
    ancestor_id: usize,
    parent_key: &Value,
) -> bool {
    let mut current = frame.clone();
    let mut visited = Vec::new();
    while let Some(parent) = frame_parent(&current, parent_key) {
        let id = parent.borrow().id;
        if id == ancestor_id {
            return true;
        }
        if visited.contains(&id) {
            return false;
        }
        visited.push(id);
        current = parent;
    }
    false
}

fn f_frame_list_z_order_for(
    i: &mut Interp,
    a: crate::lisp::Argv,
    window_system: &str,
) -> EvalResult {
    let frame_matches = |i: &Interp, frame: &crate::lisp::value::FrameRef| {
        matches!(crate::editor::frame_system_type(i, frame),
                 Value::Sym(system) if i.symbol_name(system) == window_system)
    };
    let parent_id = match a.get(0) {
        Some(Value::Frame(parent)) if !parent.borrow().dead => Some(parent.borrow().id),
        _ => None,
    };
    let order = if let Some(backend) = i.frame_window_backend.clone() {
        backend
            .frame_list_z_order()
            .map_err(|error| i.error(format!("Unable to read native frame order: {error}")))?
    } else {
        // The fallback is useful for headless tests and frame-list queries
        // before a native backend has been installed.
        let mut order = Vec::new();
        if let Some(frame) = i.selected_frame.as_ref()
            && !frame.borrow().dead
            && frame_matches(i, frame)
        {
            order.push(frame.borrow().id);
        }
        for frame in &i.frames {
            let frame_ref = frame.borrow();
            if !frame_ref.dead
                && frame_matches(i, frame)
                && !order.contains(&frame_ref.id)
            {
                order.push(frame_ref.id);
            }
        }
        order
    };

        let parent_key = Value::Sym(i.q("parent-frame"));
    let frames = i.frames.clone();
    let frames = order
        .into_iter()
        .filter_map(|id| {
            let frame = frames
                .iter()
                .find(|frame| frame.borrow().id == id && !frame.borrow().dead)?
                .clone();
            if !frame_matches(i, &frame)
                || parent_id.is_some_and(|parent| !frame_is_child_of(&frame, parent, &parent_key))
            {
                return None;
            }
            Some(Value::Frame(frame))
        })
        .collect();
    Ok(Value::list(frames))
}

fn f_ns_frame_list_z_order(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_frame_list_z_order_for(i, a, "ns")
}

fn f_gpui_frame_list_z_order(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    f_frame_list_z_order_for(i, a, "gpui")
}

fn f_gpui_frame_restack(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let frame1 = crate::editor::frame_live(i, &a[0])?;
    let frame2 = crate::editor::frame_live(i, &a[1])?;
    if !crate::editor::frame_is_gpui(i, &frame1) || !crate::editor::frame_is_gpui(i, &frame2) {
        return Err(winsys(i));
    }
    let frame1_id = frame1.borrow().id;
    let frame2_id = frame2.borrow().id;
    let Some(backend) = i.frame_window_backend.clone() else {
        return Err(winsys(i));
    };
    backend
        .prepare_frame(i, frame1_id)
        .and_then(|()| backend.prepare_frame(i, frame2_id))
        .and_then(|()| backend.restack(frame1_id, frame2_id, a.get(2).is_some_and(Value::truthy)))
        .map_err(|error| i.error(format!("Unable to restack GPUI frames: {error}")))?;
    Ok(Value::Nil)
}

fn f_ns_display_monitor_attributes_list(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let terminal = a.first().cloned().unwrap_or(Value::Nil);
    let frame = match &terminal {
        Value::Nil | Value::Frame(_) => Some(crate::editor::frame_live(i, &terminal)?),
        value if crate::editor::is_ns_terminal(i, value) => crate::editor::ns_frame::live_frame(i),
        value if crate::editor::is_terminal(i, value) => None,
        other => return Err(i.wrong_type_mut("terminal-live-p", other)),
    };
    if (crate::editor::is_ns_terminal(i, &terminal)
        || frame.as_ref().is_some_and(|frame| crate::editor::frame_is_nextstep(i, frame)))
        && let Some(attributes) = crate::lisp::builtins::misc::appkit_monitor_attributes(i)?
    {
        return Ok(attributes);
    }
    Ok(frame
        .filter(|frame| crate::editor::frame_is_nextstep(i, frame))
        .map_or(Value::Nil, |frame| {
            crate::lisp::builtins::misc::monitor_attributes_list(i, &frame)
        }))
}

fn f_ns_list_services(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    // GNU's NS_IMPL_COCOA branch returns nil unconditionally.
    let _ = (i, a);
    Ok(Value::Nil)
}

fn f_ns_reset_menu(i: &mut Interp, a: crate::lisp::Argv) -> EvalResult {
    let _ = (i, a);
    Ok(Value::Nil)
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(crate) static SUBRS: &[Subr] = &[
    S!(
        "ns-font-name",
        1,
        1,
        f_ns_font_name,
        "Determine font PostScript or family name for font NAME."
    ),
    S!(
        "ns-process-is-accessibility-trusted",
        0,
        0,
        f_ns_process_is_accessibility_trusted,
        "Return non-nil if Emacs is trusted by macOS Accessibility."
    ),
    S!(
        "ns-list-colors",
        0,
        1,
        f_ns_list_colors,
        "Return a list of all available colors."
    ),
    S!(
        "ns-badge",
        1,
        1,
        f_ns_badge,
        "Set the app icon badge to BADGE."
    ),
    S!(
        "ns-request-user-attention",
        1,
        1,
        f_ns_request_user_attention,
        "Bounce the app dock icon to request user attention."
    ),
    S!(
        "ns-progress-indicator",
        1,
        1,
        f_ns_progress_indicator,
        "Show a progress indicator on the app dock icon."
    ),
    S!(
        "ns-block-system-sleep",
        2,
        2,
        f_ns_block_system_sleep,
        "Block system idle sleep."
    ),
    S!(
        "ns-unblock-system-sleep",
        1,
        1,
        f_ns_unblock_system_sleep,
        "Unblock system idle sleep."
    ),
    S!(
        "ns-get-resource",
        2,
        2,
        f_ns_get_resource,
        "Return the value of the property NAME of OWNER from the defaults database."
    ),
    S!(
        "ns-set-resource",
        3,
        3,
        f_ns_set_resource,
        "Set property NAME of OWNER to VALUE, from the defaults database."
    ),
    S!(
        "ns-hide-emacs",
        1,
        1,
        f_ns_hide_emacs,
        "Hide Emacs (TYPE says whether to unhide)."
    ),
    S!(
        "ns-hide-others",
        0,
        0,
        f_ns_hide_others,
        "Hide all applications except Emacs."
    ),
    S!(
        "ns-emacs-info-panel",
        0,
        0,
        f_ns_emacs_info_panel,
        "Show the Emacs info panel."
    ),
    S!(
        "ns-popup-color-panel",
        0,
        1,
        f_ns_popup_color_panel,
        "Pop up the NS color panel."
    ),
    S!(
        "ns-read-file-name",
        1,
        5,
        f_ns_read_file_name,
        "Use a graphical panel to read a file name."
    ),
    S!(
        "ns-perform-service",
        2,
        2,
        f_ns_perform_service,
        "Perform Nextstep SERVICE on SEND."
    ),
    S!(
        "ns-send-items",
        1,
        1,
        f_ns_send_items,
        "Send ITEMS to the pasteboard for a service."
    ),
    S!(
        "ns-frame-restack",
        2,
        3,
        f_ns_frame_restack,
        "Restack FRAME1 above FRAME2."
    ),
    S!(
        "ns-set-auto-hide-menu-bar",
        1,
        1,
        f_ns_set_auto_hide_menu_bar,
        "Set whether the native macOS menu bar is automatically hidden."
    ),
    S!(
        "ns-frame-edges",
        0,
        2,
        f_ns_frame_edges,
        "Return edge coordinates of FRAME."
    ),
    S!(
        "ns-frame-geometry",
        0,
        1,
        f_ns_frame_geometry,
        "Return geometric attributes of FRAME."
    ),
    S!(
        "gpui-frame-list-z-order",
        0,
        1,
        f_gpui_frame_list_z_order,
        "Return GPUI frames in native Z (stacking) order."
    ),
    S!(
        "gpui-frame-restack",
        2,
        3,
        f_gpui_frame_restack,
        "Restack two GPUI frames without changing input focus."
    ),
    S!(
        "ns-frame-list-z-order",
        0,
        1,
        f_ns_frame_list_z_order,
        "Return list of Emacs' frames, in Z (stacking) order."
    ),
    S!(
        "ns-mouse-absolute-pixel-position",
        0,
        0,
        f_ns_mouse_absolute_pixel_position,
        "Return absolute mouse position."
    ),
    S!(
        "ns-set-mouse-absolute-pixel-position",
        2,
        2,
        f_ns_set_mouse_absolute_pixel_position,
        "Move mouse pointer to absolute pixel position."
    ),
    S!(
        "ns-display-monitor-attributes-list",
        0,
        1,
        f_ns_display_monitor_attributes_list,
        "Return list of monitor attributes."
    ),
    S!(
        "ns-show-character-palette",
        0,
        0,
        f_ns_show_character_palette,
        "Show the character palette."
    ),
    S!(
        "ns-own-selection-internal",
        2,
        2,
        f_ns_own_selection_internal,
        "Assert an NS selection of type SELECTION and value VALUE."
    ),
    S!(
        "ns-disown-selection-internal",
        1,
        1,
        f_ns_disown_selection_internal,
        "If we own the selection SELECTION, disown it."
    ),
    S!(
        "ns-get-selection",
        2,
        2,
        f_ns_get_selection,
        "Return text selected from some Nextstep window."
    ),
    S!(
        "ns-selection-exists-p",
        0,
        1,
        f_ns_selection_exists_p,
        "Whether there is an owner for the given X selection."
    ),
    S!(
        "ns-selection-owner-p",
        0,
        1,
        f_ns_selection_owner_p,
        "Whether the current Emacs process owns the given selection."
    ),
    S!(
        "ns-begin-drag",
        3,
        6,
        f_ns_begin_drag,
        "Drag and drop an item described by TARGETS."
    ),
    S!(
        "ns-list-services",
        0,
        0,
        f_ns_list_services,
        "List available Nextstep services."
    ),
    S!(
        "ns-reset-menu",
        0,
        0,
        f_ns_reset_menu,
        "Reset the menu bar."
    ),
    S!(
        "ns-do-applescript",
        1,
        1,
        f_ns_do_applescript,
        "Compile and execute AppleScript SCRIPT."
    ),
    S!(
        "x-apply-session-resources",
        0,
        0,
        f_x_apply_session_resources,
        "Apply session resources."
    ),
];

#[cfg(test)]
mod symbol_identity_tests {
    use super::*;
    use crate::lisp::obarray::Obarray;

    #[test]
    fn ns_geometry_lookup_keeps_key_identity_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = Obarray::new();
        let key = interp.q("outer-position");
        let geometry = Value::list(vec![Value::cons(Value::Sym(key), Value::Int(42))]);
        assert!(interp.obarray.unintern_symbol(key));

        let replacement = interp.intern("outer-position");

        assert_ne!(key, replacement);
        assert!(matches!(
            ns_geometry_attribute(&interp, &geometry, "outer-position"),
            Value::Int(42)
        ));
    }
}
