//! Print destinations, echo-area output, and *Messages* history.
//!
//! Keep destination validation, character representation, and message-log
//! updates together; evaluation and minibuffer input remain in the parent.

use super::{Interp, OutputSink};
use crate::lisp::{error::Flow, obarray::sym, print_text, text, value::Value};

impl Interp {
    // ---------- output / echo ----------

    /// Send printed output to the current destination
    /// (`standard-output`, capture buffer, or the editor's sink).
    pub fn write_output<T: print_text::OutputSource + ?Sized>(
        &mut self,
        s: &T,
    ) -> Result<(), Flow> {
        self.write_output_to(s, &Value::Nil)
    }

    /// Is the print destination STREAM currently at the beginning of a
    /// line?  Buffers/markers peek at the preceding character; the real
    /// output sink uses `out_last_char` (GNU's print_position).
    pub fn output_at_bol(&mut self, stream: &Value) -> bool {
        self.output_at_bol_checked(stream).unwrap_or(false)
    }

    pub(crate) fn output_at_bol_checked(&mut self, stream: &Value) -> Result<bool, Flow> {
        if self.capture_output {
            return Ok(self.output_buffer.ends_with('\n'));
        }
        let dest = match stream {
            Value::Nil => self.symbol_value(self.standard_output_sym),
            v => v.clone(),
        };
        match dest {
            Value::Buffer(b) => {
                let bb = b
                    .try_borrow()
                    .map_err(|_| self.error("Cannot inspect a mutably borrowed output buffer"))?;
                let p = bb.point();
                Ok(p <= bb.begv || bb.text.char_at(p - 1) == '\n')
            }
            Value::Marker(m) => {
                let mm = m
                    .try_borrow()
                    .map_err(|_| self.error("Cannot inspect a mutably borrowed output marker"))?;
                match mm.buffer.and_then(|id| self.buffers.get(id)) {
                    Some(b) => {
                        let bb = b.try_borrow().map_err(|_| {
                            self.error("Cannot inspect a mutably borrowed output buffer")
                        })?;
                        Ok(mm.position <= bb.begv || bb.text.char_at(mm.position - 1) == '\n')
                    }
                    None => Ok(false),
                }
            }
            _ if self.noninteractive => Ok(self.out_last_char.is_some_and(|c| c == '\n')),
            _ => {
                let Some(buffer) = self.current_buffer_ref() else {
                    return Ok(true);
                };
                let buffer = buffer.try_borrow()
                    .map_err(|_| self.error("Cannot inspect a mutably borrowed current buffer"))?;
                let point = buffer.point();
                Ok(point <= buffer.begv || buffer.text.char_at(point - 1) == '\n')
            }
        }
    }

    pub(crate) fn sink_text_mb<T: print_text::OutputSource + ?Sized>(
        s: &T,
        mb: bool,
    ) -> text::EmacsText {
        s.with_output(|output| output.to_text(mb))
    }

    pub(crate) fn sink_text<T: print_text::OutputSource + ?Sized>(s: &T) -> text::EmacsText {
        Self::sink_text_mb(s, true)
    }

    fn fn_stream_code(token: print_text::OutputToken) -> i128 {
        token.function_code()
    }

    pub(crate) fn checked_output_stream(&self, stream: &Value) -> Result<Value, Flow> {
        let dest = match stream {
            Value::Nil => self.symbol_value(self.standard_output_sym),
            v => v.clone(),
        };
        match &dest {
            Value::Buffer(buffer) => {
                let live = buffer
                    .try_borrow()
                    .map(|buffer| buffer.live)
                    .map_err(|_| self.error("Cannot inspect a mutably borrowed output buffer"))?;
                if !live {
                    return Err(self.error("Selecting deleted buffer"));
                }
            }
            Value::Marker(marker) => {
                let buffer = marker
                    .try_borrow()
                    .map(|marker| marker.buffer)
                    .map_err(|_| self.error("Cannot inspect a mutably borrowed output marker"))?;
                if buffer.and_then(|id| self.buffers.get(id)).is_none() {
                    return Err(self.error("Marker does not point anywhere"));
                }
            }
            _ => {}
        }
        // A nil standard-output means t; retain the resolved destination
        // even if a print-unreadable-function callback changes the variable.
        Ok(if dest.is_nil() { Value::t() } else { dest })
    }

    /// Send printed output to STREAM (nil → `standard-output', t → the
    /// real output sink, buffer/marker → insert, function → call).
    pub fn write_output_to<T: print_text::OutputSource + ?Sized>(
        &mut self,
        s: &T,
        stream: &Value,
    ) -> Result<(), Flow> {
        s.with_output(|s| {
        let dest = self.checked_output_stream(stream)?;
        if self.capture_output {
            self.output_buffer.push_str(&Self::sink_text(s));
            return Ok(());
        }
        let lambda = self.q_soft("lambda");
        let closure = self.q_soft("closure");
        let cons_function = match &dest {
            Value::Cons(cell) => {
                let head = cell
                    .try_borrow()
                    .map(|cell| cell.car.clone())
                    .map_err(|_| self.error("Cannot inspect a mutably borrowed output function"))?;
                matches!(head, Value::Sym(id) if Some(id) == lambda || Some(id) == closure)
            }
            _ => false,
        };
        match &dest {
            Value::Buffer(b) => {
                let bb = b.borrow();
                let bid = bb.id;
                let ems = self.q("enable-multibyte-characters");
                let mb = bb
                    .locals
                    .get(&ems)
                    .map(|v| v.truthy())
                    .unwrap_or_else(|| self.symbol_value(ems).truthy());
                drop(bb);
                let text = Self::sink_text_mb(s, mb);
                crate::buffer::primitives::chg_with_buffer(self, bid, |i| {
                    crate::buffer::primitives::chg_insert_pt(i, &text, false)
                })?;
            }
            Value::Marker(m) => {
                // GNU inserts before the marker, then advances it past
                // the inserted text (escapes are inserted as text).
                let mm = m.borrow();
                if let Some(buf_id) = mm.buffer {
                    let pos = mm.position;
                    drop(mm);
                    let ems = self.q("enable-multibyte-characters");
                    let mb = self
                        .buffers
                        .get(buf_id)
                        .map(|b| {
                            let bb = b.borrow();
                            bb.locals
                                .get(&ems)
                                .map(|v| v.truthy())
                                .unwrap_or_else(|| self.symbol_value(ems).truthy())
                        })
                        .unwrap_or(true);
                    let text = Self::sink_text_mb(s, mb);
                    if self.buffers.get(buf_id).is_some() {
                        crate::buffer::primitives::chg_with_buffer(self, buf_id, |i| {
                            crate::buffer::primitives::chg_insert(i, pos, &text)
                        })?;
                    }
                    let newpos = pos + text.chars().count();
                    m.borrow_mut().position = newpos;
                }
            }
            // GNU calls a function print stream once per character;
            // unibyte byte-chars arrive as raw bytes (princ) or the
            // eight-bit char code (prin1), per fn_stream_code.
            Value::Lambda(_) | Value::Subr(_) => {
                for ch in s.tokens() {
                    self.apply(&dest, vec![Value::Int(Self::fn_stream_code(ch))])?;
                }
            }
            Value::Cons(_) if cons_function => {
                for ch in s.tokens() {
                    self.apply(&dest, vec![Value::Int(Self::fn_stream_code(ch))])?;
                }
            }
            Value::Sym(sid) if *sid != sym::T => {
                for ch in s.tokens() {
                    self.apply(&dest, vec![Value::Int(Self::fn_stream_code(ch))])?;
                }
            }
            // GNU `printcharfun': any non-nil/t, non-buffer, non-marker,
            // non-function value is treated as a FUNCTION name — ints,
            // strings, vectors, non-function lists, hash-tables all die
            // in funcall with (invalid-function VALUE).
            Value::Nil | Value::Sym(_) => {
                // nil or t: the real print destination — echo area
                // interactively, stdout in batch.
                match &self.output {
                    Some(OutputSink::Buffer(buf)) => buf.borrow_mut().push_str(&Self::sink_text(s)),
                    Some(OutputSink::Function(f)) => {
                        let f = f.clone();
                        let arg = Value::string(Self::sink_text(s).as_ref());
                        self.apply(&f, vec![arg])?;
                    }
                    Some(OutputSink::Stdout) => {
                        crate::stdio::write(&s.stdout_bytes());
                        self.stderr_need_newline = true;
                    }
                    None => self.echo_message.push_str(&Self::sink_text(s)),
                }
                // Only the real output destination owns GNU's print
                // position state. Function streams have no BOL state.
                self.out_last_char = s.last_character().or(self.out_last_char);
            }
            _ => {
                // Non-nil/t, non-buffer/marker/function values are
                // function NAMES — apply yields the GNU errors
                // ((invalid-function 5) / ((invalid-function (1)) etc).
                for ch in s.tokens() {
                    self.apply(&dest, vec![Value::Int(Self::fn_stream_code(ch))])?;
                }
            }
        }
        Ok(())
            })
    }

    pub(crate) fn set_echo_message_with_properties(
        &mut self,
        message: text::EmacsText,
        properties: Vec<(usize, usize, Vec<Value>)>,
    ) {
        self.echo_message = message;
        self.echo_message_props = properties;
        crate::frontend::update_tty_echo_area(self);
    }

    /// `message` — show a string in the echo area and log it to
    /// *Messages*.  GNU's `message_dolog' logs in batch too: the
    /// buffer is created on demand (undo disabled), consecutive
    /// duplicate lines collapse into `msg [N times]', and
    /// `message-log-max' bounds the line count from the top.
    /// Insertions bypass read-only/change-hook machinery (GNU's
    /// `insert_1_both' with PREPARE=false).
    pub fn message<T: text::TextSource + ?Sized>(&mut self, s: &T) {
        s.with_text(|text| self.message_value(Value::string(text.to_owned())));
    }

    /// A formatted C message_with_string goes directly to stderr when
    /// running in batch mode or on the daemon's initial frame.
    pub(crate) fn message_with_string<T: text::TextSource + ?Sized>(&mut self, s: &T) {
        if self.message_uses_stderr() {
            s.with_text(|text| self.message_to_stderr(text));
        } else {
            self.message(s);
        }
    }

    fn message_uses_stderr(&self) -> bool {
        if self.noninteractive {
            return true;
        }
        crate::lifecycle::daemon::name().is_some()
            && self.q_soft("terminal-frame").is_some_and(|id| {
                match (&self.selected_frame, self.symbol_value(id)) {
                    (Some(selected), Value::Frame(initial)) => std::rc::Rc::ptr_eq(selected, &initial),
                    _ => false,
                }
            })
    }

    fn message_to_stderr(&mut self, s: &text::EmacsStr) {
        if self.stderr_need_newline {
            eprintln!();
        }
        self.stderr_need_newline = false;
        let mut stderr = std::io::stderr().lock();
        let bytes = s.to_owned().to_internal_bytes(true).unwrap();
        let _ = std::io::Write::write_all(&mut stderr, &bytes);
        let _ = std::io::Write::write_all(&mut stderr, b"\n");
    }

    pub(crate) fn message_inhibited(&self) -> bool {
        self.q_soft("inhibit-message")
            .is_some_and(|symbol| self.bound_p(symbol) && self.symbol_value(symbol).truthy())
    }

    pub(crate) fn clear_message(&mut self) {
        if self.boot_loading || self.message_inhibited() {
            return;
        }
        let empty = text::EmacsText::new();
        if self.message_uses_stderr() {
            text::TextSource::with_text(&empty, |text| self.message_to_stderr(text));
        } else {
            let result = self.call_echo_area_function("clear-message-function", vec![]);
            let preserve = self.q("dont-clear-message");
            if !self.sym_is(&result, preserve) {
                self.set_echo_message_with_properties(empty, Vec::new());
            }
        }
    }

    pub(crate) fn clear_echo_for_input(&mut self) {
        let has_message = !self.echo_message.is_empty();
        if has_message {
            let _ = crate::lisp::builtins::evalfn::safe_call_hook(self, "echo-area-clear-hook");
        }
        if has_message
            || self.q_soft("clear-message-function")
                .is_some_and(|symbol| self.bound_p(symbol) && self.symbol_value(symbol).truthy())
        {
            self.clear_message();
        }
    }

    pub(crate) fn echo_message_value(&mut self) -> Value {
        if self.echo_message.is_empty() {
            return Value::Nil;
        }
        let message = Value::string(self.echo_message.clone());
        if let Value::Str(string) = &message {
            self.set_str_props(string, self.echo_message_props.clone());
        }
        message
    }

    fn call_echo_area_function(&mut self, name: &str, args: Vec<Value>) -> Value {
        let variable = self.q(name);
        let function = self.symbol_value(variable);
        if !crate::lisp::builtins::data::functionp_checked(self, &function).unwrap_or(false) {
            return Value::Nil;
        }
        let mark = self.specbind_depth();
        let inhibit_quit = self.q("inhibit-quit");
        if self.specbind(inhibit_quit, Value::t()).is_err() {
            return Value::Nil;
        }
        let result = self.apply(&function, args);
        let restored = self.unbind_to(mark);
        restored.and(result).unwrap_or(Value::Nil)
    }

    pub(crate) fn message_value(&mut self, message: Value) {
        let Value::Str(original) = &message else {
            return;
        };
        let text = original.borrow().clone();
        // The display handler does not rewrite or suppress the log.
        self.message_log(&text);
        self.display_message_value(message);
    }

    pub(crate) fn display_message_value(&mut self, message: Value) {
        if self.boot_loading || self.message_inhibited() {
            return;
        }
        if self.message_uses_stderr() {
            if let Value::Str(text) = &message {
                self.message_to_stderr(&text.borrow());
            }
            return;
        }
        let display = self.message_for_display(message);
        if let Value::Str(display) = display {
            let text = display.borrow().clone();
            let properties = self.str_props(&display).to_vec();
            self.set_echo_message_with_properties(text, properties);
        } else {
            self.set_echo_message_with_properties(text::EmacsText::new(), Vec::new());
        }
    }

    pub(crate) fn message_for_display(&mut self, message: Value) -> Value {
        let display = self.call_echo_area_function("set-message-function", vec![message.clone()]);
        if display.is_nil() { message } else { display }
    }

    /// `message_dolog' body: append `s\n' to *Messages*, folding a run
    /// of identical messages into `msg [N times]'.  All positions are
    /// 0-based char indices.
    pub(crate) fn message_log<T: text::TextSource + ?Sized>(&mut self, s: &T) {
        s.with_text(|s| {
            let mut line = s.to_owned();
            line.push('\n');
            let mb = match self.buffers.by_name("*Messages*") {
                Some(id) => id,
                None => {
                    let id = self.create_buffer("*Messages*");
                    // GNU message_dolog sets buffer-undo-list=t on a fresh
                    // *Messages* (it "doesn't have undo").
                    if let Some(b) = self.buffers.get(id) {
                        b.borrow_mut().set_undo_list(Value::t());
                    }
                    id
                }
            };
            let Some(b) = self.buffers.get(mb) else {
                return;
            };
            let mut bb = b.borrow_mut();
            let z = bb.text_len();
            // GNU appends `s\n' then message_log_check_duplicate compares
            // it with the previous line; equal lines fold.
            let prev_bol = {
                let mut i = z;
                if i > 0 && bb.text.char_at(i - 1) == '\n' {
                    i -= 1;
                }
                while i > 0 && bb.text.char_at(i - 1) != '\n' {
                    i -= 1;
                }
                i
            };
            if prev_bol < z {
                let mut eol = prev_bol;
                while eol < z && bb.text.char_at(eol) != '\n' {
                    eol += 1;
                }
                let prev: text::EmacsText = (prev_bol..eol).map(|k| bb.text.char_at(k)).collect();
                // Strip a trailing " [N times]" suffix for the base text.
                let (base, count) = match prev.rfind(" [") {
                    Some(pos) => {
                        let suf = &prev[pos + 2..];
                        let digits = suf.strip_suffix(" times]");
                        match digits {
                            Some(d) if !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()) => {
                                (prev[..pos].to_string(), d.parse::<usize>().unwrap_or(1))
                            }
                            _ => (prev.clone(), 1),
                        }
                    }
                    None => (prev.clone(), 1),
                };
                if &*base == s {
                    let n = count + 1;
                    // GNU del_range_both(prev_bol, this_bol): drop the old
                    // line (incl. newline), then re-append the suffix.
                    crate::buffer::primitives::delete_preserving_undo(
                        self,
                        &mut bb,
                        prev_bol,
                        eol + 1,
                        false,
                    );
                    let z3 = bb.text_len();
                    bb.raw_insert_at(z3, &line);
                    let z2 = bb.text_len();
                    bb.raw_insert_at(z2.saturating_sub(1), &format!(" [{} times]", n));
                    let z4 = bb.text_len();
                    bb.set_point(z4);
                    drop(bb);
                    self.trim_message_log(mb);
                    return;
                }
            }
            let at_end = bb.point() >= z;
            bb.raw_insert_at(z, &line);
            if at_end {
                let z5 = bb.text_len();
                bb.set_point(z5);
            }
            drop(bb);
            self.trim_message_log(mb);
        })
    }

    /// `message-log-max': keep at most that many trailing lines in
    /// *Messages* (GNU del_range_both(BEG, BOL-of-line N-before-end)).
    fn trim_message_log(&mut self, mb: usize) {
        let ml = self.q("message-log-max");
        let Value::Int(maxl) = self.symbol_value(ml) else {
            return;
        };
        if maxl <= 0 {
            return;
        }
        let Some(b) = self.buffers.get(mb) else {
            return;
        };
        let mut bb = b.borrow_mut();
        let z = bb.text_len();
        let mut lines = 0usize;
        let mut cut = 0usize;
        for k in (0..z).rev() {
            if bb.text.char_at(k) == '\n' {
                lines += 1;
                if lines > maxl as usize {
                    cut = k + 1;
                    break;
                }
            }
        }
        if cut > 0 {
            crate::buffer::primitives::delete_preserving_undo(self, &mut bb, 0, cut, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_output_sink_propagates_callback_errors() {
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(defun qa-output-sink-error (_text)\
                           (signal 'file-error '(\"output sink\")))",
                    )
                    .unwrap();
                let function_symbol = interp.q("qa-output-sink-error");
                let function = interp.symbol_function(function_symbol);
                interp.output = Some(OutputSink::Function(function));

                let result = interp.eval_str("(princ \"printed\")");
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal))
                        if signal.is_symbol(crate::lisp::sym::FILE_ERROR)
                ));
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
