//! Darwin input readiness notifications for foreground and attached terminals.
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};

static INPUT_READY: AtomicBool = AtomicBool::new(false);

extern "C" fn notify_input(_: libc::c_int) {
    INPUT_READY.store(true, Ordering::Relaxed);
}

pub(super) struct InputNotifications {
    file: File,
    flags: libc::c_int,
    owner: libc::c_int,
    previous_handler: libc::sigaction,
}

impl InputNotifications {
    pub(super) fn enable(file: &File) -> io::Result<Self> {
        let file = file.try_clone()?;
        let fd = file.as_raw_fd();
        // F_GETOWN may return a negative process group on success.
        let (flags, owner) = unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags == -1 {
                return Err(io::Error::last_os_error());
            }
            *libc::__error() = 0;
            let owner = libc::fcntl(fd, libc::F_GETOWN);
            if owner == -1 && *libc::__error() != 0 {
                return Err(io::Error::last_os_error());
            }
            (flags, owner)
        };

        INPUT_READY.store(false, Ordering::Relaxed);
        // The signal handler only sets a lock-free notification flag.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut previous = std::mem::MaybeUninit::uninit();
        action.sa_sigaction = notify_input as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        if unsafe { libc::sigaction(libc::SIGIO, &action, previous.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }

        // The guard restores the descriptor and handler even if setup fails
        // after setting the new owner.
        let notifications = Self {
            file,
            flags,
            owner,
            previous_handler: unsafe { previous.assume_init() },
        };
        if unsafe { libc::fcntl(fd, libc::F_SETOWN, libc::getpid()) } == -1
            || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_ASYNC) } == -1
        {
            return Err(io::Error::last_os_error());
        }
        Ok(notifications)
    }

    pub(super) fn take_ready(&self) -> bool {
        INPUT_READY.swap(false, Ordering::Relaxed)
    }
}

impl Drop for InputNotifications {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        unsafe {
            libc::fcntl(fd, libc::F_SETFL, self.flags);
            libc::fcntl(fd, libc::F_SETOWN, self.owner);
            libc::sigaction(libc::SIGIO, &self.previous_handler, std::ptr::null_mut());
        }
    }
}

/// A daemon does not own the client's foreground process group. Monitor
/// the slave descriptor directly without changing the terminal's owner.
pub(super) struct TtyReadiness(OwnedFd);

impl TtyReadiness {
    pub(super) fn register(file: &File) -> io::Result<Self> {
        let queue = unsafe { libc::kqueue() };
        if queue == -1 {
            return Err(io::Error::last_os_error());
        }
        let queue = unsafe { OwnedFd::from_raw_fd(queue) };
        if unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let mut change: libc::kevent = unsafe { std::mem::zeroed() };
        change.ident = file.as_raw_fd() as libc::uintptr_t;
        change.filter = libc::EVFILT_READ;
        change.flags = libc::EV_ADD;
        loop {
            if unsafe {
                libc::kevent(
                    queue.as_raw_fd(), &change, 1, std::ptr::null_mut(), 0, std::ptr::null(),
                )
            } != -1 {
                return Ok(Self(queue));
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    pub(super) fn is_ready(&self) -> bool {
        let timeout = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        let mut event = std::mem::MaybeUninit::uninit();
        // On a queue error, let the usual nonblocking read detect the error.
        unsafe {
            libc::kevent(
                self.0.as_raw_fd(), std::ptr::null(), 0, event.as_mut_ptr(), 1, &timeout,
            ) != 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{InputNotifications, TtyReadiness};
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    #[test]
    fn attached_readiness_is_scoped_to_the_registered_descriptor() {
        let (first, mut first_writer) = UnixStream::pair().unwrap();
        let (second, mut second_writer) = UnixStream::pair().unwrap();
        let first = File::from(OwnedFd::from(first));
        let second = File::from(OwnedFd::from(second));
        let first_queue = TtyReadiness::register(&first).unwrap();
        let second_queue = TtyReadiness::register(&second).unwrap();

        first_writer.write_all(b"a").unwrap();
        assert!(first_queue.is_ready());
        assert!(!second_queue.is_ready());
        drop(first_queue);
        second_writer.write_all(b"b").unwrap();
        assert!(second_queue.is_ready());
    }

    #[test]
    fn input_notification_restores_descriptor_flags() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let reader = File::from(OwnedFd::from(reader));
        let fd = reader.as_raw_fd();
        let flags = || unsafe { libc::fcntl(fd, libc::F_GETFL) };
        let initial_flags = flags();

        let notifications = InputNotifications::enable(&reader).unwrap();
        assert_ne!(flags() & libc::O_ASYNC, 0);
        writer.write_all(b"a").unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !notifications.take_ready() {
            assert!(Instant::now() < deadline, "SIGIO did not report input readiness");
            std::thread::sleep(Duration::from_millis(1));
        }

        drop(notifications);
        assert_eq!(flags(), initial_flags);
    }
}
