//! Interactive initialization surrounding the shared command-line action stream.
//! Use GNU's live init loader and frame-settings implementation.

use crate::arguments::{self, Argument};
use remacs_runtime::{
    host,
    lisp::{EvalResult, Interp, Value},
};

fn get(i: &Interp, name: &str) -> Value {
    i.intern_soft(name)
        .map(|symbol| i.symbol_value(symbol))
        .unwrap_or(Value::Nil)
}

fn set(i: &mut Interp, name: &str, value: Value) -> EvalResult {
    let symbol = host::symbol(i, name);
    i.set_symbol_default(symbol, value)?;
    Ok(Value::Nil)
}

fn call(i: &mut Interp, name: &str, args: Vec<Value>) -> EvalResult {
    let function = Value::Sym(host::symbol(i, name));
    i.apply(&function, args)
}

pub(super) fn set_init_directory(i: &mut Interp, directory: Value) -> EvalResult {
    let directory = call(i, "expand-file-name", vec![directory])?;
    let directory = call(i, "file-name-as-directory", vec![directory])?;
    let prefix = get(i, "auto-save-list-file-prefix");
    if matches!(prefix, Value::Str(_)) {
        let suffix = Value::string("auto-save-list/.saves-");
        let previous = call(i, "expand-file-name", vec![suffix.clone(), get(i, "user-emacs-directory")])?;
        let expanded = call(i, "expand-file-name", vec![prefix])?;
        if call(i, "equal", vec![expanded, previous])?.truthy() {
            let replacement = call(i, "expand-file-name", vec![suffix, directory.clone()])?;
            set(i, "auto-save-list-file-prefix", replacement)?;
        }
    }
    set(i, "user-emacs-directory", directory.clone())?;
    set(i, "startup-init-directory", directory.clone())?;
    Ok(directory)
}

pub(super) fn update_eln_cache(i: &mut Interp) -> EvalResult {
    let update = host::symbol(i, "startup--update-eln-cache");
    if i.fbound_p(update) {
        i.apply(&Value::Sym(update), vec![])?;
    }
    Ok(Value::Nil)
}

pub(super) fn set_startup_flags(i: &mut Interp, args: &[String]) -> EvalResult {
    if arguments::options(args).any(|option| option == "--no-comp-spawn") {
        set(i, "comp-no-spawn", Value::t())?;
    }
    if arguments::options(args).any(|option| option == "--debug-init") {
        set(i, "init-file-debug", Value::t())?;
    }
    Ok(Value::Nil)
}

fn disable_mode(i: &mut Interp, name: &str) -> EvalResult {
    let symbol = host::symbol(i, name);
    if i.fbound_p(symbol) && get(i, name).truthy() {
        i.apply(&Value::Sym(symbol), vec![Value::Int(-1)])?;
    }
    set(i, name, Value::Nil)
}

pub(super) fn set_display_flags(i: &mut Interp, args: &[String]) -> EvalResult {
    let basic = arguments::options(args).any(|option| option == "--basic-display");
    if basic || arguments::options(args).any(|option| option == "--no-blinking-cursor") {
        set(i, "no-blinking-cursor", Value::t())?;
        disable_mode(i, "blink-cursor-mode")?;
    }
    if basic {
        set(i, "emacs-basic-display", Value::t())?;
        let scroll_bars = Value::Sym(host::symbol(i, "vertical-scroll-bars"));
        let parameters = get(i, "initial-frame-alist");
        set(
            i,
            "initial-frame-alist",
            Value::cons(Value::cons(scroll_bars, Value::Nil), parameters),
        )?;
        disable_mode(i, "global-font-lock-mode")?;
    }
    Ok(Value::Nil)
}

pub(super) fn apply_basic_display(i: &mut Interp) -> EvalResult {
    if !get(i, "emacs-basic-display").truthy() {
        return Ok(Value::Nil);
    }
    for name in ["menu-bar-mode", "tab-bar-mode", "tool-bar-mode"] {
        set(i, name, Value::Nil)?;
    }
    if let Some(frame) = i.selected_frame.clone() {
        let frame = Value::Frame(frame);
        if call(i, "window-system", vec![frame.clone()])?.truthy() {
            let parameters = [
                ("menu-bar-lines", Value::Int(0)),
                ("tool-bar-lines", Value::Int(0)),
                ("tab-bar-lines", Value::Int(0)),
                ("vertical-scroll-bars", Value::Nil),
            ]
            .into_iter()
            .map(|(name, value)| Value::cons(Value::Sym(host::symbol(i, name)), value))
            .collect();
            call(
                i,
                "modify-frame-parameters",
                vec![frame.clone(), Value::list(parameters)],
            )?;
            let parameters = call(i, "frame-parameters", vec![frame])?;
            set(i, "frame-initial-frame-alist", parameters)?;
        }
    }
    Ok(Value::Nil)
}

pub(super) fn setup_terminal(i: &mut Interp) -> EvalResult {
    let initialize = host::symbol(i, "tty-run-terminal-initialization");
    if i.fbound_p(initialize)
        && call(i, "tty-type", vec![])?.truthy()
        && let Some(frame) = i.selected_frame.clone()
    {
        i.apply(
            &Value::Sym(initialize),
            vec![Value::Frame(frame), Value::Nil, Value::t()],
        )?;
    }
    Ok(Value::Nil)
}

fn process_frame_arguments(i: &mut Interp, name: &str) -> EvalResult {
    let handler = host::symbol(i, name);
    if !i.fbound_p(handler) {
        return Ok(Value::Nil);
    }
    let original = get(i, "command-line-args");
    let args = i.apply(&Value::Sym(handler), vec![original.clone()])?;
    let unchanged = call(i, "equal", vec![original, args.clone()])?;
    let left = call(i, "cdr", vec![args.clone()])?;
    set(i, "command-line-args", args)?;
    set(i, "command-line-args-left", left)?;
    Ok(Value::from_bool(unchanged.is_nil()))
}

fn apply_ns_frame_parameters(i: &mut Interp) -> EvalResult {
    let Some(frame) = i.selected_frame.clone() else {
        return Ok(Value::Nil);
    };
    let initial = get(i, "initial-frame-alist");
    let system = get(i, "initial-window-system");
    let window_defaults = get(i, "window-system-default-frame-alist");
    let system_defaults = call(i, "assq", vec![system, window_defaults])?;
    let system_defaults = call(i, "cdr", vec![system_defaults])?;
    let defaults = get(i, "default-frame-alist");
    let parameters = call(
        i,
        "append",
        vec![initial.clone(), system_defaults, defaults, Value::Nil],
    )?;
    if parameters.is_nil() {
        return Ok(Value::Nil);
    }

    // The frontend has already created its initial frame. Apply the
    // parameters that GNU would give the frame constructor before user init.
    let minibuffer = Value::Sym(host::symbol(i, "minibuffer"));
    let parameters = call(i, "assq-delete-all", vec![minibuffer, parameters])?;
    // Native startup styles apply the font after the frame parameters.
    let font = Value::Sym(host::symbol(i, "font"));
    let immediate_parameters = call(i, "copy-sequence", vec![parameters.clone()])?;
    let immediate_parameters = call(i, "assq-delete-all", vec![font, immediate_parameters])?;
    call(
        i,
        "modify-frame-parameters",
        vec![Value::Frame(frame.clone()), immediate_parameters],
    )?;
    remacs_runtime::editor::ns_frame::apply_initial_options(i, &frame, parameters.clone())?;
    let baseline = get(i, "frame-initial-frame-alist");
    let baseline = call(i, "append", vec![parameters.clone(), baseline])?;
    set(i, "frame-initial-frame-alist", baseline)?;
    let initial = call(i, "frame-remove-geometry-params", vec![initial])?;
    set(i, "initial-frame-alist", initial)?;
    Ok(parameters)
}

pub fn prepare(i: &mut Interp, args: &[String]) -> EvalResult {
    i.set_startup_arguments(&arguments::lisp_arguments(args));
    set_startup_flags(i, args)?;
    set_display_flags(i, args)?;
    if i.noninteractive
        || arguments::options(args).any(|option| matches!(option, "--batch" | "--script"))
    {
        return Ok(Value::Nil);
    }
    if let Some(frame) = i.selected_frame.clone() {
        let parameters = call(i, "frame-parameters", vec![Value::Frame(frame.clone())])?;
        set(i, "frame-initial-frame", Value::Frame(frame))?;
        set(i, "frame-initial-frame-alist", parameters)?;
        set(i, "frame-notice-user-settings", Value::t())?;
    }
    let before = call(i, "current-time", vec![])?;
    set(i, "before-init-time", before)?;
    set(i, "after-init-time", Value::Nil)?;
    set(i, "user-init-file", Value::Nil)?;

    let skip_init = arguments::options(args)
        .any(|option| matches!(option, "-Q" | "--quick" | "-q" | "--no-init"));
    let skip_site = arguments::options(args)
        .any(|option| matches!(option, "-Q" | "--quick" | "--no-site-file"));
    if skip_site {
        set(i, "site-run-file", Value::Nil)?;
        let site_run_file = Value::Sym(host::symbol(i, "site-run-file"));
        let standard_value = Value::Sym(host::symbol(i, "standard-value"));
        call(
            i,
            "put",
            vec![site_run_file, standard_value, Value::list(vec![Value::Nil])],
        )?;
    }
    let inhibit_x_resources = arguments::options(args)
        .any(|option| matches!(option, "-Q" | "--quick" | "--no-x-resources"));
    set(
        i,
        "inhibit-x-resources",
        if inhibit_x_resources {
            Value::t()
        } else {
            Value::Nil
        },
    )?;
    let mut explicit_directory = None;
    for argument in arguments::arguments(args) {
        if let Argument::Option { index, name } = argument {
            let Some(option) = arguments::normalize_option(name) else {
                continue;
            };
            if option.name == "--init-directory" {
                let directory = option
                    .value
                    .or_else(|| args.get(index + 1).map(String::as_str))
                    .ok_or_else(|| i.error("Option --init-directory requires an argument"))?;
                explicit_directory = Some(Value::string(directory));
            }
        }
    }
    set(
        i,
        "init-file-user",
        if skip_init {
            Value::Nil
        } else {
            Value::string("")
        },
    )?;
    if let Some(directory) = explicit_directory.clone() {
        set_init_directory(i, directory)?;
    }

    if !skip_init {
        let early =
            i.eval_str("(lambda () (expand-file-name \"early-init.el\" startup-init-directory))")?;
        call(i, "startup--load-user-init-file", vec![early])?;
    }
    set(i, "early-init-file", get(i, "user-init-file"))?;
    update_eln_cache(i)?;
    let ns = i
        .intern_soft("ns")
        .is_some_and(|symbol| i.sym_is(&get(i, "initial-window-system"), symbol));
    if ns {
        process_frame_arguments(i, "x-handle-args")?;
    } else if call(i, "tty-type", vec![])?.truthy()
        && !call(i, "daemonp", vec![])?.truthy()
        && process_frame_arguments(i, "tty-handle-args")?.truthy()
    {
        // GNU applies initial/default frame parameters and reverse video
        // to the existing terminal frame in frame-notice-user-settings.
        set(i, "frame-initial-frame", Value::Nil)?;
    }
    let before_hook = Value::Sym(host::symbol(i, "before-init-hook"));
    call(i, "run-hooks", vec![before_hook])?;
    let ns_parameters = if ns { apply_ns_frame_parameters(i)? } else { Value::Nil };
    apply_basic_display(i)?;
    if ns && let Some(frame) = i.selected_frame.clone() {
        remacs_runtime::editor::ns_frame::initialize_primary_layout(i, &frame, &ns_parameters)?;
    }
    let erase_setup = host::symbol(i, "normal-erase-is-backspace-setup-frame");
    if i.fbound_p(erase_setup) && call(i, "tty-type", vec![])?.truthy() {
        i.apply(&Value::Sym(erase_setup), vec![])?;
    }
    if !skip_init {
        // An explicit init directory is authoritative and must not execute a
        // legacy init in the caller's home directory.
        let primary = if explicit_directory.is_some() {
            i.eval_str("(lambda () nil)")?
        } else {
            i.eval_str(
                r#"(lambda ()
              (cond
               ((equal startup-init-directory startup--xdg-config-home-emacs) nil)
               ((eq system-type 'ms-dos) "~/_emacs")
               ((not (eq system-type 'windows-nt)) "~/.emacs")
               ((directory-files "~" nil "\\`\\.emacs\\(\\.elc?\\)?\\'") "~/.emacs")
               ((directory-files "~" nil "\\`_emacs\\(\\.elc?\\)?\\'") "~/_emacs")
               (t "~/.emacs")))"#,
            )?
        };
        let alternate =
            i.eval_str("(lambda () (expand-file-name \"init.el\" startup-init-directory))")?;
        call(
            i,
            "startup--load-user-init-file",
            vec![primary, alternate, Value::t()],
        )?;
        update_eln_cache(i)?;
    }
    if get(i, "auto-save-list-file-name").is_nil() {
        let prefix = get(i, "auto-save-list-file-prefix");
        if matches!(prefix, Value::Str(_)) {
            let pid = call(i, "emacs-pid", vec![])?;
            let system = call(i, "system-name", vec![])?;
            let name = call(i, "format", vec![Value::string("%s%d-%s~"), prefix, pid, system])?;
            let name = call(i, "expand-file-name", vec![name])?;
            set(i, "auto-save-list-file-name", name)?;
        }
    }
    let after = call(i, "current-time", vec![])?;
    set(i, "after-init-time", after)?;
    let after_hook = Value::Sym(host::symbol(i, "after-init-hook"));
    let warnings = Value::Sym(host::symbol(i, "delayed-warnings-hook"));
    call(i, "run-hooks", vec![after_hook, warnings])
}

pub fn finish(i: &mut Interp) -> EvalResult {
    if i.noninteractive {
        return Ok(Value::Nil);
    }
    if !get(i, "inhibit-startup-hooks").truthy() {
        let startup = Value::Sym(host::symbol(i, "emacs-startup-hook"));
        let terminal = Value::Sym(host::symbol(i, "term-setup-hook"));
        call(i, "run-hooks", vec![startup, terminal])?;
    }
    call(i, "frame-notice-user-settings", vec![])?;
    if !get(i, "inhibit-startup-hooks").truthy() {
        let setup = Value::Sym(host::symbol(i, "window-setup-hook"));
        call(i, "run-hooks", vec![setup])?;
    }
    Ok(Value::Nil)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempInit(std::path::PathBuf);
    impl Drop for TempInit {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn startup_configures_auto_save_session_list_after_user_init() {
        let directory = std::env::temp_dir().join(format!(
            "remacs-auto-save-startup-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let _temp = TempInit(directory.clone());
        let mut i = Interp::new_with_noninteractive(false);
        let args = vec![
            "--init-directory".to_owned(),
            directory.to_string_lossy().into_owned(),
            "--no-site-file".to_owned(),
        ];
        prepare(&mut i, &args).unwrap();
        let default = i.eval_str(
            r#"(equal auto-save-list-file-name
                      (expand-file-name
                        (format "auto-save-list/.saves-%d-%s~" (emacs-pid) (system-name))
                        user-emacs-directory))"#,
        ).unwrap();
        assert!(
            default.truthy(),
            "{}",
            i.eval_str("(prin1-to-string (list noninteractive user-emacs-directory auto-save-list-file-prefix auto-save-list-file-name))")
                .map(|value| i.princ_to_string(&value)).unwrap(),
        );

        std::fs::write(directory.join("init.el"), "(setq auto-save-list-file-prefix nil)").unwrap();
        set(&mut i, "auto-save-list-file-name", Value::Nil).unwrap();
        prepare(&mut i, &args).unwrap();
        assert!(get(&i, "auto-save-list-file-name").is_nil());

        std::fs::write(directory.join("init.el"), "(setq auto-save-list-file-name \"explicit-session\")").unwrap();
        prepare(&mut i, &args).unwrap();
        assert_eq!(i.prin1_to_string(&get(&i, "auto-save-list-file-name")), "\"explicit-session\"");
    }

    #[test]
    fn gui_startup_enables_x_resources_unless_requested_off() {
        let directory = std::env::temp_dir().join(format!(
            "remacs-x-resources-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let _temp = TempInit(directory.clone());
        let mut i = Interp::new_with_noninteractive(false);
        let inhibit = host::symbol(&mut i, "inhibit-x-resources");
        for (flag, expected) in [
            (None, Value::Nil),
            (Some("-Q"), Value::t()),
            (Some("--no-x-resources"), Value::t()),
            (Some("-q"), Value::Nil),
        ] {
            let mut args = vec![
                "--init-directory".to_owned(),
                directory.to_string_lossy().into_owned(),
            ];
            if let Some(flag) = flag {
                args.push(flag.to_owned());
            }
            prepare(&mut i, &args).unwrap();
            let actual = i
                .prin1_to_string(&i.symbol_value(inhibit))
                .to_unicode_lossy();
            let expected = i.prin1_to_string(&expected).to_unicode_lossy();
            assert_eq!(actual, expected, "flag={flag:?}");
        }
    }
}
