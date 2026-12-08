//! Coding rules shared by synchronous subprocesses.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

use crate::buffer::primitives;
use crate::lisp::{
    EvalResult, Flow, Interp, Value,
    builtins::{self, coding_stream::Decoder, misc},
    process::{output_buffer_text, synchronous::Stdout},
};

fn variable(i: &mut Interp, name: &str) -> Value {
    let id = i.q(name);
    i.symbol_value(id)
}

fn rule(i: &mut Interp, operation: &str, args: &[Value]) -> EvalResult {
    let mut input = vec![Value::Sym(i.q(operation))];
    input.extend_from_slice(args);
    builtins::call_canonical_builtin(i, "find-operation-coding-system", input)
}

fn default_direction(i: &mut Interp, decoding: bool) -> Value {
    match variable(i, "default-process-coding-system") {
        Value::Cons(pair) if decoding => pair.borrow().car.clone(),
        Value::Cons(pair) => pair.borrow().cdr.clone(),
        _ => Value::Nil,
    }
}

fn complete_encoding(i: &mut Interp, requested: Value) -> EvalResult {
    let default = default_direction(i, false);
    let preferred =
        builtins::call_canonical_builtin(i, "coding-system-priority-list", vec![Value::t()])?;
    let mut base = None;
    let mut eol = None;
    for (index, candidate) in [requested, default, preferred].into_iter().enumerate() {
        if candidate.is_nil()
            || !builtins::call_canonical_builtin(i, "coding-system-p", vec![candidate.clone()])?
                .truthy()
        {
            continue;
        }
        let canonical = misc::coding_canonical(i, &candidate);
        let fixed = misc::coding_fixed_eol(i, &candidate).is_some();
        if index == 0 && canonical != "undecided" && fixed {
            return Ok(candidate);
        }
        if base.is_none() && canonical != "undecided" {
            base = Some(Value::Sym(i.intern(&canonical)));
        }
        if eol.is_none() && fixed {
            eol = Some(candidate);
        }
        if base.is_some() && eol.is_some() {
            break;
        }
    }
    let base = base.unwrap_or_else(|| Value::Sym(i.q("raw-text")));
    misc::coding_inherit_file_eol(i, &base, &eol.unwrap_or(Value::Nil))
}

fn encode(
    i: &mut Interp,
    source: Value,
    mut encoding: Value,
    argument: bool,
) -> Result<(Vec<u8>, Value), Flow> {
    let multibyte = builtins::strfn::string_multibyte_p(i, &source);
    if !multibyte
        || argument
            && !{
                let property = Value::Sym(i.q(":ascii-compatible-p"));
                builtins::call_canonical_builtin(
                    i,
                    "coding-system-get",
                    vec![encoding.clone(), property],
                )?
                .truthy()
            }
    {
        encoding = misc::raw_file_coding(i, &encoding)?;
    }
    let source = if argument {
        source
    } else {
        misc::process_encode_source(i, source, &encoding)?
    };
    let result = misc::encode_process_text(i, vec![source, encoding.clone()].into(), None, false)?;
    Ok((misc::lisp_string_bytes(i, &result), encoding))
}

fn argv_string(mut bytes: Vec<u8>) -> OsString {
    // GNU passes encoded arguments as C strings. Leave other process
    // data, such as region input, untouched.
    if let Some(end) = bytes.iter().position(|&byte| byte == 0) {
        bytes.truncate(end);
    }
    OsString::from_vec(bytes)
}

pub(crate) fn child_arguments(
    i: &mut Interp,
    arguments: &[Value],
    requested: Value,
) -> Result<Vec<OsString>, Flow> {
    if arguments.is_empty() {
        return Ok(Vec::new());
    }
    let encoding = complete_encoding(i, requested)?;
    arguments.iter().map(|argument| {
        let (bytes, _) = encode(i, argument.clone(), encoding.clone(), true)?;
        Ok(argv_string(bytes))
    }).collect()
}

pub(super) fn region_input(i: &mut Interp, args: &[Value], source: Value) -> Result<Vec<u8>, Flow> {
    let requested = variable(i, "coding-system-for-write");
    let requested = if requested.truthy() {
        requested
    } else if !variable(i, "enable-multibyte-characters").truthy() {
        Value::Sym(i.q("raw-text"))
    } else {
        match rule(i, "call-process-region", args)? {
            Value::Cons(pair) => pair.borrow().cdr.clone(),
            _ => Value::Nil,
        }
    };
    let encoding = complete_encoding(i, requested)?;
    let (bytes, used) = encode(i, source, encoding, false)?;
    let last = i.q("last-coding-system-used");
    i.store_internal_value(last, used);
    Ok(bytes)
}

/// GNU consults the call-process rule at most once for its argument and
/// output decisions. The region-input rule is a separate operation.
pub(super) struct CallCoding {
    args: Vec<Value>,
    rule: Option<Value>,
}

impl CallCoding {
    pub(super) fn new(args: Vec<Value>) -> Self {
        Self { args, rule: None }
    }

    fn rule(&mut self, i: &mut Interp) -> EvalResult {
        if let Some(coding) = &self.rule {
            return Ok(coding.clone());
        }
        let coding = rule(i, "call-process", &self.args)?;
        self.rule = Some(coding.clone());
        Ok(coding)
    }

    pub(super) fn arguments(&mut self, i: &mut Interp) -> Result<Vec<OsString>, Flow> {
        if self.args.len() < 5 {
            return Ok(Vec::new());
        }
        let requested = variable(i, "coding-system-for-write");
        let requested = if requested.truthy() {
            requested
        } else if self.args[4..]
            .iter()
            .any(|v| builtins::strfn::string_multibyte_p(i, v))
        {
            match self.rule(i)? {
                Value::Cons(pair) => pair.borrow().cdr.clone(),
                _ => Value::Nil,
            }
        } else {
            Value::Sym(i.q("raw-text"))
        };
        let encoding = complete_encoding(i, requested)?;
        let mut arguments = Vec::with_capacity(self.args.len() - 4);
        for value in &mut self.args[4..] {
            let (bytes, _) = encode(i, value.clone(), encoding.clone(), true)?;
            let text: String = bytes.iter().copied().map(char::from).collect();
            *value = Value::string_with_kind(text, false);
            arguments.push(argv_string(bytes));
        }
        Ok(arguments)
    }

    fn decoding(&mut self, i: &mut Interp) -> EvalResult {
        let requested = variable(i, "coding-system-for-read");
        let requested = if requested.truthy() {
            requested
        } else {
            match self.rule(i)? {
                Value::Cons(pair) => pair.borrow().car.clone(),
                _ => default_direction(i, true),
            }
        };
        if !requested.is_nil() {
            misc::check_coding(i, &requested)?;
        }
        if requested.is_nil() {
            // callproc's nil coding starts with detection, even when the
            // destination is unibyte. An explicit coding uses raw text there.
            Ok(Value::Sym(i.q("undecided")))
        } else if !variable(i, "enable-multibyte-characters").truthy() {
            misc::raw_file_coding(i, &requested)
        } else {
            Ok(requested)
        }
    }

    pub(super) fn decode(&mut self, i: &mut Interp, bytes: &[u8]) -> Result<(Value, Value), Flow> {
        let requested = self.decoding(i)?;
        misc::process_decode_bytes(i, bytes, &requested, &mut Default::default(), true, true)
    }
}

const MIN_BLOCK: usize = 16 * 1024;
const MAX_BLOCK: usize = 4 * MIN_BLOCK;

pub(super) struct CallOutput {
    display: bool,
    display_on_read: bool,
    probe_detection: bool,
    name: String,
    block_size: usize,
    pending: Vec<u8>,
    total: usize,
    decoder: Decoder,
}

impl CallOutput {
    pub(super) fn new(display: bool) -> Self {
        Self {
            display,
            display_on_read: display,
            probe_detection: false,
            name: String::new(),
            block_size: MIN_BLOCK,
            pending: Vec::new(),
            total: 0,
            decoder: Decoder::default(),
        }
    }

    pub(super) fn receive(
        &mut self,
        i: &mut Interp,
        buffer: Option<usize>,
        coding: &mut CallCoding,
        event: Stdout<'_>,
    ) -> Result<(), Flow> {
        let Some(buffer) = buffer else { return Ok(()) };
        primitives::chg_with_buffer(i, buffer, |i| {
            if i.current_buffer != buffer {
                return Err(i.error("Selecting deleted buffer"));
            }
            match event {
                Stdout::Start => {
                    let requested = coding.decoding(i)?;
                    let Value::Sym(name) = requested else {
                        return Err(i.wrong_type_mut("symbolp", &requested));
                    };
                    self.name = i.symbol_name(name);
                    self.probe_detection = self.display
                        && matches!(
                            misc::coding_canonical(i, &requested).as_str(),
                            "undecided" | "utf-8-auto" | "utf-16"
                        );
                }
                Stdout::Data(mut bytes) => {
                    while !bytes.is_empty() {
                        let count = bytes.len().min(self.block_size - self.pending.len());
                        self.pending.extend_from_slice(&bytes[..count]);
                        self.total += count;
                        bytes = &bytes[count..];
                        if self.display_on_read || self.pending.len() >= self.block_size - 1024 {
                            self.flush(i, buffer, false)?;
                        }
                    }
                }
                Stdout::End => {
                    if !self.pending.is_empty() || self.decoder.has_pending() {
                        self.flush(i, buffer, true)?;
                    }
                    let used = Value::Sym(i.intern(&self.name));
                    let last = i.q("last-coding-system-used");
                    i.store_internal_value(last, used);
                    if variable(i, "inherit-process-coding-system").truthy() {
                        let after =
                            Value::Sym(i.q("after-insert-file-set-buffer-file-coding-system"));
                        i.apply(&after, vec![Value::Int(self.total as i128)])?;
                    }
                }
            }
            Ok(Value::Nil)
        })?;
        Ok(())
    }

    fn flush(&mut self, i: &mut Interp, buffer: usize, eof: bool) -> Result<(), Flow> {
        let (decoded, name) = self
            .decoder
            .decode(i, &self.name, &self.pending, eof, false)?;
        let used = Value::Sym(i.intern(&name));
        if self.probe_detection {
            let found = misc::coding_canonical(i, &used);
            let previous = Value::Sym(i.intern(&self.name));
            if found != misc::coding_canonical(i, &previous) {
                self.probe_detection = false;
                // GNU retries detection with an entire block when detection
                // stops outright. Choosing an EOL alone still allows
                // immediate redisplay.
                if !eof
                    && (found == "no-conversion" || variable(i, "inhibit-eol-conversion").truthy())
                {
                    self.display_on_read = false;
                    self.decoder = Decoder::default();
                    return Ok(());
                }
            }
        }
        self.name = name;
        self.pending.clear();
        if let Value::Str(text) = decoded {
            insert_decoded(i, buffer, &text, &used)?;
        }
        if !eof {
            if self.block_size < MAX_BLOCK && self.total > 32 * self.block_size {
                self.block_size *= 2;
            }
            self.display_on_read = self.display;
            if self.display
                && let Some(redisplay) = i.frontend_redisplay.clone()
            {
                redisplay(i, crate::frontend::RedisplayRequest::ProcessOutput)?;
            }
        }
        Ok(())
    }
}

fn insert_decoded(
    i: &mut Interp,
    bid: usize,
    text: &crate::lisp::value::StrRef,
    used: &Value,
) -> Result<(), Flow> {
    use builtins::evalfn::{signal_after_change, signal_before_change};

    let buffer = primitives::cur(i);
    let point = buffer.borrow().point();
    primitives::check_writable(i)?;
    primitives::text_ro_insert(i, point)?;
    signal_before_change(i, point + 1, point + 1)?;
    let start = buffer.borrow().point();
    let decoded = output_buffer_text(i, bid, text);
    let size = decoded.chars().count();
    buffer.borrow_mut().insert(&decoded);
    if size == text.borrow().chars().count() {
        primitives::copy_str_props(i, text, start);
    }
    let depth = i.specbind_depth();
    let inhibit = i.q("inhibit-modification-hooks");
    i.specbind(inhibit, Value::t())?;
    let converted = misc::post_file_conversion(i, used, start, size);
    let converted = i.unbind_to(depth).and(converted)?;
    let size = converted.int().unwrap_or(size as i128).max(0) as usize;
    buffer.borrow_mut().set_point(start + size);
    signal_after_change(i, start + 1, start + size + 1, 0)?;
    Ok(())
}
