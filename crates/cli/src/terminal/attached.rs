//! Independent termios sessions for emacsclient terminals.
mod input;
mod keycaps;
pub(super) mod local;

use super::render;
use remacs_runtime::editor::attached_tty::foreground_frames;
use remacs_runtime::frontend::{
    self, AttachedTerminalBackend, AttachedTerminalInfo, InputEvent, KeyIo, TerminalCoding,
    TerminalDecoder, TerminalEncoder, render_terminal_frame,
};
use remacs_runtime::lisp::Interp;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const TERMINAL_WRITE_WAIT: Duration = Duration::from_millis(200);

enum TerminalInterest {
    Read,
    Write,
}

#[link(name = "ncurses")]
unsafe extern "C" {
    fn tgetent(buffer: *mut c_char, name: *const c_char) -> c_int;
    fn tgetstr(id: *const c_char, area: *mut *mut c_char) -> *mut c_char;
    fn tgetnum(id: *const c_char) -> c_int;
    fn tigetstr(name: *const c_char) -> *mut c_char;
    fn tigetflag(name: *const c_char) -> c_int;
}

pub(super) struct Capabilities {
    enter_screen: Vec<u8>,
    leave_screen: Vec<u8>,
    enter_keypad: Vec<u8>,
    leave_keypad: Vec<u8>,
    pub(super) color_cells: usize,
    key_bindings: Vec<(Vec<u8>, String)>,
}

impl Capabilities {
    pub(super) fn load(kind: &str) -> io::Result<Self> {
        static TERMINFO: Mutex<()> = Mutex::new(());
        let kind = CString::new(kind)?;
        let _guard = TERMINFO.lock().unwrap();
        if unsafe { tgetent(std::ptr::null_mut(), kind.as_ptr()) } != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unknown terminal type",
            ));
        }
        let sequence = |name: &CStr| unsafe {
            let bytes = tgetstr(name.as_ptr(), std::ptr::null_mut());
            if bytes.is_null() {
                Vec::new()
            } else {
                CStr::from_ptr(bytes).to_bytes().to_vec()
            }
        };
        let has_string = |name: &CStr| {
            let value = unsafe { tigetstr(name.as_ptr()) };
            !value.is_null() && value.addr() != usize::MAX
        };
        let flag = |name: &CStr| unsafe { tigetflag(name.as_ptr()) > 0 };
        let color_cells = if sequence(c"op").is_empty() {
            0
        } else if (has_string(c"setf24") && has_string(c"setb24"))
            || (has_string(c"setrgbf") && has_string(c"setrgbb"))
            || flag(c"RGB")
            || flag(c"Tc")
            || std::env::var("COLORTERM").is_ok_and(|value| value.eq_ignore_ascii_case("truecolor"))
        {
            1 << 24
        } else {
            unsafe { tgetnum(c"Co".as_ptr()) }.max(0) as usize
        };
        Ok(Self {
            enter_screen: sequence(c"ti"),
            leave_screen: sequence(c"te"),
            enter_keypad: sequence(c"ks"),
            leave_keypad: sequence(c"ke"),
            color_cells,
            key_bindings: keycaps::bindings(sequence),
        })
    }
}

struct Device {
    name: String,
    file: File,
    capabilities: Capabilities,
    original: libc::termios,
    active: bool,
    failed: bool,
    size: (usize, usize),
    frame: Option<usize>,
    input: input::Decoder,
    keyboard_decoder: Option<TerminalDecoder>,
    terminal_encoder: Option<Rc<TerminalEncoder>>,
    raw_escape_prefixes: Vec<u8>,
    pending_input: VecDeque<input::Input>,
    paste_enabled: bool,
    last_quit_probe: Option<Instant>,
    output: VecDeque<Vec<u8>>,
    offset: usize,
    next_screen: Option<Vec<u8>>,
    mode_set: Vec<u8>,
    mode_reset: Vec<u8>,
    redraw: bool,
}

impl Device {
    fn open(name: &str, kind: &str) -> io::Result<Self> {
        let capabilities = Capabilities::load(kind)?;
        let raw_escape_prefixes = capabilities
            .key_bindings
            .iter()
            .filter_map(|(bytes, _)| match bytes.as_slice() {
                [27, next, ..] => Some(*next),
                _ => None,
            })
            .collect();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(name)?;
        let original = tty_attributes(&file)?;
        let size = screen_size(&file).unwrap_or((80, 24));
        let mut device = Self {
            name: name.to_owned(),
            file,
            capabilities,
            original,
            active: false,
            failed: false,
            size,
            frame: None,
            input: input::Decoder::default(),
            keyboard_decoder: None,
            terminal_encoder: None,
            raw_escape_prefixes,
            pending_input: VecDeque::new(),
            paste_enabled: false,
            last_quit_probe: None,
            output: VecDeque::new(),
            offset: 0,
            next_screen: None,
            mode_set: Vec::new(),
            mode_reset: Vec::new(),
            redraw: false,
        };
        device.resume()?;
        Ok(device)
    }

    fn resume(&mut self) -> io::Result<()> {
        if self.active {
            return Ok(());
        }
        self.original = tty_attributes(&self.file)?;
        let mut raw = self.original;
        unsafe { libc::cfmakeraw(&mut raw) };
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        self.set_termios(&raw)?;
        self.active = true;
        self.size = screen_size(&self.file).unwrap_or(self.size);
        let mut enter = self.capabilities.enter_screen.clone();
        enter.extend_from_slice(b"\x1b[?25l");
        enter.extend_from_slice(&self.capabilities.enter_keypad);
        enter.extend_from_slice(&self.mode_set);
        self.update_paste_mode(&enter);
        self.redraw = true;
        self.send(enter)
    }

    fn suspend(&mut self) -> io::Result<()> {
        if !std::mem::take(&mut self.active) {
            return Ok(());
        }
        self.output.clear();
        self.offset = 0;
        self.next_screen = None;
        self.input = input::Decoder::default();
        self.pending_input.clear();
        self.last_quit_probe = None;
        let mut leave = b"\x18".to_vec();
        leave.extend_from_slice(&self.mode_reset);
        leave.extend_from_slice(&self.capabilities.leave_keypad);
        leave.extend_from_slice(b"\x1b[0m\x1b[?25h");
        leave.extend_from_slice(&self.capabilities.leave_screen);
        self.update_paste_mode(&leave);
        // Restore the shell's settings even if the PTY has lost its master
        // or has stopped accepting output.
        self.restore_screen(&leave);
        self.set_termios(&self.original)
    }

    fn restore_screen(&mut self, mut bytes: &[u8]) {
        // The final redraw can fill the PTY's output queue. Give the
        // terminal emulator a chance to drain it before the client exits.
        let deadline = Instant::now() + TERMINAL_WRITE_WAIT;
        while !bytes.is_empty() {
            match self.file.write(bytes) {
                Ok(0) => break,
                Ok(written) => bytes = &bytes[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if !self
                        .wait_ready(deadline, TerminalInterest::Write)
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    fn wait_ready(&self, deadline: Instant, interest: TerminalInterest) -> io::Result<bool> {
        let fd = self.file.as_raw_fd();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            if fd as usize >= libc::FD_SETSIZE {
                std::thread::sleep(remaining.min(Duration::from_millis(1)));
                return Ok(true);
            }
            // Darwin poll reports POLLNVAL for the controlling tty alias.
            // select follows the alias to the underlying terminal.
            let mut fds: libc::fd_set = unsafe { std::mem::zeroed() };
            let fds = &raw mut fds;
            let (read, write) = match interest {
                TerminalInterest::Read => (fds, std::ptr::null_mut()),
                TerminalInterest::Write => (std::ptr::null_mut(), fds),
            };
            let mut wait = libc::timeval {
                tv_sec: remaining.as_secs() as libc::time_t,
                tv_usec: remaining.subsec_micros() as libc::suseconds_t,
            };
            let ready = unsafe {
                libc::FD_SET(fd, fds);
                libc::select(fd + 1, read, write, std::ptr::null_mut(), &mut wait)
            };
            if ready >= 0 {
                return Ok(ready > 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    fn set_termios(&self, settings: &libc::termios) -> io::Result<()> {
        loop {
            if unsafe { libc::tcsetattr(self.file.as_raw_fd(), libc::TCSANOW, settings) } == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    fn send(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        // Control sequences from Lisp retain their order with respect to
        // screens already queued. Future full redraws may replace each other.
        if let Some(screen) = self.next_screen.take() {
            self.output.push_back(screen);
        }
        self.output.push_back(bytes);
        self.flush()
    }

    fn flush(&mut self) -> io::Result<()> {
        loop {
            if self.output.is_empty() {
                let Some(screen) = self.next_screen.take() else {
                    return Ok(());
                };
                self.output.push_back(screen);
            }
            let bytes = self.output.front().unwrap();
            if self.offset == bytes.len() {
                self.output.pop_front();
                self.offset = 0;
                continue;
            }
            match self.file.write(&bytes[self.offset..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => self.offset += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    fn finish_redisplay(&mut self, deadline: Instant) -> io::Result<()> {
        while (!self.output.is_empty() || self.next_screen.is_some())
            && self.wait_ready(deadline, TerminalInterest::Write)?
        {
            self.flush()?;
        }
        Ok(())
    }

    fn fill_input(&mut self) -> io::Result<bool> {
        let mut bytes = [0; 4096];
        match self.file.read(&mut bytes) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                self.input.extend(&bytes[..n]);
                Ok(true)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn update_paste_mode(&mut self, bytes: &[u8]) {
        if let Some(enabled) = bytes.windows(8).rev().find_map(|code| match code {
            b"\x1b[?2004h" => Some(true),
            b"\x1b[?2004l" => Some(false),
            _ => None,
        }) {
            self.paste_enabled = enabled;
        }
    }

    fn next_input(&mut self, no_more_input: bool) -> Option<input::Input> {
        self.input.next(
            no_more_input,
            &self.raw_escape_prefixes,
            self.paste_enabled,
            self.keyboard_decoder.as_ref(),
        )
    }

    fn set_coding(&mut self, coding: TerminalCoding) {
        match coding {
            TerminalCoding::Keyboard(decoder) => {
                self.keyboard_decoder = decoder;
                self.input.reset_charset();
            }
            TerminalCoding::Display(encoder) => {
                self.terminal_encoder = encoder;
                self.next_screen = None;
                self.redraw = true;
            }
        }
    }

    fn display_bytes(&self, bytes: Vec<u8>) -> Vec<u8> {
        match &self.terminal_encoder {
            Some(encoder) => encoder.encode_display(bytes),
            None => bytes,
        }
    }

    fn display_text<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        match &self.terminal_encoder {
            Some(encoder) => encoder.display_text(text),
            None => std::borrow::Cow::Borrowed(text),
        }
    }

    fn read_input(&mut self) -> io::Result<Option<input::Input>> {
        if let Some(input) = self
            .pending_input
            .pop_front()
            .or_else(|| self.next_input(false))
        {
            return Ok(Some(input));
        }
        let read = self.fill_input()?;
        Ok(self.next_input(!read))
    }

    fn scan_quit(&mut self, no_more_input: bool) -> bool {
        while let Some(input) = self.next_input(no_more_input) {
            match input {
                input::Input::Key { quit: true, .. } => return true,
                input => self.pending_input.push_back(input),
            }
        }
        false
    }

    fn take_quit(&mut self) -> bool {
        let now = Instant::now();
        if self
            .last_quit_probe
            .is_some_and(|last| now - last < Duration::from_millis(4))
        {
            return false;
        }
        self.last_quit_probe = Some(now);
        if self.scan_quit(false) {
            return true;
        }
        match self.fill_input() {
            Ok(read) => self.scan_quit(!read),
            Err(_) => {
                self.failed = true;
                false
            }
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = self.suspend();
    }
}

pub(super) fn tty_attributes(file: &impl AsRawFd) -> io::Result<libc::termios> {
    let mut settings = std::mem::MaybeUninit::uninit();
    if unsafe { libc::tcgetattr(file.as_raw_fd(), settings.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { settings.assume_init() })
}

fn screen_size(file: &File) -> Option<(usize, usize)> {
    tty_size(file).map(|(width, height)| (width.max(10), height.max(3)))
}

fn tty_size(file: &File) -> Option<(usize, usize)> {
    let mut size = std::mem::MaybeUninit::<libc::winsize>::uninit();
    if unsafe { libc::ioctl(file.as_raw_fd(), libc::TIOCGWINSZ, size.as_mut_ptr()) } != 0 {
        return None;
    }
    let size = unsafe { size.assume_init() };
    (size.ws_col != 0 && size.ws_row != 0).then_some((
        usize::from(size.ws_col),
        usize::from(size.ws_row),
    ))
}

pub enum DeviceEvent {
    Input { frame: usize, event: InputEvent },
    Redraw,
    Closed { frame: usize },
}

#[derive(Default)]
pub struct Devices {
    devices: RefCell<VecDeque<Device>>,
}

impl AttachedTerminalBackend for Devices {
    fn open(&self, name: &str, kind: &str) -> io::Result<AttachedTerminalInfo> {
        let mut device = Device::open(name, kind)?;
        let info = AttachedTerminalInfo {
            size: device.size,
            color_cells: device.capabilities.color_cells,
            key_bindings: std::mem::take(&mut device.capabilities.key_bindings),
        };
        self.devices.borrow_mut().push_back(device);
        Ok(info)
    }

    fn close(&self, name: &str) {
        self.devices
            .borrow_mut()
            .retain(|device| device.name != name);
    }

    fn set_frame(&self, name: &str, frame_id: Option<usize>) {
        if let Some(device) = self
            .devices
            .borrow_mut()
            .iter_mut()
            .find(|device| device.name == name)
        {
            device.frame = frame_id;
        }
    }

    fn size(&self, name: &str) -> Option<(usize, usize)> {
        self.devices
            .borrow()
            .iter()
            .find(|device| device.name == name)
            .map(|device| device.size)
    }

    fn set_suspended(&self, name: &str, suspended: bool) -> io::Result<()> {
        let mut devices = self.devices.borrow_mut();
        let device = devices
            .iter_mut()
            .find(|device| device.name == name)
            .ok_or(io::ErrorKind::NotConnected)?;
        if suspended {
            device.suspend()
        } else {
            device.resume()
        }
    }

    fn set_mode_sequence(&self, name: &str, reset: bool, bytes: Vec<u8>) {
        if let Some(device) = self
            .devices
            .borrow_mut()
            .iter_mut()
            .find(|device| device.name == name)
        {
            if reset {
                device.mode_reset = bytes;
            } else {
                device.mode_set = bytes;
            }
        }
    }

    fn set_coding(&self, name: &str, coding: TerminalCoding) {
        if let Some(device) = self.devices.borrow_mut().iter_mut().find(|device| device.name == name)
        {
            device.set_coding(coding);
        }
    }

    fn take_quit(&self, name: &str) -> bool {
        let Ok(mut devices) = self.devices.try_borrow_mut() else {
            return false;
        };
        devices
            .iter_mut()
            .find(|device| device.name == name && device.active && !device.failed)
            .is_some_and(Device::take_quit)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let mut devices = self.devices.borrow_mut();
        let device = devices
            .iter_mut()
            .find(|device| device.name == name)
            .ok_or(io::ErrorKind::NotConnected)?;
        if device.active && !device.failed {
            device.update_paste_mode(bytes);
            device.send(bytes.to_vec())?;
        }
        Ok(())
    }
}

impl Devices {
    pub fn is_empty(&self) -> bool {
        self.devices.borrow().is_empty()
    }

    pub fn discard_input(&self) {
        for device in self
            .devices
            .borrow_mut()
            .iter_mut()
            .filter(|device| device.active)
        {
            device.input = input::Decoder::default();
            device.pending_input.clear();
            unsafe { libc::tcflush(device.file.as_raw_fd(), libc::TCIFLUSH) };
        }
    }

    pub fn poll(&self) -> Option<DeviceEvent> {
        let mut devices = self.devices.borrow_mut();
        for _ in 0..devices.len() {
            let device = devices.front_mut().unwrap();
            let event = Self::poll_device(device);
            devices.rotate_left(1);
            if event.is_some() {
                return event;
            }
        }
        None
    }

    fn poll_device(device: &mut Device) -> Option<DeviceEvent> {
        if device.failed {
            return device
                .frame
                .take()
                .map(|frame| DeviceEvent::Closed { frame });
        }
        if !device.active {
            return None;
        }
        if std::mem::take(&mut device.redraw) {
            return Some(DeviceEvent::Redraw);
        }
        if let Some(size) = screen_size(&device.file)
            && size != device.size
        {
            device.size = size;
            return Some(DeviceEvent::Redraw);
        }
        let frame = device.frame?;
        match device.flush().and_then(|()| device.read_input()) {
            Ok(Some(input)) => {
                let event = match input {
                    input::Input::Key { code, .. } => InputEvent::Key(code),
                    input::Input::Paste(bytes) => InputEvent::TerminalPaste {
                        frame_id: Some(frame),
                        bytes,
                    },
                };
                Some(DeviceEvent::Input { frame, event })
            }
            Ok(None) => None,
            Err(_) => {
                device.failed = true;
                device.frame = None;
                Some(DeviceEvent::Closed { frame })
            }
        }
    }

    pub fn render(&self, i: &Interp) {
        let mut devices = self.devices.borrow_mut();
        for (name, frame) in foreground_frames(i) {
            let Some(device) = devices.iter_mut().find(|device| device.name == name) else {
                continue;
            };
            if !device.active || device.failed {
                continue;
            }
            let grid = render_terminal_frame(i, frame);
            let mut bytes = Vec::new();
            if render::draw_grid(&mut bytes, &grid, device.size).is_ok() {
                device.next_screen = Some(device.display_bytes(bytes));
                device.failed = device.flush().is_err();
            }
        }
    }

    pub fn finish_redisplay(&self) {
        let deadline = Instant::now() + TERMINAL_WRITE_WAIT;
        for device in &mut *self.devices.borrow_mut() {
            if device.active && !device.failed {
                device.failed = device.finish_redisplay(deadline).is_err();
            }
        }
    }

    pub fn draw_echo(&self, i: &Interp, text: &str) -> bool {
        let Some(frame) = i.selected_frame.as_ref() else {
            return false;
        };
        let id = frame.borrow().id;
        let mut devices = self.devices.borrow_mut();
        let Some(device) = devices.iter_mut().find(|device| device.frame == Some(id)) else {
            return false;
        };
        if device.active && !device.failed {
            let (width, height) = device.size;
            let mut bytes = Vec::new();
            if render::draw_echo(&mut bytes, width, height, &device.display_text(text)).is_ok() {
                let bytes = device.display_bytes(bytes);
                device.failed = device.send(bytes).is_err();
            }
        }
        true
    }
}

pub(crate) fn install(i: &mut Interp) -> Rc<RefCell<DaemonIo>> {
    let devices = Rc::<Devices>::default();
    i.set_attached_terminal_backend(devices.clone());
    let io = Rc::new(RefCell::new(DaemonIo {
        devices,
        pending: Vec::new(),
        frame: None,
        closed: None,
        redraw: false,
    }));
    frontend::install_minibuf_reader(&io, i);
    io
}

pub(crate) struct DaemonIo {
    devices: Rc<Devices>,
    pending: Vec<i128>,
    frame: Option<usize>,
    closed: Option<usize>,
    redraw: bool,
}

impl DaemonIo {
    pub(crate) fn restore_devices(&self) {
        self.devices.devices.borrow_mut().clear();
    }
}

impl KeyIo for DaemonIo {
    fn poll_key(&mut self, wait: Duration) -> io::Result<Option<i128>> {
        Ok(match self.poll_input(wait)? {
            Some(InputEvent::Key(key)) => Some(key),
            _ => None,
        })
    }

    fn poll_key_or_mouse(&mut self, wait: Duration) -> io::Result<Option<InputEvent>> {
        self.poll_input(wait)
    }

    fn poll_input(&mut self, wait: Duration) -> io::Result<Option<InputEvent>> {
        if let Some(key) = self.pending.pop() {
            return Ok(Some(InputEvent::Key(key)));
        }
        let start = Instant::now();
        loop {
            match self.devices.poll() {
                Some(DeviceEvent::Input { frame, event }) => {
                    self.frame = Some(frame);
                    return Ok(Some(event));
                }
                Some(DeviceEvent::Closed { frame }) => self.closed = Some(frame),
                Some(DeviceEvent::Redraw) => self.redraw = true,
                None => {}
            }
            if self.closed.is_some() || self.redraw || start.elapsed() >= wait {
                return Ok(None);
            }
            let remaining = wait.saturating_sub(start.elapsed());
            let delay = if self.devices.is_empty() {
                remaining
            } else {
                remaining.min(Duration::from_millis(8))
            };
            std::thread::sleep(delay);
        }
    }

    fn unread(&mut self, key: i128) {
        self.pending.push(key);
    }

    fn discard_input(&mut self) -> io::Result<()> {
        self.pending.clear();
        self.devices.discard_input();
        Ok(())
    }

    fn render(&mut self, i: &Interp) -> io::Result<()> {
        self.devices.render(i);
        Ok(())
    }

    fn finish_redisplay(&mut self) -> io::Result<()> {
        self.devices.finish_redisplay();
        Ok(())
    }

    fn draw_echo(&mut self, _text: &str) -> io::Result<()> {
        Ok(())
    }

    fn draw_echo_with_state(&mut self, i: &Interp, text: &str) -> io::Result<()> {
        self.devices.draw_echo(i, text);
        Ok(())
    }

    fn size(&self) -> (usize, usize) {
        (80, 25)
    }

    fn take_render_request(&mut self) -> bool {
        std::mem::take(&mut self.redraw)
    }

    fn take_frame_selection(&mut self) -> Option<usize> {
        self.frame.take()
    }

    fn take_frame_delete_request(&mut self) -> Option<usize> {
        self.closed.take()
    }
}
