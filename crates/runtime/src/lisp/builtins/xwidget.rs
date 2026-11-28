//! Lisp models for the native WebKit frontend.

use std::{collections::BTreeMap, rc::Rc};

use crate::frontend::xwidget::{
    XwidgetBackend, XwidgetKey, XwidgetNotice, XwidgetOperation as Op, XwidgetReply as Reply,
    XwidgetScriptValue, XwidgetSearch, XwidgetStatus,
};
use crate::lisp::value::{RecordKind, VecRef};
use crate::lisp::{Argv, EvalResult, Flow, Interp, Value};

use super::{S, arg};

// The typed record owns its Lisp values even after its native view is killed.
const ID: usize = 1;
const TITLE: usize = 2;
const BUFFER: usize = 3;
const WIDTH: usize = 4;
const HEIGHT: usize = 5;
const PLIST: usize = 6;
const QUERY: usize = 7;

#[derive(Default)]
pub(crate) struct Widgets {
    backend: Option<Rc<dyn XwidgetBackend>>,
    next_id: u64,
    next_callback: u64,
    models: BTreeMap<u64, Value>,
    views: BTreeMap<(u64, usize), Value>,
    callbacks: BTreeMap<u64, (u64, Value)>,
}

impl Widgets {
    pub(crate) fn roots(&self) -> impl Iterator<Item = &Value> {
        self.models
            .values()
            .chain(self.views.values())
            .chain(self.callbacks.values().map(|(_, function)| function))
    }
}

impl Interp {
    pub fn install_xwidget_backend(&mut self, backend: Rc<dyn XwidgetBackend>) -> EvalResult {
        self.xwidgets.backend = Some(backend);
        let public_list = self.q("xwidget-list");
        self.store_internal_value(public_list, Value::Nil);
        let views = self.q("xwidget-view-list");
        self.store_internal_value(views, Value::Nil);
        let provide = Value::Sym(self.q("provide"));
        let feature = Value::Sym(self.q("xwidget-internal"));
        self.apply(&provide, vec![feature])
    }
}

fn slots(value: &Value) -> Option<&VecRef> {
    match value {
        Value::Record(slots) if value.record_kind() == Some(RecordKind::Xwidget) => Some(slots),
        _ => None,
    }
}

pub(crate) fn is_xwidget_object(value: &Value) -> bool {
    matches!(
        value.record_kind(),
        Some(RecordKind::Xwidget | RecordKind::XwidgetView)
    )
}

fn widget(i: &mut Interp, value: &Value, live: bool) -> Result<VecRef, Flow> {
    let slots = slots(value).ok_or_else(|| i.wrong_type_mut("xwidgetp", value))?;
    if live && slots.borrow()[BUFFER].is_nil() {
        return Err(i.wrong_type_mut("xwidget-live-p", value));
    }
    Ok(slots.clone())
}

fn id(slots: &VecRef) -> u64 {
    slots.borrow()[ID].int().unwrap_or(0) as u64
}

fn request(i: &Interp, id: u64, operation: Op) -> Result<Reply, Flow> {
    i.xwidgets
        .backend
        .as_ref()
        .ok_or_else(|| i.error("Window system is not in use or not initialized"))?
        .request(id, operation)
        .map_err(|message| i.error(message))
}

fn set_model_list(i: &mut Interp) {
    let public_list = i.q("xwidget-list");
    i.store_internal_value(
        public_list,
        Value::list(i.xwidgets.models.values().rev().cloned().collect()),
    );
}

fn set_view_list(i: &mut Interp) {
    let public_list = i.q("xwidget-view-list");
    i.store_internal_value(
        public_list,
        Value::list(i.xwidgets.views.values().rev().cloned().collect()),
    );
}

fn dimension(i: &mut Interp, value: &Value) -> Result<u32, Flow> {
    let size = value
        .int()
        .filter(|&number| (0..=i32::MAX as i128).contains(&number));
    size.map(|size| size as u32)
        .ok_or_else(|| i.wrong_type_mut("wholenump", value))
}

fn integer(i: &mut Interp, value: &Value) -> Result<i128, Flow> {
    value
        .int()
        .ok_or_else(|| i.wrong_type_mut("fixnump", value))
}

fn string(i: &mut Interp, value: &Value) -> Result<String, Flow> {
    match value {
        Value::Str(value) => Ok(value.borrow().to_unicode_lossy()),
        _ => Err(i.wrong_type_mut("stringp", value)),
    }
}

fn make(i: &mut Interp, a: Argv) -> EvalResult {
    let kind = i
        .sym_id(&a[0])
        .ok_or_else(|| i.wrong_type_mut("symbolp", &a[0]))?;
    let width = dimension(i, &a[2])?;
    let height = dimension(i, &a[3])?;
    if kind != i.q("webkit") {
        return Err(i.error("Bad xwidget type"));
    }
    let related = match arg(&a, 6) {
        Value::Nil => None,
        value => Some(id(&widget(i, &value, true)?)),
    };
    let buffer = match arg(&a, 5) {
        Value::Nil => i
            .buffer_value(i.current_buffer)
            .ok_or_else(|| i.error("No current buffer"))?,
        buffer => {
            let get = Value::Sym(i.q("get-buffer-create"));
            i.apply(&get, vec![buffer])?
        }
    };
    let require = Value::Sym(i.q("require"));
    let library = Value::Sym(i.q("xwidget"));
    if i.xwidgets.backend.is_none() {
        return Err(i.error("Window system is not in use or not initialized"));
    }
    i.apply(&require, vec![library])?;
    i.xwidgets.next_id += 1;
    let id = i.xwidgets.next_id;
    request(
        i,
        id,
        Op::Create {
            width,
            height,
            related,
        },
    )?;
    let value = Value::record_with_kind(
        vec![
            Value::Sym(i.q("xwidget")),
            Value::Int(id.into()),
            a[1].clone(),
            buffer,
            Value::Int(width.into()),
            Value::Int(height.into()),
            Value::Nil,
            Value::t(),
        ],
        RecordKind::Xwidget,
    );
    i.xwidgets.models.insert(id, value.clone());
    set_model_list(i);
    Ok(value)
}

pub(crate) fn drop_buffer(i: &mut Interp, buffer: usize) {
    let widgets: Vec<_> = i
        .xwidgets
        .models
        .iter()
        .filter_map(|(&id, value)| {
            let model = slots(value)?.borrow();
            (i.buffer_id_of(&model[BUFFER]) == Some(buffer)).then_some(id)
        })
        .collect();
    if widgets.is_empty() {
        return;
    }
    for id in widgets {
        close_model(i, id);
    }
    set_model_list(i);
    set_view_list(i);
}

fn close_model(i: &mut Interp, id: u64) {
    if let Some(value) = i.xwidgets.models.remove(&id) {
        slots(&value).unwrap().borrow_mut()[BUFFER] = Value::Nil;
    }
    i.xwidgets.views.retain(|&(model, _), _| model != id);
    i.xwidgets.callbacks.retain(|_, (owner, _)| *owner != id);
    let _ = request(i, id, Op::Close);
}

fn kill(i: &mut Interp, a: Argv) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    close_model(i, id);
    set_model_list(i);
    set_view_list(i);
    Ok(Value::Nil)
}

/// On NS, WebKit owns cookie persistence. The cookies.txt option is GTK-only.
fn cookie_file(_: &mut Interp, _: Argv) -> EvalResult {
    Ok(Value::Nil)
}

pub(crate) fn prune_views(i: &mut Interp) {
    let len = i.xwidgets.views.len();
    i.xwidgets.views.retain(|_, view| {
        matches!(&view_slots(view).unwrap().borrow()[2], Value::Window(window) if !window.borrow().dead)
    });
    if i.xwidgets.views.len() != len {
        set_view_list(i);
    }
}

fn view_slots(value: &Value) -> Option<&VecRef> {
    match value {
        Value::Record(slots) if value.record_kind() == Some(RecordKind::XwidgetView) => Some(slots),
        _ => None,
    }
}

fn record_view(i: &mut Interp, widget: u64, window: usize, geometry: [i128; 6]) -> Option<Value> {
    let model = i.xwidgets.models.get(&widget)?.clone();
    let current_window = i.frames.iter().find_map(|frame| {
        frame
            .borrow()
            .windows
            .iter()
            .find(|value| {
                let value = value.borrow();
                value.id == window && !value.dead
            })
            .cloned()
    })?;
    let data = Value::vector(geometry.into_iter().map(Value::Int).collect());
    if let Some(existing) = i.xwidgets.views.get(&(widget, window)) {
        view_slots(existing).unwrap().borrow_mut()[3] = data;
        return Some(existing.clone());
    }
    let view_type = Value::Sym(i.q("xwidget-view"));
    let view = Value::record_with_kind(
        vec![view_type, model, Value::Window(current_window), data],
        RecordKind::XwidgetView,
    );
    i.xwidgets.views.insert((widget, window), view.clone());
    set_view_list(i);
    Some(view)
}

fn lookup_view(i: &mut Interp, a: Argv) -> EvalResult {
    let model = widget(i, &a[0], false)?;
    let widget = id(&model);
    if model.borrow()[BUFFER].is_nil() {
        return Ok(Value::Nil);
    }
    let window = crate::editor::win_live(i, &arg(&a, 1))?.borrow().id;
    if let Reply::View(Some(geometry)) = request(i, widget, Op::View(window))? {
        return Ok(record_view(i, widget, window, geometry).unwrap_or(Value::Nil));
    }
    Ok(i.xwidgets
        .views
        .get(&(widget, window))
        .cloned()
        .unwrap_or(Value::Nil))
}

fn view_info(i: &mut Interp, a: Argv) -> EvalResult {
    let view = view_slots(&a[0]).ok_or_else(|| i.wrong_type_mut("xwidget-view-p", &a[0]))?;
    let Value::Vec(data) = &view.borrow()[3] else {
        unreachable!();
    };
    Ok(Value::vector(data.borrow().clone()))
}

fn view_model(i: &mut Interp, a: Argv) -> EvalResult {
    let view = view_slots(&a[0]).ok_or_else(|| i.wrong_type_mut("xwidget-view-p", &a[0]))?;
    Ok(view.borrow()[1].clone())
}

fn view_window(i: &mut Interp, a: Argv) -> EvalResult {
    let view = view_slots(&a[0]).ok_or_else(|| i.wrong_type_mut("xwidget-view-p", &a[0]))?;
    Ok(view.borrow()[2].clone())
}

fn is_view(_: &mut Interp, a: Argv) -> EvalResult {
    Ok(Value::from_bool(view_slots(&a[0]).is_some()))
}

fn delete_view(i: &mut Interp, a: Argv) -> EvalResult {
    let view = view_slots(&a[0]).ok_or_else(|| i.wrong_type_mut("xwidget-view-p", &a[0]))?;
    let view = view.borrow();
    let widget = id(slots(&view[1]).unwrap());
    let Value::Window(window) = &view[2] else {
        unreachable!();
    };
    let window = window.borrow().id;
    if i.xwidgets
        .views
        .get(&(widget, window))
        .is_some_and(|live| super::eq_values(live, &a[0]))
    {
        request(i, widget, Op::DeleteView(window))?;
        i.xwidgets.views.remove(&(widget, window));
        set_view_list(i);
    }
    Ok(Value::Nil)
}

pub(crate) fn display_size(value: &Value) -> Option<(u64, usize, usize)> {
    let slots = slots(value)?.borrow();
    if slots[BUFFER].is_nil() {
        return None;
    }
    Some((
        slots[ID].int()? as u64,
        slots[WIDTH].int()? as usize,
        slots[HEIGHT].int()? as usize,
    ))
}

fn buffer_widgets(i: &mut Interp, a: Argv) -> EvalResult {
    if !matches!(a[0], Value::Nil | Value::Str(_) | Value::Buffer(_)) {
        return Err(i.wrong_type_mut("stringp", &a[0]));
    }
    let Some(id) = i.buffer_id_of(&a[0]) else {
        return Ok(Value::Nil);
    };
    Ok(Value::list(
        i.xwidgets
            .models
            .values()
            .filter(|model| i.buffer_id_of(&slots(model).unwrap().borrow()[BUFFER]) == Some(id))
            .cloned()
            .collect(),
    ))
}

fn buffer(i: &mut Interp, a: Argv) -> EvalResult {
    get(i, a, BUFFER, false)
}
fn plist(i: &mut Interp, a: Argv) -> EvalResult {
    get(i, a, PLIST, true)
}
fn query(i: &mut Interp, a: Argv) -> EvalResult {
    get(i, a, QUERY, true)
}

fn get(i: &mut Interp, a: Argv, field: usize, live: bool) -> EvalResult {
    Ok(widget(i, &a[0], live)?.borrow()[field].clone())
}

fn set_buffer(i: &mut Interp, a: Argv) -> EvalResult {
    let model = widget(i, &a[0], true)?;
    if !matches!(a[1], Value::Buffer(_)) {
        return Err(i.wrong_type_mut("bufferp", &a[1]));
    }
    model.borrow_mut()[BUFFER] = a[1].clone();
    Ok(Value::Nil)
}

fn set_plist(i: &mut Interp, a: Argv) -> EvalResult {
    let model = widget(i, &a[0], true)?;
    if !matches!(a[1], Value::Nil | Value::Cons(_)) {
        return Err(i.wrong_type_mut("listp", &a[1]));
    }
    model.borrow_mut()[PLIST] = a[1].clone();
    Ok(a[1].clone())
}

fn set_query(i: &mut Interp, a: Argv) -> EvalResult {
    widget(i, &a[0], true)?.borrow_mut()[QUERY] = Value::from_bool(a[1].truthy());
    Ok(a[1].clone())
}

fn info(i: &mut Interp, a: Argv) -> EvalResult {
    let model = widget(i, &a[0], true)?;
    let model = model.borrow();
    Ok(Value::vector(vec![
        Value::Sym(i.q("webkit")),
        model[TITLE].clone(),
        model[WIDTH].clone(),
        model[HEIGHT].clone(),
    ]))
}

fn size(i: &mut Interp, a: Argv) -> EvalResult {
    let model = widget(i, &a[0], true)?;
    let model = model.borrow();
    Ok(Value::list(vec![
        model[WIDTH].clone(),
        model[HEIGHT].clone(),
    ]))
}

fn resize(i: &mut Interp, a: Argv) -> EvalResult {
    let model = widget(i, &a[0], true)?;
    let width = dimension(i, &a[1])?;
    let height = dimension(i, &a[2])?;
    let mut model = model.borrow_mut();
    model[WIDTH] = Value::Int(width.into());
    model[HEIGHT] = Value::Int(height.into());
    Ok(Value::Nil)
}

fn is_widget(_: &mut Interp, a: Argv) -> EvalResult {
    Ok(Value::from_bool(slots(&a[0]).is_some()))
}

fn is_live(_: &mut Interp, a: Argv) -> EvalResult {
    Ok(Value::from_bool(
        slots(&a[0]).is_some_and(|model| !model.borrow()[BUFFER].is_nil()),
    ))
}

fn status(i: &mut Interp, a: &Argv) -> Result<XwidgetStatus, Flow> {
    let id = id(&widget(i, &a[0], true)?);
    match request(i, id, Op::Status)? {
        Reply::Status(status) => Ok(status),
        _ => Err(i.error("Invalid WebKit status response")),
    }
}

fn title(i: &mut Interp, a: Argv) -> EvalResult {
    Ok(Value::string(status(i, &a)?.title))
}
fn uri(i: &mut Interp, a: Argv) -> EvalResult {
    Ok(Value::string(status(i, &a)?.uri))
}
fn progress(i: &mut Interp, a: Argv) -> EvalResult {
    Ok(Value::float(status(i, &a)?.progress))
}

fn navigate(i: &mut Interp, a: Argv) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    let uri = string(i, &a[1])?;
    request(i, id, Op::Navigate(uri))?;
    Ok(Value::Nil)
}

fn history(i: &mut Interp, a: Argv) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    if let Ok(offset) = i32::try_from(integer(i, &a[1])?) {
        request(i, id, Op::History(offset))?;
    }
    Ok(Value::Nil)
}

fn history_list(i: &mut Interp, a: Argv) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    let limit = match arg(&a, 1) {
        Value::Nil => None,
        value => Some(dimension(i, &value)? as usize),
    };
    let Reply::History(items) = request(i, id, Op::HistoryList(limit))? else {
        return Err(i.error("Invalid WebKit history response"));
    };
    let mut before = Vec::new();
    let mut here = Value::Nil;
    let mut after = Vec::new();
    for (offset, title, uri) in items {
        let entry = Value::list(vec![
            Value::Int(offset.into()),
            Value::string(title),
            Value::string(uri),
        ]);
        match offset.cmp(&0) {
            std::cmp::Ordering::Less => before.push(entry),
            std::cmp::Ordering::Equal => here = entry,
            std::cmp::Ordering::Greater => after.push(entry),
        }
    }
    Ok(Value::list(vec![
        Value::list(before),
        here,
        Value::list(after),
    ]))
}

fn zoom(i: &mut Interp, a: Argv) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    if let Value::Float(value) = &a[1] {
        request(i, id, Op::Zoom(**value))?;
    }
    Ok(Value::Nil)
}

fn stop(i: &mut Interp, a: Argv) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    request(i, id, Op::Stop)?;
    Ok(Value::Nil)
}

fn search(i: &mut Interp, a: Argv) -> EvalResult {
    let query = string(i, &a[0])?;
    let id = id(&widget(i, &a[1], true)?);
    request(
        i,
        id,
        Op::Search(XwidgetSearch {
            query,
            case_insensitive: arg(&a, 2).truthy(),
            backwards: arg(&a, 3).truthy(),
            wrap: arg(&a, 4).truthy(),
        }),
    )?;
    Ok(Value::Nil)
}

fn search_next(i: &mut Interp, a: Argv) -> EvalResult {
    search_again(i, a, false)
}

fn search_previous(i: &mut Interp, a: Argv) -> EvalResult {
    search_again(i, a, true)
}

fn search_again(i: &mut Interp, a: Argv, backwards: bool) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    request(i, id, Op::SearchAgain { backwards })?;
    Ok(Value::Nil)
}

fn finish_search(i: &mut Interp, a: Argv) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    request(i, id, Op::FinishSearch)?;
    Ok(Value::Nil)
}

fn send_key(i: &mut Interp, a: Argv) -> EvalResult {
    use crate::editor::{
        CHAR_ALT, CHAR_CTL, CHAR_META, CHAR_MODIFIER_MASK, CHAR_SHIFT, CHAR_SUPER,
    };

    let widget = id(&widget(i, &a[0], true)?);
    let event = &a[1];
    let (key, modifiers) = if let Some(code) = event.int() {
        let character = u32::try_from(code & !CHAR_MODIFIER_MASK)
            .ok()
            .and_then(char::from_u32)
            .ok_or_else(|| i.error("Invalid character for WebKit"))?;
        (XwidgetKey::Character(character), code & CHAR_MODIFIER_MASK)
    } else if i.sym_id(event).is_some() {
        let modifiers = super::call_native_builtin(i, "event-modifiers", vec![event.clone()])?;
        let base = super::call_native_builtin(i, "event-basic-type", vec![event.clone()])?;
        let base = i
            .sym_id(&base)
            .filter(|_| !base.is_nil())
            .ok_or_else(|| i.error("Invalid key event for WebKit"))?;
        let mut modifiers = modifiers;
        let mut flags = 0;
        while let Value::Cons(cell) = modifiers {
            let cell = cell.borrow();
            if let Some(symbol) = i.sym_id(&cell.car) {
                flags |= match i.symbol_name(symbol).as_str() {
                    "alt" => CHAR_ALT,
                    "control" => CHAR_CTL,
                    "meta" => CHAR_META,
                    "shift" => CHAR_SHIFT,
                    "super" => CHAR_SUPER,
                    _ => 0,
                };
            }
            modifiers = cell.cdr.clone();
        }
        (XwidgetKey::Named(i.symbol_name(base)), flags)
    } else {
        return Err(i.error("Invalid key event for WebKit"));
    };
    request(i, widget, Op::Key { key, modifiers })?;
    Ok(Value::Nil)
}

fn evaluate(i: &mut Interp, a: Argv) -> EvalResult {
    let id = id(&widget(i, &a[0], true)?);
    let script = string(i, &a[1])?;
    let fun = arg(&a, 2);
    let callback = if fun.is_nil() {
        None
    } else if super::data::functionp_checked(i, &fun)? {
        i.xwidgets.next_callback += 1;
        let callback = i.xwidgets.next_callback;
        i.xwidgets.callbacks.insert(callback, (id, fun));
        Some(callback)
    } else {
        return Err(i.wrong_type_mut("invalid-function", &fun));
    };
    let reply = request(i, id, Op::Evaluate { script, callback });
    if !matches!(reply, Ok(Reply::Done))
        && let Some(callback) = callback
    {
        i.xwidgets.callbacks.remove(&callback);
    }
    if matches!(reply?, Reply::ScriptBlocked) {
        i.message("Javascript is blocked by 'CSP: sandbox'.");
    }
    Ok(Value::Nil)
}

fn script_value(value: XwidgetScriptValue) -> Value {
    use XwidgetScriptValue::*;
    match value {
        Nil => Value::Nil,
        Bool(value) => Value::from_bool(value),
        Integer(value) => Value::Int(value.into()),
        Float(value) => Value::float(value),
        String(value) => Value::string(value),
        Array(values) => Value::vector(values.into_iter().map(script_value).collect()),
        Object(pairs) => Value::vector(
            pairs
                .into_iter()
                .map(|(k, v)| Value::cons(Value::string(k), script_value(v)))
                .collect(),
        ),
    }
}

pub(crate) fn dispatch(i: &mut Interp, notice: XwidgetNotice) -> EvalResult {
    let (widget, kind, details) = match notice {
        XwidgetNotice::ViewPlaced {
            widget,
            window,
            geometry,
        } => {
            record_view(i, widget, window, geometry);
            return Ok(Value::Nil);
        }
        XwidgetNotice::LoadChanged { widget, stage } => {
            (widget, "load-changed", vec![Value::string(stage)])
        }
        XwidgetNotice::DownloadRequested {
            widget,
            uri,
            mime_type,
            filename,
        } => (
            widget,
            "download-callback",
            vec![
                Value::string(uri),
                Value::string(mime_type),
                Value::string(filename),
            ],
        ),
        XwidgetNotice::ScriptFinished {
            widget,
            callback,
            value,
        } => {
            let Some((owner, function)) = i.xwidgets.callbacks.remove(&callback) else {
                return Ok(Value::Nil);
            };
            let Some(value) = value.filter(|_| owner == widget) else {
                return Ok(Value::Nil);
            };
            (
                widget,
                "javascript-callback",
                vec![function, script_value(value)],
            )
        }
    };
    let Some(model) = i.xwidgets.models.get(&widget).cloned() else {
        return Ok(Value::Nil);
    };
    let event_type = Value::Sym(i.q("xwidget-event"));
    let key = Value::vector(vec![event_type.clone()]);
    let map = i.q("special-event-map");
    let lookup = Value::Sym(i.q("lookup-key"));
    let handler = i.apply(&lookup, vec![i.symbol_value(map), key])?;
    if handler.is_nil() {
        return Ok(Value::Nil);
    }
    let mut event = vec![event_type, Value::Sym(i.q(kind)), model];
    event.extend(details);
    let last = i.q("last-input-event");
    i.store_internal_value(last, Value::list(event));
    i.apply(&handler, vec![])
}

pub static SUBRS: &[crate::lisp::value::Subr] = &[
    S!("make-xwidget", 4, 7, make, "Make an xwidget of TYPE."),
    S!(
        "xwidgetp",
        1,
        1,
        is_widget,
        "Return t if OBJECT is an xwidget."
    ),
    S!(
        "xwidget-live-p",
        1,
        1,
        is_live,
        "Return t if OBJECT is a live xwidget."
    ),
    S!(
        "kill-xwidget",
        1,
        1,
        kill,
        "Kill XWIDGET and release its native resources."
    ),
    S!(
        "get-buffer-xwidgets",
        1,
        1,
        buffer_widgets,
        "Return xwidgets associated with BUFFER."
    ),
    S!(
        "xwidget-buffer",
        1,
        1,
        buffer,
        "Return the buffer of XWIDGET."
    ),
    S!(
        "set-xwidget-buffer",
        2,
        2,
        set_buffer,
        "Set XWIDGET's buffer to BUFFER."
    ),
    S!(
        "xwidget-plist",
        1,
        1,
        plist,
        "Return XWIDGET's property list."
    ),
    S!(
        "set-xwidget-plist",
        2,
        2,
        set_plist,
        "Replace XWIDGET's property list."
    ),
    S!(
        "xwidget-query-on-exit-flag",
        1,
        1,
        query,
        "Return XWIDGET's query-on-exit flag."
    ),
    S!(
        "set-xwidget-query-on-exit-flag",
        2,
        2,
        set_query,
        "Set XWIDGET's query-on-exit flag."
    ),
    S!(
        "xwidget-info",
        1,
        1,
        info,
        "Return XWIDGET's type, title and size."
    ),
    S!(
        "xwidget-size-request",
        1,
        1,
        size,
        "Return XWIDGET's desired size."
    ),
    S!("xwidget-resize", 3, 3, resize, "Resize XWIDGET."),
    S!(
        "xwidget-webkit-title",
        1,
        1,
        title,
        "Return the current title of XWIDGET."
    ),
    S!(
        "xwidget-webkit-uri",
        1,
        1,
        uri,
        "Return the current URL of XWIDGET."
    ),
    S!(
        "xwidget-webkit-estimated-load-progress",
        1,
        1,
        progress,
        "Return XWIDGET's estimated load progress."
    ),
    S!(
        "xwidget-webkit-goto-uri",
        2,
        2,
        navigate,
        "Load URI in XWIDGET."
    ),
    S!(
        "xwidget-webkit-goto-history",
        2,
        2,
        history,
        "Navigate XWIDGET's history."
    ),
    S!(
        "xwidget-webkit-back-forward-list",
        1,
        2,
        history_list,
        "Return XWIDGET's browsing history."
    ),
    S!(
        "xwidget-webkit-zoom",
        2,
        2,
        zoom,
        "Change XWIDGET's zoom factor."
    ),
    S!(
        "xwidget-webkit-stop-loading",
        1,
        1,
        stop,
        "Stop loading XWIDGET."
    ),
    S!(
        "xwidget-webkit-search",
        2,
        5,
        search,
        "Begin searching QUERY in XWIDGET."
    ),
    S!(
        "xwidget-webkit-next-result",
        1,
        1,
        search_next,
        "Find the next result in XWIDGET."
    ),
    S!(
        "xwidget-webkit-previous-result",
        1,
        1,
        search_previous,
        "Find the previous result in XWIDGET."
    ),
    S!(
        "xwidget-webkit-finish-search",
        1,
        1,
        finish_search,
        "Finish the search in XWIDGET."
    ),
    S!(
        "xwidget-perform-lispy-event",
        2,
        3,
        send_key,
        "Send a Lisp key event to XWIDGET."
    ),
    S!(
        "xwidget-webkit-set-cookie-storage-file",
        2,
        2,
        cookie_file,
        "Select the WebKit cookie storage file."
    ),
    S!(
        "xwidget-webkit-execute-script",
        2,
        3,
        evaluate,
        "Evaluate JavaScript in XWIDGET."
    ),
    S!(
        "xwidget-view-p",
        1,
        1,
        is_view,
        "Return t if OBJECT is an xwidget-view."
    ),
    S!(
        "xwidget-view-lookup",
        1,
        2,
        lookup_view,
        "Find the view for XWIDGET in WINDOW."
    ),
    S!(
        "xwidget-view-info",
        1,
        1,
        view_info,
        "Return the view position and clipping bounds."
    ),
    S!(
        "xwidget-view-model",
        1,
        1,
        view_model,
        "Return the model of XWIDGET-VIEW."
    ),
    S!(
        "xwidget-view-window",
        1,
        1,
        view_window,
        "Return the window of XWIDGET-VIEW."
    ),
    S!(
        "delete-xwidget-view",
        1,
        1,
        delete_view,
        "Delete XWIDGET-VIEW."
    ),
];
