//! Process-local daemon state and the background launcher's readiness pipe.

use std::io::{self, PipeWriter};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

static DAEMON: OnceLock<Daemon> = OnceLock::new();
static SHUTDOWN_SIGNAL: AtomicI32 = AtomicI32::new(0);

struct Daemon {
    name: Option<String>,
    startup: Mutex<Startup>,
}

enum Startup {
    Starting(Option<PipeWriter>),
    Finished { ready: bool },
}

/// Return true in the daemon, and false in a launcher whose child is ready.
/// This runs before interpreter initialization or worker creation.
pub fn start(name: Option<String>, background: bool) -> io::Result<bool> {
    let parent = if background {
        let Some(pipe) = background_child()? else {
            return Ok(false);
        };
        Some(pipe)
    } else {
        None
    };
    DAEMON
        .set(Daemon {
            name,
            startup: Mutex::new(Startup::Starting(parent)),
        })
        .map_err(|_| io::Error::other("daemon mode is already active"))?;
    Ok(true)
}

/// Queue service termination for the Lisp event loop so its shutdown hooks
/// can run on the interpreter thread. A repeated signal uses the OS default.
pub fn install_shutdown_signals() -> io::Result<()> {
    #[cfg(unix)]
    {
        extern "C" fn queue_shutdown(signal: i32) {
            SHUTDOWN_SIGNAL.store(signal, Ordering::Relaxed);
        }
        // SAFETY: the handler performs only a lock-free atomic store.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = queue_shutdown as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESETHAND;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        for signal in [libc::SIGTERM, libc::SIGHUP] {
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

pub(crate) fn take_shutdown_signal() -> Option<i32> {
    match SHUTDOWN_SIGNAL.swap(0, Ordering::Relaxed) {
        0 => None,
        signal => Some(signal),
    }
}

pub(crate) fn name() -> Option<Option<&'static str>> {
    DAEMON.get().map(|daemon| daemon.name.as_deref())
}

pub fn is_active() -> bool {
    DAEMON.get().is_some()
}

/// Whether the server has already completed the daemon readiness handshake.
pub fn is_ready() -> bool {
    DAEMON.get().is_some_and(|daemon| {
        matches!(
            *daemon.startup.lock().unwrap(),
            Startup::Finished { ready: true }
        )
    })
}

pub(crate) enum ReadyError {
    NotDaemon,
    AlreadyReady,
    BeforeInit,
    Io,
}

pub(crate) fn mark_ready(init_loaded: bool) -> Result<(), ReadyError> {
    let daemon = DAEMON.get().ok_or(ReadyError::NotDaemon)?;
    let mut startup = daemon.startup.lock().unwrap();
    let Startup::Starting(parent) = &mut *startup else {
        return Err(ReadyError::AlreadyReady);
    };
    if !init_loaded {
        return Err(ReadyError::BeforeInit);
    }
    let result = parent.take().map_or(Ok(()), notify_parent);
    *startup = Startup::Finished {
        ready: result.is_ok(),
    };
    result.map_err(|_| ReadyError::Io)
}

#[cfg(unix)]
const PARENT_PIPE: &str = "REMACS_DAEMON_PARENT_PIPE";

#[cfg(unix)]
fn background_child() -> io::Result<Option<PipeWriter>> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    // Re-exec so the daemon can initialize macOS system libraries in its
    // own session. pre_exec runs just the async-signal-safe POSIX setup.
    if let Some(inherited) = std::env::var_os(PARENT_PIPE) {
        // SAFETY: start runs before this process has created workers.
        unsafe { std::env::remove_var(PARENT_PIPE) };
        return inherited_pipe(&inherited).map(Some);
    }
    let (mut reader, writer) = io::pipe()?;
    let fd = writer.as_raw_fd();
    let mut args = std::env::args_os();
    let invoked_as = args.next().unwrap_or_else(|| "remacs".into());
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg0(invoked_as)
        .args(args)
        .env(PARENT_PIPE, format!("{}:{fd}", std::process::id()));
    // SAFETY: the child has no other threads, and only setsid and fcntl
    // run here before exec. The writer stays open until spawn returns.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 || libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    drop(writer);
    let mut ready = [0];
    if let Err(error) = reader.read_exact(&mut ready) {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            child.wait()?;
            return Err(io::Error::other("server did not start correctly"));
        }
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(None)
}

#[cfg(unix)]
fn inherited_pipe(inherited: &std::ffi::OsStr) -> io::Result<PipeWriter> {
    use std::os::fd::{FromRawFd, OwnedFd};

    let fd = inherited
        .to_str()
        .and_then(|value| value.split_once(':'))
        .and_then(|(parent, fd)| {
            Some((parent.parse::<libc::pid_t>().ok()?, fd.parse::<i32>().ok()?))
        })
        .filter(|(parent, fd)| *fd > libc::STDERR_FILENO && *parent == unsafe { libc::getppid() })
        .map(|(_, fd)| fd)
        .ok_or_else(|| io::Error::other("invalid daemon readiness pipe"))?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat initializes stat on success. The launcher passed an
    // owned, writable pipe descriptor, which must not survive later execs.
    unsafe {
        if libc::fstat(fd, stat.as_mut_ptr()) != 0
            || stat.assume_init().st_mode & libc::S_IFMT != libc::S_IFIFO
            || (libc::fcntl(fd, libc::F_GETFL) & libc::O_ACCMODE) != libc::O_WRONLY
            || libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0
        {
            return Err(io::Error::other("invalid daemon readiness pipe"));
        }
        Ok(PipeWriter::from(OwnedFd::from_raw_fd(fd)))
    }
}

#[cfg(unix)]
fn notify_parent(mut writer: PipeWriter) -> io::Result<()> {
    use std::io::Write;
    use std::os::fd::AsRawFd;

    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    crate::stdio::flush();
    // The Lisp worker has completed startup. Keep startup diagnostics on
    // the inherited streams until here, then detach the standard handles.
    for target in 0..=libc::STDERR_FILENO {
        if unsafe { libc::dup2(null.as_raw_fd(), target) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    writer.write_all(b"\n")
}

#[cfg(not(unix))]
fn background_child() -> io::Result<Option<PipeWriter>> {
    Err(io::Error::other(
        "background daemon mode is unavailable on this platform",
    ))
}

#[cfg(not(unix))]
fn notify_parent(_writer: PipeWriter) -> io::Result<()> {
    unreachable!("only a Unix background daemon has a readiness pipe")
}
