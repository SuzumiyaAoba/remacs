//! Materialize a fontset's configured character ranges for Lisp inspection.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::rc::Rc;

use crate::lisp::builtins::seq::make_char_table_raw;
use crate::lisp::value::{Arity, Subr};

use super::{
    DEFAULT_FONTSET, EmacsText, FrameRef, Interp, RuleMode, Scope, SymId, Value, automatic_fields,
    automatic_fontsets, decode_rules, family_for_spec, font_spec_prop, frame_live,
    frame_rule_value, misc, named_rule_value, normalized_name, registry_for_spec, rule_scope,
    script_table,
};
use crate::lisp::{Argv, EvalResult};

type Span = (u32, u32);
type OpenedFontKey = (usize, Option<EmacsText>, char, usize);
pub(crate) type OpenedFontsets = HashMap<OpenedFontKey, Vec<String>>;

fn spec_identity(font: &Value) -> Option<usize> {
    match font {
        Value::Record(spec) => Some(Rc::as_ptr(spec) as usize),
        _ => None,
    }
}

pub(crate) fn remember_opened_font(
    i: &mut Interp,
    frame_id: usize,
    character: char,
    rule: &super::display::DisplayCandidate,
    opened: &str,
) {
    let Some(spec) = spec_identity(&rule.font) else {
        return;
    };
    let name = crate::frontend::xlfd_fields(opened).map_or_else(
        || opened.to_owned(),
        |fields| {
            let mut fields = fields.map(String::from);
            fields[1] = fields[1].replace('_', " ");
            format!("-{}", fields.join("-"))
        },
    );
    let key = (frame_id, rule.name.clone(), character, spec);
    let fonts = i.fontset_opened.entry(key).or_default();
    if !fonts.contains(&name) {
        fonts.push(name);
    }
}

pub(in crate::editor) fn fontset_info(i: &mut Interp, args: Argv) -> EvalResult {
    let selected = frame_live(i, &Value::Nil)?;
    if !super::super::frame_is_graphical(i, &selected) {
        return Err(i.error("Window system is not in use or not initialized"));
    }
    let frame_value = super::arg(&args, 1);
    let frame = frame_live(i, &frame_value)?;
    let scope = rule_scope(i, &args[0], &frame_value)?;
    let is_default = matches!(&scope, Scope::Named(name) if name == DEFAULT_FONTSET);
    let subtype = i.q("fontset-info");
    let extra_slots = i.q("char-table-extra-slots");
    i.put_prop(subtype, extra_slots, Value::Int(1));
    let table = make_char_table_raw(i, Value::Sym(subtype), Value::Nil);
    let mut ranges = Ranges::new(i);
    fill_info_table(i, &frame, &scope, &table, &mut ranges)?;
    if !is_default {
        let default_table = make_char_table_raw(i, Value::Nil, Value::Nil);
        fill_info_table(
            i,
            &frame,
            &Scope::Named(EmacsText::from(DEFAULT_FONTSET)),
            &default_table,
            &mut ranges,
        )?;
        if let Value::Record(record) = &table {
            record.borrow_mut()[3] = default_table;
        }
    }
    Ok(table)
}

struct Ranges {
    scripts: HashMap<SymId, Vec<Span>>,
    charsets: HashMap<SymId, Vec<Span>>,
}

impl Ranges {
    fn new(i: &Interp) -> Self {
        let mut scripts = HashMap::<SymId, Vec<Span>>::new();
        let table = script_table(i);
        for (from, to, script) in misc::ct_effective_runs(i, &table, true) {
            if let Value::Sym(script) = script {
                scripts.entry(script).or_default().push((from, to));
            }
        }
        Self {
            scripts,
            charsets: HashMap::new(),
        }
    }

    fn target(&mut self, i: &mut Interp, target: &Value) -> Result<Vec<Span>, crate::lisp::Flow> {
        let mut ranges = match target {
            Value::Int(code) => vec![(*code as u32, *code as u32)],
            Value::Cons(_) => match span(target) {
                Some(span) => vec![span],
                None => target
                    .list_to_vec()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(Value::int)
                    .map(|code| (code as u32, code as u32))
                    .collect(),
            },
            Value::Sym(symbol) => {
                let mut ranges = self.scripts.get(symbol).cloned().unwrap_or_default();
                if super::charset::charset_name_for_symbol(i, *symbol).is_some() {
                    if !self.charsets.contains_key(symbol) {
                        let accumulator = Value::vector(Vec::new());
                        let visit = Value::Sym(i.q("map-charset-chars"));
                        i.apply(
                            &visit,
                            vec![
                                Value::Subr(&SAVE_RANGE),
                                target.clone(),
                                accumulator.clone(),
                            ],
                        )?;
                        let collected = match accumulator {
                            Value::Vec(ranges) => ranges.borrow().iter().filter_map(span).collect(),
                            _ => Vec::new(),
                        };
                        self.charsets.insert(*symbol, collected);
                    }
                    ranges.extend(&self.charsets[symbol]);
                }
                ranges
            }
            _ => Vec::new(),
        };
        ranges.sort_unstable();
        let mut merged: Vec<Span> = Vec::new();
        for (start, end) in ranges {
            if start > end {
                continue;
            }
            if let Some((_, previous_end)) = merged.last_mut()
                && start <= *previous_end + 1
            {
                *previous_end = (*previous_end).max(end);
            } else {
                merged.push((start, end));
            }
        }
        Ok(merged)
    }
}

static SAVE_RANGE: Subr = Subr {
    name: "fontset--save-charset-range",
    arity: Arity::Range { min: 2, max: 2 },
    func: |_, args| {
        if let Value::Vec(ranges) = &args[1] {
            ranges.borrow_mut().push(args[0].clone());
        }
        Ok(Value::Nil)
    },
    doc: "",
};

fn span(value: &Value) -> Option<Span> {
    let Value::Cons(pair) = value else {
        return None;
    };
    let pair = pair.borrow();
    Some((
        u32::try_from(pair.car.int()?).ok()?,
        u32::try_from(pair.cdr.int()?).ok()?,
    ))
}

fn fill_info_table(
    i: &mut Interp,
    frame: &FrameRef,
    scope: &Scope,
    table: &Value,
    ranges: &mut Ranges,
) -> EvalResult {
    let rules = match scope {
        Scope::Frame(frame) => frame_rule_value(i, frame),
        Scope::Named(name) => named_rule_value(i, name),
    };
    let rules = decode_rules(i, rules);
    let mut names = Vec::new();
    let mut events = BTreeMap::<u32, Vec<(usize, bool)>>::new();
    let mut fallback = VecDeque::new();
    let automatic = matches!(scope, Scope::Named(name) if automatic_fontsets(i).into_iter()
        .filter_map(automatic_fields).any(|(full, _, _)| normalized_name(i, &full) == *name));
    if automatic
        || matches!(scope, Scope::Frame(_)) && super::super::ns_frame::has_native_layout(frame)
    {
        fallback.push_back(super::generic_unicode_spec(i).map(|font| font_pattern(i, &font)));
    }
    for rule in &rules {
        let name = (!rule.font.is_nil()).then(|| font_pattern(i, &rule.font));
        if rule.target.is_nil() {
            add_pattern(&mut fallback, &rule.mode, name);
            continue;
        }
        let index = names.len();
        for (from, to) in ranges.target(i, &rule.target)? {
            events.entry(from).or_default().push((index, true));
            events.entry(to + 1).or_default().push((index, false));
        }
        names.push((&rule.mode, name));
    }
    i.set_char_table_defalt(table, patterns(fallback));
    let mut active = BTreeSet::new();
    let mut previous = 0;
    for (index, changes) in events {
        if previous < index && !active.is_empty() {
            let mut entries = VecDeque::new();
            for &rule in &active {
                let (mode, name): &(&RuleMode, Option<Value>) = &names[rule];
                add_pattern(&mut entries, mode, name.clone());
            }
            misc::ct_set_range_checked(i, table, previous, index - 1, patterns(entries))?;
        }
        for (rule, insert) in changes {
            if insert {
                active.insert(rule);
            } else {
                active.remove(&rule);
            }
        }
        previous = index;
    }
    let frame_id = frame.borrow().id;
    let name = match scope {
        Scope::Frame(_) => None,
        Scope::Named(name) => Some(name),
    };
    let mut opened = BTreeMap::<char, HashMap<usize, &Vec<String>>>::new();
    for ((id, fontset, character, spec), fonts) in &i.fontset_opened {
        if *id == frame_id && fontset.as_ref() == name {
            opened.entry(*character).or_default().insert(*spec, fonts);
        }
    }
    let script_table = script_table(i);
    let resolved = opened
        .into_iter()
        .map(|(character, names)| {
            let code = u32::from(character);
            let script = misc::char_table_ref(i, &script_table, code as usize);
            let [specific, fallback] = super::matching_groups(i, &rules, code.into(), &script);
            let specs = if specific.is_empty() {
                fallback
            } else {
                specific
            };
            let patterns = specs
                .iter()
                .filter(|font| !font.is_nil())
                .map(|font| {
                    let mut pattern = vec![font_pattern(i, font)];
                    if let Some(names) = spec_identity(font).and_then(|id| names.get(&id)) {
                        pattern.extend(names.iter().map(Value::string));
                    }
                    Value::list(pattern)
                })
                .collect();
            (code, Value::list(patterns))
        })
        .collect::<Vec<_>>();
    for (code, value) in resolved {
        misc::ct_set_checked(i, table, code, value)?;
    }
    Ok(Value::Nil)
}

fn add_pattern(patterns: &mut VecDeque<Option<Value>>, mode: &RuleMode, pattern: Option<Value>) {
    match mode {
        RuleMode::Replace => {
            patterns.clear();
            patterns.push_back(pattern);
        }
        RuleMode::Prepend => patterns.push_front(pattern),
        RuleMode::Append => patterns.push_back(pattern),
    }
}

fn patterns(names: VecDeque<Option<Value>>) -> Value {
    Value::list(
        names
            .into_iter()
            .flatten()
            .map(|name| Value::list(vec![name]))
            .collect(),
    )
}

fn font_pattern(i: &Interp, font: &Value) -> Value {
    let mut fields = ["*"; 14].map(String::from);
    if let Some(Value::Str(name)) = font_spec_prop(i, font, ":name") {
        let name = name.borrow().to_unicode_lossy();
        if let Some(source) = crate::frontend::xlfd_fields(&name) {
            fields = source.map(String::from);
        }
    }
    if let Some(family) = family_for_spec(i, font) {
        fields[1] = family.to_unicode_lossy();
    }
    for (index, property) in [
        (0, ":foundry"),
        (2, ":weight"),
        (3, ":slant"),
        (4, ":width"),
        (5, ":adstyle"),
    ] {
        let value = match font_spec_prop(i, font, property) {
            Some(Value::Str(text)) => text.borrow().to_unicode_lossy(),
            Some(Value::Sym(symbol)) => i.symbol_name(symbol),
            _ => continue,
        };
        fields[index] = value;
    }
    match font_spec_prop(i, font, ":size") {
        Some(Value::Int(size)) => fields[6] = size.to_string(),
        Some(Value::Float(size)) if size.is_finite() => {
            fields[7] = (10.0 * *size).round().to_string()
        }
        _ => {}
    }
    if let Value::Str(registry) = registry_for_spec(i, font) {
        let registry = registry.borrow().to_unicode_lossy();
        let (registry, encoding) = registry.rsplit_once('-').unwrap_or((&registry, "*"));
        fields[12] = registry.to_owned();
        fields[13] = encoding.to_owned();
    }
    Value::string(format!("-{}", fields.join("-")))
}
