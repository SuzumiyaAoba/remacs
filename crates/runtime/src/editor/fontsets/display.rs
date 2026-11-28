//! Build redisplay candidates using the live fontset and language priorities.

use std::collections::{HashMap, HashSet};

use crate::frontend::FontsetCandidate;
use crate::lisp::{Value, regexp};

use super::{
    DEFAULT_FONTSET, EmacsText, FrameRef, Interp, Rule, SymId, charset, decode_rules,
    family_for_spec, font_spec_prop, frame_fontset, frame_rule_value, matching_groups, misc,
    named_rule_value, registries, registry_for_spec, script_table,
};

struct DisplayRules<'a> {
    interp: &'a Interp,
    frame_name: Option<EmacsText>,
    frame: Vec<Rule>,
    default: Vec<Rule>,
    script_table: Value,
    representatives: HashMap<SymId, (String, bool)>,
    otf_scripts: HashMap<SymId, SymId>,
    charset_order: Vec<SymId>,
    encodings: Vec<(regexp::Regex, SymId)>,
    languages: Vec<String>,
}

impl<'a> DisplayRules<'a> {
    fn new(i: &'a Interp, frame: &FrameRef) -> Self {
        let frame_name = frame_fontset(i, frame);
        let frame = frame_name.as_ref().map_or_else(
            || frame_rule_value(i, frame),
            |name| named_rule_value(i, name),
        );
        let default = named_rule_value(i, &EmacsText::from(DEFAULT_FONTSET));
        Self {
            interp: i,
            frame_name,
            frame: decode_rules(i, frame),
            default: decode_rules(i, default),
            script_table: script_table(i),
            representatives: variable_alist(i, "script-representative-chars")
                .filter_map(|(script, characters)| {
                    let script = i.sym_id(&script)?;
                    let any = matches!(characters, Value::Vec(_));
                    let characters = match characters {
                        Value::Vec(chars) => chars.borrow().clone(),
                        chars => chars.list_to_vec().ok()?,
                    };
                    let sample = characters
                        .iter()
                        .filter_map(Value::int)
                        .filter_map(|code| u32::try_from(code).ok().and_then(char::from_u32))
                        .collect::<String>();
                    Some((script, (sample, any)))
                })
                .collect(),
            otf_scripts: variable_alist(i, "otf-script-alist")
                .filter_map(|(tag, script)| Some((i.sym_id(&tag)?, i.sym_id(&script)?)))
                .collect(),
            charset_order: charset::preferred_charsets(i),
            encodings: variable_alist(i, "font-encoding-alist")
                .filter_map(|(pattern, encoding)| {
                    let Value::Str(pattern) = pattern else {
                        return None;
                    };
                    let encoding = match encoding {
                        Value::Cons(pair) => pair.borrow().car.clone(),
                        encoding => encoding,
                    };
                    let regex = regexp::compile_case(&pattern.borrow(), true).ok()?;
                    Some((regex, i.sym_id(&encoding)?))
                })
                .collect(),
            languages: i
                .q_soft("current-iso639-language")
                .map(|key| language_names(i, i.symbol_value(key)))
                .unwrap_or_default(),
        }
    }

    fn candidate(&self, font: &Value) -> Option<(usize, FontsetCandidate)> {
        let i = self.interp;
        let family = family_for_spec(i, font).map(|name| name.to_unicode_lossy());
        let registry = match registry_for_spec(i, font) {
            Value::Str(registry) => registry.borrow().to_unicode_lossy(),
            _ => String::new(),
        };
        let mut languages = font_spec_prop(i, font, ":lang")
            .map(|value| language_names(i, value))
            .unwrap_or_default();
        let otf = font_spec_prop(i, font, ":otf").filter(Value::truthy);
        let script = otf
            .as_ref()
            .and_then(|value| match value {
                Value::Cons(pair) => i
                    .sym_id(&pair.borrow().car)
                    .and_then(|tag| self.otf_scripts.get(&tag).copied()),
                _ => None,
            })
            .or_else(|| font_spec_prop(i, font, ":script").and_then(|script| i.sym_id(&script)));
        let mut representative = script
            .and_then(|script| self.representatives.get(&script))
            .cloned();
        if !matches!(
            registry.as_str(),
            "" | "iso10646-1" | "unicode-bmp" | "ascii-0"
        ) {
            let descriptor = registries::REGISTRIES
                .iter()
                .find(|(name, _, _)| super::super::fonts::wildcard_matches(&registry, name));
            if let Some((_, sample, language)) = descriptor {
                representative = Some(((*sample).to_owned(), false));
                if let Some(language) = language {
                    languages.insert(0, (*language).to_owned());
                }
            } else if family.is_none() {
                return None;
            }
        }
        if family.is_none() && languages.is_empty() && representative.is_none() {
            return None;
        }
        let score = if otf.is_some() {
            0
        } else {
            let name = format!("{}-{registry}", family.as_deref().unwrap_or(""))
                .chars()
                .collect::<Vec<_>>();
            let encoding = self.encodings.iter().find_map(|(regex, charset)| {
                regexp::search(
                    regex,
                    &name,
                    0,
                    &regexp::std_syntax,
                    &regexp::no_cat,
                    regexp::NO_POINT,
                )
                .map(|_| *charset)
            });
            if let Some(encoding) = encoding {
                self.charset_order
                    .iter()
                    .position(|id| *id == encoding)
                    .unwrap_or(self.charset_order.len())
            } else {
                usize::from(
                    languages
                        .iter()
                        .any(|language| !self.languages.contains(language)),
                )
            }
        };
        let (sample, match_any_sample) = representative.unwrap_or_default();
        Some((
            score,
            FontsetCandidate {
                family,
                languages,
                sample,
                match_any_sample,
            },
        ))
    }

    fn for_character(&self, character: char) -> Vec<DisplayCandidate> {
        let code = u32::from(character) as i128;
        let script = misc::char_table_ref(self.interp, &self.script_table, code as usize);
        let [frame, frame_fallback] = matching_groups(self.interp, &self.frame, code, &script);
        let [default, default_fallback] =
            matching_groups(self.interp, &self.default, code, &script);
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        let default_name = Some(EmacsText::from(DEFAULT_FONTSET));
        for (group, name) in [
            (frame, &self.frame_name),
            (default, &default_name),
            (frame_fallback, &self.frame_name),
            (default_fallback, &default_name),
        ] {
            let mut ordered = group
                .iter()
                .take_while(|font| !font.is_nil())
                .filter_map(|font| {
                    self.candidate(font)
                        .map(|(score, candidate)| (score, candidate, font))
                })
                .collect::<Vec<_>>();
            ordered.sort_by_key(|(score, _, _)| *score);
            for (_, candidate, font) in ordered {
                if seen.insert(candidate.clone()) {
                    candidates.push(DisplayCandidate {
                        candidate,
                        name: name.clone(),
                        font: font.clone(),
                    });
                }
            }
            if group.iter().any(Value::is_nil) {
                break;
            }
        }
        candidates
    }
}

pub(crate) struct DisplayCandidate {
    pub(crate) candidate: FontsetCandidate,
    pub(super) name: Option<EmacsText>,
    pub(super) font: Value,
}

fn variable_alist<'a>(i: &'a Interp, name: &str) -> impl Iterator<Item = (Value, Value)> + 'a {
    i.q_soft(name)
        .and_then(|key| i.symbol_value(key).list_to_vec().ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|value| match value {
            Value::Cons(pair) => {
                let pair = pair.borrow();
                Some((pair.car.clone(), pair.cdr.clone()))
            }
            _ => None,
        })
}

fn language_names(i: &Interp, spec: Value) -> Vec<String> {
    let values = if matches!(spec, Value::Cons(_)) {
        spec.list_to_vec().unwrap_or_default()
    } else {
        vec![spec]
    };
    values
        .into_iter()
        .filter_map(|value| match value {
            Value::Sym(symbol) => Some(i.symbol_name(symbol)),
            Value::Str(name) => Some(name.borrow().to_unicode_lossy()),
            _ => None,
        })
        .collect()
}

pub(crate) fn fallbacks_for_character(
    i: &Interp,
    frame: &FrameRef,
    ch: char,
) -> Vec<DisplayCandidate> {
    if ch.is_ascii() {
        return Vec::new();
    }
    DisplayRules::new(i, frame).for_character(ch)
}

pub(crate) fn remember_frame_openings(
    i: &mut Interp,
    frame_id: usize,
    opened: Vec<crate::frontend::OpenedFontsetCandidate>,
) {
    if opened.is_empty() {
        return;
    }
    let Some(frame) = i.frames.iter().find(|frame| frame.borrow().id == frame_id) else {
        return;
    };
    let rules = DisplayRules::new(i, frame);
    let mut by_character = HashMap::new();
    for entry in &opened {
        by_character
            .entry(entry.character)
            .or_insert_with(|| rules.for_character(entry.character));
    }
    for entry in opened {
        if let Some(rule) = by_character[&entry.character].get(entry.index) {
            super::remember_opened_font(i, frame_id, entry.character, rule, &entry.name);
        }
    }
}

pub(crate) fn fallbacks_for_characters(
    i: &Interp,
    frame: &FrameRef,
    characters: impl IntoIterator<Item = char>,
) -> HashMap<char, Vec<FontsetCandidate>> {
    let characters = characters
        .into_iter()
        .filter(|ch| !ch.is_ascii())
        .collect::<HashSet<_>>();
    if characters.is_empty() {
        return HashMap::new();
    }
    let rules = DisplayRules::new(i, frame);
    characters
        .into_iter()
        .filter_map(|character| {
            let candidates = rules.for_character(character);
            (!candidates.is_empty()).then(|| {
                (
                    character,
                    candidates
                        .into_iter()
                        .map(|entry| entry.candidate)
                        .collect(),
                )
            })
        })
        .collect()
}
