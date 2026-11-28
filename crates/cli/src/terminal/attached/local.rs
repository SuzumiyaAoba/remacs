//! Foreground macOS tty using the same byte stream as attached terminals.
use super::{
    Device, TERMINAL_WRITE_WAIT, TerminalInterest, input::Input, render, screen_size, tty_size,
};
use remacs_runtime::frontend::{InputEvent, KeyIo, LocalTerminal, render_grid, render_terminal_frame};
use remacs_runtime::lisp::Interp;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

struct LocalDevice {
    device: Rc<RefCell<Device>>,
    unread: VecDeque<i128>,
}

impl LocalDevice {
    fn suspend(device: &mut Device) -> io::Result<Option<u8>> {
        device.suspend()?;
        let stop = if unsafe { libc::kill(libc::getpid(), libc::SIGTSTP) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        };
        device.resume()?;
        stop.map(|()| Some(device.original.c_cc[libc::VERASE]))
    }
}

impl KeyIo for LocalDevice {
    fn poll_key(&mut self, wait: Duration) -> io::Result<Option<i128>> {
        Ok(match self.poll_input(wait)? {
            Some(InputEvent::Key(key)) => Some(key),
            _ => None,
        })
    }

    fn poll_input(&mut self, wait: Duration) -> io::Result<Option<InputEvent>> {
        let mut device = self.device.borrow_mut();
        device.flush()?;
        if let Some(key) = self.unread.pop_front() {
            return Ok(Some(InputEvent::Key(key)));
        }
        let mut input = device.read_input()?;
        if input.is_none()
            && !wait.is_zero()
            && device.wait_ready(Instant::now() + wait, TerminalInterest::Read)?
        {
            input = device.read_input()?;
        }
        if let Some(size) = screen_size(&device.file) {
            device.size = size;
        }
        Ok(input.map(|input| match input {
            Input::Key { code, .. } => InputEvent::Key(code),
            Input::Paste(bytes) => InputEvent::TerminalPaste {
                frame_id: None,
                bytes,
            },
        }))
    }

    fn poll_key_or_mouse(&mut self, wait: Duration) -> io::Result<Option<InputEvent>> {
        self.poll_input(wait)
    }

    fn unread(&mut self, key: i128) {
        self.unread.push_front(key);
    }

    fn discard_input(&mut self) -> io::Result<()> {
        self.unread.clear();
        let mut device = self.device.borrow_mut();
        device.input = Default::default();
        device.pending_input.clear();
        if unsafe { libc::tcflush(device.file.as_raw_fd(), libc::TCIFLUSH) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn render(&mut self, i: &Interp) -> io::Result<()> {
        let (width, height) = self.size();
        let grid = i.selected_frame.as_ref().map_or_else(
            || render_grid(i, width, height),
            |frame| render_terminal_frame(i, frame),
        );
        let mut bytes = Vec::new();
        render::draw_grid(&mut bytes, &grid, (width, height))?;
        let mut device = self.device.borrow_mut();
        device.next_screen = Some(device.display_bytes(bytes));
        device.flush()
    }

    fn finish_redisplay(&mut self) -> io::Result<()> {
        self.device
            .borrow_mut()
            .finish_redisplay(Instant::now() + TERMINAL_WRITE_WAIT)
    }

    fn draw_echo(&mut self, text: &str) -> io::Result<()> {
        let (width, height) = self.size();
        let mut device = self.device.borrow_mut();
        let mut bytes = Vec::new();
        render::draw_echo(&mut bytes, width, height, &device.display_text(text))?;
        let bytes = device.display_bytes(bytes);
        device.send(bytes)
    }

    fn size(&self) -> (usize, usize) {
        self.device.borrow().size
    }

    fn render_on_idle(&self) -> bool {
        false
    }

    fn take_render_request(&mut self) -> bool {
        std::mem::take(&mut self.device.borrow_mut().redraw)
    }
}

pub(in crate::terminal) fn run_if_available(
    i: &mut Interp,
    arguments: Option<&[String]>,
) -> Option<io::Result<()>> {
    let kind = std::env::var("TERM").ok()?;
    let mut device = match Device::open("/dev/tty", &kind) {
        Ok(device) => device,
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENXIO | libc::ENOTTY)) => {
            return None;
        }
        Err(error) => return Some(Err(error)),
    };
    if let Err(flow) =
        i.register_local_terminal_keys(std::mem::take(&mut device.capabilities.key_bindings))
    {
        return Some(Err(io::Error::other(format!(
            "Terminal key setup: {flow:?}"
        ))));
    }
    let color_cells = device.capabilities.color_cells;
    let erase_char = device.original.c_cc[libc::VERASE];
    let device = Rc::new(RefCell::new(device));
    let tty = Rc::new(RefCell::new(LocalDevice {
        device: device.clone(),
        unread: VecDeque::new(),
    }));
    let size = device.clone();
    let suspend = device.clone();
    let quit = device.clone();
    let write = device.clone();
    let modes = device.clone();
    let keyboard = device.clone();
    i.set_local_terminal(
        LocalTerminal {
            kind,
            color_cells,
            size: Box::new(move || {
                let device = size.borrow();
                tty_size(&device.file).unwrap_or(device.size)
            }),
            suspend: Rc::new(move || LocalDevice::suspend(&mut suspend.borrow_mut())),
            take_quit: Box::new(move || {
                quit.try_borrow_mut()
                    .is_ok_and(|mut device| device.take_quit())
            }),
            write: Some(Box::new(move |bytes| {
                let mut device = write.borrow_mut();
                device.update_paste_mode(bytes);
                device.send(bytes.to_vec())
            })),
            set_mode_sequence: Some(Box::new(move |reset, bytes| {
                let mut device = modes.borrow_mut();
                if reset {
                    device.mode_reset = bytes;
                } else {
                    device.mode_set = bytes;
                }
            })),
            set_coding: Some(Rc::new(move |coding| {
                keyboard.borrow_mut().set_coding(coding);
            })),
        },
        Some(erase_char),
    );
    let result = super::super::run_with_terminal(tty, i, arguments);
    let restore = device.borrow_mut().suspend();
    Some(result.and(restore))
}
