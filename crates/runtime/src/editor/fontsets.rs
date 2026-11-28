//! Fontset rules shared by Lisp queries and graphical font selection.

use super::{FrameRef, font_spec_family, font_spec_prop, fontset_exists, frame_live};
use crate::lisp::builtins::{arg, charset, misc};
use crate::lisp::text::{EmacsChar, EmacsStr, EmacsText};
use crate::lisp::{Argv, EvalResult, Flow, Interp, SymId, Value};
use std::collections::VecDeque;

mod display;
mod info;
mod registries;

pub(crate) use display::{
    fallbacks_for_character, fallbacks_for_characters, remember_frame_openings,
};
pub(super) use info::fontset_info;
pub(crate) use info::{OpenedFontsets, remember_opened_font};

const DEFAULT_FONTSET: &str = "fontset-default";
const DEFAULT_FONTSET_NAME: &str = "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default";
const LEGACY_DEFAULT_FONTSET_NAME: &str = "-*-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default";
const REGISTERED_NAMES: &str = "remacs--fontset-names";
const AUTOMATIC_FONTSETS: &str = "remacs--automatic-fontsets";
const GLOBAL_RULES: &str = "remacs--fontsets";
const FRAME_RULES: &str = "remacs--fontset-rules";
const FRAME_NAME: &str = "remacs--frame-fontset";
const REVISION: &str = "remacs--fontset-revision";

enum Scope {
    Named(EmacsText),
    Frame(FrameRef),
}

fn normalized_name(i: &Interp, input: &EmacsStr) -> EmacsText {
    let name = input.to_lowercase();
    if name == DEFAULT_FONTSET_NAME || name == LEGACY_DEFAULT_FONTSET_NAME {
        return DEFAULT_FONTSET.into();
    }
    let aliases = i
        .q_soft("fontset-alias-alist")
        .and_then(|symbol| i.symbol_value(symbol).list_to_vec().ok())
        .unwrap_or_default();
    for alias in aliases {
        let Value::Cons(alias) = alias else { continue };
        let alias = alias.borrow();
        if let (Value::Str(full), Value::Str(short)) = (&alias.car, &alias.cdr)
            && (full.borrow().to_lowercase() == name || short.borrow().to_lowercase() == name)
        {
            let full = full.borrow().to_unicode_lossy();
            return crate::frontend::xlfd_fields(&full)
                .filter(|fields| fields[12].eq_ignore_ascii_case("fontset"))
                .map_or_else(
                    || short.borrow().to_lowercase(),
                    |fields| format!("fontset-{}", fields[13].to_lowercase()).into(),
                );
        }
    }
    name
}

fn names(i: &Interp) -> Vec<Value> {
    let mut names = i
        .q_soft(REGISTERED_NAMES)
        .and_then(|symbol| i.symbol_value(symbol).list_to_vec().ok())
        .unwrap_or_default();
    names.push(Value::string(DEFAULT_FONTSET_NAME));
    names
}

pub(super) fn list(i: &Interp) -> Value {
    Value::list(names(i))
}

pub(super) fn register(i: &mut Interp, name: Value) {
    let symbol = i.q(REGISTERED_NAMES);
    let previous = if i.bound_p(symbol) {
        i.symbol_value(symbol)
    } else {
        Value::Nil
    };
    i.store_internal_value(symbol, Value::cons(name, previous));
}

fn automatic_fontsets(i: &Interp) -> Vec<Value> {
    i.q_soft(AUTOMATIC_FONTSETS)
        .and_then(|symbol| i.symbol_value(symbol).list_to_vec().ok())
        .unwrap_or_default()
}

fn automatic_fields(entry: Value) -> Option<(EmacsText, EmacsText, bool)> {
    let [Value::Str(name), Value::Str(opened), inherited]: [Value; 3] =
        entry.list_to_vec().ok()?.try_into().ok()?
    else {
        return None;
    };
    Some((
        name.borrow().clone(),
        opened.borrow().clone(),
        inherited.truthy(),
    ))
}

pub(crate) fn select_automatic_for_frame(
    i: &mut Interp,
    frame: &FrameRef,
    opened: &str,
    inherited_size: bool,
) {
    let automatic = automatic_fontsets(i);
    if let Some(name) = automatic
        .iter()
        .cloned()
        .filter_map(automatic_fields)
        .find_map(|(name, previous, inherited)| {
            (inherited == inherited_size && previous.eq_ignore_ascii_case(opened)).then_some(name)
        })
    {
        select_for_frame(i, frame, name);
        return;
    }
    let Some(mut fields) = crate::frontend::xlfd_fields(opened) else {
        return;
    };
    let suffix = if automatic.is_empty() {
        "startup".to_owned()
    } else {
        format!("auto{}", automatic.len())
    };
    if inherited_size {
        fields[6] = "*";
        fields[7] = "*";
    }
    fields[12] = "fontset";
    fields[13] = &suffix;
    let name = Value::string(format!("-{}", fields.join("-")));
    let alias = Value::string(format!("fontset-{suffix}"));
    let ascii_alias = Value::string(opened.to_lowercase());
    let aliases = i.q("fontset-alias-alist");
    let new_aliases = Value::cons(
        Value::cons(name.clone(), ascii_alias),
        Value::cons(Value::cons(name.clone(), alias), i.symbol_value(aliases)),
    );
    i.store_internal_value(aliases, new_aliases);
    register(i, name.clone());
    let mut automatic = automatic;
    automatic.insert(
        0,
        Value::list(vec![
            name.clone(),
            Value::string(opened),
            Value::from_bool(inherited_size),
        ]),
    );
    let key = i.q(AUTOMATIC_FONTSETS);
    i.store_internal_value(key, Value::list(automatic));
    if let Value::Str(name) = name {
        select_for_frame(i, frame, name.borrow().clone());
    }
}

pub(super) fn full_name(i: &Interp, name: &EmacsStr) -> Option<EmacsText> {
    let canonical = normalized_name(i, name);
    names(i).into_iter().rev().find_map(|name| {
        let Value::Str(name) = name else { return None };
        let name = name.borrow();
        (normalized_name(i, &name) == canonical).then(|| name.clone())
    })
}

fn name_pattern_regex(pattern: &str) -> String {
    let full_xlfd = pattern.bytes().filter(|&byte| byte == b'-').count() >= 14;
    let mut regex = String::from("^");
    for character in pattern.chars() {
        match character {
            '*' if full_xlfd => regex.push_str("[^-]*"),
            '*' => regex.push_str(".*"),
            '?' => regex.push('.'),
            '[' | '.' | '\\' | '+' | '^' | '$' => {
                regex.push('\\');
                regex.push(character);
            }
            character => regex.push(character),
        }
    }
    regex.push('$');
    regex
}

pub(crate) fn query_name(i: &mut Interp, args: Argv) -> EvalResult {
    let frame = frame_live(i, &Value::Nil)?;
    if !super::frame_is_graphical(i, &frame) {
        return Err(i.error("Window system is not in use or not initialized"));
    }
    let input = super::want_str(i, &args[0])?;
    if input.is_empty() {
        return Ok(Value::Nil);
    }
    let regex = if arg(&args, 1).truthy() {
        Value::string(input)
    } else {
        if let Some(name) = full_name(i, &input) {
            return Ok(Value::string(name));
        }
        if !input.to_unicode_lossy().contains(['*', '?']) {
            return Ok(Value::Nil);
        }
        Value::string(name_pattern_regex(&input.to_unicode_lossy()))
    };
    let mark = i.specbind_depth();
    let case_fold = i.q("case-fold-search");
    let matcher = Value::Sym(i.q("string-match-p"));
    let matched = (|| {
        i.specbind(case_fold, Value::t())?;
        for name in names(i).into_iter().rev() {
            if i.apply(&matcher, vec![regex.clone(), name.clone()])?
                .truthy()
            {
                return Ok(name);
            }
        }
        Ok(Value::Nil)
    })();
    i.unbind_to(mark)?;
    matched
}

fn named(i: &mut Interp, name: &EmacsStr) -> Result<Scope, Flow> {
    if !fontset_exists(i, name) {
        return Err(i.error_q("Fontset `%s' does not exist", &[name]));
    }
    Ok(Scope::Named(normalized_name(i, name)))
}

fn rule_scope(i: &mut Interp, name: &Value, frame: &Value) -> Result<Scope, Flow> {
    match name {
        Value::Nil => {
            let frame = frame_live(i, frame)?;
            if !super::frame_is_graphical(i, &frame) {
                return Err(i.error("Can't use fontsets in non-GUI frames"));
            }
            Ok(frame_fontset(i, &frame).map_or(Scope::Frame(frame), Scope::Named))
        }
        Value::Sym(id) if *id == crate::lisp::sym::T => Ok(Scope::Named(DEFAULT_FONTSET.into())),
        Value::Str(name) => named(i, &name.borrow()),
        _ => Err(i.wrong_type_mut("stringp", name)),
    }
}

fn global_rules(i: &Interp) -> Vec<Value> {
    i.q_soft(GLOBAL_RULES)
        .and_then(|symbol| i.symbol_value(symbol).list_to_vec().ok())
        .unwrap_or_default()
}

fn named_rule_value(i: &Interp, name: &EmacsStr) -> Value {
    for entry in global_rules(i) {
        let Value::Cons(entry) = entry else { continue };
        let entry = entry.borrow();
        if matches!(&entry.car, Value::Str(key) if key.borrow().as_ref() == name) {
            return entry.cdr.clone();
        }
    }
    Value::Nil
}

fn frame_rule_value(i: &Interp, frame: &FrameRef) -> Value {
    i.q_soft(FRAME_RULES)
        .map(|key| crate::lisp::eval::plist_get(&frame.borrow().params, key))
        .unwrap_or(Value::Nil)
}

fn frame_fontset(i: &Interp, frame: &FrameRef) -> Option<EmacsText> {
    selected_fontset_name(i, frame).map(|name| normalized_name(i, &name))
}

pub(super) fn selected_fontset_name(i: &Interp, frame: &FrameRef) -> Option<EmacsText> {
    let Value::Str(name) = super::frame_parameter_value(i, frame, FRAME_NAME) else {
        return None;
    };
    Some(name.borrow().clone())
}

pub(super) fn selected_fontset_matches(i: &Interp, frame: &FrameRef, opened: &str) -> bool {
    let Some(pattern) =
        selected_fontset_name(i, frame).and_then(|name| ascii_font_name(i, &name))
    else {
        return false;
    };
    let pattern = pattern.to_unicode_lossy();
    if let (Some(expected), Some(actual)) = (
        crate::frontend::xlfd_fields(&pattern),
        crate::frontend::xlfd_fields(opened),
    ) {
        return expected[..12].iter().zip(&actual[..12]).enumerate().all(
            |(index, (expected, actual))| {
                expected.is_empty()
                    || *expected == "*"
                    || (matches!(index, 6 | 7) && *expected == "0")
                    || expected.eq_ignore_ascii_case(actual)
            },
        );
    }
    let (expected, expected_size) = crate::frontend::font_family_and_size(&pattern);
    let (actual, actual_size) = crate::frontend::font_family_and_size(opened);
    expected.eq_ignore_ascii_case(&actual) && expected_size.is_none_or(|size| Some(size) == actual_size)
}

pub(crate) fn ascii_font_name(i: &Interp, name: &EmacsStr) -> Option<EmacsText> {
    let full_name = full_name(i, name)?;
    if let Some(opened) = automatic_fontsets(i)
        .into_iter()
        .filter_map(automatic_fields)
        .find_map(|(name, opened, _)| (name == full_name).then_some(opened))
    {
        return Some(opened);
    }
    let name = normalized_name(i, &full_name);
    let mut rules = decode_rules(i, named_rule_value(i, &name));
    rules.retain(|rule| !rule.target.is_nil());
    if let Some(font) = matching_rules(i, &rules, 0x41, &Value::Nil).first() {
        if let Some(Value::Str(name)) = font_spec_prop(i, font, ":name") {
            return Some(name.borrow().clone());
        }
        if let Some(family) = family_for_spec(i, font) {
            return Some(family);
        }
    }
    let full_name = full_name.to_unicode_lossy();
    let mut fields = crate::frontend::xlfd_fields(&full_name)?;
    fields[12] = "iso8859";
    fields[13] = "1";
    Some(format!("-{}", fields.join("-")).into())
}

pub(super) fn apply_frame_fontset(
    i: &mut Interp,
    frame: &FrameRef,
    value: &Value,
) -> Result<Option<Value>, Flow> {
    let Value::Str(requested) = value else {
        return Ok(None);
    };
    let requested = requested.borrow();
    let Some(name) = full_name(i, &requested) else {
        return Ok(None);
    };
    if normalized_name(i, &name) == DEFAULT_FONTSET {
        return Err(i.error("The default fontset can't be used for a frame font"));
    }
    let Some(ascii) = ascii_font_name(i, &name) else {
        return Err(i.error_q("Font `%s' is not defined", &[&*requested]));
    };
    let Some(info) = super::fonts::font_info(i, frame, ascii.to_unicode_lossy())? else {
        return Err(i.error_q("Font `%s' is not defined", &[&*requested]));
    };
    let value = Value::string(info.opened_name);
    super::fonts::install_frame_font(i, frame, &value)?;
    select_for_frame(i, frame, name);
    Ok(Some(value))
}

pub(super) fn select_for_frame(i: &mut Interp, frame: &FrameRef, name: EmacsText) {
    if selected_fontset_name(i, frame).as_ref() == Some(&name) {
        return;
    }
    let default = i.q("default");
    super::set_frame_face_attr(i, frame, &default, ":fontset", Value::string(name.clone()));
    let key = Value::Sym(i.q(FRAME_NAME));
    {
        let mut frame = frame.borrow_mut();
        frame.params = crate::lisp::eval::plist_put_front(&frame.params, &key, Value::string(name));
    }
    invalidate_metrics(i);
}

pub(crate) fn clear_frame_fontset(i: &mut Interp, frame: &FrameRef) {
    if frame_fontset(i, frame).is_none() {
        return;
    }
    let key = Value::Sym(i.q(FRAME_NAME));
    {
        let mut frame = frame.borrow_mut();
        frame.params = crate::lisp::eval::plist_remove_v(&frame.params, &key);
    }
    let default = i.q("default");
    super::clear_frame_face_attr(i, frame, &default, ":fontset");
    invalidate_metrics(i);
}

fn normalize_font(i: &mut Interp, value: &Value) -> EvalResult {
    match value {
        Value::Nil => Ok(Value::Nil),
        spec if spec.record_kind() == Some(crate::lisp::value::RecordKind::FontSpec) => {
            Ok(spec.clone())
        }
        Value::Str(_) => {
            let function = Value::Sym(i.q("font-spec"));
            let name = Value::Sym(i.q(":name"));
            i.apply(&function, vec![name, value.clone()])
        }
        Value::Cons(pair) => {
            let (family, registry) = {
                let pair = pair.borrow();
                (pair.car.clone(), pair.cdr.clone())
            };
            let function = Value::Sym(i.q("font-spec"));
            let mut arguments = Vec::new();
            if let Value::Str(family) = &family {
                let family = family.borrow().to_unicode_lossy();
                let (foundry, family) = family.split_once('-').unwrap_or(("", &family));
                if !foundry.is_empty() && foundry != "*" {
                    arguments.extend([Value::Sym(i.q(":foundry")), Value::string(foundry)]);
                }
                arguments.extend([Value::Sym(i.q(":family")), Value::string(family)]);
            } else if !family.is_nil() {
                return Err(i.wrong_type_mut("stringp", &family));
            }
            if let Value::Str(registry) = &registry {
                let mut registry = registry.borrow().to_unicode_lossy().to_lowercase();
                if !registry.contains('-') {
                    if !registry.ends_with('*') {
                        registry.push('*');
                    }
                    registry.push_str("-*");
                }
                arguments.extend([Value::Sym(i.q(":registry")), Value::string(registry)]);
            } else if !registry.is_nil() {
                return Err(i.wrong_type_mut("stringp", &registry));
            }
            i.apply(&function, arguments)
        }
        _ => {
            let error = i.q("font");
            Err(i.signal_data(
                error,
                vec![Value::string("Invalid font-spec"), value.clone()],
            ))
        }
    }
}

pub(super) fn known_script(i: &Interp, script: SymId) -> bool {
    let table = script_table(i);
    let Value::Record(table) = table else {
        return false;
    };
    let scripts = table.borrow().get(3).cloned().unwrap_or(Value::Nil);
    scripts
        .list_to_vec()
        .unwrap_or_default()
        .iter()
        .any(|value| i.sym_id(value) == Some(script))
}

fn script_table(i: &Interp) -> Value {
    i.q_soft("char-script-table")
        .map(|symbol| i.symbol_value(symbol))
        .unwrap_or(Value::Nil)
}

pub(super) fn set(i: &mut Interp, args: &Argv) -> EvalResult {
    let scope = rule_scope(i, &args[0], &arg(args, 3))?;
    let font = normalize_font(i, &args[2])?;
    let target = &args[1];
    let target = if let Value::Cons(pair) = target {
        let pair = pair.borrow();
        if matches!((&pair.car, &pair.cdr), (Value::Int(_), Value::Int(_))) {
            Value::cons(pair.car.clone(), pair.cdr.clone())
        } else {
            Value::list(target.list_to_vec().unwrap_or_default())
        }
    } else {
        target.clone()
    };
    let rule = Value::list(vec![target, font, arg(args, 4)]);
    match scope {
        Scope::Frame(frame) => {
            let rules = Value::cons(rule, frame_rule_value(i, &frame));
            let key = Value::Sym(i.q(FRAME_RULES));
            let mut frame = frame.borrow_mut();
            frame.params = crate::lisp::eval::plist_put_front(&frame.params, &key, rules);
        }
        Scope::Named(name) => {
            let rules = Value::cons(rule, named_rule_value(i, &name));
            let mut sets = global_rules(i);
            sets.retain(|entry| {
                !matches!(entry, Value::Cons(entry)
                if matches!(&entry.borrow().car, Value::Str(key) if *key.borrow() == name))
            });
            sets.push(Value::cons(Value::string(name), rules));
            let key = i.q(GLOBAL_RULES);
            i.store_internal_value(key, Value::list(sets));
        }
    }
    invalidate_metrics(i);
    Ok(Value::Nil)
}

pub(crate) fn invalidate_metrics(i: &mut Interp) {
    let value = revision(i).wrapping_add(1);
    let key = i.q(REVISION);
    i.store_internal_value(key, Value::Int(i128::from(value)));
    i.frame_font_metrics.clear();
    i.fontset_opened.clear();
}

pub(crate) fn revision(i: &Interp) -> u64 {
    i.q_soft(REVISION)
        .and_then(|key| i.symbol_value(key).int())
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(0)
}

pub(super) fn initialize_named(i: &mut Interp, name: &Value, fontlist: Value) -> EvalResult {
    let Scope::Named(canonical) = rule_scope(i, name, &Value::Nil)? else {
        unreachable!("new-fontset requires a name");
    };
    let mut sets = global_rules(i);
    sets.retain(|entry| {
        !matches!(entry, Value::Cons(entry)
        if matches!(&entry.borrow().car, Value::Str(key) if *key.borrow() == canonical))
    });
    let key = i.q(GLOBAL_RULES);
    i.store_internal_value(key, Value::list(sets));
    invalidate_metrics(i);
    let entries = crate::lisp::builtins::want_list(i, &fontlist)?;
    let append = Value::Sym(i.q("append"));
    for entry in entries {
        let Value::Cons(entry) = entry else {
            return Err(i.wrong_type_mut("listp", &entry));
        };
        let (target, fonts) = {
            let entry = entry.borrow();
            (entry.car.clone(), entry.cdr.clone())
        };
        let specifications = match fonts.list_to_vec() {
            Ok(entries) if !fonts.is_nil() => entries,
            _ => vec![fonts],
        };
        for font in specifications {
            super::f_fontset_font(
                i,
                vec![
                    name.clone(),
                    target.clone(),
                    font,
                    Value::Nil,
                    append.clone(),
                ]
                .into(),
            )?;
        }
    }
    Ok(Value::Nil)
}
fn target_matches(i: &Interp, target: &Value, code: i128, script: &Value) -> bool {
    match target {
        Value::Int(target) => *target == code,
        Value::Cons(pair) => {
            let pair = pair.borrow();
            if let (Some(start), Some(end)) = (pair.car.int(), pair.cdr.int()) {
                (start..=end).contains(&code)
            } else {
                target
                    .list_to_vec()
                    .unwrap_or_default()
                    .iter()
                    .any(|value| value.int() == Some(code))
            }
        }
        Value::Sym(id) => {
            i.sym_id(script) == Some(*id)
                || charset::charset_name_for_symbol(i, *id).is_some_and(|name| {
                    charset::charset_encode_for_symbol(i, *id, &name, code as i64).is_some()
                })
        }
        _ => false,
    }
}

struct Rule {
    target: Value,
    font: Value,
    mode: RuleMode,
}

enum RuleMode {
    Replace,
    Prepend,
    Append,
}

fn decode_rules(i: &Interp, rules: Value) -> Vec<Rule> {
    let prepend = i.q_soft("prepend");
    let append = i.q_soft("append");
    rules
        .list_to_vec()
        .unwrap_or_default()
        .into_iter()
        .rev()
        .filter_map(|rule| {
            let [target, font, how]: [Value; 3] = rule.list_to_vec().ok()?.try_into().ok()?;
            let how = i.sym_id(&how);
            let mode = if how.is_some() && how == prepend {
                RuleMode::Prepend
            } else if how.is_some() && how == append {
                RuleMode::Append
            } else {
                RuleMode::Replace
            };
            Some(Rule { target, font, mode })
        })
        .collect()
}

fn matching_groups(i: &Interp, rules: &[Rule], code: i128, script: &Value) -> [Vec<Value>; 2] {
    let mut primary = VecDeque::new();
    let mut fallback = VecDeque::new();
    for rule in rules {
        let selected = if rule.target.is_nil() {
            &mut fallback
        } else if target_matches(i, &rule.target, code, script) {
            &mut primary
        } else {
            continue;
        };
        match rule.mode {
            RuleMode::Prepend => selected.push_front(rule.font.clone()),
            RuleMode::Append => selected.push_back(rule.font.clone()),
            RuleMode::Replace => {
                selected.clear();
                selected.push_back(rule.font.clone());
            }
        }
    }
    [primary.into(), fallback.into()]
}

fn matching_rules(i: &Interp, rules: &[Rule], code: i128, script: &Value) -> Vec<Value> {
    matching_groups(i, rules, code, script)
        .into_iter()
        .flatten()
        .collect()
}

fn specs_for_character(i: &Interp, scope: &Scope, code: i128) -> Vec<Value> {
    let script = misc::char_table_ref(i, &script_table(i), code as usize);
    let mut result = match scope {
        Scope::Frame(frame) => {
            let local = frame_rule_value(i, frame);
            let registered = frame_fontset(i, frame);
            let source = registered
                .as_ref()
                .map_or(local, |name| named_rule_value(i, name));
            let rules = decode_rules(i, source);
            let mut rules = matching_rules(i, &rules, code, &script);
            if !rules.is_empty()
                && registered.is_none()
                && super::ns_frame::has_native_layout(frame)
            {
                rules.extend(generic_unicode_spec(i));
            }
            rules
        }
        Scope::Named(name) => {
            let mut rules = matching_rules(
                i,
                &decode_rules(i, named_rule_value(i, name)),
                code,
                &script,
            );
            if !rules.is_empty()
                && automatic_fontsets(i)
                    .into_iter()
                    .filter_map(automatic_fields)
                    .any(|(full, _, _)| &normalized_name(i, &full) == name)
            {
                rules.extend(generic_unicode_spec(i));
            }
            rules
        }
    };
    if !matches!(scope, Scope::Named(name) if name == DEFAULT_FONTSET) {
        result.extend(matching_rules(
            i,
            &decode_rules(i, named_rule_value(i, &EmacsText::from(DEFAULT_FONTSET))),
            code,
            &script,
        ));
    }
    result
}

fn generic_unicode_spec(i: &Interp) -> Option<Value> {
    let tag = i.q_soft("font-spec")?;
    let registry = i.q_soft(":registry")?;
    Some(Value::record_with_kind(
        vec![
            Value::Sym(tag),
            Value::list(vec![Value::Sym(registry), Value::string("iso10646-1")]),
        ],
        crate::lisp::value::RecordKind::FontSpec,
    ))
}

fn font_registry_string(i: &Interp, value: Value) -> Value {
    let name: EmacsText = match value {
        Value::Sym(symbol) => i.symbol_name(symbol).into(),
        Value::Str(value) => value.borrow().clone(),
        _ => return Value::Nil,
    };
    Value::string(name.to_lowercase())
}

fn family_for_spec(i: &Interp, font: &Value) -> Option<EmacsText> {
    match font_spec_prop(i, font, ":family") {
        Some(Value::Sym(id)) => Some(i.symbol_name(id).into()),
        Some(Value::Str(family)) => Some(family.borrow().clone()),
        _ => font_spec_prop(i, font, ":name").and_then(|name| match name {
            Value::Str(name) => {
                let name = name.borrow();
                if name.starts_with('-') {
                    font_spec_family(i, font)
                } else {
                    Some(
                        crate::frontend::font_family_and_size(&name.to_unicode_lossy())
                            .0
                            .into(),
                    )
                }
            }
            _ => None,
        }),
    }
}

fn registry_for_spec(i: &Interp, font: &Value) -> Value {
    if let Some(registry) = font_spec_prop(i, font, ":registry") {
        return font_registry_string(i, registry);
    }
    if let Some(Value::Str(name)) = font_spec_prop(i, font, ":name") {
        let name = name.borrow().to_unicode_lossy();
        if let Some(fields) = crate::frontend::xlfd_fields(&name) {
            return Value::string(format!("{}-{}", fields[12], fields[13]).to_lowercase());
        }
    }
    Value::Nil
}

fn repertory_contains(i: &mut Interp, pattern: &Value, code: i128) -> Result<bool, Flow> {
    let (family, registry) = {
        let Value::Cons(pattern) = pattern else {
            return Ok(false);
        };
        let pattern = pattern.borrow();
        let text = |value: &Value| match value {
            Value::Str(s) => s.borrow().to_unicode_lossy(),
            _ => String::new(),
        };
        (text(&pattern.car), text(&pattern.cdr))
    };
    let name = Value::string(format!("{family}-{registry}"));
    let encodings = i
        .q_soft("font-encoding-alist")
        .and_then(|symbol| i.symbol_value(symbol).list_to_vec().ok())
        .unwrap_or_default();
    let matcher = Value::Sym(i.q("string-match-p"));
    for entry in encodings {
        let Value::Cons(entry) = entry else { continue };
        let (regexp, encoding) = {
            let entry = entry.borrow();
            (entry.car.clone(), entry.cdr.clone())
        };
        if !matches!(regexp, Value::Str(_))
            || !i.apply(&matcher, vec![regexp, name.clone()])?.truthy()
        {
            continue;
        }
        let repertory = match encoding {
            Value::Cons(value) => value.borrow().cdr.clone(),
            value => value,
        };
        return Ok(match repertory {
            Value::Sym(symbol) => charset::charset_name_for_symbol(i, symbol).is_none_or(|name| {
                charset::charset_encode_for_symbol(i, symbol, &name, code as i64).is_some()
            }),
            _ => true,
        });
    }
    Ok(code < 128)
}

pub(super) fn query(i: &mut Interp, args: Argv) -> EvalResult {
    let scope = rule_scope(i, &args[0], &Value::Nil)?;
    let code = args[1]
        .int()
        .filter(|code| (0..=i128::from(EmacsChar::MAX)).contains(code))
        .ok_or_else(|| i.wrong_type_mut("characterp", &args[1]))?;
    let all = arg(&args, 2).truthy();
    let mut result = Vec::new();
    let mark = i.specbind_depth();
    let case_fold = i.q("case-fold-search");
    let measured = (|| -> EvalResult {
        i.specbind(case_fold, Value::t())?;
        for font in specs_for_character(i, &scope, code) {
            if font.is_nil() {
                return Ok(Value::Nil);
            }
            let family = family_for_spec(i, &font).map_or(Value::Nil, Value::string);
            let pattern = Value::cons(family, registry_for_spec(i, &font));
            if repertory_contains(i, &pattern, code)? {
                if !all {
                    return Ok(pattern);
                }
                result.push(pattern);
            }
        }
        Ok(Value::list(result))
    })();
    i.unbind_to(mark)?;
    measured
}
