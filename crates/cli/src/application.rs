//! remacs — Emacs-compatible editor.
//!
//! Usage:
//!   remacs [options] [FILE...]
//!   --batch: batch mode (no TUI)
//!   -Q / --no-init: skip initialization files
//!   --eval EXPR / --execute EXPR: evaluate Lisp
//!   --load FILE / -l FILE: load a Lisp file
//!   --script FILE: batch + load
//!   --version

use crate::arguments as cli;

const HELP: &str = r#"Usage: remacs [OPTION...] [FILE...]
An Emacs-compatible editor.

Startup options:
  --help, -help                 Display this help and exit
  --version                    Display the version and exit
  --fingerprint                Display the portable image fingerprint and exit
  --batch                      Run without an interactive editor
  --daemon[=NAME], --bg-daemon[=NAME]
                               Start an Emacs server in the background
  --fg-daemon[=NAME]            Start an Emacs server in the foreground
  --chdir DIR                  Change working directory before startup
  -nw, --no-window-system       Use the terminal UI instead of the GUI
  -t, --terminal DEVICE         Use DEVICE for terminal input and output
  -Q, --quick                   Skip init files and X resources
  -q, --no-init-file            Skip user init files
      --no-site-lisp           Exclude site Lisp directories
      --no-build-details       Omit build time and build host
      --init-directory DIR      Set the user initialization directory
  --debug-init                 Enter the debugger for initialization errors
  -D, --basic-display          Use a simplified display
  -nbc, --no-blinking-cursor   Disable cursor blinking
  --no-x-resources              Ignore X resources
  --dump-file FILE             Restore a portable Remacs image
  --module-assertions          Check dynamic module API use

File and evaluation actions:
  --eval EXPR, --execute EXPR   Evaluate the first Lisp object in EXPR
  -f, --funcall FUNCTION        Call FUNCTION
  -l, --load FILE               Load a Lisp file or library
  -L, --directory DIR           Add DIR to load-path; ':DIR' appends it
  --script FILE                Load FILE with lexical binding, then exit
  --visit FILE                 Visit FILE
  +LINE[:COLUMN]               Position point in the next visited file
  --insert FILE                Insert FILE into the current buffer
  --kill                       Exit after processing actions
  FILE                         Visit FILE before processing later actions
  --                           Treat all following arguments as filenames

GNU single-hyphen long aliases and --OPTION=VALUE are accepted where supported.
For diagnostics, --ieval EXPR evaluates forms and locates an evaluation error.
"#;

/// GUI entrypoint supplied by the application; this crate never depends on GPUI.
pub type GuiRunner = fn(&[String], Option<&str>, &[String]) -> std::io::Result<()>;

/// Run GNU-compatible startup with the available frontends.
pub fn run(gui: Option<GuiRunner>) {
    remacs_runtime::lifecycle::initialize();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = cli::sort_initial_arguments(&raw).unwrap_or_else(|error| {
        eprintln!("remacs: {error}");
        remacs_runtime::lifecycle::exit(1)
    });
    let startup = cli::StartupOptions::scan(&args);
    let gui = gui.filter(|_| startup.daemon.is_none() || cfg!(target_os = "macos"));
    if let Some(daemon) = startup
        .daemon
        .as_ref()
        .filter(|_| !startup.version && !startup.fingerprint && !startup.help)
    {
        match remacs_runtime::lifecycle::daemon::start(daemon.name.clone(), daemon.background) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                eprintln!("remacs: {error}");
                remacs_runtime::lifecycle::exit(1);
            }
        }
    }
    // GNU sets its `noninteractive' flag during main()'s argv scan —
    // before the interpreter is initialized — so init-time code like
    // `global-font-lock-mode''s `:init-value (not noninteractive)'
    // already sees the batch state.  Carry it to `Interp::new'.
    if startup.batch {
        // SAFETY: set before Interp::new spawns work; the value is
        // only read during startup on this same thread anyway.
        unsafe { std::env::set_var("REMACS_NONINTERACTIVE", "1") };
    }
    // Deep Lisp recursion (eager macroexpansion of nested backquotes
    // in e.g. transient.el) overflows the default thread stack; GNU's
    // C eval frames are far smaller.  Batch and terminal sessions run
    // the interpreter on a worker with a generous stack.  The AppKit
    // GUI must stay on the main thread, so only the headless path is
    // moved; gui.rs enlarges its logic thread separately.
    if gui.is_none() || startup.headless {
        run_headless(move || real_main(args, gui, startup));
        remacs_runtime::lifecycle::exit(0);
    }
    real_main(args, gui, startup);
    remacs_runtime::lifecycle::exit(0);
}

fn run_headless(run: impl FnOnce() + Send + 'static) {
    let child = std::thread::Builder::new()
        .name("remacs-main".into())
        .stack_size(512 * 1024 * 1024)
        .spawn(run)
        .expect("failed to spawn interpreter thread");
    if let Err(panic) = child.join() {
        // Preserve the worker panic and Rust's failure exit status;
        // returning normally here used to report success to the caller.
        std::panic::resume_unwind(panic);
    }
}

#[cfg(test)]
mod headless_tests {
    use super::run_headless;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn waits_for_the_interpreter_worker_to_finish() {
        let completed = Arc::new(AtomicBool::new(false));
        let worker_completed = completed.clone();
        run_headless(move || worker_completed.store(true, Ordering::SeqCst));
        assert!(completed.load(Ordering::SeqCst));
    }

    #[test]
    fn worker_panic_propagates_after_unwinding_its_resources() {
        struct Cleanup(Arc<AtomicBool>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let cleaned = Arc::new(AtomicBool::new(false));
        let worker_cleaned = cleaned.clone();
        let panic = std::panic::catch_unwind(move || {
            run_headless(move || {
                let _cleanup = Cleanup(worker_cleaned);
                panic!("interpreter worker failure");
            })
        })
        .expect_err("worker panic was swallowed");
        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"interpreter worker failure")
        );
        assert!(cleaned.load(Ordering::SeqCst));
    }
}

#[cfg(unix)]
fn redirect_to_terminal(path: &str) -> std::io::Result<()> {
    use std::io::{self, IsTerminal};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let device = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    if !device.is_terminal() {
        return Err(io::Error::other("not a tty"));
    }
    // Stage the descriptor above stdio even when the caller closed stdin or
    // stdout. dup2 then installs both descriptors without close-on-exec.
    let fd = unsafe { libc::fcntl(device.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let terminal = unsafe { OwnedFd::from_raw_fd(fd) };
    drop(device);
    for stream in [libc::STDIN_FILENO, libc::STDOUT_FILENO] {
        if unsafe { libc::dup2(terminal.as_raw_fd(), stream) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn redirect_to_terminal(_path: &str) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "selecting a terminal device is unsupported on this platform",
    ))
}

fn real_main(mut args: Vec<String>, gui: Option<GuiRunner>, startup: cli::StartupOptions) {
    // GNU prints the version without booting the interpreter.
    if startup.version {
        remacs_runtime::stdio::write(b"remacs 0.1 (Emacs-compatible editor in Rust)\n");
        return;
    }
    if startup.fingerprint {
        let mut text = match remacs_runtime::lisp::dump::executable_fingerprint_hex() {
            Ok(text) => text,
            Err(error) => {
                eprintln!("remacs: Cannot fingerprint executable: {error}");
                remacs_runtime::lifecycle::exit(1);
            }
        };
        text.push('\n');
        remacs_runtime::stdio::write(text.as_bytes());
        return;
    }
    if let Some(directory) = cli::take_working_directory(&mut args) {
        if let Err(error) = std::env::set_current_dir(&directory) {
            let program = std::env::args()
                .next()
                .unwrap_or_else(|| "remacs".to_owned());
            eprintln!(
                "{program}: Can't chdir to {directory}: {}",
                remacs_runtime::lifecycle::os_error_message(&error)
            );
            remacs_runtime::lifecycle::exit(1);
        }
    }
    let mut selected_terminal = None;
    while let Some(path) = cli::take_terminal(&mut args) {
        if let Err(error) = redirect_to_terminal(&path) {
            eprintln!("remacs: {path}: {}", remacs_runtime::lifecycle::os_error_message(&error));
            remacs_runtime::lifecycle::exit(1);
        }
        eprintln!("Using {path}");
        selected_terminal = Some(path);
    }
    if startup.module_assertions {
        remacs_runtime::lisp::module::enable_assertions();
    }
    // Version has GNU's priority; help still respects explicit/sidecar image
    // validation, but can skip Lisp bootstrap when there is no image.
    let (args, dump_file) = match cli::dump_file(&args) {
        Ok(values) => values,
        Err(error) => {
            eprintln!("remacs: {error}");
            remacs_runtime::lifecycle::exit(255);
        }
    };
    let dump_file = dump_file.or_else(|| {
        std::env::current_exe()
            .ok()
            .map(|p| p.with_extension("pdmp"))
            .filter(|p| p.is_file())
            .map(|p| p.to_string_lossy().into_owned())
    });
    if startup.help && dump_file.is_none() {
        remacs_runtime::stdio::write(HELP.as_bytes());
        return;
    }

    // GUI dispatch BEFORE `Interp::new': run_gui spawns its own
    // interpreter on the logic thread, so building one here would be
    // a thrown-away ~30s prelude — and any arg that forces batch or
    // the terminal front-end keeps this process headless.
    if let Some(gui) = gui.filter(|_| !startup.headless) {
        let files: Vec<String> = cli::arguments(&args)
            .filter_map(|arg| match arg {
                cli::Argument::File(name) => Some(name.to_string()),
                cli::Argument::Option { .. } => None,
            })
            .collect();
        return match gui(&files, dump_file.as_deref(), &args) {
            Ok(()) => {}
            Err(e) => {
                eprintln!("remacs: gui error: {}", e);
                remacs_runtime::lifecycle::exit(1);
            }
        };
    }

    let mut i = match crate::startup::create_interpreter(dump_file.as_deref(), &args) {
        Ok(interpreter) => interpreter,
        Err(remacs_runtime::lisp::dump::LoadError::Exit(code)) => {
            remacs_runtime::lifecycle::exit(code)
        }
        Err(error) => {
            eprintln!("remacs: {error}");
            remacs_runtime::lifecycle::exit(255);
        }
    };
    if startup.help {
        remacs_runtime::stdio::write(HELP.as_bytes());
        return;
    }

    if startup.daemon.is_some() {
        let code = crate::startup::run_daemon(&mut i, &args);
        remacs_runtime::lifecycle::exit(code);
    }

    let terminal_startup = cfg!(feature = "terminal")
        && !startup.batch
        && !crate::startup::uses_diagnostic_queue(&mut i, &args);
    if !terminal_startup {
        crate::startup::run_process_arguments(&mut i, &args);
    }

    #[cfg(feature = "terminal")]
    match crate::terminal::run_session(
        &mut i,
        terminal_startup.then_some(&args),
        selected_terminal.as_deref(),
    ) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("remacs: terminal error: {}", e);
            remacs_runtime::lifecycle::exit(1);
        }
    }
    #[cfg(not(feature = "terminal"))]
    {
        let _ = selected_terminal;
        eprintln!("remacs: terminal frontend is not enabled in this build");
        remacs_runtime::lifecycle::exit(1);
    }
}
