//! Core Text fontset matching by representative characters and design language.

use std::cell::RefCell;
use std::collections::HashMap;

use cocoa::base::{BOOL, YES, id, nil};
use cocoa::foundation::{NSArray, NSString};
use objc::{msg_send, sel, sel_impl};
use remacs_runtime::frontend::{FontsetCandidate, NativeFontFace};

use super::{OwnedCf, appkit_string, font_faces, glyph_code, open_font};

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCopySupportedLanguages(font: id) -> id;
    fn CTFontManagerCopyAvailableFontFamilyNames() -> id;
}

thread_local! {
    static MATCHING_FACES: RefCell<HashMap<FontsetCandidate, Vec<NativeFontFace>>> =
        RefCell::default();
}

pub(super) fn find_candidate_face(
    candidate: &FontsetCandidate,
    traits: [&str; 3],
    character: char,
) -> Option<NativeFontFace> {
    MATCHING_FACES.with_borrow_mut(|cache| {
        let faces = cache
            .entry(candidate.clone())
            .or_insert_with(|| matching_faces(candidate));
        let mut best = None;
        let mut best_score = u8::MAX;
        for face in faces {
            let score = style_score(face, traits);
            if score < best_score
                && open_font(&face.postscript_name, 12.0)
                    .is_some_and(|font| glyph_code(font, character).is_some())
            {
                best = Some(face.clone());
                if score == 0 {
                    break;
                }
                best_score = score;
            }
        }
        best
    })
}

fn style_score(face: &NativeFontFace, [weight, slant, width]: [&str; 3]) -> u8 {
    u8::from(face.width != width) * 4
        + u8::from(face.weight != weight) * 2
        + u8::from(face.slant != slant)
}

fn matching_faces(candidate: &FontsetCandidate) -> Vec<NativeFontFace> {
    if let Some(family) = &candidate.family {
        return font_faces(Some(family))
            .into_iter()
            .filter(|face| satisfies(face, candidate))
            .collect();
    }
    let preferred = if candidate.sample.is_empty() || candidate.match_any_sample {
        None
    } else {
        super::shaping::preferred_family(
            &candidate.sample,
            candidate.languages.first().map(String::as_str),
        )
    };
    let mut by_family = HashMap::<String, Vec<NativeFontFace>>::new();
    for face in font_faces(None) {
        by_family.entry(face.family.clone()).or_default().push(face);
    }
    let mut matching = Vec::new();
    let mut append_family = |family: &str| {
        if let Some(faces) = by_family.remove(family) {
            matching.extend(faces.into_iter().filter(|face| satisfies(face, candidate)));
        }
    };
    if let Some(preferred) = preferred {
        append_family(&preferred);
    }
    if let Some(families) = OwnedCf::new(unsafe { CTFontManagerCopyAvailableFontFamilyNames() }) {
        for index in 0..unsafe { NSArray::count(families.0) } {
            let name = unsafe { NSArray::objectAtIndex(families.0, index) };
            if let Some(family) = appkit_string(name)
                && !family.starts_with('.')
                && family != "LastResort"
            {
                append_family(&family);
            }
        }
    }
    matching
}

fn satisfies(face: &NativeFontFace, candidate: &FontsetCandidate) -> bool {
    let Some(font) = open_font(&face.postscript_name, 12.0) else {
        return false;
    };
    if !candidate.sample.is_empty() {
        let mut glyphs = candidate
            .sample
            .chars()
            .map(|ch| glyph_code(font, ch).is_some());
        let supported = if candidate.match_any_sample {
            glyphs.any(|has_glyph| has_glyph)
        } else {
            glyphs.all(|has_glyph| has_glyph)
        };
        if !supported {
            return false;
        }
    }
    if candidate.languages.is_empty() {
        return true;
    }
    let Some(languages) = OwnedCf::new(unsafe { CTFontCopySupportedLanguages(font) }) else {
        return false;
    };
    unsafe {
        candidate.languages.iter().all(|language| {
            let name: id = msg_send![NSString::alloc(nil).init_str(language), autorelease];
            let supported: BOOL = msg_send![languages.0, containsObject: name];
            if supported == YES || language != "zh-Hans" {
                supported == YES
            } else {
                let chinese: id = msg_send![NSString::alloc(nil).init_str("zh"), autorelease];
                let supported: BOOL = msg_send![languages.0, containsObject: chinese];
                supported == YES
            }
        })
    }
}
