//! Lifecycle and results of children that have no Lisp process object.

use std::io::{self, PipeReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Output};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use crate::frontend::InputEvent;
use crate::lisp::{EvalResult, Flow, Interp, Value, builtins::misc, sym};

fn reap_children(receiver: mpsc::Receiver<Child>) {
    let mut children: Vec<Child> = Vec::new();
    loop {
        if children.is_empty() {
            let Ok(child) = receiver.recv() else { return };
            children.push(child);
        } else {
            match receiver.recv_timeout(Duration::from_millis(20)) {
                Ok(child) => children.push(child),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    for mut child in children {
                        let _ = child.wait();
                    }
                    return;
                }
            }
        }
        children.retain_mut(|child| match child.try_wait() {
            Ok(status) => status.is_none(),
            Err(error) => error.kind() == io::ErrorKind::Interrupted,
        });
    }
}

/// Numeric destinations create no Lisp process and leave the child running
/// even after the editor exits. Reap exactly the handles we started.
pub(crate) fn launch_detached(command: &mut Command) -> io::Result<()> {
    static REAPER: OnceLock<Option<mpsc::Sender<Child>>> = OnceLock::new();
    let sender = REAPER
        .get_or_init(|| {
            let (sender, receiver) = mpsc::channel();
            std::thread::Builder::new()
                .name("remacs-child-reaper".into())
                .spawn(move || reap_children(receiver))
                .ok()
                .map(|_| sender)
        })
        .as_ref()
        .ok_or_else(|| io::Error::other("Cannot start detached child reaper"))?;
    let child = spawn(command)?;
    sender.send(child).map_err(|mpsc::SendError(mut child)| {
        super::kill_child_group_and_reap(&mut child);
        io::Error::other("Detached child reaper stopped")
    })
}

pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    command.process_group(0).spawn()
}

pub(crate) enum Error {
    Spawn(io::Error),
    Wait(io::Error),
    Lisp(Flow),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Wait(error)
    }
}

struct ForegroundChild {
    child: Child,
    running: bool,
}

impl ForegroundChild {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        self.running = status.is_none();
        Ok(status)
    }
}

impl Drop for ForegroundChild {
    fn drop(&mut self) {
        if self.running {
            super::kill_child_group_and_reap(&mut self.child);
        }
    }
}

fn nonblocking(pipe: Option<&impl AsRawFd>) -> io::Result<()> {
    let Some(pipe) = pipe else {
        return Ok(());
    };
    let fd = pipe.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn read_chunk(pipe: &mut Option<impl Read>, bytes: &mut [u8]) -> io::Result<usize> {
    let Some(reader) = pipe.as_mut() else {
        return Ok(0);
    };
    match reader.read(bytes) {
        Ok(0) => {
            pipe.take();
            Ok(0)
        }
        Ok(size) => Ok(size),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(0)
        }
        Err(error) => Err(error),
    }
}

fn check_quit(i: &mut Interp) -> Result<(), Flow> {
    // The GUI's atomic request handles C-g before the corresponding queued
    // key is read. The terminal finds the raw key by polling the reader.
    i.maybe_quit()?;
    if i.quit_request.is_none()
        && let Some(reader) = i.frontend_input_pending_reader.clone()
    {
        reader(i)?;
    }
    let quit_char = crate::editor::winxtra::input_quit_char(i);
    if let Some(index) = i
        .pending_frontend_input
        .iter()
        .position(|event| matches!(event, InputEvent::Key(key) if *key == quit_char))
    {
        i.pending_frontend_input.remove(index);
        i.quit_flag = true;
    }
    i.maybe_quit()
}

fn interrupt(i: &mut Interp, child: &mut ForegroundChild) {
    let pid = child.child.id() as libc::pid_t;
    // spawn establishes this child's private process group before exec.
    unsafe { libc::kill(-pid, libc::SIGINT) };
    i.message_with_string("Waiting for process to die...(type C-g again to kill it instantly)");
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                i.message_with_string("Waiting for process to die...done");
                return;
            }
            Ok(None) => {}
            Err(_) => {
                i.message_with_string("Waiting for process to die...internal error");
                return;
            }
        }
        if check_quit(i).is_err() {
            // The owner sends SIGKILL and waits as we leave the call.
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) enum Stdout<'a> {
    Start,
    Data(&'a [u8]),
    End,
}

pub(crate) fn run(
    i: &mut Interp,
    mut command: Command,
    stdout: Option<PipeReader>,
    detached: bool,
    receive: impl FnMut(&mut Interp, Stdout<'_>) -> Result<(), Flow>,
) -> Result<Option<ExitStatus>, Error> {
    if detached {
        launch_detached(&mut command).map_err(Error::Spawn)?;
        return Ok(None);
    }
    foreground(i, command, stdout, receive).map(|(status, _)| Some(status))
}

pub(crate) fn foreground_output(
    i: &mut Interp,
    command: Command,
    stdout: Option<PipeReader>,
) -> Result<Output, Error> {
    let mut output = Vec::new();
    let (status, stderr) = foreground(i, command, stdout, |_, event| {
        if let Stdout::Data(bytes) = event {
            output.extend_from_slice(bytes);
        }
        Ok(())
    })?;
    Ok(Output {
        status,
        stdout: output,
        stderr,
    })
}

fn foreground(
    i: &mut Interp,
    mut command: Command,
    mut stdout: Option<PipeReader>,
    receive: impl FnMut(&mut Interp, Stdout<'_>) -> Result<(), Flow>,
) -> Result<(ExitStatus, Vec<u8>), Error> {
    check_available(i).map_err(Error::Lisp)?;
    let mut child = ForegroundChild {
        child: spawn(&mut command).map_err(Error::Spawn)?,
        running: true,
    };
    // Close the parent's copies of the output pipe's writers before reading.
    drop(command);
    i.synchronous_process_running = true;
    let mut stderr = child.child.stderr.take();
    let result = wait_for_output(i, &mut child, &mut stdout, &mut stderr, receive);
    if let Err(Error::Lisp(flow)) = &result
        && (matches!(flow, Flow::Quit)
            || matches!(flow, Flow::Signal(signal) if signal.is_symbol(sym::QUIT)))
    {
        interrupt(i, &mut child);
    }
    drop(child);
    i.synchronous_process_running = false;
    result
}

pub(crate) fn check_available(i: &Interp) -> Result<(), Flow> {
    if i.synchronous_process_running {
        Err(i.error("call-process invoked recursively"))
    } else {
        Ok(())
    }
}

fn wait_for_output(
    i: &mut Interp,
    child: &mut ForegroundChild,
    out: &mut Option<PipeReader>,
    err: &mut Option<std::process::ChildStderr>,
    mut receive: impl FnMut(&mut Interp, Stdout<'_>) -> Result<(), Flow>,
) -> Result<(ExitStatus, Vec<u8>), Error> {
    nonblocking(out.as_ref())?;
    nonblocking(err.as_ref())?;
    if out.is_some() {
        receive(i, Stdout::Start).map_err(Error::Lisp)?;
    }
    let mut bytes = [0; 65536];
    let mut stderr = Vec::new();
    loop {
        check_quit(i).map_err(Error::Lisp)?;
        let receiving = out.is_some();
        let read_out = read_chunk(out, &mut bytes)?;
        if read_out > 0 {
            receive(i, Stdout::Data(&bytes[..read_out])).map_err(Error::Lisp)?;
        } else if receiving && out.is_none() {
            receive(i, Stdout::End).map_err(Error::Lisp)?;
        }
        let read_err = read_chunk(err, &mut bytes)?;
        stderr.extend_from_slice(&bytes[..read_err]);
        if out.is_none()
            && err.is_none()
            && let Some(status) = child.try_wait()?
        {
            return Ok((status, stderr));
        }
        if read_out == 0 && read_err == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

pub(super) fn signal_description(signal: i32) -> Vec<u8> {
    // Copy the platform description before another call can reuse
    // strsignal's backing storage.
    static SIGNAL_TEXT: Mutex<()> = Mutex::new(());
    let _guard = SIGNAL_TEXT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let name = unsafe { libc::strsignal(signal) };
    if name.is_null() {
        b"unknown".to_vec()
    } else {
        unsafe { std::ffi::CStr::from_ptr(name) }
            .to_bytes()
            .to_vec()
    }
}

pub(crate) fn result(i: &mut Interp, status: ExitStatus) -> EvalResult {
    if let Some(code) = status.code() {
        return Ok(Value::Int(code.into()));
    }
    let Some(signal) = status.signal() else {
        return Ok(Value::string("internal error"));
    };
    let bytes = signal_description(signal);
    let locale = i.q("locale-coding-system");
    let coding = i.symbol_value(locale);
    let (text, used) =
        misc::process_decode_bytes(i, &bytes, &coding, &mut Default::default(), true, true)?;
    misc::process_decode_result(i, text, &used)
}
