//! Lisp identities and frame membership for terminals attached to a daemon.
use super::{FrameRef, tty_layout};
use crate::lisp::{EvalResult, Flow, Interp, SymId, Value};

pub(crate) struct Terminal {
    id: usize,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) token: Value,
    pub(crate) parameters: Vec<(Value, Value)>,
    pub(crate) hover_help_visible: bool,
    pub(crate) output_flow_control: bool,
    pub(crate) meta_mode: crate::frontend::TerminalMetaMode,
    pub(crate) keyboard_coding: Value,
    pub(crate) terminal_coding: Value,
    pub(crate) terminal_encoder: Option<std::rc::Rc<crate::frontend::TerminalEncoder>>,
    pub(crate) color_cells: usize,
    pub(crate) face_capabilities: crate::frontend::TerminalFaceCapabilities,
    pub(crate) output_buffer_size: std::rc::Rc<std::cell::Cell<usize>>,
    pub(crate) keymaps: [Value; 3],
    pub(crate) geometry: std::rc::Rc<tty_layout::DeviceGeometry>,
    frames: Vec<usize>,
    closing: bool,
    suspended: bool,
}

pub(crate) struct Request {
    pub(crate) name: String,
    kind: String,
}

const KEYMAP_VARIABLES: [&str; 3] = [
    "input-decode-map",
    "local-function-key-map",
    "overriding-terminal-local-map",
];

#[derive(Clone, Copy)]
pub(crate) struct KeymapBinding {
    terminal_id: usize,
    slot: usize,
}

impl KeymapBinding {
    pub(crate) fn value(self, i: &Interp) -> Option<&Value> {
        i.attached_terminals
            .iter()
            .find(|tty| tty.id == self.terminal_id)
            .map(|tty| &tty.keymaps[self.slot])
    }

    pub(crate) fn set(self, i: &mut Interp, value: Value) {
        if let Some(tty) = i
            .attached_terminals
            .iter_mut()
            .find(|tty| tty.id == self.terminal_id)
        {
            tty.keymaps[self.slot] = value;
        }
    }
}

pub(crate) fn keymap_binding(i: &Interp, symbol: SymId) -> Option<KeymapBinding> {
    let slot = i
        .attached_keymap_symbols?
        .iter()
        .position(|id| *id == symbol)?;
    let frame = i.selected_frame.as_ref()?.try_borrow().ok()?;
    let terminal_id = i
        .attached_terminals
        .iter()
        .find(|tty| tty.frames.contains(&frame.id))?
        .id;
    Some(KeymapBinding { terminal_id, slot })
}

pub(crate) fn is_keymap_variable(i: &Interp, symbol: SymId) -> bool {
    KEYMAP_VARIABLES
        .iter()
        .any(|name| i.q_soft(name) == Some(symbol))
}

pub(crate) fn keymap_value(i: &Interp, symbol: SymId) -> Option<&Value> {
    keymap_binding(i, symbol).and_then(|binding| binding.value(i))
}

fn make_keymaps(i: &mut Interp) -> Result<[Value; 3], Flow> {
    if i.attached_keymap_symbols.is_none() {
        i.attached_keymap_symbols = Some(KEYMAP_VARIABLES.map(|name| i.q(name)));
    }
    let keymap = Value::Sym(i.q("keymap"));
    let input = Value::cons(keymap.clone(), Value::Nil);
    let local = Value::cons(keymap, Value::Nil);
    let parent = i.q("function-key-map");
    super::f_set_keymap_parent(i, vec![local.clone(), i.symbol_value(parent)].into())?;
    Ok([input, local, Value::Nil])
}

pub(crate) fn index(i: &Interp, value: &Value) -> Option<usize> {
    match value {
        Value::Nil => i
            .selected_frame
            .as_ref()
            .and_then(|frame| frame_index(i, frame)),
        Value::Frame(frame) if !frame.borrow().dead => frame_index(i, frame),
        value => i
            .attached_terminals
            .iter()
            .position(|tty| super::eq_values(&tty.token, value)),
    }
}

pub(crate) fn frame_index(i: &Interp, frame: &FrameRef) -> Option<usize> {
    if i.attached_terminals.is_empty() {
        return None;
    }
    let id = frame.borrow().id;
    i.attached_terminals
        .iter()
        .position(|tty| tty.frames.contains(&id))
}

pub(crate) fn request(i: &mut Interp, entries: &[Value]) -> Result<Option<Request>, Flow> {
    if i.attached_terminal_backend.is_none() {
        return Ok(None);
    }
    let parameter = |name| {
        let Value::Cons(pair) = super::state_assq(i, entries, name)? else {
            return None;
        };
        Some(pair.borrow().cdr.clone())
    };
    if let Some(terminal) = parameter("terminal") {
        return Ok(index(i, &terminal).map(|index| {
            let tty = &i.attached_terminals[index];
            Request {
                name: tty.name.clone(),
                kind: tty.kind.clone(),
            }
        }));
    }
    let device = parameter("tty").filter(|value| !value.is_nil());
    if let Some(device) = device {
        let kind = parameter("tty-type").unwrap_or(Value::Nil);
        let name = crate::lisp::builtins::want_string(i, &device)?.to_unicode_lossy();
        let kind = if kind.is_nil() {
            i.attached_terminals
                .iter()
                .find(|tty| tty.name == name)
                .map(|tty| tty.kind.clone())
                .ok_or_else(|| i.error("Unknown terminal type"))?
        } else {
            crate::lisp::builtins::want_string(i, &kind)?.to_unicode_lossy()
        };
        return Ok(Some(Request { name, kind }));
    }
    if parameter("window-system").is_some_and(|value| value.truthy())
        || parameter("display").is_some_and(|value| value.truthy())
    {
        return Ok(None);
    }
    Ok(index(i, &Value::Nil).map(|index| {
        let tty = &i.attached_terminals[index];
        Request {
            name: tty.name.clone(),
            kind: tty.kind.clone(),
        }
    }))
}

pub(crate) fn open(i: &mut Interp, request: Request) -> Result<(usize, (usize, usize)), Flow> {
    let host = i.attached_terminal_backend.as_ref().unwrap().clone();
    if let Some(index) = i
        .attached_terminals
        .iter()
        .position(|tty| tty.name == request.name)
    {
        if i.attached_terminals[index].closing {
            return Err(i.error("Terminal is being deleted"));
        }
        let size = host.size(&request.name).unwrap_or((80, 24));
        return Ok((index, i.attached_terminals[index].geometry.display_size(size)));
    }
    let keymaps = make_keymaps(i)?;
    let info = host
        .open(&request.name, &request.kind)
        .map_err(|error| i.error(format!("Cannot open terminal {}: {error}", request.name)))?;
    if let Err(flow) = register_terminal_keys(i, &keymaps[0], info.key_bindings) {
        host.close(&request.name);
        return Err(flow);
    }
    let id = i.next_attached_terminal_id;
    i.next_attached_terminal_id += 1;
    let token = super::terminal_object(i, id as i128, Value::string(&request.name));
    use crate::{frontend::TerminalCoding, lisp::builtins::coding_legacy::terminal_coding};
    let keyboard_coding = i.keyboard_coding.clone();
    let display_coding = i.terminal_coding.clone();
    host.set_coding(&request.name, terminal_coding(i, &keyboard_coding, true));
    let coding = terminal_coding(i, &display_coding, false);
    let terminal_encoder = match &coding {
        TerminalCoding::Display(encoder) => encoder.clone(),
        TerminalCoding::Keyboard(_) => None,
    };
    host.set_coding(&request.name, coding);
    let tty = Terminal {
        output_buffer_size: info.output_buffer_size,
        id,
        name: request.name,
        kind: request.kind,
        token,
        parameters: Vec::new(),
        hover_help_visible: false,
        output_flow_control: false,
        meta_mode: Default::default(),
        keyboard_coding,
        terminal_coding: display_coding,
        terminal_encoder,
        color_cells: info.color_cells,
        face_capabilities: info.face_capabilities,
        keymaps,
        geometry: tty_layout::DeviceGeometry::new(info.size),
        frames: Vec::new(),
        closing: false,
        suspended: false,
    };
    let index = i.attached_terminals.len();
    i.attached_terminals.push(tty);
    Ok((index, info.size))
}

pub(crate) fn register_terminal_keys(
    i: &mut Interp,
    map: &Value,
    key_bindings: Vec<(Vec<u8>, String)>,
) -> Result<(), Flow> {
    for (sequence, name) in key_bindings {
        let raw = Value::vector(
            sequence
                .into_iter()
                .map(|byte| Value::Int(byte.into()))
                .collect(),
        );
        let key = Value::vector(vec![Value::Sym(i.intern(&name))]);
        match super::f_define_key(i, vec![map.clone(), raw, key].into()) {
            Ok(_) => {}
            // GNU ignores a termcap conflict, keeping the definitions it
            // has already installed on this keyboard.
            Err(Flow::Signal(signal)) if !signal.is_symbol(crate::lisp::sym::QUIT) => break,
            Err(flow) => return Err(flow),
        }
    }
    Ok(())
}

pub(crate) fn insert_frame(i: &mut Interp, token: &Value, frame: &FrameRef) -> bool {
    let Some(index) = index(i, token) else {
        return false;
    };
    let tty = &mut i.attached_terminals[index];
    tty.frames.push(frame.borrow().id);
    i.attached_terminal_backend
        .as_ref()
        .unwrap()
        .set_frame(&tty.name, tty.frames.first().copied());
    true
}

pub(crate) fn select_frame(i: &mut Interp, frame: &FrameRef) {
    if let Some(index) = frame_index(i, frame) {
        let id = frame.borrow().id;
        let frames = &mut i.attached_terminals[index].frames;
        if let Some(position) = frames.iter().position(|frame| *frame == id) {
            frames[..=position].rotate_right(1);
        }
        i.attached_terminal_backend
            .as_ref()
            .unwrap()
            .set_frame(&i.attached_terminals[index].name, Some(id));
    }
}

fn close(i: &mut Interp, index: usize) {
    let tty = i.attached_terminals.remove(index);
    if let Some(host) = &i.attached_terminal_backend {
        host.close(&tty.name);
    }
}

pub(crate) fn discard_unused(i: &mut Interp, terminal: &Value) {
    if let Some(index) = index(i, terminal)
        && i.attached_terminals[index].frames.is_empty()
        && !i.attached_terminals[index].closing
    {
        close(i, index);
    }
}

pub(crate) fn remove_frame(i: &mut Interp, frame: &FrameRef) -> EvalResult {
    if let Some(index) = frame_index(i, frame) {
        let tty = &mut i.attached_terminals[index];
        tty.frames.retain(|id| *id != frame.borrow().id);
        if tty.frames.is_empty() && !tty.closing {
            let token = tty.token.clone();
            return delete(i, &token);
        }
        i.attached_terminal_backend
            .as_ref()
            .unwrap()
            .set_frame(&tty.name, tty.frames.first().copied());
    }
    Ok(Value::Nil)
}

pub(crate) fn delete(i: &mut Interp, terminal: &Value) -> EvalResult {
    let Some(index) = index(i, terminal) else {
        return Ok(Value::Nil);
    };
    let tty = &mut i.attached_terminals[index];
    if tty.closing {
        return Ok(Value::Nil);
    }
    tty.closing = true;
    let token = tty.token.clone();
    let members = tty.frames.clone();
    let hooks = Value::Sym(i.q("run-hook-with-args"));
    let delete = Value::Sym(i.q("delete-terminal-functions"));
    let result = i.apply(&hooks, vec![delete, token.clone()]);
    let frames: Vec<_> = i
        .frames
        .iter()
        .filter(|frame| members.contains(&frame.borrow().id))
        .cloned()
        .collect();
    for frame in frames {
        if let Err(flow) = super::delete_frame(i, frame, true, false) {
            if let Some(index) = self::index(i, &token) {
                i.attached_terminals[index].closing = false;
            }
            return Err(flow);
        }
    }
    if let Some(index) = self::index(i, &token) {
        close(i, index);
    }
    result.map(|_| Value::Nil)
}

pub(crate) fn set_suspended(i: &mut Interp, terminal: &Value, suspend: bool) -> EvalResult {
    let (was_suspended, token) = if let Some(index) = index(i, terminal) {
        let tty = &i.attached_terminals[index];
        (tty.suspended, tty.token.clone())
    } else if let Some(state) =
        super::winxtra::local_terminal(i, terminal).and_then(|tty| tty.device_output.as_ref())
    {
        (state.suspended, super::terminal_token(i))
    } else {
        return Err(i.error(if suspend {
            "Attempt to suspend a non-text terminal device"
        } else {
            "Attempt to resume a non-text terminal device"
        }));
    };
    if was_suspended == suspend {
        return Ok(Value::Nil);
    }
    let run = Value::Sym(i.q("run-hook-with-args"));
    let hook = Value::Sym(i.q(if suspend {
        "suspend-tty-functions"
    } else {
        "resume-tty-functions"
    }));
    if suspend {
        i.apply(&run, vec![hook.clone(), token.clone()])?;
    }
    let frame = if let Some(index) = self::index(i, &token) {
        i.attached_terminal_backend
            .as_ref()
            .unwrap()
            .set_suspended(&i.attached_terminals[index].name, suspend)
            .map_err(|error| i.error(error.to_string()))?;
        i.attached_terminals[index].suspended = suspend;
        if !suspend {
            sync_sizes(i);
        }
        self::index(i, &token)
            .and_then(|index| foreground_frame(i, &i.attached_terminals[index]))
            .cloned()
    } else if super::winxtra::local_terminal(i, &token).is_some() {
        let Some(output) = i
            .local_terminal
            .as_mut()
            .and_then(|tty| tty.device_output.as_mut())
        else {
            return Ok(Value::Nil);
        };
        if let Err(error) = (output.set_suspended)(suspend) {
            return Err(i.error(error.to_string()));
        }
        output.suspended = suspend;
        if !suspend && let Some(terminal) = &i.local_terminal {
            let size = (terminal.size)();
            // Match the attached-terminal path: Lisp resume hooks see the
            // new geometry even before the command loop redraws the frame.
            let frames: Vec<_> = i.frames.iter().filter(|frame| {
                frame.borrow().tty_layout.is_some()
                    && super::winxtra::local_terminal(i, &Value::Frame((*frame).clone())).is_some()
            }).cloned().collect();
            for frame in frames {
                tty_layout::sync_physical_size(i, &frame, size);
            }
        }
        i.selected_frame
            .iter()
            .chain(&i.frames)
            .find(|frame| {
                !frame.borrow().dead
                    && super::winxtra::local_terminal(i, &Value::Frame((*frame).clone())).is_some()
            })
            .cloned()
    } else {
        return Ok(Value::Nil);
    };
    if let Some(frame) = frame {
        if suspend {
            super::set_frame_invisible(i, &frame)?;
        } else {
            super::set_frame_visibility(i, &frame, true)?;
        }
    }
    if !suspend {
        i.apply(&run, vec![hook, token])?;
    }
    Ok(Value::Nil)
}

pub(crate) fn update_terminal_mode(
    i: &mut Interp,
    terminal: &Value,
    parameter: &Value,
    strings: &Value,
) -> Result<(), Flow> {
    let index = index(i, terminal);
    let local = super::winxtra::local_terminal(i, terminal)
        .is_some_and(|tty| tty.set_mode_sequence.is_some());
    if index.is_none() && !local {
        return Ok(());
    }
    let reset = match parameter {
        Value::Sym(key) if *key == i.q("tty-mode-reset-strings") => true,
        Value::Sym(key) if *key == i.q("tty-mode-set-strings") => false,
        _ => return Ok(()),
    };
    let mut bytes = Vec::new();
    for item in strings.list_to_vec().unwrap_or_default() {
        if let Value::Str(text) = item {
            bytes.extend(crate::lisp::builtins::strfn::try_gnu_sbytes(i, &text)?);
        }
    }
    if let Some(index) = index {
        i.attached_terminal_backend
            .as_ref()
            .unwrap()
            .set_mode_sequence(&i.attached_terminals[index].name, reset, bytes);
    } else if let Some(set) = super::winxtra::local_terminal(i, terminal)
        .and_then(|tty| tty.set_mode_sequence.as_ref())
    {
        set(reset, bytes);
    }
    Ok(())
}

pub(crate) fn write(i: &mut Interp, terminal: &Value, bytes: &[u8]) -> Option<EvalResult> {
    let result = if let Some(index) = index(i, terminal) {
        let tty = &i.attached_terminals[index];
        i.attached_terminal_backend.as_ref()?.write(&tty.name, bytes)
    } else {
        let write = super::winxtra::local_terminal(i, terminal)?.write.as_ref()?;
        write(bytes)
    };
    Some(
        result
            .map(|_| Value::Nil)
            .map_err(|error| i.error(error.to_string())),
    )
}

pub(crate) fn ring_bell(i: &Interp, visible: bool) -> bool {
    let terminal = &Value::Nil;
    if let Some(index) = index(i, terminal)
        && let Some(host) = &i.attached_terminal_backend
    {
        let _ = host.ring_bell(&i.attached_terminals[index].name, visible);
        return true;
    }
    if let Some(output) = super::winxtra::local_terminal(i, terminal)
        .and_then(|terminal| terminal.device_output.as_ref())
    {
        let _ = (output.ring_bell)(visible);
        return true;
    }
    false
}

/// The foreground frame on each attached terminal, independent of the
/// interpreter's transient selection during Lisp server callbacks.
pub fn foreground_frames(i: &Interp) -> impl Iterator<Item = (&str, &FrameRef)> {
    i.attached_terminals
        .iter()
        .filter_map(|tty| foreground_frame(i, tty).map(|frame| (tty.name.as_str(), frame)))
}

pub(crate) fn foreground_frame<'a>(i: &'a Interp, tty: &Terminal) -> Option<&'a FrameRef> {
    let id = *tty.frames.first()?;
    i.frames.iter().find(|frame| frame.borrow().id == id)
}

pub(crate) fn sync_sizes(i: &mut Interp) -> bool {
    let Some(host) = &i.attached_terminal_backend else {
        return false;
    };
    let mut resizes = Vec::new();
    for tty in &i.attached_terminals {
        let Some((width, height)) = host.size(&tty.name) else {
            continue;
        };
        for frame in i
            .frames
            .iter()
            .filter(|frame| tty.frames.contains(&frame.borrow().id))
        {
            resizes.push((frame.clone(), (width, height)));
        }
    }
    let mut changed = false;
    for (frame, size) in resizes {
        let live = !frame.borrow().dead;
        if live {
            changed |= tty_layout::sync_physical_size(i, &frame, size);
        }
    }
    changed
}

pub fn has_frame(i: &Interp, frame: &FrameRef) -> bool {
    frame_index(i, frame).is_some()
}

pub(crate) fn selected_id(i: &Interp) -> Option<usize> {
    index(i, &Value::Nil).map(|index| i.attached_terminals[index].id)
}

pub(crate) fn is_live(i: &Interp, id: usize) -> bool {
    i.attached_terminals.iter().any(|tty| tty.id == id)
}

pub(crate) fn take_quit(i: &Interp) -> bool {
    let Some(host) = &i.attached_terminal_backend else {
        return false;
    };
    let Some(id) = i
        .selected_frame
        .as_ref()
        .and_then(|frame| frame.try_borrow().ok())
        .map(|frame| frame.id)
    else {
        return false;
    };
    i.attached_terminals
        .iter()
        .find(|tty| tty.frames.contains(&id))
        .is_some_and(|tty| host.take_quit(&tty.name, i.minibuf_level > 0))
}
