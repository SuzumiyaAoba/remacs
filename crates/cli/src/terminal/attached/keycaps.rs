//! Translate termcap's key capability names to Emacs keysyms.
use std::ffi::CStr;

// Order follows GNU term.c: later definitions take precedence when
// a terminal sends the same bytes for two keys.
const KEYS: &[(&CStr, &str)] = &[
    (c"kh", "home"),
    (c"kl", "left"),
    (c"ku", "up"),
    (c"kr", "right"),
    (c"kd", "down"),
    (c"%8", "prior"),
    (c"%5", "next"),
    (c"@7", "end"),
    (c"@1", "begin"),
    (c"*6", "select"),
    (c"%9", "print"),
    (c"@4", "execute"),
    (c"&8", "undo"),
    (c"%0", "redo"),
    (c"%7", "menu"),
    (c"@0", "find"),
    (c"@2", "cancel"),
    (c"%1", "help"),
    (c"&4", "reset"),
    (c"kE", "clearline"),
    (c"kA", "insertline"),
    (c"kL", "deleteline"),
    (c"kI", "insertchar"),
    (c"kD", "deletechar"),
    (c"kB", "backtab"),
    (c"@8", "kp-enter"),
    (c"K4", "kp-1"),
    (c"K5", "kp-3"),
    (c"K2", "kp-5"),
    (c"K1", "kp-7"),
    (c"K3", "kp-9"),
    (c"k1", "f1"),
    (c"k2", "f2"),
    (c"k3", "f3"),
    (c"k4", "f4"),
    (c"k5", "f5"),
    (c"k6", "f6"),
    (c"k7", "f7"),
    (c"k8", "f8"),
    (c"k9", "f9"),
    (c"&0", "S-cancel"),
    (c"&9", "S-begin"),
    (c"*0", "S-find"),
    (c"*1", "S-execute"),
    (c"*4", "S-delete"),
    (c"*7", "S-end"),
    (c"*8", "S-clearline"),
    (c"#1", "S-help"),
    (c"#2", "S-home"),
    (c"#3", "S-insert"),
    (c"#4", "S-left"),
    (c"%d", "S-menu"),
    (c"%c", "S-next"),
    (c"%e", "S-prior"),
    (c"%f", "S-print"),
    (c"%g", "S-redo"),
    (c"%i", "S-right"),
    (c"!3", "S-undo"),
];

pub(super) fn bindings(sequence: impl Fn(&CStr) -> Vec<u8>) -> Vec<(Vec<u8>, String)> {
    let mut bindings = Vec::new();
    let mut add = |bytes: Vec<u8>, name: &str| {
        if !bytes.is_empty() {
            bindings.push((bytes, name.to_owned()));
        }
    };
    for &(capability, name) in KEYS {
        add(sequence(capability), name);
    }
    let f10 = sequence(c"k;");
    // Older termcaps use k0 for f10; use it for f0 if k; is present.
    add(sequence(c"k0"), if f10.is_empty() { "f10" } else { "f0" });
    add(f10, "f10");
    for (suffix, number) in (b'1'..=b'9')
        .chain(b'A'..=b'Z')
        .chain(b'a'..=b'r')
        .zip(11..)
    {
        let capability = [b'F', suffix, 0];
        let capability = CStr::from_bytes_with_nul(&capability).unwrap();
        add(sequence(capability), &format!("f{number}"));
    }
    bindings
}
