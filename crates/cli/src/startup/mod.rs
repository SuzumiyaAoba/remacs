//! Shared command-line startup actions for the terminal and GUI.
mod actions;
mod diagnostics;
mod init;
mod queue;
mod shutdown;

use crate::arguments::StartupOptions;
use actions::{Action, run_action, visit_file};
use diagnostics::{eval_bisect, report_startup_flow};
pub use init::{finish as finish_gui_startup, prepare as prepare_gui_startup};
use queue::{Argument, CommandLine, argument_text};
use remacs_runtime::host;
use remacs_runtime::lisp::{EvalResult, Flow, Interp, OutputSink, Value};
use shutdown::batch_exit;

/// Prepare the same Lisp-visible invocation for a fresh or restored session.
pub fn create_interpreter(
    image: Option<&str>,
    args: &[String],
) -> Result<Interp, remacs_runtime::lisp::dump::LoadError> {
    let arguments = if StartupOptions::scan(args).daemon.is_some() {
        crate::arguments::daemon_arguments(args)
    } else {
        crate::arguments::lisp_arguments(args)
    };
    if let Some(path) = image {
        remacs_runtime::lisp::dump::load_with_arguments(
            std::path::Path::new(path),
            Some(&arguments),
        )
    } else {
        let mut interp = Interp::new();
        interp.set_startup_arguments(&arguments);
        Ok(interp)
    }
}

/// Start the Lisp server before entering its command loop.
pub fn initialize_daemon(i: &mut Interp, args: &[String]) -> Result<(), i128> {
    let startup = (|| {
        init::set_startup_flags(i, args)?;
        let processed = host::symbol(i, "command-line-processed");
        i.set_symbol_default(processed, Value::Nil)?;
        if let Some(frame) = i.selected_frame.clone() {
            let terminal_frame = host::symbol(i, "terminal-frame");
            i.set_symbol_default(terminal_frame, Value::Frame(frame))?;
        }
        let top_level = Value::Sym(host::symbol(i, "normal-top-level"));
        i.apply(&top_level, vec![])
    })();
    if let Err(flow) = startup {
        if let Flow::Exit(code) = flow {
            return Err(code);
        }
        if !remacs_runtime::lifecycle::daemon::is_ready() {
            diagnostics::report_flow(i, flow);
            return Err(1);
        }
        diagnostics::report_interactive_flow(i, flow)?;
    }
    Ok(())
}

pub(crate) fn run_daemon(i: &mut Interp, args: &[String]) -> i128 {
    #[cfg(all(target_os = "macos", feature = "terminal"))]
    if !i.noninteractive {
        return run_terminal_capable_daemon(i, args);
    }
    if let Err(code) = initialize_daemon(i, args) {
        return code;
    }
    let result = if i.noninteractive {
        remacs_runtime::frontend::run_batch_editor(i)
    } else {
        remacs_runtime::frontend::run_daemon_editor(i)
    };
    match result {
        Ok(()) => 0,
        Err(Flow::Exit(code)) => code,
        Err(flow) => {
            diagnostics::report_flow(i, flow);
            1
        }
    }
}

#[cfg(all(target_os = "macos", feature = "terminal"))]
fn run_terminal_capable_daemon(i: &mut Interp, args: &[String]) -> i128 {
    let terminal = crate::terminal::attached::install(i);
    if let Err(code) = initialize_daemon(i, args) {
        terminal.borrow().restore_devices();
        return code;
    }
    let result = remacs_runtime::lifecycle::daemon::install_shutdown_signals()
        .and_then(|()| remacs_runtime::frontend::run_editor_with_shared(terminal.clone(), i));
    terminal.borrow().restore_devices();
    match result {
        Ok(()) => remacs_runtime::host::exit_status(i).unwrap_or(0),
        Err(error) => {
            eprintln!("remacs: {error}");
            1
        }
    }
}

/// Apply the live argument stream before starting an editor front-end.
/// Batch failures end the process; interactive failures return to the front-end.
pub fn run(i: &mut Interp, args: &[String]) {
    i.set_startup_arguments(&crate::arguments::lisp_arguments(args));
    run_process_arguments(i, args);
}

pub(crate) fn run_process_arguments(i: &mut Interp, args: &[String]) {
    let batch = StartupOptions::scan(args).batch;
    if let Err(flow) = init::set_startup_flags(i, args)
        .and_then(|_| init::set_display_flags(i, args))
        .and_then(|_| init::apply_basic_display(i))
    {
        report_startup_flow(i, flow, batch);
        return;
    }
    if uses_diagnostic_queue(i, args) {
        let file_directory = startup_directory(i);
        let queue = CommandLine::new(i, args);
        run_queue(i, queue, batch, file_directory);
        return;
    }
    for argument in crate::arguments::arguments(args) {
        let crate::arguments::Argument::Option { name, index } = argument else {
            continue;
        };
        let Some(option) = crate::arguments::normalize_option(name) else {
            continue;
        };
        let result = match option.name {
            "-Q" | "--quick" | "--no-x-resources" => {
                let id = host::symbol(i, "inhibit-x-resources");
                i.set_symbol_default(id, Value::t()).map(|_| Value::Nil)
            }
            "--init-directory" => {
                let directory = option
                    .value
                    .or_else(|| args.get(index + 1).map(String::as_str));
                init::set_init_directory(i, directory.map(Value::string).unwrap_or(Value::Nil))
                    .and_then(|_| init::update_eln_cache(i))
            }
            _ => continue,
        };
        if let Err(flow) = result {
            report_startup_flow(i, flow, batch);
            return;
        }
    }
    let all = host::symbol(i, "command-line-args");
    let arguments = match i.symbol_value(all) {
        Value::Cons(cell) => cell.borrow().cdr.clone(),
        Value::Nil => Value::Nil,
        other => {
            let error = i.wrong_type_mut("listp", &other);
            report_startup_flow(i, error, batch);
            return;
        }
    };
    run_lisp_arguments(i, arguments, batch);
}

/// Continue the live Lisp argument queue left by GUI initialization.
pub fn run_prepared(i: &mut Interp) {
    let batch = i.noninteractive;
    if partial_boot(i) {
        let file_directory = startup_directory(i);
        let queue = CommandLine::prepared(i);
        run_queue(i, queue, batch, file_directory);
    } else {
        let left = host::symbol(i, "command-line-args-left");
        run_lisp_arguments(i, i.symbol_value(left), batch);
    }
}

fn partial_boot(i: &mut Interp) -> bool {
    // These bootstrap diagnostic modes can finish before startup.el is loaded.
    let parser = host::symbol(i, "command-line-1");
    !i.fbound_p(parser)
        && ["REMACS_NO_PRELUDE", "PRELUDE_MAX", "PRELUDE_TRACE"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
}

pub(crate) fn uses_diagnostic_queue(i: &mut Interp, args: &[String]) -> bool {
    partial_boot(i) || crate::arguments::options(args).any(|option| option == "--ieval")
}

/// Run init files, the live argument queue and the final startup hooks with
/// the interactive front-end's input reader and frame already available.
pub fn run_interactive(i: &mut Interp, args: &[String]) -> EvalResult {
    init::prepare(i, args)?;
    init::setup_terminal(i)?;
    if partial_boot(i) {
        run_prepared(i);
    } else {
        let left = host::symbol(i, "command-line-args-left");
        if let Err(flow) = eval_lisp_arguments(i, i.symbol_value(left)) {
            diagnostics::report_interactive_flow(i, flow).map_err(Flow::Exit)?;
        }
    }
    if i.quit_editor {
        return Err(Flow::Exit(host::exit_status(i).unwrap_or(0)));
    }
    if let Err(flow) = init::finish(i) {
        diagnostics::report_interactive_flow(i, flow).map_err(Flow::Exit)?;
    }
    Ok(Value::Nil)
}

fn eval_lisp_arguments(i: &mut Interp, arguments: Value) -> EvalResult {
    i.output.get_or_insert(OutputSink::Stdout);
    let left = host::symbol(i, "command-line-args-left");
    let parser = Value::Sym(host::symbol(i, "command-line-1"));
    i.set_symbol(left, Value::Nil).and_then(|_| {
        i.with_call_frame("normal-top-level", vec![], |i| {
            i.with_call_frame("command-line", vec![], |i| {
                i.apply(&parser, vec![arguments])
            })
        })
    })
}

fn run_lisp_arguments(i: &mut Interp, arguments: Value, batch: bool) {
    if let Err(flow) = eval_lisp_arguments(i, arguments) {
        report_startup_flow(i, flow, batch);
        return;
    }
    if i.quit_editor {
        remacs_runtime::lifecycle::exit(0);
    }
    if batch {
        batch_exit(i, 0);
    }
}

fn startup_directory(i: &mut Interp) -> Value {
    // GNU captures this directory once before processing file arguments.
    // Visiting a file must not change the base for subsequent file names.
    let directory_symbol = host::symbol(i, "command-line-default-directory");
    i.symbol_value(directory_symbol)
}

fn run_queue(i: &mut Interp, mut queue: CommandLine, mut batch: bool, file_directory: Value) {
    let mut load_path_options = remacs_runtime::lisp::load::CommandLineLoadPath::default();
    loop {
        let (argument, rest) = match queue.next(i) {
            Ok(Some(argument)) => argument,
            Ok(None) => break,
            Err(flow) => {
                argument_error(i, flow, batch);
                return;
            }
        };
        let (name, operand) = match argument {
            Argument::File(file) => {
                inhibit_startup(i);
                if !visit_file(i, &file, &file_directory, batch) {
                    return;
                }
                continue;
            }
            Argument::Option { name, operand } => (name, operand),
        };
        match name {
            // -Q inhibits site/user init, the splash screen and X resources.
            // GUI initialization is performed before this live action stream.
            "-Q" | "--quick" | "--no-x-resources" => {
                let symbol = host::symbol(i, "inhibit-x-resources");
                let _ = i.set_symbol_default(symbol, Value::t());
            }
            "--batch" => batch = true,
            "--no-init" | "-q" | "-nw" | "--debug-init" | "--basic-display" | "--no-blinking-cursor" => {}
            "--init-directory" => {
                if let Err(flow) = init::set_init_directory(i, operand.unwrap())
                    .and_then(|_| init::update_eln_cache(i))
                {
                    argument_error(i, flow, batch);
                    return;
                }
            }
            "--ieval" => eval_bisect(i, &argument_text(&operand.unwrap())),
            "-L" | "--directory" => {
                let directory = argument_text(&operand.unwrap());
                let result = with_command_line_frames(i, rest, |i| {
                    load_path_options.add(i, Value::string(&directory))
                });
                if let Err(flow) = result {
                    argument_error(i, flow, batch);
                    return;
                }
            }
            "--eval" | "--execute" | "-f" | "--funcall" => {
                // GNU inhibits the startup screen before evaluating/calling.
                inhibit_startup(i);
                let action = match name {
                    "--eval" | "--execute" => Action::Eval(operand.unwrap()),
                    _ => Action::Funcall(operand.unwrap()),
                };
                if !finish_action(i, action, rest, batch) {
                    return;
                }
            }
            "--load" | "-l" => {
                if !finish_action(
                    i,
                    Action::Load(argument_text(&operand.unwrap())),
                    rest,
                    batch,
                ) {
                    return;
                }
            }
            "--script" => {
                if !run_action(
                    i,
                    Action::Script(argument_text(&operand.unwrap())),
                    rest,
                    batch,
                ) {
                    batch_exit(i, 255);
                }
                batch_exit(i, 0);
            }
            _ => {
                let flow = with_command_line_frames(i, rest, |i| {
                    Err(i.error(&format!("Unknown option `{name}'")))
                })
                .unwrap_err();
                argument_error(i, flow, batch);
                return;
            }
        }
    }

    if batch {
        // GNU completes batch processing with kill-emacs, including its hook.
        batch_exit(i, 0);
    }
}

fn argument_error(i: &mut Interp, flow: Flow, batch: bool) {
    let _ = report_startup_flow(i, flow, batch);
}

fn finish_action(i: &mut Interp, action: Action, rest: Value, batch: bool) -> bool {
    if !run_action(i, action, rest, batch) {
        if batch {
            batch_exit(i, 255);
        }
        return false;
    }
    if i.quit_editor {
        remacs_runtime::lifecycle::exit(0);
    }
    true
}

/// The varalias `inhibit-splash-screen' shares this cell.
fn inhibit_startup(i: &mut Interp) {
    let id = host::symbol(i, "inhibit-startup-screen");
    let _ = i.set_symbol_default(id, Value::t());
}

/// Run an actual command-line action with the Lisp-visible entry frames.
fn with_command_line_frames(
    i: &mut Interp,
    rest: Value,
    run: impl FnOnce(&mut Interp) -> EvalResult,
) -> EvalResult {
    i.with_call_frame("normal-top-level", vec![], |i| {
        i.with_call_frame("command-line", vec![], |i| {
            i.with_call_frame("command-line-1", vec![rest], run)
        })
    })
}
