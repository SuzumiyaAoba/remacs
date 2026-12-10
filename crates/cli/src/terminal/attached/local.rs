//! Foreground macOS tty using the same byte stream as attached terminals.
use super::{
    Device, InputPoll, TERMINAL_WRITE_WAIT, TerminalInterest, input::Input, render, screen_size,
};
use remacs_runtime::frontend::{InputEvent, KeyIo, LocalTerminal, render_grid, render_terminal_frame};
use remacs_runtime::lisp::Interp;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::ffi::CStr;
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

    fn poll_with_mode(&mut self, wait: Duration, mode: InputPoll) -> io::Result<Option<InputEvent>> {
        let mut device = self.device.borrow_mut();
        if !device.active {
            std::thread::sleep(wait);
            return Ok(None);
        }
        device.flush()?;
        if let Some(key) = self.unread.pop_front() {
            return Ok(Some(InputEvent::Key(key)));
        }
        let mut input = device.read_input(mode)?;
        if input.is_none()
            && !wait.is_zero()
            && device.wait_ready(Instant::now() + wait, TerminalInterest::Read)?
        {
            input = device.read_input(mode)?;
        }
        device.size = screen_size(&device.file, device.size);
        Ok(input.map(|input| match input {
            Input::Key { code, .. } => InputEvent::Key(code),
            Input::Paste { bytes, .. } => InputEvent::TerminalPaste {
                frame_id: None,
                bytes,
            },
        }))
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
        self.poll_with_mode(wait, InputPoll::Decoded)
    }

    fn poll_raw_terminal_input(&mut self, wait: Duration) -> io::Result<Option<InputEvent>> {
        self.poll_with_mode(wait, InputPoll::Raw)
    }

    fn poll_terminal_character(&mut self, wait: Duration) -> io::Result<Option<InputEvent>> {
        self.poll_with_mode(wait, InputPoll::Character)
    }

    fn poll_wait_input(&mut self, wait: Duration) -> io::Result<(bool, Option<InputEvent>)> {
        let mut device = self.device.borrow_mut();
        if !device.active {
            std::thread::sleep(wait);
            return Ok((false, None));
        }
        device.flush()?;
        if !self.unread.is_empty()
            || device.input_ready()?
        {
            return Ok((true, None));
        }
        let ready = !wait.is_zero()
            && device.wait_ready(Instant::now() + wait, TerminalInterest::Read)?
            && device.input_ready()?;
        Ok((ready, None))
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
        device.input.clear();
        device.pending_input.clear();
        if unsafe { libc::tcflush(device.file.as_raw_fd(), libc::TCIFLUSH) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn render(&mut self, i: &Interp) -> io::Result<()> {
        if !self.device.borrow().active {
            return Ok(());
        }
        let (width, height) = self.size();
        let grid = i.selected_frame.as_ref().map_or_else(
            || render_grid(i, width, height),
            |frame| render_terminal_frame(i, frame),
        );
        let mut bytes = Vec::new();
        let mut device = self.device.borrow_mut();
        let physical_colors = device.capabilities.color_cells;
        let colors = i.selected_frame.as_ref().map_or(physical_colors, |frame| {
            remacs_runtime::editor::terminal_frame_color_cells(i, frame, physical_colors)
        });
        render::draw_grid(
            &mut bytes,
            &grid,
            (width, height),
            colors,
            device.capabilities.decorations(),
        )?;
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
        if !device.active {
            return Ok(());
        }
        let mut bytes = Vec::new();
        render::draw_echo(&mut bytes, width, height, &device.display_text(text))?;
        let bytes = device.display_bytes(bytes);
        device.send(bytes)
    }

    fn size(&self) -> (usize, usize) {
        let device = self.device.borrow();
        screen_size(&device.file, device.size)
    }

    fn render_on_idle(&self) -> bool {
        false
    }

    fn take_render_request(&mut self) -> bool {
        std::mem::take(&mut self.device.borrow_mut().redraw)
    }
}

pub(in crate::terminal) fn stdin_terminal_name() -> io::Result<Option<String>> {
    use std::io::IsTerminal;
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return Ok(None);
    }
    let mut path = [0; libc::PATH_MAX as usize];
    let status = unsafe { libc::ttyname_r(stdin.as_raw_fd(), path.as_mut_ptr(), path.len()) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    let name = unsafe { CStr::from_ptr(path.as_ptr()) };
    let name = name.to_str().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(Some(name.to_owned()))
}

fn configure_interrupts(device: &mut Device, controlling: bool, enabled: bool) -> io::Result<()> {
    if controlling {
        device.set_input_interrupt_mode(enabled)
    } else {
        if enabled != device.attached_readiness.is_some() {
            device.attached_readiness = enabled
                .then(|| super::interrupts::TtyReadiness::register(&device.file))
                .transpose()?;
        }
        Ok(())
    }
}

pub(in crate::terminal) fn run_if_available(
    i: &mut Interp,
    arguments: Option<&[String]>,
    selected_terminal: Option<&str>,
) -> Option<io::Result<()>> {
    let kind = match std::env::var("TERM") {
        Ok(kind) => kind,
        Err(std::env::VarError::NotPresent) => {
            return Some(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Please set the environment variable TERM",
            )));
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            return Some(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The environment variable TERM is not valid UTF-8",
            )));
        }
    };
    let (mut device, controlling) = if let Some(name) = selected_terminal {
        let device = match Device::open(name, &kind) {
            Ok(device) => device,
            Err(error) => return Some(Err(error)),
        };
        let controlling = unsafe { libc::tcgetpgrp(device.file.as_raw_fd()) } >= 0;
        (device, controlling)
    } else {
        match Device::open("/dev/tty", &kind) {
            Ok(device) => (device, true),
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENXIO | libc::ENOTTY)) => {
                let name = match stdin_terminal_name() {
                    Ok(Some(name)) => name,
                    Ok(None) => return None,
                    Err(error) => return Some(Err(error)),
                };
                match Device::open(&name, &kind) {
                    Ok(device) => (device, false),
                    Err(error) => return Some(Err(error)),
                }
            }
            Err(error) => return Some(Err(error)),
        }
    };
    if let Err(flow) =
        i.register_local_terminal_keys(std::mem::take(&mut device.capabilities.key_bindings))
    {
        return Some(Err(io::Error::other(format!(
            "Terminal key setup: {flow:?}"
        ))));
    }
    if let Err(error) = configure_interrupts(&mut device, controlling, i.input_interrupt_mode()) {
        return Some(Err(error));
    }
    let color_cells = device.capabilities.color_cells;
    let face_capabilities = device.capabilities.face_capabilities();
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
    let output = device.clone();
    let termscript = device.clone();
    let underline = device.clone();
    let bell = device.clone();
    let flow_control = device.clone();
    let interrupt_mode = device.clone();
    let meta = device.clone();
    let quit_setting = device.clone();
    let (name, buffer_size) = {
        let device = device.borrow();
        (device.name.clone(), device.output_buffer_size.clone())
    };
    i.set_local_terminal(
        LocalTerminal {
            face_capabilities,
            name,
            controlling,
            hover_help_visible: false,
            output_flow_control: false,
            meta_mode: Default::default(),
            quit_char: 7,
            set_quit_char: Box::new(move |code| quit_setting.borrow_mut().input.set_quit_char(code)),
            set_meta_mode: Some(Box::new(move |mode| meta.borrow_mut().input.set_meta_mode(mode))),
            set_input_interrupt_mode: Some(Box::new(move |enabled| {
                configure_interrupts(&mut interrupt_mode.borrow_mut(), controlling, enabled)
            })),
            set_output_flow_control: Some(Box::new(move |enabled| {
                flow_control.borrow_mut().set_output_flow_control(enabled)
            })),
            device_output: Some(remacs_runtime::frontend::LocalTerminalOutput {
                buffer_size,
                suspended: false,
                set_termscript: Box::new(move |path| termscript.borrow_mut().set_termscript(path)),
                ring_bell: Box::new(move |visible| bell.borrow_mut().ring_bell(visible)),
                disable_plain_underline: Box::new(move || {
                    underline.borrow_mut().capabilities.underline.clear();
                }),
                set_suspended: Box::new(move |suspended| {
                    let mut device = output.borrow_mut();
                    if suspended { device.suspend() } else { device.resume() }
                }),
            }),
            kind,
            color_cells,
            size: Box::new(move || {
                let device = size.borrow();
                screen_size(&device.file, device.size)
            }),
            suspend: Rc::new(move || LocalDevice::suspend(&mut suspend.borrow_mut())),
            take_quit: Box::new(move |discard_pending| {
                quit.try_borrow_mut()
                    .is_ok_and(|mut device| device.take_quit(discard_pending))
            }),
            write: Some(Box::new(move |bytes| {
                let mut device = write.borrow_mut();
                device.update_paste_mode(bytes);
                device.send_immediate(bytes.to_vec())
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
