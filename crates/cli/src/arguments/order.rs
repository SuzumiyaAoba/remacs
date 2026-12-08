//! Process the initial argv in the priority order used by GNU emacs.c.
//! Lisp receives the original spellings and performs action-option completion.

use std::cmp::Reverse;

// Short name, long name, startup priority, separate operand.
const STANDARD: &[(&str, &str, i16, bool)] = &[
    ("-version", "--version", 150, false),
    ("-fingerprint", "--fingerprint", 140, false),
    ("-chdir", "--chdir", 130, true),
    ("-t", "--terminal", 120, true),
    ("-nw", "--no-window-system", 110, false),
    ("-nw", "--no-windows", 110, false),
    ("-batch", "--batch", 100, false),
    ("-script", "--script", 100, true),
    ("-daemon", "--daemon", 99, false),
    ("-bg-daemon", "--bg-daemon", 99, false),
    ("-fg-daemon", "--fg-daemon", 99, false),
    ("-help", "--help", 90, false),
    ("-nl", "--no-loadup", 70, false),
    ("-nsl", "--no-site-lisp", 65, false),
    ("-no-build-details", "--no-build-details", 63, false),
    ("-module-assertions", "--module-assertions", 62, false),
    ("-d", "--display", 60, true),
    ("-display", "", 60, true),
    ("-Q", "--quick", 55, false),
    ("-quick", "", 55, false),
    ("-x", "", 55, false),
    ("-q", "--no-init-file", 50, false),
    ("-no-init-file", "", 50, false),
    ("-init-directory", "--init-directory", 30, true),
    ("-no-x-resources", "--no-x-resources", 40, false),
    ("-no-site-file", "--no-site-file", 40, false),
    ("-no-comp-spawn", "--no-comp-spawn", 60, false),
    ("-u", "--user", 30, true),
    ("-user", "", 30, true),
    ("-debug-init", "--debug-init", 20, false),
    ("-iconic", "--iconic", 15, false),
    ("-D", "--basic-display", 12, false),
    ("-basic-display", "", 12, false),
    ("-nbc", "--no-blinking-cursor", 12, false),
    ("-nbi", "--no-bitmap-icon", 10, false),
    ("-bg", "--background-color", 10, true),
    ("-background", "", 10, true),
    ("-fg", "--foreground-color", 10, true),
    ("-foreground", "", 10, true),
    ("-bd", "--border-color", 10, true),
    ("-bw", "--border-width", 10, true),
    ("-ib", "--internal-border", 10, true),
    ("-ms", "--mouse-color", 10, true),
    ("-cr", "--cursor-color", 10, true),
    ("-fn", "--font", 10, true),
    ("-font", "", 10, true),
    ("-fs", "--fullscreen", 10, false),
    ("-fw", "--fullwidth", 10, false),
    ("-fh", "--fullheight", 10, false),
    ("-mm", "--maximized", 10, false),
    ("-g", "--geometry", 10, true),
    ("-geometry", "", 10, true),
    ("-T", "--title", 10, true),
    ("-title", "", 10, true),
    ("-name", "--name", 10, true),
    ("-xrm", "--xrm", 10, true),
    ("-parent-id", "--parent-id", 10, true),
    ("-r", "--reverse-video", 5, false),
    ("-rv", "", 5, false),
    ("-reverse", "", 5, false),
    ("-hb", "--horizontal-scroll-bars", 5, false),
    ("-vb", "--vertical-scroll-bars", 5, false),
    ("-color", "--color", 5, false),
    ("-no-splash", "--no-splash", 3, false),
    ("-no-desktop", "--no-desktop", 3, false),
    ("-temacs", "--temacs", 1, true),
    ("-dump-file", "--dump-file", 1, true),
    #[cfg(target_os = "macos")]
    ("-NSAutoLaunch", "", 5, true),
    #[cfg(target_os = "macos")]
    ("-NXAutoLaunch", "", 5, true),
    #[cfg(target_os = "macos")]
    ("-_NSMachLaunch", "", 85, true),
    #[cfg(target_os = "macos")]
    ("-MachLaunch", "", 85, true),
    #[cfg(target_os = "macos")]
    ("-macosx", "", 85, false),
    #[cfg(target_os = "macos")]
    ("-NSHost", "", 85, true),
    ("-L", "--directory", 0, true),
    ("-directory", "", 0, true),
    ("-l", "--load", 0, true),
    ("-load", "", 0, true),
    ("-scriptload", "", 0, true),
    ("-f", "--funcall", 0, true),
    ("-funcall", "", 0, true),
    ("-eval", "--eval", 0, true),
    ("-execute", "--execute", 0, true),
    ("-find-file", "--find-file", 0, true),
    ("-visit", "--visit", 0, true),
    ("-file", "--file", 0, true),
    ("-insert", "--insert", 0, true),
    #[cfg(target_os = "macos")]
    ("-NXOpen", "", 0, true),
    #[cfg(target_os = "macos")]
    ("-NXOpenTemp", "", 0, true),
    #[cfg(target_os = "macos")]
    ("-NSOpen", "", 0, true),
    #[cfg(target_os = "macos")]
    ("-NSOpenTemp", "", 0, true),
    #[cfg(target_os = "macos")]
    ("-GSFilePath", "", 0, true),
    ("-kill", "--kill", -10, false),
    ("--ieval", "", 0, true),
];

#[derive(Clone, Copy)]
pub(super) struct Shape {
    priority: i16,
    pub(super) takes_operand: bool,
}

pub(super) fn shape(raw: &str) -> Option<Shape> {
    classify(raw).ok().flatten()
}

/// Resolve an unambiguous spelling using the same table as argv sorting.
fn long_option(name: &str) -> Result<Option<&'static (&'static str, &'static str, i16, bool)>, ()> {
    let mut matches = STANDARD.iter().filter(|(_, long, ..)| long.starts_with(name));
    let Some(first) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(());
    }
    Ok(Some(first))
}

pub(super) fn startup_long_name(name: &str) -> Option<&'static str> {
    if !name.starts_with("--") || name.len() < 3 {
        return None;
    }
    let (_, long, ..) = long_option(name).ok().flatten()?;
    match *long {
        "--batch" if name.len() >= 5 => Some(long),
        "--terminal" | "--fingerprint" if name.len() >= 4 => Some(long),
        "--no-window-system" | "--no-windows" if name.len() >= 6 => Some(long),
        "--script" | "--help" | "--version" => Some(long),
        _ => None,
    }
}

fn classify(raw: &str) -> Result<Option<Shape>, ()> {
    let exact = STANDARD.iter().find(|(short, ..)| *short == raw);
    let (spec, inline) = if let Some(spec) = exact {
        (spec, false)
    } else {
        if !raw.starts_with("--") || raw == "--" {
            return Ok(None);
        }
        let (name, inline) = raw
            .split_once('=')
            .map_or((raw, false), |(name, _)| (name, true));
        let Some(spec) = long_option(name)? else {
            return Ok(None);
        };
        (spec, inline)
    };
    Ok(Some(Shape {
        priority: spec.2,
        takes_operand: spec.3 && !inline,
    }))
}

pub(crate) fn sort(args: &[String]) -> Result<Vec<String>, String> {
    let mut groups = Vec::new();
    let mut at = 0;
    while at < args.len() {
        let raw = &args[at];
        if raw == "--" {
            groups.push((-100, false, &args[at..]));
            break;
        }
        let spec = classify(raw).unwrap_or_else(|()| {
            eprintln!("Option '{raw}' matched multiple standard arguments");
            None
        });
        let takes_operand = spec.is_some_and(|s| s.takes_operand);
        let end = at + 1 + usize::from(takes_operand);
        if end > args.len() {
            return Err(format!("Option '{raw}' requires an argument"));
        }
        groups.push((
            spec.map_or(0, |s| s.priority),
            spec.is_some() && !takes_operand,
            &args[at..end],
        ));
        at = end;
    }
    groups.sort_by_key(|(priority, _, _)| Reverse(*priority));
    let mut sorted = Vec::with_capacity(args.len());
    for (_, no_operand, group) in groups {
        if no_operand && sorted.last() == group.first() {
            continue;
        }
        sorted.extend_from_slice(group);
    }
    Ok(sorted)
}
