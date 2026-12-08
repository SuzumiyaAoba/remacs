use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use super::graph::{Decoder, Encoder, Node, Ref, Result, decode_text, encode_text};
use super::runtime::Runtime;
use crate::buffer::{BufferSet, SharedText};
use crate::editor::{HorizontalScrollBarType, VerticalScrollBarType};
use crate::lisp::value::*;
use crate::lisp::{Interp, memory};

#[derive(Serialize, Deserialize)]
pub(super) struct Image {
    pub nodes: Vec<Node>,
    sources: super::sources::Sources,
    interned: Vec<Ref>,
    symbol_counters: (u64, u64),
    runtime: Runtime,
    buffers: Vec<Option<BufferData>>,
    texts: Vec<TextData>,
    buffer_order: Vec<usize>,
    buffer_counter: u64,
    undo_symbol: Ref,
    undo_inhibit: bool,
    current_buffer: usize,
    minibuffers: Vec<usize>,
    frames: Vec<Ref>,
    selected_frame: Option<Ref>,
    #[serde(default)]
    next_lisp_frame_id: Option<usize>,
    #[serde(default)]
    frame_selection: FrameSelectionData,
    frame_data: Vec<FrameData>,
    window_data: Vec<WindowData>,
    #[serde(default)]
    window_select_count: Option<u64>,
    main_thread: MainThreadData,
}

#[derive(Default, Serialize, Deserialize)]
struct FrameSelectionData {
    old: Option<Ref>,
    #[serde(default)]
    batch_initial_window: Option<Ref>,
    last_nonminibuffer: Option<Ref>,
    focus_redirects: Vec<(usize, Ref)>,
}

fn decode_frame(i: &mut Interp, decoder: &mut Decoder<'_>, reference: &Ref) -> Result<FrameRef> {
    match decoder.value(i, reference)? {
        Value::Frame(frame) => Ok(frame),
        _ => Err("Invalid frame reference in dump".to_owned()),
    }
}

#[derive(Serialize, Deserialize)]
struct MainThreadData {
    name: Option<Vec<u32>>,
    result: Option<Ref>,
    last_error: Option<Ref>,
    pending_signal: Option<(Ref, Ref)>,
}

#[derive(Serialize, Deserialize)]
struct TextData {
    text: Vec<u32>,
    gap: (usize, usize, u64, bool),
    intervals: Vec<(usize, usize, Vec<Ref>)>,
    ticks: [u64; 3],
    had_intervals: bool,
}

#[derive(Serialize, Deserialize)]
struct BufferData {
    id: usize,
    name: Vec<u32>,
    #[serde(default)]
    name_object: Option<Ref>,
    text: usize,
    #[serde(default)]
    auto_save_tick: u64,
    #[serde(default)]
    auto_save_length: i64,
    point: usize,
    last_window_start: usize,
    last_selected_window: Option<Ref>,
    mark: Option<Ref>,
    begv: usize,
    zv: usize,
    locals: Vec<(Ref, Ref)>,
    overlays: Vec<OverlayData>,
    file_name: Option<Vec<u32>>,
    undo_pt_before: Option<usize>,
    live: bool,
    base_buffer: Option<usize>,
    syntax_table: Option<Ref>,
    case_table: Option<Ref>,
    category_table: Option<Ref>,
    narrow_labels: Vec<(usize, usize, Ref)>,
    file_modtime_ns: String,
    file_modtime_size: String,
    #[serde(default)]
    visited_file_unchanged: bool,
    create_lockfiles: bool,
    suspended_mode: Option<Ref>,
    last_name: Option<Vec<u32>>,
    #[serde(default)]
    last_name_object: Option<Ref>,
    inhibit_buffer_hooks: bool,
}

#[derive(Serialize, Deserialize)]
struct OverlayData {
    start: usize,
    end: usize,
    plist: Ref,
    front_advance: bool,
    rear_advance: bool,
    evaporate: bool,
    handle: Ref,
}

fn initial_change_stamp() -> u64 {
    1
}

#[derive(Serialize, Deserialize)]
struct FrameData {
    id: usize,
    #[serde(default)]
    lisp_id: Option<usize>,
    name: Ref,
    #[serde(default)]
    explicit_name: bool,
    windows: Vec<Ref>,
    selected: Ref,
    minibuffer: Option<Ref>,
    root: Option<Ref>,
    menu_shift: bool,
    #[serde(default)]
    batch_resized: bool,
    #[serde(default)]
    batch_native_height: Option<usize>,
    #[serde(default)]
    batch_reported_size: Option<(usize, usize)>,
    #[serde(default)]
    batch_pixel_row_offsets: (i128, i128),
    #[serde(default)]
    batch_root_top: Option<usize>,
    text_margin: usize,
    width: usize,
    height: usize,
    old_selected: Option<Ref>,
    #[serde(default = "initial_change_stamp")]
    change_stamp: u64,
    #[serde(default)]
    change_window_count: usize,
    #[serde(default)]
    change_selected: Option<usize>,
    #[serde(default)]
    change_frame_selected: bool,
    #[serde(default)]
    change_size: Option<(usize, usize)>,
    #[serde(default)]
    change_pixel_size: Option<(usize, usize)>,
    #[serde(default)]
    window_state_change: bool,
    buffer_list: Vec<usize>,
    buried_buffer_list: Vec<usize>,
    #[serde(default)]
    face_attributes: Vec<(Ref, Ref)>,
    params: Ref,
    dead: bool,
}

fn frame_pixel_size_from_params(i: &Interp, params: &Value) -> (usize, usize) {
    let pixel = |name: &str| {
        i.q_soft(name)
            .map(|key| crate::lisp::eval::plist_get(params, key))
            .and_then(|value| value.int())
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(0)
    };
    (pixel("pixel-width"), pixel("pixel-height"))
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SavedCombinationLimit {
    Lisp(Ref),
    Legacy(bool),
}

#[derive(Serialize, Deserialize)]
struct WindowData {
    id: usize,
    buffer: usize,
    point: usize,
    start: usize,
    #[serde(default)]
    point_marker: Option<Ref>,
    #[serde(default)]
    start_marker: Option<Ref>,
    hscroll: usize,
    top: usize,
    height: usize,
    left: usize,
    width: usize,
    #[serde(default)]
    pixelwise_width_adjustment: Option<String>,
    #[serde(default)]
    pixelwise_height_adjustment: Option<String>,
    #[serde(default)]
    normal_size: Option<(f64, f64)>,
    dedicated: Ref,
    #[serde(default)]
    display_table: Option<Ref>,
    minibuffer: bool,
    params: Ref,
    margins: (usize, usize),
    #[serde(default)]
    fringes: Option<(Option<usize>, Option<usize>, bool, bool)>,
    suspend_hscroll: bool,
    #[serde(default)]
    suspend_vscroll: bool,
    old_point: usize,
    #[serde(default)]
    old_point_marker: Option<Ref>,
    min_hscroll: usize,
    #[serde(default)]
    scroll_bars: Option<(
        Option<usize>,
        VerticalScrollBarType,
        Option<usize>,
        HorizontalScrollBarType,
        bool,
    )>,
    use_time: u64,
    prev_buffers: Ref,
    next_buffers: Ref,
    horiz: Option<bool>,
    children: Vec<Ref>,
    parent: Option<Ref>,
    combination_limit: SavedCombinationLimit,
    dead: bool,
    new_total: String,
    new_pixel: String,
    new_normal: Ref,
    old_buffer: Ref,
    #[serde(default)]
    change_stamp: u64,
    #[serde(default)]
    change_frame: Option<usize>,
    #[serde(default)]
    change_clock: Option<u64>,
    #[serde(default)]
    change_size: Option<[usize; 5]>,
    #[serde(default)]
    old_pixel_size: Option<[usize; 4]>,
    cursor_type: Ref,
}

impl Image {
    pub fn relocate_bundled_sources(&mut self) -> Result<()> {
        let files = self.sources.relocate(&mut self.nodes)?;
        for buffer in self.buffers.iter_mut().flatten() {
            if let Some(file) = &mut buffer.file_name {
                if let Some(new) = files.get(file) {
                    *file = new.clone();
                    // This source was republished from identical, shipped
                    // bytes. Keep a stale or unknown saved timestamp intact.
                    if buffer.visited_file_unchanged
                        && let Ok(path) = decode_text(new).to_os_string()
                        && let Ok(metadata) = std::fs::metadata(path)
                        && let Ok(time) = metadata.modified()
                        && let crate::buffer::VisitedFileModtime::Recorded(ns) = time.into()
                    {
                        buffer.file_modtime_ns = if ns < 0 {
                            format!("recorded:{ns}")
                        } else {
                            ns.to_string()
                        };
                        buffer.file_modtime_size = metadata.len().to_string();
                    }
                }
            }
        }
        Ok(())
    }
    fn external<'a>(
        &self,
        values: &'a FxHashMap<String, Value>,
        reference: &Ref,
    ) -> Result<&'a Value> {
        let Ref::Object(id) = reference else {
            return Err("Invalid session object reference".into());
        };
        let Some(Node::External(name)) = self.nodes.get(*id as usize) else {
            return Err("Invalid external dump node".into());
        };
        values
            .get(name)
            .ok_or_else(|| format!("Missing session object {name}"))
    }

    pub fn restore(&self, i: &mut Interp) -> Result<()> {
        if self
            .buffers
            .get(self.current_buffer)
            .and_then(Option::as_ref)
            .is_none_or(|b| !b.live)
        {
            return Err("Invalid current buffer in portable dump".into());
        }
        let names: Vec<_> = self
            .buffers
            .iter()
            .map(|b| b.as_ref().map(|b| decode_text(&b.name)))
            .collect();
        i.buffers = BufferSet::prepare_dump_slots(&names);
        i.current_buffer = self.current_buffer;
        let mut externals = FxHashMap::default();
        for (id, buffer) in self.buffers.iter().enumerate() {
            if buffer.is_some() {
                externals.insert(
                    format!("buffer:{id}"),
                    Value::Buffer(i.buffers.get(id).ok_or("Missing prepared buffer")?),
                );
            }
        }
        externals.insert("main-thread".into(), Value::Thread(i.threads[0].clone()));
        for window in &self.window_data {
            let object = crate::editor::Window::new(window.buffer);
            object.borrow_mut().id = window.id;
            if externals
                .insert(format!("window:{}", window.id), Value::Window(object))
                .is_some()
            {
                return Err("Duplicate window ids in portable dump".into());
            }
        }
        for frame in &self.frame_data {
            let Value::Window(selected) = self.external(&externals, &frame.selected)? else {
                return Err("Invalid selected window in dump".into());
            };
            let object = crate::editor::Frame {
                id: frame.id,
                lisp_id: frame.lisp_id.unwrap_or(frame.id),
                pointer_visible: true,
                name: Value::string_ref(""),
                explicit_name: frame.explicit_name,
                windows: Vec::new(),
                selected: selected.clone(),
                minibuffer: None,
                root: None,
                menu_shift: frame.menu_shift,
                batch_resized: frame.batch_resized,
                batch_native_height: frame.batch_native_height,
                batch_reported_size: frame.batch_reported_size,
                batch_pixel_row_offsets: frame.batch_pixel_row_offsets,
                batch_root_top: frame.batch_root_top,
                text_margin: frame.text_margin,
                tty_layout: None,
                width: frame.width,
                height: frame.height,
                font_cell_size: None,
                ns_layout: None,
                old_selected: None,
                change_stamp: Rc::new(std::cell::Cell::new(frame.change_stamp)),
                change_window_count: frame.change_window_count,
                change_selected: frame.change_selected,
                change_frame_selected: frame.change_frame_selected,
                change_size: frame.change_size,
                change_pixel_size: frame.change_pixel_size,
                window_state_change: frame.window_state_change,
                buffer_list: frame.buffer_list.clone(),
                buried_buffer_list: frame.buried_buffer_list.clone(),
                face_attributes: Vec::new(),
                params: Value::Nil,
                dead: frame.dead,
            };
            if externals
                .insert(
                    format!("frame:{}", frame.id),
                    Value::Frame(memory::allocate(object, Value::Frame)),
                )
                .is_some()
            {
                return Err("Duplicate frame ids in portable dump".into());
            }
        }
        let mut decoder = Decoder::new(i, &self.nodes, &externals)?;
        let mut texts = Vec::new();
        for text in &self.texts {
            let intervals = text
                .intervals
                .iter()
                .map(|(a, b, p)| Ok((*a, *b, decoder.values(i, p)?)))
                .collect::<Result<_>>()?;
            texts.push(SharedText::from_dump(
                &decode_text(&text.text),
                intervals,
                text.ticks,
                text.had_intervals,
                text.gap,
            )?);
        }
        for (id, data) in self.buffers.iter().enumerate() {
            let Some(data) = data else {
                continue;
            };
            if data.id != id {
                return Err("Inconsistent buffer slot in portable dump".into());
            }
            let object = i.buffers.get(id).ok_or("Missing restored buffer")?;
            let text = texts
                .get(data.text)
                .ok_or("Invalid shared text id")?
                .clone();
            if data.live && (data.begv > data.point || data.point > data.zv || data.zv > text.len())
            {
                return Err("Invalid buffer bounds in portable dump".into());
            }
            let base_buffer = data
                .base_buffer
                .map(|id| {
                    i.buffers
                        .get(id)
                        .ok_or_else(|| "Invalid indirect base buffer".to_owned())
                })
                .transpose()?;
            let locals = data
                .locals
                .iter()
                .map(|(s, v)| Ok((decoder.symbol(s)?, decoder.value(i, v)?)))
                .collect::<Result<_>>()?;
            let overlays = data
                .overlays
                .iter()
                .map(|o| {
                    Ok(crate::buffer::Overlay {
                        start: o.start,
                        end: o.end,
                        buffer: None,
                        plist: decoder.value(i, &o.plist)?,
                        front_advance: o.front_advance,
                        rear_advance: o.rear_advance,
                        evaporate: o.evaporate,
                        handle: decoder.value(i, &o.handle)?,
                    })
                })
                .collect::<Result<_>>()?;
            let last_name = data.last_name_object.as_ref()
                .map(|reference| decoder.value(i, reference))
                .transpose()?
                .or_else(|| data.last_name.as_ref().map(|name| Value::string(decode_text(name))));
            let name_object = data.name_object.as_ref()
                .map(|reference| decoder.value(i, reference))
                .transpose()?;
            let last_selected_window = data
                .last_selected_window
                .as_ref()
                .map(|r| match decoder.value(i, r)? {
                    Value::Window(w) => Ok(Rc::downgrade(&w)),
                    _ => Err("Invalid buffer display window".to_owned()),
                })
                .transpose()?;
            let mark = data
                .mark
                .as_ref()
                .map(|r| match decoder.value(i, r)? {
                    Value::Marker(m) => Ok(m),
                    _ => Err("Invalid dumped buffer mark".to_owned()),
                })
                .transpose()?;
            let syntax_table = data
                .syntax_table
                .as_ref()
                .map(|r| decoder.value(i, r))
                .transpose()?;
            let case_table = data
                .case_table
                .as_ref()
                .map(|r| decoder.value(i, r))
                .transpose()?;
            let category_table = data
                .category_table
                .as_ref()
                .map(|r| decoder.value(i, r))
                .transpose()?;
            let narrow_labels = data
                .narrow_labels
                .iter()
                .map(|(a, b, v)| Ok((*a, *b, decoder.value(i, v)?)))
                .collect::<Result<_>>()?;
            let suspended_mode = data
                .suspended_mode
                .as_ref()
                .map(|r| decoder.value(i, r))
                .transpose()?;
            {
                let mut b = object.borrow_mut();
                b.name_object = name_object;
                b.text = text;
                b.auto_save_tick = data.auto_save_tick;
                b.auto_save_length = data.auto_save_length;
                b.point = data.point;
                b.begv = data.begv;
                b.zv = data.zv;
                b.last_window_start = data.last_window_start;
                b.last_selected_window = last_selected_window;
                b.mark = mark;
                b.locals = locals;
                b.overlays = overlays;
                b.file_name = data.file_name.as_ref().map(|s| decode_text(s));
                b.undo_pt_before = data.undo_pt_before;
                b.live = data.live;
                b.base_buffer = base_buffer;
                b.syntax_table = syntax_table;
                b.case_table = case_table;
                b.category_table = category_table;
                b.narrow_labels = narrow_labels;
                use crate::buffer::VisitedFileModtime;
                b.file_modtime = match data.file_modtime_ns.as_str() {
                    "-2" => VisitedFileModtime::Unknown,
                    "-1" => VisitedFileModtime::Missing,
                    time => VisitedFileModtime::Recorded(
                        time.strip_prefix("recorded:").unwrap_or(time)
                            .parse().map_err(|_| "Invalid dumped file timestamp")?,
                    ),
                };
                b.file_modtime_size = data
                    .file_modtime_size
                    .parse()
                    .map_err(|_| "Invalid dumped file size")?;
                b.file_lock_name = None;
                b.create_lockfiles = data.create_lockfiles;
                b.suspended_mode = suspended_mode;
                b.last_name = last_name;
                b.inhibit_buffer_hooks = data.inhibit_buffer_hooks;
            }
            object.borrow().text.add_viewer(&object);
        }
        let window = |i: &mut Interp, d: &mut Decoder<'_>, r: &Ref| -> Result<WindowRef> {
            match d.value(i, r)? {
                Value::Window(w) => Ok(w),
                _ => Err("Invalid window reference in dump".into()),
            }
        };
        for data in &self.window_data {
            let Value::Window(object) = externals
                .get(&format!("window:{}", data.id))
                .ok_or("Missing restored window")?
            else {
                return Err("Invalid window object".into());
            };
            let dedicated = decoder.value(i, &data.dedicated)?;
            let params = decoder.value(i, &data.params)?;
            let display_table = match &data.display_table {
                Some(reference) => decoder.value(i, reference)?,
                None => crate::lisp::eval::plist_get(&params, i.q("display-table")),
            };
            let combination_limit = match &data.combination_limit {
                SavedCombinationLimit::Lisp(reference) => decoder.value(i, reference)?,
                SavedCombinationLimit::Legacy(flag) => Value::from_bool(*flag),
            };
            let prev_buffers = decoder.value(i, &data.prev_buffers)?;
            let next_buffers = decoder.value(i, &data.next_buffers)?;
            let children = data
                .children
                .iter()
                .map(|r| window(i, &mut decoder, r))
                .collect::<Result<_>>()?;
            let parent = data
                .parent
                .as_ref()
                .map(|r| Ok::<_, String>(Rc::downgrade(&window(i, &mut decoder, r)?)))
                .transpose()?;
            let new_normal = decoder.value(i, &data.new_normal)?;
            let old_buffer = decoder.value(i, &data.old_buffer)?;
            let cursor_type = decoder.value(i, &data.cursor_type)?;
            let old_point_marker = data
                .old_point_marker
                .as_ref()
                .map(|marker| decoder.value(i, marker))
                .transpose()?
                .unwrap_or(Value::Nil);
            let mut position_marker = |reference: &Option<Ref>| {
                reference.as_ref().map(|reference| {
                    match decoder.value(i, reference)? {
                        Value::Marker(marker) => Ok(marker),
                        _ => Err("Invalid window position marker in dump".to_owned()),
                    }
                }).transpose()
            };
            let point_marker = position_marker(&data.point_marker)?;
            let start_marker = position_marker(&data.start_marker)?;
            let mut w = object.borrow_mut();
            w.buffer = data.buffer;
            if let Some(marker) = point_marker {
                w.point_marker = marker;
            }
            if let Some(marker) = start_marker {
                w.start_marker = marker;
            }
            w.set_point(data.point);
            w.set_start(data.start);
            w.hscroll = data.hscroll;
            w.top = data.top;
            w.height = data.height;
            w.left = data.left;
            w.width = data.width;
            w.pixelwise_width_adjustment = data
                .pixelwise_width_adjustment
                .as_deref()
                .unwrap_or("0")
                .parse()
                .map_err(|_| "Invalid dumped window pixel width adjustment")?;
            w.pixelwise_height_adjustment = data
                .pixelwise_height_adjustment
                .as_deref()
                .unwrap_or("0")
                .parse()
                .map_err(|_| "Invalid dumped window pixel height adjustment")?;
            w.dedicated = dedicated;
            w.display_table = display_table;
            w.minibuffer = data.minibuffer;
            w.params = params;
            w.margins = data.margins;
            w.fringes = data.fringes;
            w.suspend_hscroll = data.suspend_hscroll;
            w.suspend_vscroll = data.suspend_vscroll;
            w.old_point = data.old_point;
            w.old_point_marker = old_point_marker;
            w.min_hscroll = data.min_hscroll;
            w.scroll_bars = data.scroll_bars;
            w.use_time = data.use_time;
            w.prev_buffers = prev_buffers;
            w.next_buffers = next_buffers;
            w.horiz = data.horiz;
            w.children = children;
            w.parent = parent;
            w.combination_limit = combination_limit;
            w.dead = data.dead;
            w.new_total = data
                .new_total
                .parse()
                .map_err(|_| "Invalid dumped window size")?;
            w.new_pixel = data
                .new_pixel
                .parse()
                .map_err(|_| "Invalid dumped pixel size")?;
            w.new_normal = new_normal;
            w.normal_size = data.normal_size.unwrap_or((1.0, 1.0));
            w.old_buffer = old_buffer;
            w.change_stamp = data.change_stamp;
            w.change_frame = data.change_frame;
            w.change_clock = data
                .change_clock
                .map(|stamp| Rc::new(std::cell::Cell::new(stamp)));
            w.change_size = data.change_size;
            w.old_pixel_size = data.old_pixel_size;
            w.cursor_type = cursor_type;
        }
        // Older images have only integer geometry; recover their
        // fractions after all parent and child rectangles are restored.
        for data in &self.window_data {
            if data.old_point_marker.is_none() && !data.dead && data.horiz.is_none() {
                if let Some(Value::Window(window)) = externals.get(&format!("window:{}", data.id)) {
                    crate::editor::set_window_old_point(
                        i,
                        &mut window.borrow_mut(),
                        data.old_point,
                    );
                }
            }
            if data.normal_size.is_none() {
                if let Some(Value::Window(window)) = externals.get(&format!("window:{}", data.id)) {
                    crate::editor::update_window_normal_size(window, false);
                    crate::editor::update_window_normal_size(window, true);
                }
            }
        }
        for data in &self.frame_data {
            let Value::Frame(object) = externals
                .get(&format!("frame:{}", data.id))
                .ok_or("Missing restored frame")?
            else {
                return Err("Invalid frame object".into());
            };
            let Value::Str(name) = decoder.value(i, &data.name)? else {
                return Err("Invalid dumped frame name".into());
            };
            let windows = data
                .windows
                .iter()
                .map(|r| window(i, &mut decoder, r))
                .collect::<Result<_>>()?;
            let selected = window(i, &mut decoder, &data.selected)?;
            let minibuffer = data
                .minibuffer
                .as_ref()
                .map(|r| window(i, &mut decoder, r))
                .transpose()?;
            let root = data
                .root
                .as_ref()
                .map(|r| window(i, &mut decoder, r))
                .transpose()?;
            let old_selected = data
                .old_selected
                .as_ref()
                .map(|r| window(i, &mut decoder, r))
                .transpose()?;
            let face_attributes = data
                .face_attributes
                .iter()
                .map(|(face, attrs)| Ok((decoder.symbol(face)?, decoder.value(i, attrs)?)))
                .collect::<Result<Vec<_>>>()?;
            let params = decoder.value(i, &data.params)?;
            let pixel_size = frame_pixel_size_from_params(i, &params);
            let mut f = object.borrow_mut();
            f.name = name;
            f.windows = windows;
            f.selected = selected;
            f.minibuffer = minibuffer;
            f.root = root;
            f.old_selected = old_selected;
            f.change_stamp.set(data.change_stamp);
            f.change_window_count = data.change_window_count;
            f.change_selected = data.change_selected;
            f.change_frame_selected = data.change_frame_selected;
            f.change_size = data.change_size;
            f.change_pixel_size = data.change_pixel_size.or(Some(pixel_size));
            f.window_state_change = data.window_state_change;
            f.face_attributes = face_attributes;
            f.params = params;
        }
        for data in &self.window_data {
            if let Some(frame) = data.change_frame {
                if let (Some(Value::Window(window)), Some(Value::Frame(frame))) = (
                    externals.get(&format!("window:{}", data.id)),
                    externals.get(&format!("frame:{}", frame)),
                ) {
                    window.borrow_mut().change_clock = Some(frame.borrow().change_stamp.clone());
                }
            }
        }
        self.runtime.restore(i, &mut decoder)?;
        decoder.finish(i)?;
        let interned = self
            .interned
            .iter()
            .map(|r| decoder.symbol(r))
            .collect::<Result<Vec<_>>>()?;
        i.obarray.restore_dump_membership(
            &interned,
            &decoder.symbol_ids(),
            self.symbol_counters,
        )?;
        let undo = decoder.symbol(&self.undo_symbol)?;
        i.buffers.finish_dump_registry(
            self.buffer_order.clone(),
            self.buffer_counter,
            undo,
            self.undo_inhibit,
        )?;
        i.minibuf_list = self.minibuffers.clone();
        i.frames = self
            .frames
            .iter()
            .map(|r| match decoder.value(i, r)? {
                Value::Frame(f) => Ok(f),
                _ => Err("Invalid frame list in dump".to_owned()),
            })
            .collect::<Result<_>>()?;
        for frame in &i.frames {
            crate::editor::register_frame_windows(i, frame);
        }
        i.selected_frame = self
            .selected_frame
            .as_ref()
            .map(|r| decode_frame(i, &mut decoder, r))
            .transpose()?;
        i.next_lisp_frame_id = self.next_lisp_frame_id.unwrap_or_else(|| {
            let live_max = self.frame_data.iter().map(|frame| frame.lisp_id.unwrap_or(frame.id)).max();
            let deleted_frames = i.q_soft("undelete-frame--deleted-frames")
                .and_then(|symbol| i.symbol_value(symbol).list_to_vec().ok())
                .unwrap_or_default();
            let deleted_max = deleted_frames.iter()
                .filter_map(|entry| entry.list_to_vec().ok())
                .filter_map(|entry| entry.get(3).and_then(crate::editor::requested_lisp_frame_id))
                .max();
            live_max.into_iter().chain(deleted_max).max().unwrap_or(0).saturating_add(1)
        });
        i.old_selected_frame = self.frame_selection.old.as_ref()
            .map(|r| decode_frame(i, &mut decoder, r))
            .transpose()?.or_else(|| i.selected_frame.clone());
        i.batch_initial_window = self.frame_selection.batch_initial_window.as_ref()
            .map(|reference| match decoder.value(i, reference)? {
                Value::Window(window) => Ok(window),
                _ => Err("Invalid initial batch window in dump".to_owned()),
            })
            .transpose()?
            .or_else(|| i.noninteractive.then(|| i.frames.first()).flatten()
                .map(|frame| frame.borrow().selected.clone()));
        i.last_nonminibuffer_frame = self.frame_selection.last_nonminibuffer.as_ref()
            .map(|r| decode_frame(i, &mut decoder, r))
            .transpose()?.or_else(|| {
                i.selected_frame.iter().chain(i.frames.iter())
                    .find(|frame| !frame.borrow().minibuffer_only()).cloned()
            });
        i.frame_focus_redirects = self.frame_selection.focus_redirects.iter()
            .map(|(source, target)| Ok((*source, decode_frame(i, &mut decoder, target)?)))
            .collect::<Result<_>>()?;
        // Old session images did not retain the owning frame of a window.
        for frame in &i.frames {
            let id = frame.borrow().id;
            for window in crate::editor::changes::frame_windows(frame) {
                window.borrow_mut().change_frame.get_or_insert(id);
                window.borrow_mut().change_clock = Some(frame.borrow().change_stamp.clone());
            }
        }
        i.window_select_count = self.window_select_count.unwrap_or_else(|| {
            self.window_data
                .iter()
                .map(|window| window.use_time)
                .max()
                .unwrap_or(0)
        });
        let result = self
            .main_thread
            .result
            .as_ref()
            .map(|r| decoder.value(i, r))
            .transpose()?;
        let last_error = self
            .main_thread
            .last_error
            .as_ref()
            .map(|r| decoder.value(i, r))
            .transpose()?;
        let pending = self
            .main_thread
            .pending_signal
            .as_ref()
            .map(|(a, b)| Ok::<_, String>((decoder.value(i, a)?, decoder.value(i, b)?)))
            .transpose()?;
        {
            let mut t = i.threads[0].borrow_mut();
            t.name = self.main_thread.name.as_ref().map(|s| decode_text(s));
            t.result = result;
            t.last_error = last_error;
            t.pending_signal = pending;
        }
        // Re-establish weak marker chains after shared text has been installed.
        for (index, node) in self.nodes.iter().enumerate() {
            if let Node::Marker {
                buffer: Some(id), ..
            } = node
            {
                let buffer = i.buffers.get(*id).ok_or("Invalid marker buffer in dump")?;
                let Value::Marker(marker) = decoder.value(i, &Ref::Object(index as u32))? else {
                    return Err("Invalid restored marker".into());
                };
                buffer.borrow_mut().register_marker(&marker);
            }
        }
        crate::editor::reserve_dump_ids(
            self.window_data.iter().map(|w| w.id).max().unwrap_or(0),
            self.frame_data.iter().map(|f| f.id).max().unwrap_or(0),
        );
        Ok(())
    }

    pub fn capture(i: &Interp) -> Result<Self> {
        if i.treesit.has_dump_resources() {
            return Err("Cannot dump active tree-sitter objects".into());
        }
        if i.filenotify.has_dump_resources() {
            return Err("Cannot dump active file notification watches".into());
        }
        if !i.dbus.buses.is_empty() || !i.dbus.fds.is_empty() {
            return Err("Cannot dump active D-Bus connections".into());
        }
        if i.processes.iter().any(|p| !p.borrow().dead) {
            return Err("Cannot dump process objects".into());
        }
        if i.minibuf_level != 0 {
            return Err("Cannot dump an active minibuffer read".into());
        }
        let mut encoder = Encoder::new(i);
        let main = i.threads.first().ok_or("Missing main Lisp thread")?;
        encoder.external(&Value::Thread(main.clone()), "main-thread".into())?;
        let mut interned = Vec::new();
        for id in 0..i.obarray.len() as SymId {
            if i.obarray.is_core_symbol(id) || i.obarray.is_initial_symbol(id) {
                let reference = encoder.symbol(id)?;
                if i.obarray.is_initial_symbol(id) {
                    interned.push(reference);
                }
            }
        }
        let mut runtime = Runtime::capture(i, &mut encoder)?;
        let (buffers, buffer_order, buffer_counter, undo_symbol, undo_inhibit) =
            i.buffers.dump_registry();
        let mut texts = Vec::new();
        let mut text_ids = FxHashMap::default();
        let mut buffer_data = Vec::with_capacity(buffers.len());
        for buffer in buffers {
            buffer_data.push(
                buffer
                    .as_ref()
                    .map(|buffer| Self::buffer(buffer, &mut encoder, &mut texts, &mut text_ids))
                    .transpose()?,
            );
        }
        let frames = i
            .frames
            .iter()
            .map(|f| encoder.value(&Value::Frame(f.clone())))
            .collect::<Result<_>>()?;
        let selected_frame = i
            .selected_frame
            .as_ref()
            .map(|f| encoder.value(&Value::Frame(f.clone())))
            .transpose()?;
        let frame_selection = FrameSelectionData {
            old: i.old_selected_frame.as_ref()
                .map(|frame| encoder.value(&Value::Frame(frame.clone()))).transpose()?,
            batch_initial_window: i.batch_initial_window.as_ref()
                .map(|window| encoder.value(&Value::Window(window.clone()))).transpose()?,
            last_nonminibuffer: i.last_nonminibuffer_frame.as_ref()
                .map(|frame| encoder.value(&Value::Frame(frame.clone()))).transpose()?,
            focus_redirects: i.frame_focus_redirects.iter()
                .map(|(source, target)| Ok((*source, encoder.value(&Value::Frame(target.clone()))?)))
                .collect::<Result<_>>()?,
        };
        let main = main.borrow();
        let main_thread = MainThreadData {
            name: main.name.as_deref().map(encode_text),
            result: main.result.as_ref().map(|v| encoder.value(v)).transpose()?,
            last_error: main
                .last_error
                .as_ref()
                .map(|v| encoder.value(v))
                .transpose()?,
            pending_signal: main
                .pending_signal
                .as_ref()
                .map(|(a, b)| Ok::<_, String>((encoder.value(a)?, encoder.value(b)?)))
                .transpose()?,
        };
        let undo_symbol = encoder.symbol(undo_symbol)?;
        let mut frame_data = Vec::new();
        let mut window_data = Vec::new();
        let mut seen = FxHashSet::default();
        loop {
            runtime.capture_weak(i, &mut encoder)?;
            encoder.drain()?;
            let pending: Vec<_> = encoder
                .external_objects()
                .into_iter()
                .filter(|(name, _)| !seen.contains(name))
                .collect();
            if pending.is_empty() {
                break;
            }
            for (name, value) in pending {
                seen.insert(name);
                match value {
                    Value::Frame(frame) => frame_data.push(Self::frame(&frame, &mut encoder)?),
                    Value::Window(window) => window_data.push(Self::window(&window, &mut encoder)?),
                    Value::Buffer(buffer) => {
                        let id = buffer.borrow().id;
                        let Some(slot) = buffer_data.get_mut(id) else {
                            return Err("Buffer outside its session registry".into());
                        };
                        if slot.is_none() {
                            if buffer.borrow().live {
                                return Err("Live buffer missing from its session registry".into());
                            }
                            *slot = Some(Self::buffer(&buffer, &mut encoder, &mut texts, &mut text_ids)?);
                        }
                    }
                    Value::Thread(thread) if Rc::ptr_eq(&thread, &i.threads[0]) => {}
                    _ => return Err("Cannot dump this external runtime object".into()),
                }
            }
        }
        let sources = super::sources::Sources::capture(i, &mut encoder)?;
        let nodes = encoder.finish()?;
        Ok(Self {
            nodes,
            sources,
            interned,
            symbol_counters: i.obarray.dump_counters(),
            runtime,
            buffers: buffer_data,
            texts,
            buffer_order,
            buffer_counter,
            undo_symbol,
            undo_inhibit,
            current_buffer: i.current_buffer,
            minibuffers: i.minibuf_list.clone(),
            frames,
            selected_frame,
            next_lisp_frame_id: Some(i.next_lisp_frame_id),
            frame_selection,
            frame_data,
            window_data,
            window_select_count: Some(i.window_select_count),
            main_thread,
        })
    }

    fn buffer(
        buffer: &BufferRef,
        e: &mut Encoder<'_>,
        texts: &mut Vec<TextData>,
        ids: &mut FxHashMap<usize, usize>,
    ) -> Result<BufferData> {
        let b = buffer.borrow();
        if b.overlays.iter().any(|o| o.buffer.is_some()) {
            return Err("dumping overlays is not yet implemented".into());
        }
        let text = if let Some(id) = ids.get(&b.text.dump_identity()) {
            *id
        } else {
            let id = texts.len();
            ids.insert(b.text.dump_identity(), id);
            let intervals = b
                .text
                .props
                .borrow()
                .intervals()
                .iter()
                .map(|(a, b, p)| Ok((*a, *b, e.values(p)?)))
                .collect::<Result<_>>()?;
            texts.push(TextData {
                text: encode_text(&b.text.text()),
                gap: b.text.dump_gap(),
                intervals,
                ticks: [
                    b.text.mod_tick.get(),
                    b.text.chars_mod_tick.get(),
                    b.text.save_tick.get(),
                ],
                had_intervals: b.text.had_intervals.get(),
            });
            id
        };
        let optional =
            |e: &mut Encoder<'_>, v: &Option<Value>| v.as_ref().map(|v| e.value(v)).transpose();
        let visited_file_unchanged =
            if let crate::buffer::VisitedFileModtime::Recorded(_) = b.file_modtime
                && let Some(name) = &b.file_name
                && let Ok(path) = name.to_os_string()
                && let Ok(metadata) = std::fs::metadata(path)
                && let Ok(time) = metadata.modified()
            {
                b.file_modtime == time.into()
                && (b.file_modtime_size < 0 || b.file_modtime_size == i128::from(metadata.len()))
            } else {
                false
            };
        Ok(BufferData {
            id: b.id,
            name: encode_text(&b.name),
            name_object: optional(e, &b.name_object)?,
            text,
            auto_save_tick: b.auto_save_tick,
            auto_save_length: b.auto_save_length,
            point: b.point,
            last_window_start: b.last_window_start,
            last_selected_window: b
                .last_selected_window
                .as_ref()
                .and_then(|w| w.upgrade())
                .map(|w| e.value(&Value::Window(w)))
                .transpose()?,
            mark: b
                .mark
                .as_ref()
                .map(|m| e.value(&Value::Marker(m.clone())))
                .transpose()?,
            begv: b.begv,
            zv: b.zv,
            locals: b
                .locals
                .iter()
                .map(|(s, v)| Ok((e.symbol(*s)?, e.value(v)?)))
                .collect::<Result<_>>()?,
            overlays: b
                .overlays
                .iter()
                .map(|o| {
                    Ok(OverlayData {
                        start: o.start,
                        end: o.end,
                        plist: e.value(&o.plist)?,
                        front_advance: o.front_advance,
                        rear_advance: o.rear_advance,
                        evaporate: o.evaporate,
                        handle: e.value(&o.handle)?,
                    })
                })
                .collect::<Result<_>>()?,
            file_name: b.file_name.as_deref().map(encode_text),
            undo_pt_before: b.undo_pt_before,
            live: b.live,
            base_buffer: b.base_buffer.as_ref().map(|b| b.borrow().id),
            syntax_table: optional(e, &b.syntax_table)?,
            case_table: optional(e, &b.case_table)?,
            category_table: optional(e, &b.category_table)?,
            narrow_labels: b
                .narrow_labels
                .iter()
                .map(|(a, b, v)| Ok((*a, *b, e.value(v)?)))
                .collect::<Result<_>>()?,
            file_modtime_ns: match b.file_modtime {
                crate::buffer::VisitedFileModtime::Unknown => "-2".to_owned(),
                crate::buffer::VisitedFileModtime::Missing => "-1".to_owned(),
                crate::buffer::VisitedFileModtime::Recorded(ns) if ns < 0 => format!("recorded:{ns}"),
                crate::buffer::VisitedFileModtime::Recorded(ns) => ns.to_string(),
            },
            file_modtime_size: b.file_modtime_size.to_string(),
            visited_file_unchanged,
            create_lockfiles: b.create_lockfiles,
            suspended_mode: optional(e, &b.suspended_mode)?,
            last_name: None,
            last_name_object: optional(e, &b.last_name)?,
            inhibit_buffer_hooks: b.inhibit_buffer_hooks,
        })
    }

    fn frame(frame: &FrameRef, e: &mut Encoder<'_>) -> Result<FrameData> {
        let f = frame.borrow();
        let window = |e: &mut Encoder<'_>, w: &WindowRef| e.value(&Value::Window(w.clone()));
        Ok(FrameData {
            id: f.id,
            lisp_id: Some(f.lisp_id),
            name: e.value(&Value::Str(f.name.clone()))?,
            explicit_name: f.explicit_name,
            windows: f
                .windows
                .iter()
                .map(|w| window(e, w))
                .collect::<Result<_>>()?,
            selected: window(e, &f.selected)?,
            minibuffer: f.minibuffer.as_ref().map(|w| window(e, w)).transpose()?,
            root: f.root.as_ref().map(|w| window(e, w)).transpose()?,
            menu_shift: f.menu_shift,
            batch_resized: f.batch_resized,
            batch_native_height: f.batch_native_height,
            batch_reported_size: f.batch_reported_size,
            batch_pixel_row_offsets: f.batch_pixel_row_offsets,
            batch_root_top: f.batch_root_top,
            text_margin: f.text_margin,
            width: f.width,
            height: f.height,
            old_selected: f.old_selected.as_ref().map(|w| window(e, w)).transpose()?,
            change_stamp: f.change_stamp.get(),
            change_window_count: f.change_window_count,
            change_selected: f.change_selected,
            change_frame_selected: f.change_frame_selected,
            change_size: f.change_size,
            change_pixel_size: f.change_pixel_size,
            window_state_change: f.window_state_change,
            buffer_list: f.buffer_list.clone(),
            buried_buffer_list: f.buried_buffer_list.clone(),
            face_attributes: f
                .face_attributes
                .iter()
                .map(|(face, attrs)| Ok((e.value(&Value::Sym(*face))?, e.value(attrs)?)))
                .collect::<Result<_>>()?,
            params: e.value(&f.params)?,
            dead: f.dead,
        })
    }
    fn window(window: &WindowRef, e: &mut Encoder<'_>) -> Result<WindowData> {
        let w = window.borrow();
        Ok(WindowData {
            id: w.id,
            buffer: w.buffer,
            point: w.point(),
            start: w.start(),
            point_marker: Some(e.value(&Value::Marker(w.point_marker.clone()))?),
            start_marker: Some(e.value(&Value::Marker(w.start_marker.clone()))?),
            hscroll: w.hscroll,
            top: w.top,
            height: w.height,
            left: w.left,
            width: w.width,
            pixelwise_width_adjustment: Some(w.pixelwise_width_adjustment.to_string()),
            pixelwise_height_adjustment: Some(w.pixelwise_height_adjustment.to_string()),
            normal_size: Some(w.normal_size),
            dedicated: e.value(&w.dedicated)?,
            display_table: Some(e.value(&w.display_table)?),
            minibuffer: w.minibuffer,
            params: e.value(&w.params)?,
            margins: w.margins,
            fringes: w.fringes,
            suspend_hscroll: w.suspend_hscroll,
            suspend_vscroll: w.suspend_vscroll,
            old_point: w.old_point_position(),
            old_point_marker: if w.old_point_marker.is_nil() {
                None
            } else {
                Some(e.value(&w.old_point_marker)?)
            },
            min_hscroll: w.min_hscroll,
            scroll_bars: w.scroll_bars,
            use_time: w.use_time,
            prev_buffers: e.value(&w.prev_buffers)?,
            next_buffers: e.value(&w.next_buffers)?,
            horiz: w.horiz,
            children: w
                .children
                .iter()
                .map(|w| e.value(&Value::Window(w.clone())))
                .collect::<Result<_>>()?,
            parent: w
                .parent
                .as_ref()
                .and_then(|w| w.upgrade())
                .map(|w| e.value(&Value::Window(w)))
                .transpose()?,
            combination_limit: SavedCombinationLimit::Lisp(e.value(&w.combination_limit)?),
            dead: w.dead,
            new_total: w.new_total.to_string(),
            new_pixel: w.new_pixel.to_string(),
            new_normal: e.value(&w.new_normal)?,
            old_buffer: e.value(&w.old_buffer)?,
            change_stamp: w.change_stamp,
            change_frame: w.change_frame,
            change_clock: w.change_clock.as_ref().map(|clock| clock.get()),
            change_size: w.change_size,
            old_pixel_size: w.old_pixel_size,
            cursor_type: e.value(&w.cursor_type)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_selection_and_focus_redirection_survive_an_image() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let mut source = Interp::new();
                let initial = source.selected_frame.clone().unwrap();
                source.noninteractive = false;
                let Value::Frame(target) = source.eval_str("(make-frame)").unwrap() else {
                    panic!("make-frame did not create a frame");
                };
                let initial_id = initial.borrow().id;
                let target_id = target.borrow().id;
                let lisp_id = target.borrow().lisp_id;
                let next_lisp_id = source.next_lisp_frame_id;
                let redirect = Value::Sym(source.q("redirect-frame-focus"));
                source.apply(&redirect, vec![Value::Frame(initial.clone()), Value::Frame(target.clone())]).unwrap();
                let select = Value::Sym(source.q("select-frame"));
                source.apply(&select, vec![Value::Frame(target)]).unwrap();

                let bytes = serde_json::to_vec(&Image::capture(&source).unwrap()).unwrap();
                drop(source);
                let image: Image = serde_json::from_slice(&bytes).unwrap();
                drop(bytes);
                let mut restored = Interp::new();
                image.restore(&mut restored).unwrap();
                assert_eq!(restored.selected_frame.as_ref().unwrap().borrow().id, target_id);
                assert_eq!(restored.last_nonminibuffer_frame.as_ref().unwrap().borrow().id, target_id);
                assert_eq!(restored.old_selected_frame.as_ref().unwrap().borrow().id, initial_id);
                assert_eq!(restored.frame_focus_redirects[&initial_id].borrow().id, target_id);
                assert_eq!(restored.selected_frame.as_ref().unwrap().borrow().lisp_id, lisp_id);
                assert_eq!(restored.next_lisp_frame_id, next_lisp_id);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn frame_pixel_size_defaults_in_legacy_dumps() {
        let nil = serde_json::to_value(Ref::Nil).unwrap();
        let mut value = serde_json::json!({
            "id": 1,
            "name": nil.clone(),
            "windows": [],
            "selected": nil.clone(),
            "minibuffer": null,
            "root": null,
            "menu_shift": false,
            "text_margin": 0,
            "width": 80,
            "height": 24,
            "buffer_list": [],
            "buried_buffer_list": [],
            "params": nil,
            "dead": false,
        });

        let legacy: FrameData = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.change_pixel_size, None);

        value["change_pixel_size"] = serde_json::json!([800, 600]);
        let current: FrameData = serde_json::from_value(value).unwrap();
        assert_eq!(current.change_pixel_size, Some((800, 600)));
    }

    #[test]
    fn window_change_history_survives_pending_changes_and_removed_frames() {
        std::thread::Builder::new().stack_size(128 << 20).spawn(|| {
            let mut source = Interp::new();
            source.eval_str(r#"(progn
              (dolist (hook '(window-buffer-change-functions window-size-change-functions
                             window-selection-change-functions window-state-change-functions
                             window-configuration-change-hook window-state-change-hook))
                (set-default hook nil))
              (setq qa289-live (selected-window)
                    qa289-dead (split-window nil 20 'right)
                    qa289-next (get-buffer-create "qa289-session-next")))"#).unwrap();
            crate::editor::changes::run(&mut source).unwrap();
            source.eval_str("(set-window-buffer qa289-live qa289-next)").unwrap();
            crate::editor::changes::run(&mut source).unwrap();
            source.eval_str("(delete-window qa289-dead) (set-window-buffer qa289-live (get-buffer \"*scratch*\"))").unwrap();
            source.eval_str(
                "(setq qa-dead-buffer (generate-new-buffer \" *dump-killed*\"))
                 (kill-buffer qa-dead-buffer)
                 (setq qa-saved-table (make-display-table))
                 (set-window-display-table qa289-live qa-saved-table)
                 (set-window-parameter qa289-live 'display-table 'old-param)
                 (lossage-size 125)",
            ).unwrap();
            let bytes = serde_json::to_vec(&Image::capture(&source).unwrap()).unwrap();
            drop(source);
            let image: Image = serde_json::from_slice(&bytes).unwrap();
            drop(bytes);
            let mut restored = Interp::new();
            image.restore(&mut restored).unwrap();
            let before = restored.eval_str("(list (eq (window-old-buffer qa289-live) qa289-next) (eq (window-old-buffer qa289-dead) (get-buffer \"*scratch*\")))").unwrap();
            assert_eq!(restored.prin1_to_string(&before), "(t t)");
            crate::editor::changes::run(&mut restored).unwrap();
            let after = restored.eval_str("(list (eq (window-old-buffer qa289-live) (get-buffer \"*scratch*\")) (window-old-buffer qa289-dead))").unwrap();
            assert_eq!(restored.prin1_to_string(&after), "(t t)");
            let display = restored.eval_str(
                "(list (eq qa-saved-table (window-display-table qa289-live))
                       (window-parameter qa289-live 'display-table) (lossage-size)
                       (bufferp qa-dead-buffer) (buffer-live-p qa-dead-buffer)
                       (memq qa-dead-buffer (buffer-list)))",
            ).unwrap();
            assert_eq!(restored.prin1_to_string(&display), "(t old-param 125 t nil nil)");
            // Keeping a window must keep enough of its owning frame's epoch
            // to interpret the history even after that frame leaves the UI.
            restored.frames.clear();
            restored.selected_frame = None;
            let orphan = Image::capture(&restored).unwrap();
            orphan.restore(&mut restored).unwrap();
            let old = restored.eval_str("(window-old-buffer qa289-dead)").unwrap();
            assert!(old.truthy());
            assert!(matches!(old, Value::Sym(crate::lisp::sym::T)));
            let mut legacy = serde_json::to_value(&image).unwrap();
            legacy.as_object_mut().unwrap().remove("frame_selection");
            legacy.as_object_mut().unwrap().remove("next_lisp_frame_id");
            for frame in legacy["frame_data"].as_array_mut().unwrap() {
                let fields = frame.as_object_mut().unwrap();
                fields.remove("lisp_id");
                for name in ["change_stamp", "change_window_count", "change_selected", "change_frame_selected", "change_size", "change_pixel_size", "window_state_change"] { fields.remove(name); }
            }
            for window in legacy["window_data"].as_array_mut().unwrap() {
                let fields = window.as_object_mut().unwrap();
                fields.remove("display_table");
                fields.insert("combination_limit".into(), false.into());
                for name in [
                    "change_stamp",
                    "change_frame",
                    "change_clock",
                    "change_size",
                    "old_pixel_size",
                ] {
                    fields.remove(name);
                }
            }
            let legacy: Image = serde_json::from_value(legacy).unwrap();
            legacy.restore(&mut restored).unwrap();
            let table = restored.eval_str("(window-display-table qa289-live)").unwrap();
            assert_eq!(restored.prin1_to_string(&table), "old-param");
            crate::editor::changes::run(&mut restored).unwrap();
            let old = restored.eval_str("(eq (window-old-buffer qa289-live) (get-buffer \"*scratch*\"))").unwrap();
            assert!(old.truthy());
        }).unwrap().join().unwrap();
    }

    #[test]
    fn window_old_point_markers_survive_redisplay_and_session_restore() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let mut source = Interp::new();
                source
                    .eval_str(
                        r#"(progn
                  (erase-buffer) (insert "012345678901234567890123456789")
                  (goto-char 5)
                  (setq dump288-other (split-window nil 20 'right))
                  (set-window-point dump288-other 14)
                  (goto-char 1) (insert "abc"))"#,
                    )
                    .unwrap();
                let image = Image::capture(&source).unwrap();
                let bytes = serde_json::to_vec(&image).unwrap();
                let image: Image = serde_json::from_slice(&bytes).unwrap();
                let mut restored = Interp::new();
                image.restore(&mut restored).unwrap();
                let point = restored
                    .eval_str(
                        r#"(progn
                  (goto-char 1) (insert "xyz")
                  (window-old-point dump288-other))"#,
                    )
                    .unwrap();
                assert_eq!(restored.prin1_to_string(&point), "11");
                crate::frontend::render_grid(&restored, 80, 25);
                let equal = restored
                    .eval_str("(= (window-old-point dump288-other) (window-point dump288-other))")
                    .unwrap();
                assert!(equal.truthy());
                let point = restored
                    .eval_str(
                        r#"(progn
                  (goto-char 1) (insert "qq")
                  (window-old-point dump288-other))"#,
                    )
                    .unwrap();
                assert_eq!(restored.prin1_to_string(&point), "22");
                let mut legacy = serde_json::to_value(&image).unwrap();
                for window in legacy["window_data"].as_array_mut().unwrap() {
                    let window = window.as_object_mut().unwrap();
                    window.remove("old_point_marker");
                    window.remove("point_marker");
                    window.remove("start_marker");
                }
                let legacy: Image = serde_json::from_value(legacy).unwrap();
                legacy.restore(&mut restored).unwrap();
                let point = restored
                    .eval_str(
                        r#"(progn
                  (goto-char 1) (insert "z")
                  (window-old-point dump288-other))"#,
                    )
                    .unwrap();
                assert_eq!(restored.prin1_to_string(&point), "9");
                restored.eval_str("(erase-buffer)").unwrap();
                crate::frontend::render_grid(&restored, 80, 25);
                let point = restored
                    .eval_str("(window-old-point dump288-other)")
                    .unwrap();
                assert_eq!(restored.prin1_to_string(&point), "1");
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn window_use_counts_are_isolated_and_survive_session_restore() {
        std::thread::Builder::new()
                .stack_size(128 << 20)
                .spawn(|| {
                    let mut source = Interp::new();
                    source.eval_str("(setq dump287-first (selected-window) dump287-other (split-window nil 20 'right))").unwrap();
                    source.eval_str("(select-window dump287-first)").unwrap();
                    // Another editor instance must not invalidate this instance's
                    // most recent selection, even on the same host thread.
                    let mut other = Interp::new();
                    other.eval_str("(select-window (selected-window))").unwrap();
                    let result = source.eval_str("(let ((before (window-use-time dump287-first))) (list (= before (window-bump-use-time dump287-other)) (= (window-use-time dump287-first) (1+ before))))").unwrap();
                    assert_eq!(source.prin1_to_string(&result), "(t t)");
                    source.eval_str("(select-window dump287-other) (select-window dump287-first t) (delete-window dump287-other) (setq dump287-other nil)").unwrap();
                    let image = Image::capture(&source).unwrap();
                    let bytes = serde_json::to_vec(&image).unwrap();
                    let image: Image = serde_json::from_slice(&bytes).unwrap();
                    let mut restored = Interp::new();
                    image.restore(&mut restored).unwrap();
                    // The deleted window's latest count must remain remembered.
                    let result = restored.eval_str("(window-bump-use-time (minibuffer-window))").unwrap();
                    assert!(result.is_nil());
                    let mut legacy = serde_json::to_value(&image).unwrap();
                    legacy.as_object_mut().unwrap().remove("window_select_count");
                    let legacy: Image = serde_json::from_value(legacy).unwrap();
                    legacy.restore(&mut restored).unwrap();
                    let result = restored.eval_str("(select-window (selected-window)) (integerp (window-bump-use-time (minibuffer-window)))").unwrap();
                    assert!(result.truthy());
                })
                .unwrap().join().unwrap();
    }

    #[test]
    fn session_roundtrip_preserves_normal_window_sizes() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let mut source = Interp::new();
                source.eval_str("(split-window nil 20 'right)").unwrap();
                let image = Image::capture(&source).unwrap();
                let bytes = serde_json::to_vec(&image).unwrap();
                let image: Image = serde_json::from_slice(&bytes).unwrap();
                let mut restored = Interp::new();
                image.restore(&mut restored).unwrap();
                let sizes = restored
                    .eval_str("(mapcar (lambda (w) (window-normal-size w t)) (window-list))")
                    .unwrap();
                assert_eq!(restored.prin1_to_string(&sizes), "(0.25 0.75)");
                let mut legacy = serde_json::to_value(&image).unwrap();
                for window in legacy["window_data"].as_array_mut().unwrap() {
                    window.as_object_mut().unwrap().remove("normal_size");
                }
                let legacy: Image = serde_json::from_value(legacy).unwrap();
                legacy.restore(&mut restored).unwrap();
                let sizes = restored
                    .eval_str("(mapcar (lambda (w) (window-normal-size w t)) (window-list))")
                    .unwrap();
                assert_eq!(restored.prin1_to_string(&sizes), "(0.25 0.75)");
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn complete_session_roundtrip_preserves_program_buffers_and_dispatch_metadata() {
        std::thread::Builder::new().stack_size(128 << 20).spawn(|| {
            let mut source=Interp::new();
            source.eval_str(r#"(progn
              (defvar dump-test-cycle (list 'payload))
              (setcdr dump-test-cycle dump-test-cycle)
              (defvar dump-test-alias dump-test-cycle)
              (defvar dump-test-shared (eval '(let ((count 6))
                (list (lambda () (setq count (1+ count))) (lambda () count))) t))
              (defun dump-test-function (arg) (+ arg 19))
              (defalias 'dump-test-function-alias 'dump-test-function)
              (defvar dump-test-buffer (get-buffer-create "dump-session-buffer"))
              (with-current-buffer dump-test-buffer
                (insert "日本語 abc")
                (put-text-property 1 3 'dump-property dump-test-cycle)
                (narrow-to-region 2 7)
                (goto-char 4)
                (set (make-local-variable 'dump-local) dump-test-cycle))
              (defvar dump-test-indirect (make-indirect-buffer dump-test-buffer "dump-session-indirect"))
              (defvar dump-test-marker (with-current-buffer dump-test-buffer (copy-marker 4)))
              nil)"#).unwrap();
            let image=Image::capture(&source).unwrap();
            let bytes=serde_json::to_vec(&image).unwrap();
            let image:Image=serde_json::from_slice(&bytes).unwrap();
            let mut restored=Interp::new();
            image.restore(&mut restored).unwrap();
            let result=restored.eval_str(r#"(list
              (eq dump-test-cycle dump-test-alias)
              (eq dump-test-cycle (cdr dump-test-cycle))
              (dump-test-function-alias 4)
              (funcall (car dump-test-shared))
              (funcall (cadr dump-test-shared))
              (with-current-buffer dump-test-buffer
                (list (point) (point-min) (point-max) (eq dump-local dump-test-cycle)
                      (eq (get-text-property 2 'dump-property) dump-test-cycle)))
              (eq (buffer-base-buffer dump-test-indirect) dump-test-buffer)
              (eq (marker-buffer dump-test-marker) dump-test-buffer)
              (marker-position dump-test-marker))"#).unwrap();
            assert_eq!(restored.prin1_to_string(&result),"(t t 23 7 7 (4 2 7 t t) t t 4)");
            restored.eval_str("(with-current-buffer dump-test-indirect (widen) (goto-char 1) (insert \"X\"))").unwrap();
            let result=restored.eval_str("(list (with-current-buffer dump-test-buffer (buffer-size)) (marker-position dump-test-marker))").unwrap();
            assert_eq!(restored.prin1_to_string(&result),"(8 5)");
        }).unwrap().join().unwrap();
    }

    #[test]
    fn session_images_without_autosave_ticks_remain_readable() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let mut source = Interp::new();
                source
                    .eval_str(
                        r#"(progn
                  (setq dump155-old (get-buffer-create "dump155-old"))
                  (with-current-buffer dump155-old
                    (insert "x") (restore-buffer-modified-p 'autosaved)))"#,
                    )
                    .unwrap();
                let image = Image::capture(&source).unwrap();
                let mut json = serde_json::to_value(&image).unwrap();
                for buffer in json["buffers"].as_array_mut().unwrap() {
                    if let Some(fields) = buffer.as_object_mut() {
                        fields.remove("auto_save_tick");
                    }
                }
                let image: Image = serde_json::from_value(json).unwrap();
                let mut restored = Interp::new();
                image.restore(&mut restored).unwrap();
                let modified = restored
                    .eval_str("(buffer-modified-p dump155-old)")
                    .unwrap();
                assert_eq!(restored.prin1_to_string(&modified), "t");
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
