//! Independent termios sessions for emacsclient terminals.
mod input;
mod interrupts;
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
use std::ffi::{CStr, CString, c_char, c_int, c_long};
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
    fn tparm(format: *const c_char, ...) -> *mut c_char;
    fn tputs(sequence: *const c_char, lines: c_int, write_byte: extern "C" fn(c_int) -> c_int) -> c_int;
}

// tputs routes terminfo output through a callback and consumes padding
// directives. The caller holds the terminfo lock until the bytes are copied.
fn terminfo_output(sequence: &CStr) -> Vec<u8> {
    thread_local! {
        static OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }
    extern "C" fn push_byte(byte: c_int) -> c_int {
        OUTPUT.with(|bytes| bytes.borrow_mut().push(byte as u8));
        byte
    }

    let result = unsafe { tputs(sequence.as_ptr(), 1, push_byte) };
    let bytes = OUTPUT.with(|output| std::mem::take(&mut *output.borrow_mut()));
    if result < 0 { Vec::new() } else { bytes }
}

// Preserve flash timing between the writes that switch reverse video
// on and off. Expanding the whole sequence into a buffer would lose it.
fn bell_sequence(mut bytes: &[u8]) -> Vec<(Vec<u8>, Duration)> {
    let mut sequence = Vec::new();
    while let Some(start) = bytes.windows(2).position(|window| window == b"$<") {
        let parameters = &bytes[start + 2..];
        let Some(end) = parameters.iter().position(|byte| *byte == b'>') else {
            break;
        };
        let delay = std::str::from_utf8(&parameters[..end]).ok()
            .and_then(|value| value.trim_end_matches(['*', '/']).parse::<f64>().ok())
            .and_then(|milliseconds| Duration::try_from_secs_f64(milliseconds / 1000.0).ok());
        let Some(delay) = delay else {
            break;
        };
        sequence.push((bytes[..start].to_vec(), delay));
        bytes = &parameters[end + 1..];
    }
    if !bytes.is_empty() {
        sequence.push((bytes.to_vec(), Duration::ZERO));
    }
    sequence
}

pub(super) struct Capabilities {
    enter_screen: Vec<u8>,
    leave_screen: Vec<u8>,
    enter_keypad: Vec<u8>,
    leave_keypad: Vec<u8>,
    bell: Vec<(Vec<u8>, Duration)>,
    visible_bell: Vec<(Vec<u8>, Duration)>,
    pub(super) color_cells: usize,
    default_size: (usize, usize),
    styled_underlines: Option<render::StyledUnderlines>,
    bold: Vec<u8>,
    italic: Vec<u8>,
    underline: Vec<u8>,
    strike: Vec<u8>,
    overline: Vec<u8>,
    no_color_video: u32,
    has_italic: bool,
    has_standout: bool,
    key_bindings: Vec<(Vec<u8>, String)>,
}

impl Capabilities {
    pub(super) fn load(kind: &str) -> io::Result<Self> {
        static TERMINFO: Mutex<()> = Mutex::new(());
        let terminal_name = CString::new(kind)?;
        let _guard = TERMINFO.lock().unwrap();
        if kind.is_empty() || unsafe { tgetent(std::ptr::null_mut(), terminal_name.as_ptr()) } != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Terminal type {kind:?} is not defined"),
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
        if sequence(c"cm").is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Terminal type {kind:?} lacks the ability to position the cursor"),
            ));
        }
        let has_string = |name: &CStr| {
            let value = unsafe { tigetstr(name.as_ptr()) };
            !value.is_null() && value.addr() != usize::MAX
        };
        let extended_sequence = |name: &CStr| {
            let value = unsafe { tigetstr(name.as_ptr()) };
            if value.is_null() || value.addr() == usize::MAX {
                Vec::new()
            } else {
                unsafe { CStr::from_ptr(value) }.to_bytes().to_vec()
            }
        };
        let output = |bytes| {
            CString::new(bytes).map_or_else(|_| Vec::new(), |sequence| terminfo_output(&sequence))
        };
        let flag = |name: &CStr| unsafe { tigetflag(name.as_ptr()) > 0 };
        let styled_underlines = if has_string(c"Smulx") {
            let format = unsafe { tigetstr(c"Smulx".as_ptr()) };
            let sequences: render::StyledUnderlines = std::array::from_fn(|index| {
                // Smulx takes the numeric SGR style. Double starts at 2.
                let code = (index + 2) as c_long;
                let zero: c_long = 0;
                let expanded = unsafe {
                    tparm(format, code, zero, zero, zero, zero, zero, zero, zero, zero)
                };
                if expanded.is_null() || expanded.addr() == usize::MAX {
                    Vec::new()
                } else {
                    terminfo_output(unsafe { CStr::from_ptr(expanded) })
                }
            });
            sequences.iter().any(|sequence| !sequence.is_empty()).then_some(sequences)
        } else if flag(c"Su") {
            Some(std::array::from_fn(|index| format!("\x1b[4:{}m", index + 2).into_bytes()))
        } else {
            None
        };
        let color_cells = if sequence(c"op").is_empty() {
            0
        } else if (has_string(c"setf24") && has_string(c"setb24"))
            || (has_string(c"setrgbf") && has_string(c"setrgbb"))
            || flag(c"RGB")
            || flag(c"Tc")
            || std::env::var("COLORTERM").is_ok_and(|value| value.eq_ignore_ascii_case("truecolor"))
        {
            render::TRUE_COLOR_CELLS
        } else {
            unsafe { tgetnum(c"Co".as_ptr()) }.max(0) as usize
        };
        let dimension = |capability: &CStr, fallback| {
            u16::try_from(unsafe { tgetnum(capability.as_ptr()) })
                .ok()
                .filter(|dimension| *dimension > 0)
                .map_or(fallback, usize::from)
        };
        let mut italic = extended_sequence(c"sitm");
        let has_italic = !italic.is_empty();
        if !has_italic {
            italic = sequence(c"mh");
        }
        let bell = sequence(c"bl");
        Ok(Self {
            bell: bell_sequence(if bell.is_empty() { b"\x07" } else { &bell }),
            visible_bell: bell_sequence(&sequence(c"vb")),
            bold: output(sequence(c"md")),
            italic: output(italic),
            has_italic,
            has_standout: !sequence(c"so").is_empty(),
            underline: output(sequence(c"us")),
            default_size: (dimension(c"co", 80), dimension(c"li", 24)),
            styled_underlines,
            strike: output(extended_sequence(c"smxx")),
            overline: output(extended_sequence(c"Smol")),
            no_color_video: unsafe { tgetnum(c"NC".as_ptr()) }.max(0) as u32,
            enter_screen: sequence(c"ti"),
            leave_screen: sequence(c"te"),
            enter_keypad: sequence(c"ks"),
            leave_keypad: sequence(c"ke"),
            color_cells,
            key_bindings: keycaps::bindings(sequence),
        })
    }

    fn decorations(&self) -> render::DecorationSequences<'_> {
        render::DecorationSequences {
            styled_underlines: self.styled_underlines.as_ref(),
            bold: &self.bold,
            italic: &self.italic,
            underline: &self.underline,
            strike: &self.strike,
            overline: &self.overline,
            no_color_video: self.no_color_video,
        }
    }

    pub(super) fn face_capabilities(&self) -> frontend::TerminalFaceCapabilities {
        self.decorations().face_capabilities(self.color_cells, self.has_italic, self.has_standout)
    }

}

struct Device {
    name: String,
    file: File,
    termscript: Option<File>,
    capabilities: Capabilities,
    original: libc::termios,
    output_flow_control: bool,
    interrupt_input: bool,
    input_notifications: Option<interrupts::InputNotifications>,
    attached_readiness: Option<interrupts::TtyReadiness>,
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
    output_buffer_size: Rc<std::cell::Cell<usize>>,
    buffered_output: Vec<u8>,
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
        let size = tty_size(&file, capabilities.default_size);
        if !valid_screen_size(size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Screen size {}x{} is too small", size.0, size.1),
            ));
        }
        let mut device = Self {
            name: name.to_owned(),
            file,
            termscript: None,
            capabilities,
            original,
            output_flow_control: false,
            interrupt_input: false,
            input_notifications: None,
            attached_readiness: None,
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
            output_buffer_size: Rc::default(),
            buffered_output: Vec::new(),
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
        if self.output_flow_control {
            raw.c_iflag |= libc::IXON;
        } else {
            raw.c_iflag &= !libc::IXON;
        }
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        self.set_termios(&raw)?;
        if self.interrupt_input {
            match interrupts::InputNotifications::enable(&self.file) {
                Ok(notifications) => self.input_notifications = Some(notifications),
                Err(error) => {
                    let _ = self.set_termios(&self.original);
                    return Err(error);
                }
            }
        }
        self.active = true;
        self.size = screen_size(&self.file, self.size);
        let mut enter = self.capabilities.enter_screen.clone();
        enter.extend_from_slice(b"\x1b[?25l");
        enter.extend_from_slice(&self.capabilities.enter_keypad);
        enter.extend_from_slice(&self.mode_set);
        self.update_paste_mode(&enter);
        self.redraw = true;
        self.send_immediate(enter)
    }

    fn suspend(&mut self) -> io::Result<()> {
        if !std::mem::take(&mut self.active) {
            return Ok(());
        }
        self.input_notifications = None;
        if self.output_buffer_size.get() != 0 {
            let _ = self.finish_redisplay(Instant::now() + TERMINAL_WRITE_WAIT);
        }
        self.output.clear();
        self.buffered_output.clear();
        self.offset = 0;
        self.next_screen = None;
        self.input.clear();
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
                Ok(written) => {
                    record_terminal_output(&mut self.termscript, &bytes[..written]);
                    bytes = &bytes[written..];
                }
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

    fn set_input_interrupt_mode(&mut self, enabled: bool) -> io::Result<()> {
        if self.interrupt_input != enabled {
            self.input_notifications = if enabled && self.active {
                Some(interrupts::InputNotifications::enable(&self.file)?)
            } else {
                None
            };
            self.interrupt_input = enabled;
        }
        Ok(())
    }

    fn set_output_flow_control(&mut self, enabled: bool) -> io::Result<()> {
        if self.active {
            set_tty_output_flow_control(&self.file, enabled)?;
        }
        self.output_flow_control = enabled;
        Ok(())
    }

    fn set_termios(&self, settings: &libc::termios) -> io::Result<()> {
        set_tty_attributes(&self.file, settings)
    }

    fn queue_output(&mut self, bytes: Vec<u8>) {
        let size = self.output_buffer_size.get();
        if self.buffered_output.is_empty() && bytes.len() >= size {
            self.output.push_back(bytes);
        } else {
            self.buffered_output.extend(bytes);
            if self.buffered_output.len() >= size {
                self.output.push_back(std::mem::take(&mut self.buffered_output));
            }
        }
    }

    fn send(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        // Control sequences from Lisp retain their order with respect to
        // screens already queued. Future full redraws may replace each other.
        if let Some(screen) = self.next_screen.take() {
            self.queue_output(screen);
        }
        self.queue_output(bytes);
        self.flush()
    }

    fn release_buffered_output(&mut self) {
        if !self.buffered_output.is_empty() {
            self.output.push_back(std::mem::take(&mut self.buffered_output));
        }
    }

    fn send_immediate(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        self.send(bytes)?;
        self.release_buffered_output();
        self.flush()
    }

    fn flush(&mut self) -> io::Result<()> {
        loop {
            if self.output.is_empty() {
                let Some(screen) = self.next_screen.take() else {
                    return Ok(());
                };
                self.queue_output(screen);
                continue;
            }
            let bytes = self.output.front().unwrap();
            if self.offset == bytes.len() {
                self.output.pop_front();
                self.offset = 0;
                continue;
            }
            match self.file.write(&bytes[self.offset..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    record_terminal_output(&mut self.termscript, &bytes[self.offset..self.offset + n]);
                    self.offset += n;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    fn ring_bell(&mut self, visible: bool) -> io::Result<()> {
        if !self.active || self.failed {
            return Ok(());
        }
        let sequence = if visible && !self.capabilities.visible_bell.is_empty() {
            &self.capabilities.visible_bell
        } else {
            &self.capabilities.bell
        };
        for (bytes, delay) in sequence.clone() {
            self.send_immediate(bytes)?;
            if !delay.is_zero() {
                self.finish_redisplay(Instant::now() + TERMINAL_WRITE_WAIT)?;
                std::thread::sleep(delay);
            }
        }
        Ok(())
    }

    fn set_termscript(&mut self, path: Option<&std::path::Path>) -> io::Result<()> {
        // Pending writes belong to the current recording state, even when
        // the PTY was temporarily full when the bytes were sent.
        self.finish_redisplay(Instant::now() + TERMINAL_WRITE_WAIT)?;
        if !self.output.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "terminal output is still pending",
            ));
        }
        self.termscript = path.map(File::create).transpose()?;
        Ok(())
    }

    fn finish_redisplay(&mut self, deadline: Instant) -> io::Result<()> {
        if let Some(screen) = self.next_screen.take() {
            self.queue_output(screen);
        }
        self.release_buffered_output();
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

    fn input_ready(&mut self) -> io::Result<bool> {
        if !self.pending_input.is_empty() || self.input.has_buffered_bytes() {
            return Ok(true);
        }
        self.fill_input()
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

    fn next_input(&mut self, no_more_input: bool, capture_raw: bool, decode_paste: bool) -> Option<input::Input> {
        if !decode_paste {
            return self.input.next_character(self.keyboard_decoder.as_ref());
        }
        self.input.next(
            no_more_input,
            &self.raw_escape_prefixes,
            self.paste_enabled,
            self.keyboard_decoder.as_ref(),
            capture_raw,
        )
    }

    fn set_coding(&mut self, coding: TerminalCoding) {
        match coding {
            TerminalCoding::Keyboard(decoder) => {
                self.keyboard_decoder = decoder;
                self.input.reset_charset(&mut self.pending_input);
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

    fn read_input(&mut self, mode: InputPoll) -> io::Result<Option<input::Input>> {
        let decode_paste = matches!(mode, InputPoll::Decoded);
        if !decode_paste {
            self.input.restore_pending_bytes(&mut self.pending_input);
        }
        if matches!(mode, InputPoll::Raw) {
            if let Some(input) = self.input.next_raw() {
                return Ok(Some(input));
            }
            self.fill_input()?;
            return Ok(self.input.next_raw());
        }
        if let Some(input) = self
            .pending_input
            .pop_front()
            .or_else(|| self.next_input(false, false, decode_paste))
        {
            return Ok(Some(input));
        }
        let read = self.fill_input()?;
        Ok(self.next_input(!read, false, decode_paste))
    }

    fn scan_quit(&mut self, no_more_input: bool, discard_pending: bool) -> bool {
        while let Some(input) = self.next_input(no_more_input, true, true) {
            match input {
                input::Input::Key { quit: true, .. } => {
                    if discard_pending {
                        self.pending_input.clear();
                    }
                    return true;
                }
                input => self.pending_input.push_back(input),
            }
        }
        false
    }

    fn take_quit(&mut self, discard_pending: bool) -> bool {
        let now = Instant::now();
        let notified = self.input_notifications.as_ref()
            .is_some_and(|notifications| notifications.take_ready());
        if !notified && self.last_quit_probe
            .is_some_and(|last| now - last < Duration::from_millis(4))
        {
            return false;
        }
        self.last_quit_probe = Some(now);
        if self.scan_quit(false, discard_pending) {
            return true;
        }
        if self.attached_readiness.as_ref().is_some_and(|queue| !queue.is_ready()) {
            return self.scan_quit(true, discard_pending);
        }
        match self.fill_input() {
            Ok(read) => self.scan_quit(!read, discard_pending),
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

pub(super) fn set_tty_output_flow_control(file: &impl AsRawFd, enabled: bool) -> io::Result<()> {
    let mut settings = tty_attributes(file)?;
    if enabled {
        settings.c_iflag |= libc::IXON;
    } else {
        settings.c_iflag &= !libc::IXON;
    }
    set_tty_attributes(file, &settings)
}

fn set_tty_attributes(file: &impl AsRawFd, settings: &libc::termios) -> io::Result<()> {
    loop {
        if unsafe { libc::tcsetattr(file.as_raw_fd(), libc::TCSANOW, settings) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn record_terminal_output(termscript: &mut Option<File>, bytes: &[u8]) {
    if let Some(file) = termscript && file.write_all(bytes).is_err() {
        // A failed diagnostic file must not interrupt the terminal.
        *termscript = None;
    }
}

fn valid_screen_size((width, height): (usize, usize)) -> bool {
    width >= 3 && height >= 3
}

fn screen_size(file: &File, fallback: (usize, usize)) -> (usize, usize) {
    let reported = tty_size(file, fallback);
    // GNU uses a wider minimum for live resizes than for initial frames.
    if reported.0 >= 6 && valid_screen_size(reported) {
        reported
    } else {
        fallback
    }
}

fn tty_size(file: &File, fallback: (usize, usize)) -> (usize, usize) {
    let mut size = std::mem::MaybeUninit::<libc::winsize>::uninit();
    if unsafe { libc::ioctl(file.as_raw_fd(), libc::TIOCGWINSZ, size.as_mut_ptr()) } != 0 {
        return fallback;
    }
    let size = unsafe { size.assume_init() };
    // A PTY can report either axis even when the other has not been set.
    let dimension = |value, fallback| {
        std::num::NonZeroU16::new(value).map_or(fallback, |value| usize::from(value.get()))
    };
    (
        dimension(size.ws_col, fallback.0),
        dimension(size.ws_row, fallback.1),
    )
}

pub enum DeviceEvent {
    Input { frame: usize, event: InputEvent },
    InputReady,
    Redraw,
    Closed { frame: usize },
}

#[derive(Clone, Copy)]
enum InputPoll {
    Decoded,
    Raw,
    Character,
    Ready,
}

pub struct Devices {
    devices: RefCell<VecDeque<Device>>,
    interrupt_input: std::cell::Cell<bool>,
}

impl Devices {
    pub fn new(interrupt_input: bool) -> Self {
        Self {
            devices: RefCell::new(VecDeque::new()),
            interrupt_input: std::cell::Cell::new(interrupt_input),
        }
    }
}

impl Default for Devices {
    fn default() -> Self {
        Self::new(true)
    }
}

impl AttachedTerminalBackend for Devices {
    fn open(&self, name: &str, kind: &str) -> io::Result<AttachedTerminalInfo> {
        let mut device = Device::open(name, kind)?;
        if self.interrupt_input.get() {
            device.attached_readiness = Some(interrupts::TtyReadiness::register(&device.file)?);
        }
        let info = AttachedTerminalInfo {
            output_buffer_size: device.output_buffer_size.clone(),
            size: device.size,
            color_cells: device.capabilities.color_cells,
            face_capabilities: device.capabilities.face_capabilities(),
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
            .map(|device| screen_size(&device.file, device.size))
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

    fn set_input_interrupt_mode(&self, enabled: bool) -> io::Result<()> {
        if self.interrupt_input.get() == enabled {
            return Ok(());
        }
        let mut devices = self.devices.borrow_mut();
        if enabled {
            let queues = devices.iter()
                .map(|device| interrupts::TtyReadiness::register(&device.file))
                .collect::<io::Result<Vec<_>>>()?;
            for (device, queue) in devices.iter_mut().zip(queues) {
                device.attached_readiness = Some(queue);
            }
        } else {
            for device in devices.iter_mut() {
                device.attached_readiness = None;
            }
        }
        self.interrupt_input.set(enabled);
        Ok(())
    }

    fn set_meta_mode(&self, name: &str, mode: remacs_runtime::frontend::TerminalMetaMode) {
        if let Some(device) = self.devices.borrow_mut().iter_mut().find(|device| device.name == name) {
            device.input.set_meta_mode(mode);
        }
    }

    fn set_output_flow_control(&self, name: &str, enabled: bool) -> io::Result<()> {
        let mut devices = self.devices.borrow_mut();
        let device = devices.iter_mut().find(|device| device.name == name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Terminal no longer exists"))?;
        device.set_output_flow_control(enabled)
    }

    fn take_quit(&self, name: &str, discard_pending: bool) -> bool {
        let Ok(mut devices) = self.devices.try_borrow_mut() else {
            return false;
        };
        devices
            .iter_mut()
            .find(|device| device.name == name && device.active && !device.failed)
            .is_some_and(|device| device.take_quit(discard_pending))
    }

    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let mut devices = self.devices.borrow_mut();
        let device = devices
            .iter_mut()
            .find(|device| device.name == name)
            .ok_or(io::ErrorKind::NotConnected)?;
        if device.active && !device.failed {
            device.update_paste_mode(bytes);
            device.send_immediate(bytes.to_vec())?;
        }
        Ok(())
    }

    fn ring_bell(&self, name: &str, visible: bool) -> io::Result<()> {
        self.devices.borrow_mut().iter_mut()
            .find(|device| device.name == name)
            .ok_or(io::ErrorKind::NotConnected)?
            .ring_bell(visible)
    }

    fn disable_plain_underline(&self, name: &str) {
        if let Some(device) = self.devices.borrow_mut().iter_mut().find(|device| device.name == name) {
            device.capabilities.underline.clear();
        }
    }

    fn set_termscript(&self, name: &str, file: Option<&std::path::Path>) -> io::Result<()> {
        self.devices.borrow_mut().iter_mut()
            .find(|device| device.name == name)
            .ok_or(io::ErrorKind::NotConnected)?
            .set_termscript(file)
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
            device.input.clear();
            device.pending_input.clear();
            unsafe { libc::tcflush(device.file.as_raw_fd(), libc::TCIFLUSH) };
        }
    }

    pub fn poll(&self) -> Option<DeviceEvent> {
        self.poll_with_mode(InputPoll::Decoded)
    }

    pub fn poll_raw(&self) -> Option<DeviceEvent> {
        self.poll_with_mode(InputPoll::Raw)
    }

    pub fn poll_character(&self) -> Option<DeviceEvent> {
        self.poll_with_mode(InputPoll::Character)
    }

    pub fn poll_ready(&self) -> Option<DeviceEvent> {
        self.poll_with_mode(InputPoll::Ready)
    }

    fn poll_with_mode(&self, mode: InputPoll) -> Option<DeviceEvent> {
        let mut devices = self.devices.borrow_mut();
        for _ in 0..devices.len() {
            let device = devices.front_mut().unwrap();
            let event = Self::poll_device(device, mode);
            devices.rotate_left(1);
            if event.is_some() {
                return event;
            }
        }
        None
    }

    fn poll_device(device: &mut Device, mode: InputPoll) -> Option<DeviceEvent> {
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
        let size = screen_size(&device.file, device.size);
        if size != device.size {
            device.size = size;
            return Some(DeviceEvent::Redraw);
        }
        let frame = device.frame?;
        let result = device.flush().and_then(|()| {
            if matches!(mode, InputPoll::Ready) {
                return device.input_ready().map(|ready| ready.then_some(DeviceEvent::InputReady));
            }
            device.read_input(mode).map(|input| input.map(|input| {
                let event = match input {
                    input::Input::Key { code, .. } => InputEvent::Key(code),
                    input::Input::Paste { bytes, .. } => InputEvent::TerminalPaste {
                        frame_id: Some(frame),
                        bytes,
                    },
                };
                DeviceEvent::Input { frame, event }
            }))
        });
        match result {
            Ok(event) => event,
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
            if render::draw_grid(
                &mut bytes,
                &grid,
                screen_size(&device.file, device.size),
                remacs_runtime::editor::terminal_frame_color_cells(
                    i, frame, device.capabilities.color_cells,
                ),
                device.capabilities.decorations(),
            ).is_ok() {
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
    let devices = Rc::new(Devices::new(i.input_interrupt_mode()));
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

    fn poll_with_mode(&mut self, wait: Duration, mode: InputPoll) -> Option<DeviceEvent> {
        let start = Instant::now();
        loop {
            match self.devices.poll_with_mode(mode) {
                Some(event @ DeviceEvent::Input { frame, .. }) => {
                    self.frame = Some(frame);
                    return Some(event);
                }
                Some(DeviceEvent::InputReady) => return Some(DeviceEvent::InputReady),
                Some(DeviceEvent::Closed { frame }) => self.closed = Some(frame),
                Some(DeviceEvent::Redraw) => self.redraw = true,
                None => {}
            }
            if self.closed.is_some() || self.redraw || start.elapsed() >= wait {
                return None;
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

    fn read_input(&mut self, wait: Duration, mode: InputPoll) -> Option<InputEvent> {
        if let Some(key) = self.pending.pop() {
            return Some(InputEvent::Key(key));
        }
        match self.poll_with_mode(wait, mode) {
            Some(DeviceEvent::Input { event, .. }) => Some(event),
            _ => None,
        }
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
        Ok(self.read_input(wait, InputPoll::Decoded))
    }

    fn poll_raw_terminal_input(&mut self, wait: Duration) -> io::Result<Option<InputEvent>> {
        Ok(self.read_input(wait, InputPoll::Raw))
    }

    fn poll_terminal_character(&mut self, wait: Duration) -> io::Result<Option<InputEvent>> {
        Ok(self.read_input(wait, InputPoll::Character))
    }

    fn poll_wait_input(&mut self, wait: Duration) -> io::Result<(bool, Option<InputEvent>)> {
        let ready = !self.pending.is_empty()
            || matches!(self.poll_with_mode(wait, InputPoll::Ready), Some(DeviceEvent::InputReady));
        Ok((ready, None))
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

#[cfg(test)]
mod tests {
    use super::Capabilities;

    #[test]
    fn terminal_startup_requires_cursor_addressing() {
        let error = Capabilities::load("dumb")
            .err()
            .expect("dumb has no cursor addressing");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("position the cursor"));
        assert!(Capabilities::load("vt100").is_ok());
        for kind in ["", "unknown-remacs-test"] {
            let error = Capabilities::load(kind).err().expect("undefined TERM");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), format!("Terminal type {kind:?} is not defined"));
        }
    }
}
