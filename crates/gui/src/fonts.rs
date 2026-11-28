//! Font face enumeration on AppKit's main thread.

use cocoa::base::{id, nil};
use cocoa::foundation::{NSArray, NSInteger, NSRange, NSSize, NSString, NSUInteger};
use core_graphics::geometry::CGRect;
use objc::{class, msg_send, sel, sel_impl};
use remacs_runtime::frontend::{
    FontAtStyle, FontGlyph, FontInfo, FontsetCandidate, NativeFontFace, OpenedFont, font_family_and_size, font_name_style,
    format_font_xlfd,
};

use super::appkit_string;

mod variations;
pub(super) use variations::font_variation_glyphs;
mod shaping;
pub(super) use shaping::shape_font_glyphs;
mod fontsets;

pub(super) fn font_family_alias(family: &str) -> Option<String> {
    if !family.eq_ignore_ascii_case("Sans Serif") {
        return None;
    }
    let font: id = unsafe { msg_send![class!(NSFont), userFontOfSize: 0.0_f64] };
    if font == nil {
        return None;
    }
    appkit_string(unsafe { msg_send![font, familyName] })
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontGetSize(font: id) -> f64;
    fn CTFontGetAscent(font: id) -> f64;
    fn CTFontGetDescent(font: id) -> f64;
    fn CTFontGetLeading(font: id) -> f64;
    fn CTFontGetSymbolicTraits(font: id) -> u32;
    fn CTFontCreateForString(font: id, string: id, range: NSRange) -> id;
    fn CTFontGetGlyphsForCharacters(
        font: id,
        characters: *const u16,
        glyphs: *mut u16,
        count: isize,
    ) -> bool;
    fn CTFontGetAdvancesForGlyphs(
        font: id,
        orientation: u32,
        glyphs: *const u16,
        advances: *mut NSSize,
        count: isize,
    ) -> f64;
    fn CTFontGetBoundingRectsForGlyphs(
        font: id,
        orientation: u32,
        glyphs: *const u16,
        rects: *mut CGRect,
        count: isize,
    ) -> CGRect;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGRectIntegral(rect: CGRect) -> CGRect;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: id);
}

struct OwnedCf(id);

impl OwnedCf {
    fn new(value: id) -> Option<Self> {
        (value != nil).then_some(Self(value))
    }
}

impl Drop for OwnedCf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

pub(super) fn font_faces(requested: Option<&str>) -> Vec<NativeFontFace> {
    unsafe {
        let manager: id = msg_send![class!(NSFontManager), sharedFontManager];
        let families: id = msg_send![manager, availableFontFamilies];
        let mut faces = Vec::new();
        for index in 0..NSArray::count(families) {
            let name = NSArray::objectAtIndex(families, index);
            let Some(family) = appkit_string(name) else {
                continue;
            };
            if requested.is_some_and(|requested| !family.eq_ignore_ascii_case(requested)) {
                continue;
            }
            let members: id = msg_send![manager, availableMembersOfFontFamily: name];
            if members == nil {
                continue;
            }
            for index in 0..NSArray::count(members) {
                let member = NSArray::objectAtIndex(members, index);
                if NSArray::count(member) < 4 {
                    continue;
                }
                let Some(postscript_name) = appkit_string(NSArray::objectAtIndex(member, 0)) else {
                    continue;
                };
                let number = NSArray::objectAtIndex(member, 2);
                let native_weight: NSInteger = msg_send![number, integerValue];
                let number = NSArray::objectAtIndex(member, 3);
                let traits: NSUInteger = msg_send![number, unsignedIntegerValue];
                let weight = match native_weight {
                    ..=1 => "thin",
                    2 => "extra-light",
                    3 => "light",
                    4..=5 => "regular",
                    6 => "medium",
                    7..=8 => "semi-bold",
                    9 => "bold",
                    10 => "extra-bold",
                    _ => "black",
                };
                let slant = if traits & 1 == 0 {
                    "normal"
                } else if postscript_name.to_ascii_lowercase().contains("oblique") {
                    "oblique"
                } else {
                    "italic"
                };
                let width = if traits & (0x10 | 0x40) != 0 {
                    "condensed"
                } else if traits & 0x20 != 0 {
                    "expanded"
                } else {
                    "normal"
                };
                faces.push(NativeFontFace {
                    family: family.clone(),
                    postscript_name,
                    weight: weight.to_owned(),
                    slant: slant.to_owned(),
                    width: width.to_owned(),
                    fixed_pitch: traits & 1024 != 0,
                });
            }
        }
        faces
    }
}

pub(super) fn font_info(name: &str, default_size: f64) -> Option<FontInfo> {
    let (family, size) = font_family_and_size(name);
    let face = select_face(&family, font_name_style(name))?;
    let font = open_font(&face.postscript_name, size.unwrap_or(default_size))?;
    Some(opened_font_info(font, &face))
}

pub(super) fn opened_font_at(
    family: &str,
    size: f64,
    style: &FontAtStyle,
    character: Option<char>,
    fallbacks: &[FontsetCandidate],
) -> Option<OpenedFont> {
    let face = select_face(family, style_names(style).map(Some))?;
    let font = open_font(&face.postscript_name, size)?;
    if let Some(character) = character.filter(|character| glyph_code(font, *character).is_none()) {
        if let Some((fallback_index, face)) = matching_fallback_face(style, character, fallbacks)
            && let Some(font) = open_font(&face.postscript_name, size)
        {
            let info = opened_font_info(font, &face);
            return Some(OpenedFont { face, info, fallback_index: Some(fallback_index) });
        }
        if let Some((face, info)) = character_fallback(font, character) {
            return Some(OpenedFont { face, info, fallback_index: None });
        }
    }
    let info = opened_font_info(font, &face);
    Some(OpenedFont { face, info, fallback_index: None })
}

pub(super) fn fallback_face(
    style: &FontAtStyle,
    character: char,
    candidates: &[FontsetCandidate],
) -> Option<NativeFontFace> {
    matching_fallback_face(style, character, candidates).map(|(_, face)| face)
}

pub(super) fn matching_fallback_face(
    style: &FontAtStyle,
    character: char,
    candidates: &[FontsetCandidate],
) -> Option<(usize, NativeFontFace)> {
    let traits = style_names(style);
    candidates.iter().enumerate().find_map(|(index, candidate)| {
        fontsets::find_candidate_face(candidate, traits, character).map(|face| (index, face))
    })
}

fn style_names(style: &FontAtStyle) -> [&'static str; 3] {
    let weight = match style.weight.unwrap_or(if style.bold { 700 } else { 400 }) {
        ..=149 => "thin",
        150..=249 => "extra-light",
        250..=349 => "light",
        350..=449 => "regular",
        450..=549 => "medium",
        550..=649 => "semi-bold",
        650..=749 => "bold",
        750..=849 => "extra-bold",
        _ => "black",
    };
    let slant = if style.italic { "italic" } else { "normal" };
    let width = match style.width.unwrap_or(100) {
        ..=90 => "condensed",
        111.. => "expanded",
        _ => "normal",
    };
    [weight, slant, width]
}

fn character_fallback(font: id, character: char) -> Option<(NativeFontFace, FontInfo)> {
    unsafe {
        let text = NSString::alloc(nil).init_str(&character.to_string());
        let fallback = OwnedCf::new(CTFontCreateForString(
            font, text, NSRange::new(0, character.len_utf16() as _),
        ));
        let _: () = msg_send![text, release];
        let fallback = fallback?;
        let family = appkit_string(msg_send![fallback.0, familyName])?;
        let name = appkit_string(msg_send![fallback.0, fontName])?;
        let face = font_faces(Some(&family)).into_iter().find(|face| face.postscript_name == name)?;
        let info = opened_font_info(fallback.0, &face);
        Some((face, info))
    }
}

fn opened_font_info(font: id, face: &NativeFontFace) -> FontInfo {
    let characters: [u16; 95] = std::array::from_fn(|index| b' ' as u16 + index as u16);
    let mut glyphs = [0; 95];
    let mut advances = std::array::from_fn::<_, 95, _>(|_| NSSize::new(0.0, 0.0));
    let (size, mut ascent, descent, mut leading) = unsafe {
        CTFontGetGlyphsForCharacters(font, characters.as_ptr(), glyphs.as_mut_ptr(), 95);
        CTFontGetAdvancesForGlyphs(font, 1, glyphs.as_ptr(), advances.as_mut_ptr(), 95);
        (
            CTFontGetSize(font).round() as i128,
            CTFontGetAscent(font),
            CTFontGetDescent(font),
            CTFontGetLeading(font),
        )
    };
    if matches!(face.family.as_str(), "Courier" | "Helvetica" | "Times") {
        ascent += (ascent + descent) * 0.15;
    } else if face.family.starts_with("Hiragino") {
        leading *= 0.25;
        ascent += leading;
    }
    let ascent = ascent.round() as i128;
    let descent = (descent + leading).round() as i128;
    let space_width = if glyphs[0] == 0 {
        size
    } else {
        advances[0].width.round() as i128
    };
    let average_width = if glyphs.contains(&0) {
        space_width
    } else {
        advances
            .iter()
            .map(|advance| advance.width.round() as i128)
            .sum::<i128>()
            / 95
    };
    let spacing = if face.fixed_pitch { 100 } else { 0 };
    let opened_name = format_font_xlfd(
        &face.family,
        [&face.weight, &face.slant, &face.width],
        Some(size as i64),
        None,
        face.fixed_pitch,
    );
    let full_name = format!(
        "{}:pixelsize={size}:weight={}:slant={}:width={}:spacing={spacing}:scalable=true",
        face.family, face.weight, face.slant, face.width,
    );
    FontInfo {
        opened_name,
        full_name,
        size,
        height: ascent + descent,
        baseline_offset: 0,
        relative_compose: 0,
        default_ascent: 0,
        max_width: space_width,
        ascent,
        descent,
        space_width,
        average_width,
        filename: None,
    }
}

pub(super) fn font_has_char(name: &str, character: char) -> Option<bool> {
    let font = open_font(name, 0.0)?;
    Some(glyph_code(font, character).is_some())
}

pub(super) fn font_glyphs(
    name: &str,
    size: f64,
    characters: &[u32],
) -> Option<Vec<Option<FontGlyph>>> {
    let font = open_font(name, size)?;
    let space_width = monospace_space_width(font);
    Some(
        characters
            .iter()
            .map(|code| {
                let glyph = glyph_code(font, char::from_u32(*code)?)?;
                Some(glyph_metrics(font, glyph, space_width))
            })
            .collect(),
    )
}

fn glyph_code(font: id, character: char) -> Option<u16> {
    let mut units = [0; 2];
    let characters = character.encode_utf16(&mut units);
    let mut glyphs = [0; 2];
    let found = unsafe {
        CTFontGetGlyphsForCharacters(
            font,
            characters.as_ptr(),
            glyphs.as_mut_ptr(),
            characters.len() as isize,
        )
    };
    (found && glyphs[0] != 0).then_some(glyphs[0])
}

fn glyph_advance(font: id, glyph: u16) -> f64 {
    unsafe { CTFontGetAdvancesForGlyphs(font, 1, &glyph, std::ptr::null_mut(), 1) }
}

fn monospace_space_width(font: id) -> Option<f64> {
    let fixed_pitch = unsafe { CTFontGetSymbolicTraits(font) } & 1024 != 0;
    fixed_pitch.then(|| glyph_code(font, ' ').map_or(0.0, |glyph| glyph_advance(font, glyph).round()))
}

fn monospace_multiplier(advance: f64, space_width: f64) -> Option<f64> {
    if space_width == 0.0 {
        return None;
    }
    let multiplier = (advance / space_width).round();
    (multiplier > 1.0 && (advance / multiplier).round() == space_width).then_some(multiplier)
}

fn glyph_metrics(font: id, glyph: u16, space_width: Option<f64>) -> FontGlyph {
    let advance = glyph_advance(font, glyph);
    let mut width = advance.round();
    // Match the NS driver's fractional correction and LCD smoothing margin.
    const FRACTION_SCALE: f64 = 14.0;
    const LCD_MARGIN: f64 = 0.396_f32 as f64;
    let fraction = if let Some(space_width) = space_width {
        if let Some(multiplier) = monospace_multiplier(advance, space_width) {
            width = space_width * multiplier;
            ((advance / multiplier - space_width) * FRACTION_SCALE).round() * multiplier
                / FRACTION_SCALE
        } else {
            0.0
        }
    } else {
        ((advance - width) * FRACTION_SCALE).round() / FRACTION_SCALE
    };
    let mut bounds =
        unsafe { CTFontGetBoundingRectsForGlyphs(font, 1, &glyph, std::ptr::null_mut(), 1) };
    bounds.origin.x -= fraction / 2.0;
    if bounds.size.width > 0.0 {
        bounds.origin.x -= LCD_MARGIN;
        bounds.size.width += 2.0 * LCD_MARGIN;
    }
    let bounds = unsafe { CGRectIntegral(bounds) };
    FontGlyph {
        code: glyph,
        width: width as i64,
        left_bearing: bounds.origin.x as i64,
        right_bearing: (bounds.origin.x + bounds.size.width) as i64,
        ascent: (bounds.origin.y + bounds.size.height) as i64,
        descent: -bounds.origin.y as i64,
    }
}

fn select_face(family: &str, [weight, slant, width]: [Option<&str>; 3]) -> Option<NativeFontFace> {
    let faces = font_faces(Some(family));
    if faces.is_empty() {
        let font = open_font(family, 0.0)?;
        let family = appkit_string(unsafe { msg_send![font, familyName] })?;
        let name = appkit_string(unsafe { msg_send![font, fontName] })?;
        return font_faces(Some(&family))
            .into_iter()
            .find(|face| face.postscript_name == name);
    }
    let weight = match weight {
        None | Some("normal") => "regular",
        Some(weight) => weight,
    };
    let slant = match slant {
        None | Some("r") => "normal",
        Some("i") => "italic",
        Some("o") => "oblique",
        Some(slant) => slant,
    };
    let width = width.unwrap_or("normal");
    faces.into_iter().min_by_key(|face| {
        u8::from(face.width != width) * 4
            + u8::from(face.weight != weight) * 2
            + u8::from(face.slant != slant)
    })
}

fn open_font(name: &str, size: f64) -> Option<id> {
    if !(0.0..=f64::from(i32::MAX)).contains(&size) {
        return None;
    }
    unsafe {
        let name = NSString::alloc(nil).init_str(name);
        let font: id = msg_send![class!(NSFont), fontWithName: name size: size];
        let _: () = msg_send![name, release];
        (font != nil).then_some(font)
    }
}
