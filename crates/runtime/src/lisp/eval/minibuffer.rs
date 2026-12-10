//! Minibuffer lifetime, history, and front-end/batch input.

use super::{Interp, state::MinibufferCaller};
use crate::lisp::{
    error::{EvalResult, Flow},
    obarray::sym,
    value::{SymId, Value},
};
use std::rc::Rc;

struct TtyMinibufferView {
    width: usize,
    height: usize,
    start: usize,
    hscroll: usize,
    min_hscroll: usize,
    suspend_hscroll: bool,
    point: usize,
}

fn tty_minibuffer_width(frame: &crate::editor::FrameRef) -> Option<usize> {
    crate::editor::tty_layout::physical_size(frame)
        .map(|(width, _)| width.min(frame.borrow().width))
}

fn specbind_in_scope(
    interp: &mut Interp,
    mark: usize,
    symbol: SymId,
    value: Value,
) -> Result<(), Flow> {
    if let Err(error) = interp.specbind(symbol, value) {
        interp.unbind_to(mark)?;
        return Err(error);
    }
    Ok(())
}

fn show_minibuffer_frame(interp: &mut Interp, frame: &crate::editor::FrameRef) -> Result<(), Flow> {
    if !crate::editor::frame_is_nextstep(interp, frame) {
        return Ok(());
    }
    if crate::editor::frame_visibility(interp, frame) != crate::frontend::FrameVisibility::Visible {
        crate::editor::set_frame_visibility(interp, frame, true)?;
    }
    if interp.q_soft("minibuffer-auto-raise")
        .is_some_and(|symbol| interp.symbol_value(symbol).truthy())
    {
        let raise = Value::Sym(interp.q("raise-frame"));
        interp.apply(&raise, vec![Value::Frame(frame.clone())])?;
    }
    Ok(())
}

fn apply_minibuffer_exit_frame(
    interp: &mut Interp,
    frame: &crate::editor::FrameRef,
) -> Result<(), Flow> {
    let Some(parameter) = interp.q_soft("minibuffer-exit") else {
        return Ok(());
    };
    let parameters = frame.borrow().params.clone();
    let value = crate::lisp::eval::plist_get_v(&parameters, &Value::Sym(parameter));
    if value.is_nil() {
        return Ok(());
    }
    if matches!(
        &value,
        Value::Sym(symbol)
            if matches!(interp.symbol_name(*symbol).as_str(), "iconify-frame" | "delete-frame")
    ) {
        interp
            .apply(&value, vec![Value::Frame(frame.clone())])
            .map(|_| ())
    } else {
        crate::editor::set_frame_invisible(interp, frame)
    }
}

impl Interp {
    pub(crate) fn check_minibuffer_initial_contents(&mut self, initial: &Value) -> Result<(), Flow> {
        let (text, position) = match initial {
            Value::Nil | Value::Str(_) => return Ok(()),
            Value::Cons(cell) => super::cons_parts(self, cell)?,
            other => return Err(self.wrong_type_mut("stringp", other)),
        };
        if !matches!(text, Value::Str(_)) {
            return Err(self.wrong_type_mut("stringp", &text));
        }
        if !position.is_nil() {
            crate::lisp::builtins::want_fixnum(self, &position)?;
        }
        Ok(())
    }

    /// Read minibuffer input via the front-end hook. `single` reads one
    /// raw key event instead of a full line.
    pub fn minibuf_input<T: crate::lisp::text::TextSource + ?Sized>(
        &mut self,
        prompt: &T,
        single: bool,
    ) -> Result<MinibufInput, Flow> {
        prompt.with_text(|prompt| {
            let reader = self.minibuf_reader.clone();
            match reader {
                Some(r) => r(self, prompt, single),
                None => Err(self.error("minibuffer input unavailable")),
            }
        })
    }

    /// Buffer text after the prompt field of the active minibuffer —
    /// what a finished `read-from-minibuffer' returns.
    pub fn minibuf_contents(&self) -> crate::lisp::text::EmacsText {
        // A completion can exit the minibuffer while its list window
        // is still selected. Read from the buffer that owns the prompt.
        let buffer = usize::try_from(self.minibuf_level)
            .ok()
            .filter(|depth| *depth > 0)
            .and_then(|depth| self.minibuf_list.get(depth).copied())
            .unwrap_or(self.current_buffer);
        let Some(b) = self.buffers.get(buffer) else {
            return crate::lisp::text::EmacsText::new();
        };
        let bb = b.borrow();
        let end = bb.zv.min(bb.text_len());
        let start = self
            .minibuf_prompts
            .last()
            .map(|p| p.chars().count())
            .unwrap_or(0)
            .max(bb.begv)
            .min(end);
        bb.text.substring(start, end)
    }

    /// GNU `get_minibuffer' (minibuf.c): the ` *Minibuf-{depth}*'
    /// buffer for DEPTH, (re)creating dead or missing entries.
    /// Depth 0 is ` *Minibuf-0*', the never-active null minibuffer.
    pub fn get_minibuffer(&mut self, depth: usize) -> usize {
        while self.minibuf_list.len() <= depth {
            self.minibuf_list.push(usize::MAX);
        }
        let mut id = self.minibuf_list[depth];
        if id == usize::MAX || !self.buffer_live(id) {
            let name = format!(" *Minibuf-{depth}*");
            id = self
                .buffers
                .by_name(&name)
                .unwrap_or_else(|| self.create_buffer(&name));
            self.minibuf_list[depth] = id;
        }
        id
    }

    /// Is `id` a real minibuffer (on `Vminibuffer_list')?
    pub fn is_minibuffer(&self, id: usize) -> bool {
        self.minibuf_list.iter().any(|&x| x == id)
    }

    /// Point the window hosting this read at buffer `id`
    /// (GNU `set_window_buffer (minibuf_window, buf)').
    fn set_minibuf_window_buffer(&mut self, window: Option<&crate::editor::WindowRef>, id: usize) {
        if let Some(window) = window.filter(|window| !window.borrow().dead) {
            window.borrow_mut().buffer = id;
            crate::editor::register_window_buffer(self, window);
            crate::editor::record_buffer_display(self, id);
        }
    }

    pub(crate) fn active_minibuffer(&self) -> Option<&crate::editor::WindowRef> {
        self.active_minibuffer_window.as_ref()
            .filter(|window| self.minibuf_level > 0 && !window.borrow().dead)
    }

    /// GNU `read_minibuf' (minibuf.c), interactive path only:
    /// switch to ` *Minibuf-{depth}*', install the prompt with its
    /// `field'/`front-sticky'/`rear-nonsticky' and
    /// `minibuffer-prompt-properties', run `minibuffer-setup-hook',
    /// read input, then run `minibuffer-exit-hook' (safe) and unwind.
    /// GNU runs the setup hook via `run_hook', so an error in it
    /// aborts the read — but the exit hook and the state restoration
    /// still run, exactly like the C unwind-protect chain.
    pub fn minibuf_read<T: crate::lisp::text::TextSource + ?Sized>(
        &mut self,
        prompt: &T,
        args: MinibufArgs,
    ) -> Result<crate::lisp::text::EmacsText, Flow> {
        let Value::Str(text) = self.minibuf_read_value(prompt, args)? else {
            unreachable!("a minibuffer line is a string");
        };
        let text = text.borrow().clone();
        Ok(text)
    }

    pub(crate) fn minibuf_read_value<T: crate::lisp::text::TextSource + ?Sized>(
        &mut self,
        prompt: &T,
        args: MinibufArgs,
    ) -> EvalResult {
        self.check_minibuffer_initial_contents(&args.initial)?;
        prompt.with_text(|prompt| {
            let inherited_method = args.inherit_input_method
                .then(|| self.q_soft("current-input-method"))
                .flatten()
                .filter(|id| self.bound_p(*id))
                .map(|id| self.symbol_value(id))
                .filter(Value::truthy);
            let multibyte = self.q("enable-multibyte-characters");
            let use_multibyte = !args.inherit_input_method || self.symbol_value(multibyte).truthy();
            // Fread_from_minibuffer's HIST handling: symbol → (sym . 0),
            // cons → (HISTVAR . HISTPOS), nil HISTVAR → `minibuffer-history'.
            let (histvar, histpos) = match &args.hist {
                Value::Cons(c) => {
                    let (hv, hp) = {
                        let cc = c.borrow();
                        (cc.car.clone(), cc.cdr.int().unwrap_or(0))
                    };
                    (hv, hp)
                }
                v => (v.clone(), 0),
            };
            let histvar = if histvar.is_nil() {
                Value::Sym(self.q("minibuffer-history"))
            } else {
                histvar
            };

            // GNU: `enable-recursive-minibuffers' nil + already inside a
            // minibuffer → `user-error' in the minibuffer window, else
            // `throw 'exit' with the message.
            if self.minibuf_level > 0 {
                let erm = self
                    .q_soft("enable-recursive-minibuffers")
                    .map(|id| self.symbol_value(id).truthy())
                    .unwrap_or(false);
                if !erm {
                    let msg = "Command attempted to use minibuffer while in minibuffer";
                    if self.is_minibuffer(self.current_buffer) {
                        let ue = self.q("user-error");
                        return Err(self.signal_data(ue, vec![Value::string(msg)]));
                    }
                    return Err(Flow::Throw(Value::Sym(self.q("exit")), Value::string(msg)));
                }
            }

            let mark = self.specbind_depth();
            // specbind minibuffer-default ← DEFALT, inhibit-read-only ← nil.
            let mdef = self.q("minibuffer-default");
            specbind_in_scope(self, mark, mdef, args.defalt.clone())?;
            let iro = self.q("inhibit-read-only");
            specbind_in_scope(self, mark, iro, Value::Nil)?;
            // specbind minibuffer-completing-file-name ← current value;
            // a `lambda' on entry (t from an outer read) normalizes to nil.
            let cf = self.q("minibuffer-completing-file-name");
            let cfv = self.symbol_value(cf);
            specbind_in_scope(self, mark, cf, cfv.clone())?;
            if matches!(cfv, Value::Sym(s) if s == sym::LAMBDA) {
                if let Err(error) = self.set_symbol(cf, Value::Nil) {
                    self.unbind_to(mark)?;
                    return Err(error);
                }
            }

            // GNU creates the depth-N minibuffer before bumping the level.
            let depth = self.minibuf_level.max(0) as usize + 1;
            let mb_id = self.get_minibuffer(depth);
            self.minibuf_level += 1;
            // GNU `get_minibuffer': `Vcommand_loop_level_list[depth]' ←
            // `command_loop_level' (remacs `recursion_depth').  Rewritten
            // on every read, not just when the buffer is created.
            while self.minibuf_cll.len() <= depth {
                self.minibuf_cll.push(0);
            }
            self.minibuf_cll[depth] = self.recursion_depth;
            let saved_buf = self.current_buffer;

            // minibuf_save_list vars (per-level dynamic state).
            let mhp = self.q("minibuffer-history-position");
            let mhv = self.q("minibuffer-history-variable");
            let hform = self
                .q_soft("minibuffer-help-form")
                .map(|id| self.symbol_value(id))
                .unwrap_or(Value::Nil);
            let hf = self.q("help-form");
            let cpa = self.q("current-prefix-arg");
            let cpav = self.symbol_value(cpa);
            // The C reader restores these per-level Lisp variables from
            // minibuf_save_list in read_minibuf_unwind, before calling
            // minibuffer-inactive-mode. The earlier minibuffer-default,
            // inhibit-read-only, and completing-file-name bindings remain
            // active until the outer unbind_to after that cleanup.
            let per_level_mark = self.specbind_depth();
            let bindings = (|| {
                self.specbind(mhp, Value::Int(histpos))?;
                self.specbind(mhv, histvar.clone())?;
                self.specbind(hf, hform)?;
                self.specbind(cpa, cpav)?;
                // Non-nil completing-file-name becomes `lambda' for this
                // read; a `lambda' on entry was normalized above.
                if self.symbol_value(cf).truthy() {
                    let lam = Value::Sym(self.q("lambda"));
                    self.set_symbol(cf, lam)?;
                }
                // GNU initializes an unbound history variable before the
                // read, and a watcher error aborts the minibuffer entry.
                if let Value::Sym(hsid) = &histvar {
                    if matches!(self.obarray.symbol(*hsid).value, Value::Sym(s) if s == sym::UNBOUND)
                        && !self.obarray.symbol(*hsid).constant
                    {
                        self.set_symbol(*hsid, Value::Nil)?;
                    }
                }
                Ok(())
            })();
            if let Err(error) = bindings {
                self.minibuf_level -= 1;
                self.unbind_to(mark)?;
                return Err(error);
            }

            self.minibuf_prompts.push(prompt.to_string());

            let caller = MinibufferCaller::capture(self, saved_buf);
            let selected_window = crate::editor::sel_window(self);
            let minibuffer_window = self.selected_frame.as_ref()
                .and_then(|frame| crate::editor::frame_minibuffer(self, frame));
            let minibuffer_frame = minibuffer_window.as_ref()
                .and_then(|window| crate::editor::frame_of_window(self, window))
                .or_else(|| self.selected_frame.clone());
            let tty_view = minibuffer_frame.as_ref()
                .and_then(tty_minibuffer_width)
                .and_then(|width| minibuffer_window.as_ref().map(|window| {
                    let window = window.borrow();
                    TtyMinibufferView {
                        width,
                        height: window.height,
                        start: window.start(),
                        hscroll: window.hscroll,
                        min_hscroll: window.min_hscroll,
                        suspend_hscroll: window.suspend_hscroll,
                        point: window.point(),
                    }
                }));
            let host_selection = minibuffer_frame.as_ref()
                .filter(|host| self.selected_frame.as_ref().is_some_and(|frame| !Rc::ptr_eq(host, frame)))
                .map(|host| (host.clone(), host.borrow().selected.clone()));
            let previous_active = std::mem::replace(&mut self.active_minibuffer_window, minibuffer_window.clone());
            let previous_selected = self.minibuf_selected_window.clone();

            // ---- enter the minibuffer ----
            self.set_current_buffer(mb_id);
            // GNU set_minibuffer_mode: `minibuffer-mode' if fbound (it
            // resets locals and runs its mode hook).
            let mm = self.q("minibuffer-mode");
            let mode_r = minibuffer_frame.as_ref().map_or(Ok(()), |frame| show_minibuffer_frame(self, frame))
                .and_then(|_| {
                    if self.fbound_p(mm) {
                        self.apply(&Value::Sym(mm), vec![])
                    } else {
                        Ok(Value::Nil)
                    }
                });
            // bset_truncate_lines (current_buffer, Qnil).
            let tl = self.q("truncate-lines");
            if let Some(b) = self.buffers.get(mb_id) {
                b.borrow_mut().locals.insert(tl, Value::Nil);
            }
            // Display the minibuffer in the mini window.
            // GNU `Fselect_window (minibuf_window, Qnil)': the read runs
            // with the minibuffer window selected (window-minibuffer-p,
            // minibuffer-selected-window & friends observe it).
            let already_selected_minibuffer = match (&selected_window, &minibuffer_window) {
                (Some(selected), Some(minibuffer)) => Rc::ptr_eq(selected, minibuffer),
                _ => false,
            };
            // GNU preserves the original caller window during recursive
            // reads in the same minibuffer window, and replaces it only
            // for a new top-level read or a different minibuffer window.
            if depth == 1 || !already_selected_minibuffer {
                self.minibuf_selected_window = selected_window;
            }
            if let (Some(frame), Some(window)) = (&minibuffer_frame, &minibuffer_window) {
                self.selected_frame = Some(frame.clone());
                frame.borrow_mut().selected = window.clone();
            }
            self.set_minibuf_window_buffer(minibuffer_window.as_ref(), mb_id);
            if tty_view.is_some() && let Some(window) = &minibuffer_window {
                let mut window = window.borrow_mut();
                window.set_start(0);
                window.hscroll = 0;
                window.min_hscroll = 0;
                window.suspend_hscroll = false;
                window.set_point(0);
                window.redisplay_end = None;
                window.last_display_end = None;
                window.tty_display_rows = Default::default();
            }

            // Erase, insert prompt + initial input — GNU binds
            // inhibit-read-only and inhibit-modification-hooks around it.
            let input_r = mode_r.and_then(|_| {
                let m2 = self.specbind_depth();
                let iro = self.q("inhibit-read-only");
                let imh = self.q("inhibit-modification-hooks");
                let r = (|| {
                    self.specbind(iro, Value::t())?;
                    self.specbind(imh, Value::t())?;
                    if use_multibyte != self.symbol_value(multibyte).truthy() {
                        let set_multibyte = Value::Sym(self.q("set-buffer-multibyte"));
                        self.apply(&set_multibyte, vec![Value::from_bool(use_multibyte)])?;
                    }
                    self.minibuf_install(prompt, &args.initial, mb_id)
                })();
                self.unbind_to(m2)?;
                r
            });

            // Local keymap: KEYMAP arg or `minibuffer-local-map' (GNU
            // substitutes it for nil before bset_keymap).
            let input_r = input_r.and_then(|_| {
                let map = if args.keymap.is_nil() {
                    self.q_soft("minibuffer-local-map")
                        .map(|id| self.symbol_value(id))
                        .unwrap_or(Value::Nil)
                } else {
                    args.keymap.clone()
                };
                let km = self.q("local-keymap");
                if let Some(b) = self.buffers.get(mb_id) {
                    b.borrow_mut().locals.insert(km, map);
                }
                // GNU: no undo past this point.
                if let Some(b) = self.buffers.get(mb_id) {
                    b.borrow_mut().set_undo_list(Value::Nil);
                }
                if let Some(method) = inherited_method {
                    let activate = Value::Sym(self.q("activate-input-method"));
                    self.apply(&activate, vec![method])?;
                }
                // `minibuffer-setup-hook' — GNU `run_hook' (not safe):
                // an error aborts the read after unwinding.
                match crate::lisp::builtins::evalfn::call_hook(self, "minibuffer-setup-hook") {
                    Ok(_) => {
                        // GNU wraps the command loop in
                        // `internal_catch (Qexit, ...)': `exit-minibuffer'
                        // throws `exit', ending the read.  The front-end
                        // loop reports the throw via `minibuf_exited'
                        // (a raw Flow::Throw can't cross its io boundary).
                        let exit_sym = Value::Sym(self.q("exit"));
                        self.catch_tags.push(exit_sym.clone());
                        let prev_catching = std::mem::replace(&mut self.minibuf_catching_exit, true);
                        let prev_exited = std::mem::take(&mut self.minibuf_exited);
                        let prev_exit_fn = self.minibuf_exit_fn.take();
                        let prev_pending_flow = self.minibuf_pending_flow.take();
                        // A scripted `MinibufInput::Key' is dispatched
                        // through the minibuffer's real keymaps (the
                        // front-end's `minibuf_loop' behavior): remap
                        // bindings like y-or-n-p-map's `y-or-n-p-insert-*'
                        // run as commands instead of inserting raw text.
                        let mut keys: Vec<i128> = Vec::new();
                        let mut arg_mode = false;
                        let r = loop {
                            match self.minibuf_input(prompt, false) {
                                Ok(MinibufInput::Key(k)) => {
                                    if let Err(e) = crate::frontend::minibuf_dispatch_key(
                                        self,
                                        k,
                                        &mut keys,
                                        &mut arg_mode,
                                    ) {
                                        break Err(e);
                                    }
                                    if let Some(f) = self.minibuf_exit_fn.take() {
                                        break Ok(MinibufInput::Call(f));
                                    }
                                    if self.minibuf_exited {
                                        break Ok(MinibufInput::Text(self.minibuf_contents()));
                                    }
                                    if let Some(f) = self.minibuf_pending_flow.take() {
                                        break Err(f);
                                    }
                                    continue;
                                }
                                other => break other,
                            }
                        };
                        self.minibuf_catching_exit = prev_catching;
                        self.minibuf_exited = prev_exited;
                        self.minibuf_exit_fn = prev_exit_fn;
                        self.minibuf_pending_flow = prev_pending_flow;
                        self.catch_tags.pop();
                        match r {
                            // An `exit' throw that bypassed the front-end
                            // flag (test readers, throws from Lisp): GNU
                            // signals `error' for a thrown string, else
                            // ends the read with the buffer contents.
                            Err(Flow::Throw(tag, v)) if crate::lisp::eq_values(&tag, &exit_sym) => {
                                match &v {
                                    Value::Str(_) => {
                                        let es = Value::Sym(self.q("error"));
                                        Err(Flow::signal(es, Value::list(vec![v.clone()])))
                                    }
                                    Value::Sym(_) if v.truthy() => Err(Flow::Quit),
                                    _ => Ok(MinibufInput::Text(self.minibuf_contents())),
                                }
                            }
                            // GNU `recursive_edit_1' calls a function
                            // thrown through `exit' before unbinding —
                            // `minibuffer-quit-recursive-edit' throws a
                            // lambda that signals `minibuffer-quit'.
                            Ok(MinibufInput::Call(f)) => match self.apply(&f, vec![]) {
                                Ok(_) => Ok(MinibufInput::Text(self.minibuf_contents())),
                                Err(e) => Err(e),
                            },
                            // A tty interrupt can reach the input loop as
                            // quit before C-g runs abort-minibuffers. Report
                            // it as a cancelled read to the calling loop.
                            Err(Flow::Signal(signal)) if signal.is_symbol(sym::QUIT) => {
                                let quit = self.q("minibuffer-quit");
                                Err(self.signal(quit, Value::Nil))
                            }
                            other => other,
                        }
                    }
                    Err(f) => Err(f),
                }
            });

            // ---- unwind: run_exit_minibuf_hook, then read_minibuf_unwind.
            if self.buffer_live(mb_id) {
                self.set_current_buffer(mb_id);
            }
            let line = match &input_r {
                Ok(MinibufInput::Text(text)) => {
                    let line = Value::string(text.clone());
                    let allow = self.q("minibuffer-allow-text-properties");
                    if self.symbol_value(allow).truthy()
                        && let (Value::Str(string), Some(buffer)) = (&line, self.buffers.get(mb_id))
                    {
                        let properties = {
                            let buffer = buffer.borrow();
                            let end = buffer.zv.min(buffer.text_len());
                            let start = prompt.chars().count().max(buffer.begv).min(end);
                            let properties = if buffer.text.substring(start, end) == *text {
                                buffer.text.props.borrow().slice(start, end)
                            } else {
                                Vec::new()
                            };
                            properties
                        };
                        self.set_str_props(string, properties);
                    }
                    line
                }
                _ => Value::Nil,
            };
            let hook_r =
                crate::lisp::builtins::evalfn::safe_call_hook(self, "minibuffer-exit-hook");
            self.minibuf_level -= 1;
            self.minibuf_prompts.pop();
            let per_level_unbind_r = self.unbind_to(per_level_mark);
            // The input has already been copied out. Erase the expired
            // buffer before its inactive mode and any caller cleanup run.
            let erase_r = if self.buffer_live(mb_id) {
                self.set_current_buffer(mb_id);
                let depth = self.specbind_depth();
                let read_only = self.q("inhibit-read-only");
                let modification_hooks = self.q("inhibit-modification-hooks");
                let deactivate_mark = self.q("deactivate-mark");
                let saved_deactivate_mark = self.symbol_value(deactivate_mark);
                let result = (|| {
                    self.specbind(read_only, Value::t())?;
                    self.specbind(modification_hooks, Value::t())?;
                    crate::lisp::builtins::call_canonical_builtin(self, "erase-buffer", vec![])
                })();
                self.store_internal_value(deactivate_mark, saved_deactivate_mark);
                self.unbind_to(depth).and(result)
            } else {
                Ok(Value::Nil)
            };
            // GNU calls `minibuffer-inactive-mode' in the expired
            // minibuffer after restoring the per-level vars, while the
            // outer minibuffer bindings are still active.
            let inactive_mode_r = if self.buffer_live(mb_id) {
                self.set_current_buffer(mb_id);
                let im = self.q("minibuffer-inactive-mode");
                if self.fbound_p(im) {
                    self.apply(&Value::Sym(im), vec![])
                } else {
                    Ok(Value::Nil)
                }
            } else {
                Ok(Value::Nil)
            };
            // Resume the enclosing read when it shares this window.
            let same_window = matches!((&previous_active, &minibuffer_window),
                (Some(previous), Some(current)) if Rc::ptr_eq(previous, current));
            let idle_depth = if same_window { self.minibuf_level.max(0) as usize } else { 0 };
            let idle = self.get_minibuffer(idle_depth);
            self.set_minibuf_window_buffer(minibuffer_window.as_ref(), idle);
            let mut resumed_at_new_tty_width = false;
            if let (Some(view), Some(window), Some(frame)) =
                (tty_view, &minibuffer_window, &minibuffer_frame)
                && !frame.borrow().dead && !window.borrow().dead
            {
                let width = tty_minibuffer_width(frame).unwrap_or(view.width);
                resumed_at_new_tty_width = same_window && width != view.width;
                let resized = {
                    let mut window = window.borrow_mut();
                    let resized = window.height != view.height;
                    window.set_start(view.start);
                    window.min_hscroll = view.min_hscroll;
                    window.suspend_hscroll = view.suspend_hscroll;
                    window.hscroll = if same_window && width > view.width && !view.suspend_hscroll {
                        view.min_hscroll
                    } else {
                        view.hscroll
                    };
                    window.set_point(view.point);
                    window.redisplay_end = None;
                    window.last_display_end = None;
                    window.tty_display_rows = Default::default();
                    resized
                };
                if resized
                    && crate::editor::resize_terminal_minibuffer(self, frame, window, view.height)
                        .is_ok_and(|handled| !handled)
                {
                    window.borrow_mut().height = view.height;
                    let (frame_width, frame_height) = {
                        let frame = frame.borrow();
                        (frame.width, frame.height)
                    };
                    crate::editor::reflow_frame_windows(frame, frame_width, frame_height);
                }
            }
            if let Some((host, selected)) = host_selection
                && !host.borrow().dead && !selected.borrow().dead
            {
                host.borrow_mut().selected = selected;
            }
            self.active_minibuffer_window = previous_active;
            self.minibuf_selected_window = previous_selected;
            caller.restore(self);
            // Match read_minibuf's outer unbind_to: it runs after both
            // recorded cleanup functions, so its error has final precedence.
            let unbind_r = self.unbind_to(mark);
            unbind_r?;
            inactive_mode_r?;
            erase_r?;
            per_level_unbind_r?;
            if resumed_at_new_tty_width {
                crate::frontend::update_tty_echo_area_after_resize(self);
            }
            let minibuffer_exit_r = if self.minibuf_level == 0 {
                match &minibuffer_frame {
                    Some(frame) if !frame.borrow().dead => {
                        apply_minibuffer_exit_frame(self, frame)
                    }
                    _ => Ok(()),
                }
            } else {
                Ok(())
            };
            if let Err(f) = hook_r {
                return Err(f);
            }
            minibuffer_exit_r?;

            let input = input_r?;

            // History push — after restoring the calling buffer (GNU:
            // "in case the history variable is buffer-local").
            if let MinibufInput::Text(text) = &input {
                let han = self
                    .q_soft("history-add-new-input")
                    .map(|id| self.symbol_value(id).truthy())
                    .unwrap_or(true);
                let histstring = if !text.is_empty() {
                    Some(line.clone())
                } else {
                    match &args.defalt {
                        Value::Str(_) => Some(args.defalt.clone()),
                        Value::Cons(c) => {
                            let h = c.borrow().car.clone();
                            if matches!(h, Value::Str(_)) {
                                Some(h)
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                };
                if han && histstring.is_some() {
                    let ah = self.q("add-to-history");
                    if self.fbound_p(ah) {
                        self.apply(
                            &Value::Sym(ah),
                            vec![histvar.clone(), histstring.unwrap()],
                        )?;
                    }
                }
            }

            match input {
                MinibufInput::Text(_) => Ok(line),
                MinibufInput::Key(k) => Ok(Value::string(crate::lisp::value::lisp_char(k as u32)
                    .map(|c| c.to_string())
                    .unwrap_or_default())),
                // Handled in the input phase (applied before unwinding);
                // unreachable here.
                MinibufInput::Event(_) | MinibufInput::Call(_) => {
                    Ok(Value::string(crate::lisp::text::EmacsText::new()))
                }
            }
        })
    }

    /// Read a full input line via the front-end hook.
    pub fn minibuf_line<T: crate::lisp::text::TextSource + ?Sized>(
        &mut self,
        prompt: &T,
    ) -> Result<crate::lisp::text::EmacsText, Flow> {
        self.minibuf_read(prompt, MinibufArgs::default())
    }

    /// The minibuffer-enter half of GNU `read_minibuf': erase the
    /// buffer, insert the prompt with `field'/`front-sticky'/
    /// `rear-nonsticky' plus `minibuffer-prompt-properties' (faces
    /// appended, not overwriting), then insert INITIAL-CONTENTS and
    /// position point.
    fn minibuf_install<T: crate::lisp::text::TextSource + ?Sized>(
        &mut self,
        prompt: &T,
        initial: &Value,
        mb_id: usize,
    ) -> EvalResult {
        prompt.with_text(|prompt| {
            if let Some(b) = self.buffers.get(mb_id) {
                let mut bb = b.borrow_mut();
                bb.overlays.clear();
                let len = bb.text_len();
                if len > 0 {
                    crate::buffer::primitives::delete_preserving_undo(self, &mut bb, 0, len, false);
                }
                bb.set_point(0);
                if !prompt.is_empty() {
                    bb.insert(prompt);
                }
            }
            let pend = prompt.chars().count();
            // front-sticky t, rear-nonsticky t, field t over the prompt.
            if pend > 0 {
                for (key, val) in [
                    ("front-sticky", Value::t()),
                    ("rear-nonsticky", Value::t()),
                    ("field", Value::t()),
                ] {
                    let key_sym = self.q(key);
                    crate::buffer::primitives::f_put_text_property(
                        self,
                        vec![
                            Value::Int(1),
                            Value::Int(pend as i128 + 1),
                            Value::Sym(key_sym),
                            val,
                        ]
                        .into(),
                    )?;
                }
                // minibuffer-prompt-properties plist: `face' is appended
                // via add-face-text-property, others via put-text-property.
                let mpp = self
                    .q_soft("minibuffer-prompt-properties")
                    .map(|id| self.symbol_value(id))
                    .unwrap_or(Value::Nil);
                let face_property = self.q_soft("face");
                if let Value::Cons(_) = &mpp {
                    let mut list = mpp.clone();
                    let mut seen = rustc_hash::FxHashSet::default();
                    while let Value::Cons(c) = list.clone() {
                        if !seen.insert(Rc::as_ptr(&c) as usize) {
                            return Err(self.signal_data(sym::CIRCULAR_LIST, vec![list.clone()]));
                        }
                        let (key, rest) = {
                            let cc = c.borrow();
                            (cc.car.clone(), cc.cdr.clone())
                        };
                        let (val, rest) = match &rest {
                            Value::Cons(c2) => {
                                let cc2 = c2.borrow();
                                (cc2.car.clone(), cc2.cdr.clone())
                            }
                            _ => (Value::Nil, Value::Nil),
                        };
                        let is_face = matches!(&key, Value::Sym(s) if Some(*s) == face_property);
                        if is_face {
                            crate::buffer::primitives::f_add_face_text_property(
                                self,
                                vec![Value::Int(1), Value::Int(pend as i128 + 1), val, Value::t()]
                                    .into(),
                            )?;
                        } else {
                            crate::buffer::primitives::f_put_text_property(
                                self,
                                vec![Value::Int(1), Value::Int(pend as i128 + 1), key, val].into(),
                            )?;
                        }
                        list = rest;
                    }
                }
            }
            // Initial input: string, or (STRING . POS) where POS is a
            // 1-based offset converted to distance-from-end.
            let (init, pos) = match initial {
                Value::Cons(c) => {
                    let (s, n) = {
                        let cc = c.borrow();
                        (cc.car.clone(), cc.cdr.clone())
                    };
                    let slen = match &s {
                        Value::Str(t) => t.borrow().chars().count() as i128,
                        _ => 0,
                    };
                    let p = match n.int() {
                        Some(x) if x < 1 => -slen,
                        Some(x) => x - 1 - slen,
                        None => 0,
                    };
                    (s, p)
                }
                v => (v.clone(), 0),
            };
            if matches!(init, Value::Str(_)) {
                crate::lisp::builtins::call_canonical_builtin(self, "insert", vec![init])?;
                if let Some(b) = self.buffers.get(mb_id) {
                    let mut bb = b.borrow_mut();
                    let len = bb.text_len();
                    let target = (bb.point() as i128 + pos).max(pend as i128);
                    if target > len as i128 {
                        drop(bb);
                        let end = self.q("end-of-buffer");
                        return Err(self.signal_data(end, Vec::new()));
                    }
                    bb.set_point(target as usize);
                }
            }
            Ok(Value::Nil)
        })
    }

    /// `(end-of-file "Error reading from stdin")' — the signal GNU
    /// raises when noninteractive minibuffer input hits EOF.
    pub fn batch_eof_flow(&mut self) -> Flow {
        let eof = self.q("end-of-file");
        self.signal_data(eof, vec![Value::string("Error reading from stdin")])
    }

    /// GNU `read_minibuf_noninteractive': echo PROMPT on stdout and
    /// read from stdin until `\n', `\r', or EOF.  A `\r' does not
    /// consume a following `\n' (GNU's getchar loop stops at `\r').
    /// EOF before any character signals `end-of-file'; a partial
    /// line at EOF is still returned.  When `read-hide-char' is a
    /// character, that many masking glyphs plus a newline are echoed.
    pub fn batch_read_line<T: crate::lisp::text::TextSource + ?Sized>(
        &mut self,
        prompt: &T,
    ) -> EvalResult {
        prompt.with_text(|prompt| {
            let mut output = crate::lisp::print_text::PrintText::new();
            output.push_str(prompt);
            crate::stdio::write(&output.stdout_bytes());
            crate::stdio::flush();
            let hide = self
                .q_soft("read-hide-char")
                .map(|id| self.symbol_value(id))
                .and_then(|v| match v {
                    Value::Int(n) if (0..=0x3fffff).contains(&n) => {
                        crate::lisp::value::lisp_char(n as u32)
                    }
                    _ => None,
                });
            let mut line: Vec<u8> = Vec::new();
            let mut got_eof = false;
            loop {
                match crate::stdio::read_byte() {
                    None => {
                        got_eof = true;
                        break;
                    }
                    Some(b'\n' | b'\r') => break,
                    Some(byte) => line.push(byte),
                }
            }
            if let Some(h) = hide {
                let mut out = crate::lisp::print_text::PrintText::new();
                for _ in 0..line.len() {
                    out.push(h);
                }
                out.push('\n');
                crate::stdio::write(&out.stdout_bytes());
                crate::stdio::flush();
            }
            // GNU `read_minibuf_noninteractive' bypasses the minibuffer
            // entirely — `minibuffer-depth' stays 0, no hooks run.
            if got_eof && line.is_empty() {
                Err(self.batch_eof_flow())
            } else {
                let (text, multibyte) = crate::lisp::value::auto_string_bytes(&line);
                let value = Value::string_with_kind(text, multibyte);
                if let Value::Str(string) = &value {
                    if multibyte {
                        self.mark_multibyte(string);
                    } else {
                        self.mark_unibyte(string);
                    }
                }
                Ok(value)
            }
        })
    }

    /// Minibuffer line input in batch: read one line from stdin when
    /// running noninteractively.  Returns `None' when a front-end
    /// reader should handle it instead.
    pub fn batch_minibuf_line<T: crate::lisp::text::TextSource + ?Sized>(
        &mut self,
        prompt: &T,
    ) -> Result<Option<Value>, Flow> {
        prompt.with_text(|prompt| {
            if self.minibuf_reader.is_none() && self.noninteractive {
                return self.batch_read_line(prompt).map(Some);
            }
            Ok(None)
        })
    }

    /// True when the selected window is the minibuffer window
    /// (GNU `BASE_EQ (selected_window, minibuf_window)').
    pub fn selected_window_is_minibuffer(&self) -> bool {
        let Some(sel) = crate::editor::sel_window(self) else {
            return false;
        };
        if let Some(active) = self.active_minibuffer() {
            return Rc::ptr_eq(&sel, active);
        }
        let Some(frame) = &self.selected_frame else {
            return false;
        };
        match &frame.borrow().minibuffer {
            Some(mb) => Rc::ptr_eq(&sel, mb),
            None => false,
        }
    }

    /// GNU `string_to_object' (minibuf.c): read a Lisp object from
    /// VAL; an empty string falls back to DEFALT's string (or first
    /// string element).  Trailing non-whitespace signals
    /// `invalid-read-syntax'.
    pub fn string_to_object(&mut self, val: &Value, defalt: &Value) -> EvalResult {
        let mut source = val.clone();
        if !matches!(&source, Value::Str(s) if !s.borrow().is_empty()) {
            let d = match defalt {
                Value::Cons(c) => c.borrow().car.clone(),
                _ => defalt.clone(),
            };
            if matches!(&d, Value::Str(_)) {
                source = d;
            }
        }
        let text = match &source {
            Value::Str(s) => s.borrow().clone(),
            _ => crate::lisp::text::EmacsText::new(),
        };
        let multibyte = crate::lisp::builtins::strfn::string_multibyte_p(self, &source);
        let (form, pos) = self.read_from_string_kind(&text, 0, None, multibyte)?;
        if text.chars().skip(pos).any(|c| c != ' ' && c != '\t' && c != '\n') {
            let irs = self.q("invalid-read-syntax");
            return Err(self.signal_data(
                irs,
                vec![Value::string("Trailing garbage following expression")],
            ));
        }
        Ok(form)
    }
}

/// Result of a minibuffer read from the front-end.
pub enum MinibufInput {
    /// A completed input line.
    Text(crate::lisp::text::EmacsText),
    /// A single raw key event code (modifier bits included).
    Key(i128),
    /// A non-character event read through `read-event'.
    Event(Value),
    /// A function thrown through the `exit' catch (GNU calls it
    /// after `recursive_edit_1' unwinds — `minibuffer-quit-recursive-
    /// edit' uses this to signal `minibuffer-quit' post-cleanup).
    Call(Value),
}

/// Per-read arguments mirroring GNU `read_minibuf' (minibuf.c).
pub struct MinibufArgs {
    /// `read-from-minibuffer' HISTORY: nil/`t'/symbol/(HISTVAR . HISTPOS).
    pub hist: Value,
    /// DEFAULT-VALUE → specbound `minibuffer-default' and the
    /// empty-input `histstring'.
    pub defalt: Value,
    /// INITIAL-CONTENTS: nil, string, or (STRING . POS).
    pub initial: Value,
    /// KEYMAP override; nil substitutes `minibuffer-local-map'.
    pub keymap: Value,
    pub inherit_input_method: bool,
}

impl Default for MinibufArgs {
    fn default() -> Self {
        MinibufArgs {
            hist: Value::Nil,
            defalt: Value::Nil,
            initial: Value::Nil,
            keymap: Value::Nil,
            inherit_input_method: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_installation_keeps_its_property_symbol_after_unintern() {
        let mut interp = Interp::vacant();
        interp.obarray = crate::lisp::obarray::Obarray::new();
        let property = interp.q("front-sticky");
        assert!(interp.obarray.unintern_symbol(property));
        let replacement = interp.intern("front-sticky");

        let buffer = interp.create_buffer("qa-minibuffer-property-unintern");
        interp.set_current_buffer(buffer);
        interp
            .minibuf_install(">", &Value::Nil, buffer)
            .expect("install prompt properties");
        let installed = crate::buffer::primitives::f_get_text_property(
            &mut interp,
            vec![Value::Int(1), Value::Sym(property)].into(),
        )
        .unwrap();
        let installed_replacement = crate::buffer::primitives::f_get_text_property(
            &mut interp,
            vec![Value::Int(1), Value::Sym(replacement)].into(),
        )
        .unwrap();

        assert!(installed.truthy());
        assert!(installed_replacement.is_nil());
    }

    #[test]
    fn minibuffer_prompt_property_errors_propagate_after_unwind() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str("(setq minibuffer-prompt-properties '(5 t))")
                    .unwrap();

                let input_called = Rc::new(std::cell::Cell::new(false));
                let input_called_by_reader = input_called.clone();
                interp.minibuf_reader = Some(Rc::new(move |_, _, _| {
                    input_called_by_reader.set(true);
                    Ok(MinibufInput::Text("answer".into()))
                }));

                let mark = interp.specbind_depth();
                let buffer = interp.current_buffer;
                let level = interp.minibuf_level;
                let result = interp.minibuf_read("Prompt: ", MinibufArgs::default());
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal))
                        if signal.is_symbol(sym::WRONG_TYPE_ARGUMENT)
                ));
                assert!(!input_called.get());
                assert_eq!(interp.specbind_depth(), mark);
                assert_eq!(interp.minibuf_level, level);
                assert_eq!(interp.current_buffer, buffer);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn minibuffer_inactive_mode_errors_propagate_after_unwind() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(defun minibuffer-inactive-mode ()\
                           (signal 'file-error '(\"inactive mode\")))",
                    )
                    .unwrap();
                interp.minibuf_reader =
                    Some(Rc::new(|_, _, _| Ok(MinibufInput::Text("answer".into()))));

                let mark = interp.specbind_depth();
                let buffer = interp.current_buffer;
                let result = interp.minibuf_read("Prompt: ", MinibufArgs::default());
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal)) if signal.is_symbol(sym::FILE_ERROR)
                ));
                assert_eq!(interp.specbind_depth(), mark);
                assert_eq!(interp.minibuf_level, 0);
                assert_eq!(interp.current_buffer, buffer);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn minibuffer_inactive_mode_runs_between_per_level_and_outer_unbinding() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(setq minibuffer-default \"outer\" minibuffer-history-position 77 history-add-new-input nil)",
                    )
                    .unwrap();
                interp
                    .eval_str(
                        "(defvar qa-minibuf-inactive-observed nil)\
                         (defun minibuffer-inactive-mode ()\
                           (setq qa-minibuf-inactive-observed\
                                 (list minibuffer-default minibuffer-history-position)))",
                    )
                    .unwrap();
                interp.minibuf_reader = Some(Rc::new(|_, _, _| {
                    Ok(MinibufInput::Text("answer".into()))
                }));

                let result = interp.minibuf_read(
                    "Prompt: ",
                    MinibufArgs {
                        defalt: Value::string("inner"),
                        ..MinibufArgs::default()
                    },
                );
                let result = match result {
                    Ok(result) => result,
                    Err(Flow::Signal(signal)) => panic!(
                        "minibuffer read signaled {}",
                        interp.prin1_to_string(&signal.condition)
                    ),
                    Err(flow) => panic!("minibuffer read returned {flow:?}"),
                };
                assert_eq!(result.as_str(), "answer");
                let observed_id = interp.q("qa-minibuf-inactive-observed");
                let observed = interp.symbol_value(observed_id);
                assert_eq!(interp.prin1_to_string(&observed), "(\"inner\" 77)");
                let default_id = interp.q("minibuffer-default");
                let default_value = interp.symbol_value(default_id);
                assert_eq!(
                    interp.prin1_to_string(&default_value),
                    "\"outer\""
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn later_minibuffer_cleanup_error_replaces_exit_hook_throw() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(defun qa-minibuf-exit-throw ()\
                           (throw 'qa-minibuf-exit-tag 'exit-hook))\
                         (setq minibuffer-exit-hook '(qa-minibuf-exit-throw))\
                         (defun minibuffer-inactive-mode ()\
                           (signal 'file-error '(\"inactive cleanup\")))",
                    )
                    .unwrap();
                interp.minibuf_reader =
                    Some(Rc::new(|_, _, _| Ok(MinibufInput::Text("answer".into()))));

                let mark = interp.specbind_depth();
                let buffer = interp.current_buffer;
                let result = interp.minibuf_read("Prompt: ", MinibufArgs::default());
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal)) if signal.is_symbol(sym::FILE_ERROR)
                ));
                assert_eq!(interp.specbind_depth(), mark);
                assert_eq!(interp.minibuf_level, 0);
                assert_eq!(interp.current_buffer, buffer);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn minibuffer_history_add_errors_propagate_after_unwind() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(defvar qa-minibuffer-history nil)\
                         (setq history-add-new-input t)\
                         (defun qa-minibuffer-history-watcher\
                                (_symbol _value operation _where)\
                           (when (eq operation 'set)\
                             (signal 'file-error '(\"history watcher\"))))\
                         (add-variable-watcher 'qa-minibuffer-history\
                                               #'qa-minibuffer-history-watcher)",
                    )
                    .unwrap();
                interp.minibuf_reader =
                    Some(Rc::new(|_, _, _| Ok(MinibufInput::Text("answer".into()))));

                let mark = interp.specbind_depth();
                let buffer = interp.current_buffer;
                let history = interp.q("qa-minibuffer-history");
                let result = interp.minibuf_read(
                    "Prompt: ",
                    MinibufArgs {
                        hist: Value::Sym(history),
                        ..MinibufArgs::default()
                    },
                );
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal)) if signal.is_symbol(sym::FILE_ERROR)
                ));
                assert_eq!(interp.specbind_depth(), mark);
                assert_eq!(interp.minibuf_level, 0);
                assert_eq!(interp.current_buffer, buffer);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn minibuf_read_unwinds_a_failed_initial_specbind() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                interp
                    .eval_str(
                        "(defvar minibuf-test-watcher-target nil)\
                         (defvar minibuf-test-watcher-fail-on nil)\
                         (defun minibuf-test-watcher (symbol _value operation _where)\
                           (if (and (eq symbol minibuf-test-watcher-target)\
                                    (eq operation minibuf-test-watcher-fail-on))\
                               (signal (if (eq operation 'let) 'file-error 'arith-error)\
                                       '(\"watcher\"))\
                             nil))\
                         (add-variable-watcher 'minibuffer-default #'minibuf-test-watcher)\
                         (add-variable-watcher 'minibuffer-history-position #'minibuf-test-watcher)\
                         (add-variable-watcher 'inhibit-modification-hooks #'minibuf-test-watcher)",
                    )
                    .unwrap();

                let input_called = Rc::new(std::cell::Cell::new(false));
                let input_called_by_reader = input_called.clone();
                interp.minibuf_reader = Some(Rc::new(move |_, _, _| {
                    input_called_by_reader.set(true);
                    Ok(MinibufInput::Text("answer".into()))
                }));

                let read = |interp: &mut Interp, target: &str, operation: &str| {
                    interp
                        .eval_str(&format!(
                            "(setq minibuf-test-watcher-target '{target} \
                                  minibuf-test-watcher-fail-on '{operation})"
                        ))
                        .unwrap();
                    input_called.set(false);
                    let mark = interp.specbind_depth();
                    let level = interp.minibuf_level;
                    let buffer = interp.current_buffer;
                    let result = interp.minibuf_read("Prompt: ", MinibufArgs::default());
                    (
                        result,
                        input_called.get(),
                        mark,
                        level,
                        buffer,
                        interp.specbind_depth(),
                        interp.minibuf_level,
                        interp.current_buffer,
                    )
                };

                // Initial bindings fail before minibuffer entry.
                let (result, called, mark, level, buffer, depth_after, level_after, buffer_after) =
                    read(&mut interp, "minibuffer-default", "let");
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal)) if signal.is_symbol(sym::FILE_ERROR)
                ));
                assert!(!called);
                assert_eq!(depth_after, mark);
                assert_eq!(level_after, level);
                assert_eq!(buffer_after, buffer);

                // Per-level minibuffer bindings fail after the level is raised.
                let (result, called, mark, level, buffer, depth_after, level_after, buffer_after) =
                    read(&mut interp, "minibuffer-history-position", "let");
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal)) if signal.is_symbol(sym::FILE_ERROR)
                ));
                assert!(!called);
                assert_eq!(depth_after, mark);
                assert_eq!(level_after, level);
                assert_eq!(buffer_after, buffer);

                // Temporary prompt-install bindings unwind when their watcher fails.
                let (result, called, mark, level, buffer, depth_after, level_after, buffer_after) =
                    read(&mut interp, "inhibit-modification-hooks", "let");
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal)) if signal.is_symbol(sym::FILE_ERROR)
                ));
                assert!(!called);
                assert_eq!(depth_after, mark);
                assert_eq!(level_after, level);
                assert_eq!(buffer_after, buffer);

                // A cleanup watcher error replaces the successful read result.
                let (result, called, mark, level, buffer, depth_after, level_after, buffer_after) =
                    read(&mut interp, "minibuffer-default", "unlet");
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal)) if signal.is_symbol(sym::ARITH_ERROR)
                ));
                assert!(called);
                assert_eq!(depth_after, mark);
                assert_eq!(level_after, level);
                assert_eq!(buffer_after, buffer);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn minibuffer_prompt_property_cycle_signals_and_unwinds() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let properties = Value::list(vec![
                    Value::Sym(interp.intern("face")),
                    Value::Sym(interp.intern("bold")),
                ]);
                let Value::Cons(first) = &properties else {
                    unreachable!()
                };
                let Value::Cons(second) = first.borrow().cdr.clone() else {
                    unreachable!()
                };
                second.borrow_mut().cdr = properties.clone();
                let property = interp.intern("minibuffer-prompt-properties");
                interp.set_symbol(property, properties).unwrap();

                let reader_called = Rc::new(std::cell::Cell::new(false));
                let reader_called_from_hook = reader_called.clone();
                interp.minibuf_reader = Some(Rc::new(move |_, _, _| {
                    reader_called_from_hook.set(true);
                    Ok(MinibufInput::Text("answer".into()))
                }));
                let specbind_mark = interp.specbind_depth();
                let current_buffer = interp.current_buffer;
                let minibuf_level = interp.minibuf_level;
                let result = interp.minibuf_read("Prompt: ", MinibufArgs::default());
                assert!(matches!(
                    result,
                    Err(Flow::Signal(ref signal)) if signal.is_symbol(sym::CIRCULAR_LIST)
                ));
                assert!(!reader_called.get());
                assert_eq!(interp.specbind_depth(), specbind_mark);
                assert_eq!(interp.current_buffer, current_buffer);
                assert_eq!(interp.minibuf_level, minibuf_level);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn uninterned_face_named_prompt_property_stays_a_regular_property() {
        std::thread::Builder::new()
            .stack_size(128 * 1024 * 1024)
            .spawn(|| {
                let mut interp = Interp::new();
                let face = interp.make_symbol("face");
                let value = Value::Sym(interp.intern("bold"));
                let properties = Value::list(vec![Value::Sym(face), value.clone()]);
                let property = interp.intern("minibuffer-prompt-properties");
                interp.set_symbol(property, properties).unwrap();
                interp.minibuf_reader =
                    Some(Rc::new(|_, _, _| Ok(MinibufInput::Text("answer".into()))));

                interp
                    .minibuf_read("Prompt: ", MinibufArgs::default())
                    .unwrap();
                let minibuffer = interp.get_minibuffer(1);
                let buffer = Value::Buffer(
                    interp
                        .buffers
                        .get(minibuffer)
                        .expect("minibuffer remains live")
                        .clone(),
                );
                let fake_face = crate::buffer::primitives::f_get_text_property(
                    &mut interp,
                    vec![Value::Int(1), Value::Sym(face), buffer.clone()].into(),
                )
                .unwrap();
                let canonical_face_id = interp.intern("face");
                let canonical_face = crate::buffer::primitives::f_get_text_property(
                    &mut interp,
                    vec![Value::Int(1), Value::Sym(canonical_face_id), buffer].into(),
                )
                .unwrap();
                assert!(crate::lisp::builtins::eq_values(&fake_face, &value));
                assert!(canonical_face.is_nil());
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
