//! Crossterm session lifecycle and the terminal KeyIo adapter.
use crossterm::{
    cursor,
    event::{self, Event},
    queue,
    style::{Attribute, SetAttribute},
    terminal::{self},
};
use keys::key_event_to_code;
use remacs_runtime::frontend::{self, KeyIo, render_grid, render_terminal_frame};
use remacs_runtime::lisp::Interp;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::rc::Rc;
use std::time::Duration;
#[cfg(target_os = "macos")]
use std::time::Instant;

mod keys;
mod render;
#[cfg(target_os = "macos")]
pub mod attached;

/// The terminal screen.
pub struct Terminal {
    pub width: usize,
    pub height: usize,
    out: Box<dyn io::Write>,
    /// Keys deferred by a quit check or put back by the command loop.
    pending: VecDeque<i128>,
    #[cfg(target_os = "macos")]
    last_quit_probe: Option<Instant>,
    #[cfg(target_os = "macos")]
    output_flow_control: bool,
    #[cfg(target_os = "macos")]
    quit_char: u8,
    active: bool,
}

impl Terminal {
    /// Enter raw mode + alternate screen.
    pub fn enter() -> io::Result<Terminal> {
        let (w, h) = terminal::size().unwrap_or((80, 24));
        let w = w.max(10);
        let h = h.max(3);
        terminal::enable_raw_mode()?;
        let mut screen = Terminal {
            width: w as usize,
            height: h as usize,
            out: Box::new(io::stdout()),
            pending: VecDeque::new(),
            #[cfg(target_os = "macos")]
            last_quit_probe: None,
            #[cfg(target_os = "macos")]
            output_flow_control: false,
            #[cfg(target_os = "macos")]
            quit_char: 7,
            active: true,
        };
        queue!(screen.out, terminal::EnterAlternateScreen, cursor::Hide)?;
        screen.out.flush()?;
        Ok(screen)
    }

    /// Restore the terminal. Always call before exit (RAII via Drop).
    pub fn leave(&mut self) {
        if !std::mem::take(&mut self.active) {
            return;
        }
        let _ = queue!(
            self.out,
            SetAttribute(Attribute::Reset),
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = self.out.flush();
        let _ = terminal::disable_raw_mode();
    }

    #[cfg(target_os = "macos")]
    fn suspend(&mut self) -> io::Result<Option<u8>> {
        self.leave();
        let result = if unsafe { libc::kill(libc::getpid(), libc::SIGTSTP) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        };
        let erase_char = tty_erase_char();
        let mut resumed = Self::enter()?;
        if self.output_flow_control {
            resumed.set_output_flow_control(true)?;
        }
        resumed.pending = std::mem::take(&mut self.pending);
        resumed.quit_char = self.quit_char;
        *self = resumed;
        result.map(|()| erase_char)
    }

    #[cfg(target_os = "macos")]
    fn set_output_flow_control(&mut self, enabled: bool) -> io::Result<()> {
        use std::io::IsTerminal;
        let stdin = io::stdin();
        if stdin.is_terminal() {
            attached::set_tty_output_flow_control(&stdin, enabled)?;
        } else {
            let tty = std::fs::File::open("/dev/tty")?;
            attached::set_tty_output_flow_control(&tty, enabled)?;
        }
        self.output_flow_control = enabled;
        Ok(())
    }

    fn read_key(&mut self, dur: Duration) -> io::Result<Option<i128>> {
        if !event::poll(dur)? {
            return Ok(None);
        }
        match event::read()? {
            Event::Key(k) => Ok(key_event_to_code(k)),
            Event::Resize(w, h) => {
                self.width = (w as usize).max(10);
                self.height = (h as usize).max(3);
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    #[cfg(target_os = "macos")]
    fn take_quit(&mut self, discard_pending: bool) -> bool {
        let now = Instant::now();
        if !self.active
            || self.last_quit_probe.is_some_and(|last| now - last < Duration::from_millis(4))
        {
            return false;
        }
        self.last_quit_probe = Some(now);
        // Bound each poll so a stream of input cannot stall Lisp evaluation.
        for _ in 0..32 {
            match self.read_key(Duration::ZERO) {
                Ok(Some(code)) if code == i128::from(self.quit_char) => {
                    if discard_pending {
                        self.pending.clear();
                    }
                    return true;
                }
                Ok(Some(key)) => self.pending.push_back(key),
                _ => break,
            }
        }
        false
    }
}

impl KeyIo for Terminal {
    fn poll_key(&mut self, dur: Duration) -> io::Result<Option<i128>> {
        if let Some(key) = self.pending.pop_front() {
            return Ok(Some(key));
        }
        self.read_key(dur)
    }

    /// Push a key back to the pending queue.
    fn unread(&mut self, k: i128) {
        self.pending.push_front(k);
    }

    /// Draw the frame: each window's buffer, mode lines, minibuffer line.
    fn render(&mut self, i: &Interp) -> io::Result<()> {
        let grid = i.selected_frame.as_ref().map_or_else(
            || render_grid(i, self.width, self.height),
            |frame| render_terminal_frame(i, frame),
        );
        render::draw_grid(
            &mut self.out,
            &grid,
            (self.width, self.height),
            render::TRUE_COLOR_CELLS,
            render::DecorationSequences {
                bold: b"\x1b[1m",
                italic: b"\x1b[3m",
                underline: b"\x1b[4m",
                strike: b"\x1b[9m",
                overline: b"\x1b[53m",
                ..Default::default()
            },
        )
    }

    /// Draw the echo-area line with TEXT, cursor at its end.
    fn draw_echo(&mut self, text: &str) -> io::Result<()> {
        render::draw_echo(&mut self.out, self.width, self.height, text)
    }

    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.leave();
    }
}

/// Run the editor until `C-x C-c` (or `kill-emacs`).
pub fn run_editor(i: &mut Interp) -> io::Result<()> {
    run_session(i, None, None)
}

#[cfg(target_os = "macos")]
fn tty_erase_char() -> Option<u8> {
    attached::tty_attributes(&io::stdin())
        .ok()
        .map(|attributes| attributes.c_cc[libc::VERASE])
}

pub(crate) fn run_session(
    i: &mut Interp,
    arguments: Option<&[String]>,
    _selected_terminal: Option<&str>,
) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(result) = attached::local::run_if_available(i, arguments, _selected_terminal) {
        return result;
    }

    #[cfg(target_os = "macos")]
    let erase_char = tty_erase_char();
    let terminal = Rc::new(RefCell::new(Terminal::enter()?));
    #[cfg(target_os = "macos")]
    {
        let kind = std::env::var("TERM").unwrap_or_default();
        let capabilities = attached::Capabilities::load(&kind).ok();
        let color_cells = capabilities.as_ref().map_or(0, |capabilities| capabilities.color_cells);
        let face_capabilities = capabilities.as_ref()
            .map_or_else(Default::default, attached::Capabilities::face_capabilities);
        let suspend = terminal.clone();
        let size = terminal.clone();
        let quit = terminal.clone();
        let quit_setting = terminal.clone();
        let flow_control = terminal.clone();
        let controlling = std::fs::File::open("/dev/tty").is_ok();
        let name = if controlling {
            "/dev/tty".to_owned()
        } else {
            attached::local::stdin_terminal_name()?.unwrap_or_else(|| "/dev/tty".to_owned())
        };
        i.set_local_terminal(
            frontend::LocalTerminal {
                face_capabilities,
                name,
                controlling,
                device_output: None,
                output_flow_control: false,
                meta_mode: Default::default(),
                quit_char: 7,
                set_quit_char: Box::new(move |code| quit_setting.borrow_mut().quit_char = code),
                set_meta_mode: None,
                set_input_interrupt_mode: None,
                set_output_flow_control: Some(Box::new(move |enabled| {
                    flow_control.borrow_mut().set_output_flow_control(enabled)
                })),
                hover_help_visible: false,
                kind,
                color_cells,
                size: Box::new(move || {
                    terminal::size()
                        .ok()
                        .filter(|&(width, height)| width != 0 && height != 0)
                        .map_or_else(
                            || size.borrow().size(),
                            |(width, height)| (width.into(), height.into()),
                        )
                }),
                suspend: Rc::new(move || suspend.borrow_mut().suspend()),
                take_quit: Box::new(move |discard_pending| {
                    quit.try_borrow_mut().is_ok_and(|mut tty| tty.take_quit(discard_pending))
                }),
                write: None,
                set_mode_sequence: None,
                set_coding: None,
            },
            erase_char,
        );
    }
    let result = run_with_terminal(terminal.clone(), i, arguments);
    // The input callbacks can retain the terminal past the command loop.
    terminal.borrow_mut().leave();
    result
}

fn run_with_terminal<T: KeyIo + 'static>(
    terminal: Rc<RefCell<T>>,
    i: &mut Interp,
    arguments: Option<&[String]>,
) -> io::Result<()> {
    use remacs_runtime::lisp::Flow;

    #[cfg(target_os = "macos")]
    remacs_runtime::lifecycle::daemon::install_shutdown_signals()?;
    frontend::install_minibuf_reader(&terminal, i);
    let (width, height) = terminal.borrow().size();
    remacs_runtime::editor::initialize_local_terminal_frame(i, width, height);
    let startup = arguments.map(|args| crate::startup::run_interactive(i, args));
    let result = match startup {
        Some(Err(Flow::Exit(_))) => Ok(()),
        Some(Err(Flow::Signal(signal))) => Err(io::Error::other(
            remacs_runtime::lisp::builtins::error_message(i, &signal.condition).to_unicode_lossy(),
        )),
        Some(Err(flow)) => Err(io::Error::other(format!("Terminal startup: {flow:?}"))),
        _ => frontend::run_editor_with_shared(terminal, i),
    };
    // A hangup can make a read or write fail before the next Lisp safe point.
    if let Err(Flow::Exit(_)) = frontend::check_shutdown_signal(i) {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if result.as_ref().is_err_and(|error| {
        matches!(error.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe)
            || matches!(error.raw_os_error(), Some(libc::EIO | libc::ENXIO))
    }) && let Err(Flow::Exit(_)) = frontend::shutdown_disconnected_terminal(i) {
        return Ok(());
    }
    result
}

#[cfg(test)]
mod tests;
