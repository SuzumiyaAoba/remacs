//! Shape a glyph string on AppKit's thread using the opened Core Text font.

use cocoa::base::{id, nil};
use cocoa::foundation::{NSArray, NSPoint, NSString};
use objc::{class, msg_send, sel, sel_impl};
use remacs_runtime::frontend::ShapedFontGlyph;

use super::{OwnedCf, glyph_code, glyph_metrics, monospace_multiplier, monospace_space_width, open_font};

#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    location: isize,
    length: isize,
}

impl Range {
    fn end(self) -> isize {
        self.location + self.length
    }
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFEqual(first: id, second: id) -> u8;
    fn CFStringGetRangeOfComposedCharactersAtIndex(string: id, index: isize) -> Range;
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    static kCTFontAttributeName: id;
    static kCTKernAttributeName: id;
    static kCTLanguageAttributeName: id;
    fn CTFontCopyPostScriptName(font: id) -> id;
    fn CTLineCreateWithAttributedString(string: id) -> id;
    fn CTLineGetGlyphRuns(line: id) -> id;
    fn CTRunGetAttributes(run: id) -> id;
    fn CTRunGetGlyphCount(run: id) -> isize;
    fn CTRunGetStatus(run: id) -> u32;
    fn CTRunGetStringRange(run: id) -> Range;
    fn CTRunGetStringIndices(run: id, range: Range, indices: *mut isize);
    fn CTRunGetGlyphs(run: id, range: Range, glyphs: *mut u16);
    fn CTRunGetPositions(run: id, range: Range, positions: *mut NSPoint);
    fn CTRunGetTypographicBounds(
        run: id,
        range: Range,
        ascent: *mut f64,
        descent: *mut f64,
        leading: *mut f64,
    ) -> f64;
}

pub(super) fn preferred_family(sample: &str, language: Option<&str>) -> Option<String> {
    unsafe {
        let string: id = msg_send![NSString::alloc(nil).init_str(sample), autorelease];
        let attributes: id = msg_send![class!(NSMutableDictionary), dictionary];
        if let Some(language) = language {
            let language: id = msg_send![NSString::alloc(nil).init_str(language), autorelease];
            let _: () = msg_send![attributes, setObject: language forKey: kCTLanguageAttributeName];
        }
        let attributed: id = msg_send![class!(NSAttributedString), alloc];
        let attributed: id = msg_send![attributed, initWithString: string attributes: attributes];
        let attributed: id = msg_send![attributed, autorelease];
        let line = OwnedCf::new(CTLineCreateWithAttributedString(attributed))?;
        let runs = CTLineGetGlyphRuns(line.0);
        let mut selected: Option<(id, OwnedCf)> = None;
        for index in 0..NSArray::count(runs) {
            let run = NSArray::objectAtIndex(runs, index);
            let attributes = CTRunGetAttributes(run);
            let font: id = msg_send![attributes, objectForKey: kCTFontAttributeName];
            if font == nil {
                return None;
            }
            let name = OwnedCf::new(CTFontCopyPostScriptName(font))?;
            if let Some((_, previous)) = &selected {
                if CFEqual(name.0, previous.0) == 0 {
                    return None;
                }
            } else {
                selected = Some((font, name));
            }
        }
        let (font, _) = selected?;
        super::appkit_string(msg_send![font, familyName])
    }
}

struct RunGlyph {
    code: u16,
    character: u32,
    composed: Range,
    advance: f64,
    x: f64,
    y: f64,
}

pub(crate) fn shape_font_glyphs(
    name: &str,
    size: f64,
    characters: &[u32],
) -> Option<Vec<ShapedFontGlyph>> {
    let font = open_font(name, size)?;
    let mut text = String::new();
    let mut utf16_offsets = Vec::with_capacity(characters.len() + 1);
    let mut offset = 0;
    for &code in characters {
        let character = char::from_u32(code)?;
        text.push(character);
        utf16_offsets.push(offset);
        offset += character.len_utf16() as isize;
    }
    utf16_offsets.push(offset);
    unsafe {
        let string: id = msg_send![NSString::alloc(nil).init_str(&text), autorelease];
        let attributes: id = msg_send![class!(NSMutableDictionary), dictionary];
        let zero: id = msg_send![class!(NSNumber), numberWithFloat: 0.0_f32];
        let _: () = msg_send![attributes, setObject: font forKey: kCTFontAttributeName];
        let _: () = msg_send![attributes, setObject: zero forKey: kCTKernAttributeName];
        let attributed: id = msg_send![class!(NSAttributedString), alloc];
        let attributed: id = msg_send![attributed, initWithString: string attributes: attributes];
        let attributed: id = msg_send![attributed, autorelease];
        let line = OwnedCf::new(CTLineCreateWithAttributedString(attributed))?;
        let name = OwnedCf::new(CTFontCopyPostScriptName(font))?;
        let runs = CTLineGetGlyphRuns(line.0);
        let mut result = Vec::new();
        let mut total_advance = 0.0;
        let space_width = monospace_space_width(font);
        for index in 0..NSArray::count(runs) {
            let run = NSArray::objectAtIndex(runs, index);
            let attributes = CTRunGetAttributes(run);
            let run_font: id = msg_send![attributes, objectForKey: kCTFontAttributeName];
            if run_font == nil {
                return None;
            }
            if run_font != font {
                let run_name = OwnedCf::new(CTFontCopyPostScriptName(run_font))?;
                if CFEqual(name.0, run_name.0) == 0 {
                    return None;
                }
            }
            let glyphs = run_glyphs(run, string, characters, &utf16_offsets, &mut total_advance)?;
            let rtl = CTRunGetStatus(run) & 1 != 0;
            let range = CTRunGetStringRange(run);
            let mut minimum_start = range.end();
            // In logical order, a cluster ends at the next group's earliest
            // source position. This also includes characters absorbed by ligatures.
            let logical_to_visual = |index| if rtl { glyphs.len() - 1 - index } else { index };
            let mut next_starts = vec![0; glyphs.len()];
            for index in (0..glyphs.len()).rev() {
                next_starts[index] = minimum_start;
                minimum_start =
                    minimum_start.min(glyphs[logical_to_visual(index)].composed.location);
            }
            let mut start = range.location;
            let mut end = start;
            let mut cluster = 0;
            for (index, next_start) in next_starts.into_iter().enumerate() {
                end = end.max(glyphs[logical_to_visual(index)].composed.end());
                if next_start < end {
                    continue;
                }
                let from = utf16_offsets.binary_search(&start).ok()?;
                let to = utf16_offsets
                    .binary_search(&next_start)
                    .ok()?
                    .checked_sub(1)?;
                for member in cluster..=index {
                    let member = if rtl {
                        index - (member - cluster)
                    } else {
                        member
                    };
                    let glyph = &glyphs[logical_to_visual(member)];
                    let metrics = glyph_metrics(font, glyph.code, space_width);
                    let advance = space_width
                        .and_then(|width| {
                            monospace_multiplier(glyph.advance, width).map(|n| width * n)
                        })
                        .unwrap_or_else(|| glyph.advance.round())
                        as i64;
                    let x = glyph.x.round() as i64;
                    let y = (-glyph.y).round() as i64;
                    result.push(ShapedFontGlyph {
                        from,
                        to,
                        character: match char::from_u32(glyph.character) {
                            Some(character) if glyph_code(font, character) == Some(glyph.code) => {
                                glyph.character
                            }
                            _ => 0,
                        },
                        adjustment: (x != 0 || y != 0 || advance != metrics.width)
                            .then_some([x, y, advance]),
                        metrics,
                    });
                }
                start = next_start;
                end = start;
                cluster = index + 1;
            }
            if cluster != glyphs.len() {
                return None;
            }
        }
        Some(result)
    }
}

fn run_glyphs(
    run: id,
    string: id,
    characters: &[u32],
    utf16_offsets: &[isize],
    total_advance: &mut f64,
) -> Option<Vec<RunGlyph>> {
    unsafe {
        (0..CTRunGetGlyphCount(run))
            .map(|location| {
                let range = Range {
                    location,
                    length: 1,
                };
                let mut index = 0;
                let mut code = 0;
                let mut position = NSPoint::new(0.0, 0.0);
                CTRunGetStringIndices(run, range, &mut index);
                CTRunGetGlyphs(run, range, &mut code);
                CTRunGetPositions(run, range, &mut position);
                let x = position.x - *total_advance;
                let end = position.x
                    + CTRunGetTypographicBounds(
                        run,
                        range,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                let advance = (end - *total_advance).max(0.0);
                *total_advance += advance;
                let character = *characters.get(utf16_offsets.binary_search(&index).ok()?)?;
                Some(RunGlyph {
                    code,
                    character,
                    composed: CFStringGetRangeOfComposedCharactersAtIndex(string, index),
                    advance,
                    x,
                    y: position.y,
                })
            })
            .collect()
    }
}
