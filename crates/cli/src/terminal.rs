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
        resumed.pending = std::mem::take(&mut self.pending);
        *self = resumed;
        result.map(|()| erase_char)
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
    fn take_quit(&mut self) -> bool {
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
                Ok(Some(7)) => return true,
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
        render::draw_grid(&mut self.out, &grid, (self.width, self.height))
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
    run_session(i, None)
}

#[cfg(target_os = "macos")]
fn tty_erase_char() -> Option<u8> {
    attached::tty_attributes(&io::stdin())
        .ok()
        .map(|attributes| attributes.c_cc[libc::VERASE])
}

pub(crate) fn run_session(i: &mut Interp, arguments: Option<&[String]>) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(result) = attached::local::run_if_available(i, arguments) {
        return result;
    }

    #[cfg(target_os = "macos")]
    let erase_char = tty_erase_char();
    let terminal = Rc::new(RefCell::new(Terminal::enter()?));
    #[cfg(target_os = "macos")]
    {
        let kind = std::env::var("TERM").unwrap_or_default();
        let color_cells = attached::Capabilities::load(&kind)
            .map_or(0, |capabilities| capabilities.color_cells);
        let suspend = terminal.clone();
        let size = terminal.clone();
        let quit = terminal.clone();
        i.set_local_terminal(
            frontend::LocalTerminal {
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
                take_quit: Box::new(move || {
                    quit.try_borrow_mut().is_ok_and(|mut tty| tty.take_quit())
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

    frontend::install_minibuf_reader(&terminal, i);
    let (width, height) = terminal.borrow().size();
    remacs_runtime::editor::initialize_local_terminal_frame(i, width, height);
    let startup = arguments.map(|args| crate::startup::run_interactive(i, args));
    match startup {
        Some(Err(Flow::Exit(_))) => Ok(()),
        Some(Err(Flow::Signal(signal))) => Err(io::Error::other(
            remacs_runtime::lisp::builtins::error_message(i, &signal.condition).to_unicode_lossy(),
        )),
        Some(Err(flow)) => Err(io::Error::other(format!("Terminal startup: {flow:?}"))),
        _ => frontend::run_editor_with_shared(terminal, i),
    }
}

#[cfg(test)]
mod tests;
