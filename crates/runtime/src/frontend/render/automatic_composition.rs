use crate::editor::{FrameRef, WindowRef, frame_of_window};
use crate::lisp::{
    Flow, Interp, Value,
    builtins::misc::{
        CompositionPixelCluster, composition_pixel_clusters, find_native_composition_in_window,
        static_composition_ranges,
    },
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    ops::Range,
    rc::Rc,
};

pub(super) fn measure(
    i: &mut Interp,
    window: &WindowRef,
    buffer: usize,
    mut layout: Range<usize>,
    end: usize,
    for_paint: bool,
) -> Result<BTreeMap<usize, CompositionPixelCluster>, Flow> {
    let Some(zv) = i.buffers.get(buffer).map(|buffer| buffer.borrow().zv) else {
        return Ok(BTreeMap::new());
    };
    layout.end = layout.end.min(zv);
    let end = end.min(layout.end);
    if layout.start >= end {
        return Ok(BTreeMap::new());
    }
    let saved = (i.current_buffer != buffer).then(|| i.save_excursion_state(false));
    if saved.is_some() {
        i.set_current_buffer(buffer);
    }
    let result = (|| {
        let mut clusters = BTreeMap::new();
        let explicit = static_composition_ranges(i, &Value::Nil)?;
        let mut position = layout.start;
        while position < end {
            let next = explicit.partition_point(|(span, _)| span.end <= position as i128 + 1);
            let mut boundary = layout.end;
            if let Some((span, _)) = explicit.get(next) {
                if span.start <= position as i128 + 1 {
                    position = (span.end - 1) as usize;
                    continue;
                }
                boundary = boundary.min((span.start - 1) as usize);
            }
            let found = find_native_composition_in_window(
                i,
                window,
                position as i128 + 1,
                boundary as i128 + 1,
                &Value::Nil,
            )?;
            let fields = found.list_to_vec().unwrap_or_default();
            let [Value::Int(start), Value::Int(stop), shaped] = &fields[..] else {
                position = boundary;
                continue;
            };
            let (Ok(start), Ok(stop)) = (usize::try_from(start - 1), usize::try_from(stop - 1))
            else {
                break;
            };
            if start >= end || stop <= position {
                break;
            }
            if let Some(found_clusters) = composition_pixel_clusters(i, shaped, for_paint) {
                for mut cluster in found_clusters {
                    cluster.source = cluster.source.start + start..cluster.source.end + start;
                    if cluster.source.start >= layout.start && cluster.source.end <= boundary {
                        clusters.insert(cluster.source.start, cluster);
                    }
                }
            }
            position = stop;
        }
        Ok(clusters)
    })();
    if let Some(saved) = saved {
        i.restore_excursion_state(saved);
    }
    result
}

type MeasuredCompositions = BTreeMap<usize, CompositionPixelCluster>;

#[derive(Clone)]
struct WindowCompositions {
    buffer: usize,
    clusters: Rc<MeasuredCompositions>,
}

type InterpreterCompositions = HashMap<usize, WindowCompositions>;

thread_local! {
    static WINDOW_COMPOSITIONS: RefCell<HashMap<usize, InterpreterCompositions>> =
        RefCell::new(HashMap::new());
}

pub(crate) struct AutomaticCompositionCacheGuard {
    interpreter: usize,
    previous: Option<InterpreterCompositions>,
}

impl Drop for AutomaticCompositionCacheGuard {
    fn drop(&mut self) {
        WINDOW_COMPOSITIONS.with(|cache| {
            let mut cache = cache.borrow_mut();
            if let Some(previous) = self.previous.take() {
                cache.insert(self.interpreter, previous);
            } else {
                cache.remove(&self.interpreter);
            }
        });
    }
}

fn key(i: &Interp) -> usize {
    i as *const Interp as usize
}

pub(super) fn cached(i: &Interp, window: usize, buffer: usize) -> Option<Rc<MeasuredCompositions>> {
    WINDOW_COMPOSITIONS.with(|cache| {
        let cache = cache.borrow();
        let entry = cache.get(&key(i))?.get(&window)?;
        (entry.buffer == buffer && !entry.clusters.is_empty()).then(|| entry.clusters.clone())
    })
}

fn measure_window(
    i: &mut Interp,
    frame: &FrameRef,
    window: &WindowRef,
) -> Result<Option<(usize, WindowCompositions)>, Flow> {
    if !crate::editor::ns_frame::has_native_layout(frame) {
        return Ok(None);
    }
    let (id, buffer, point, height) = {
        let window = window.borrow();
        if window.dead {
            return Ok(None);
        }
        (window.id, window.buffer, window.start(), window.height)
    };
    let Some(source) = i.buffers.get(buffer) else {
        return Ok(None);
    };
    let bounds = {
        let source = source.borrow();
        let first = source.text.line_of_pos(point.clamp(source.begv, source.zv));
        let start = source.text.line_start(first).max(source.begv);
        let end = source
            .text
            .line_start(first.saturating_add(height).saturating_add(1))
            .min(source.zv);
        start..end
    };
    let clusters = measure(i, window, buffer, bounds.clone(), bounds.end, true)?;
    Ok(Some((
        id,
        WindowCompositions {
            buffer,
            clusters: Rc::new(clusters),
        },
    )))
}

fn activate(i: &Interp, additions: InterpreterCompositions) -> AutomaticCompositionCacheGuard {
    let interpreter = key(i);
    let previous = WINDOW_COMPOSITIONS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let mut active = cache.get(&interpreter).cloned().unwrap_or_default();
        active.extend(additions);
        cache.insert(interpreter, active)
    });
    AutomaticCompositionCacheGuard {
        interpreter,
        previous,
    }
}

fn prepared(i: &Interp, window: usize) -> bool {
    WINDOW_COMPOSITIONS.with(|cache| {
        cache
            .borrow()
            .get(&key(i))
            .is_some_and(|windows| windows.contains_key(&window))
    })
}

fn empty_entry(window: &WindowRef) -> (usize, WindowCompositions) {
    let state = window.borrow();
    (
        state.id,
        WindowCompositions {
            buffer: state.buffer,
            clusters: Rc::new(BTreeMap::new()),
        },
    )
}

fn store(i: &Interp, id: usize, entry: WindowCompositions) {
    WINDOW_COMPOSITIONS.with(|cache| {
        cache
            .borrow_mut()
            .entry(key(i))
            .or_default()
            .insert(id, entry);
    });
}

pub(crate) fn prepare_window(
    i: &mut Interp,
    window: &WindowRef,
) -> Result<AutomaticCompositionCacheGuard, Flow> {
    let id = window.borrow().id;
    let Some(frame) = frame_of_window(i, window).filter(crate::editor::ns_frame::has_native_layout)
    else {
        return Ok(activate(i, HashMap::new()));
    };
    if prepared(i, id) {
        return Ok(activate(i, HashMap::new()));
    }
    // A composition callback can query geometry for the same window.
    // Mark it prepared before calling Lisp to bound that recursion.
    let guard = activate(i, HashMap::from([empty_entry(window)]));
    if let Some((id, entry)) = measure_window(i, &frame, window)? {
        store(i, id, entry);
    }
    Ok(guard)
}

pub(crate) fn prepare_motion(
    i: &mut Interp,
    window: &WindowRef,
    buffer: usize,
    point: usize,
    lines: i128,
) -> Result<Option<AutomaticCompositionCacheGuard>, Flow> {
    let id = window.borrow().id;
    if !frame_of_window(i, window).is_some_and(|frame| crate::editor::ns_frame::has_native_layout(&frame))
        || !super::buffer_setting(i, "auto-composition-mode", buffer).truthy()
        || prepared(i, id)
    {
        return Ok(None);
    }
    let Some(source) = i.buffers.get(buffer) else {
        return Ok(None);
    };
    let bounds = {
        let source = source.borrow();
        let line = source.text.line_of_pos(point.clamp(source.begv, source.zv));
        let distance = usize::try_from(lines.unsigned_abs()).unwrap_or(usize::MAX);
        let first = line.saturating_sub(if lines < 0 { distance.saturating_add(1) } else { 1 });
        let last = line.saturating_add(if lines > 0 { distance } else { 0 }).saturating_add(2);
        source.text.line_start(first).max(source.begv)..source.text.line_start(last).min(source.zv)
    };
    let guard = activate(i, HashMap::from([(id, WindowCompositions {
        buffer,
        clusters: Rc::new(BTreeMap::new()),
    })]));
    let clusters = measure(i, window, buffer, bounds.clone(), bounds.end, true)?;
    store(i, id, WindowCompositions { buffer, clusters: Rc::new(clusters) });
    Ok(Some(guard))
}

pub(super) fn prepare_frames(i: &mut Interp) -> Result<AutomaticCompositionCacheGuard, Flow> {
    let windows = i
        .frames
        .iter()
        .filter(|frame| !frame.borrow().dead && crate::editor::ns_frame::has_native_layout(frame))
        .flat_map(|frame| {
            crate::editor::changes::frame_windows(frame)
                .into_iter()
                .map(|window| (frame.clone(), window))
        })
        .filter(|(_, window)| !prepared(i, window.borrow().id))
        .collect::<Vec<_>>();
    let guard = activate(
        i,
        windows
            .iter()
            .map(|(_, window)| empty_entry(window))
            .collect(),
    );
    for (frame, window) in windows {
        if let Some((id, composition)) = measure_window(i, &frame, &window)? {
            store(i, id, composition);
        }
    }
    Ok(guard)
}
