use std::{borrow::Cow, collections::HashMap, rc::Rc};

/// External byte mappings for ASCII-compatible terminal input.
pub struct TerminalDecoder {
    pub(crate) single_bytes: Box<[u32; 128]>,
    pub(crate) lead_bytes: Vec<Option<TerminalLeadByte>>,
    pub(crate) iso_2022_jp: Option<Iso2022Jp>,
}

type TrailByteTable = Box<[u32; 256]>;

pub(crate) enum TerminalLeadByte {
    Pair(TrailByteTable),
    Triple(Vec<Option<TrailByteTable>>),
}

pub(crate) struct Iso2022Jp {
    pub(crate) roman: Box<[u32; 128]>,
    pub(crate) kanji: Vec<Box<[u32; 94]>>,
    pub(crate) old_kanji: Vec<Box<[u32; 94]>>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TerminalCharset {
    #[default]
    Ascii,
    Roman,
    Kanji,
    OldKanji,
}

impl TerminalCharset {
    fn escape(self) -> &'static [u8; 3] {
        match self {
            Self::Ascii => b"\x1b(B",
            Self::Roman => b"\x1b(J",
            Self::Kanji => b"\x1b$B",
            Self::OldKanji => b"\x1b$@",
        }
    }
}

pub enum TerminalDesignation {
    Unchanged,
    Incomplete,
    Select(TerminalCharset, usize),
}

impl TerminalDecoder {
    pub fn designation(&self, bytes: &[u8]) -> TerminalDesignation {
        use TerminalCharset::{Ascii, Kanji, OldKanji, Roman};

        if self.iso_2022_jp.is_none() || bytes.first() != Some(&0x1b) || bytes.len() < 2 {
            return TerminalDesignation::Unchanged;
        }
        let sequences: &[(&[u8], TerminalCharset)] = &[
            (Ascii.escape(), Ascii),
            (Roman.escape(), Roman),
            (Kanji.escape(), Kanji),
            (OldKanji.escape(), OldKanji),
            (b"\x1b$(B", Kanji),
            (b"\x1b$(@", OldKanji),
        ];
        for &(sequence, charset) in sequences {
            if bytes.starts_with(sequence) {
                return TerminalDesignation::Select(charset, sequence.len());
            }
            if sequence.starts_with(bytes) {
                return TerminalDesignation::Incomplete;
            }
        }
        TerminalDesignation::Unchanged
    }

    pub fn character(&self, bytes: &[u8], charset: TerminalCharset) -> Option<(u32, usize)> {
        let first = *bytes.first()?;
        if first < 128 {
            if let Some(jp) = &self.iso_2022_jp
                && (0x21..=0x7e).contains(&first)
            {
                let rows = match charset {
                    TerminalCharset::Ascii => return Some((first.into(), 1)),
                    TerminalCharset::Roman => return Some((jp.roman[usize::from(first)], 1)),
                    TerminalCharset::Kanji => &jp.kanji,
                    TerminalCharset::OldKanji => &jp.old_kanji,
                };
                let second = *bytes.get(1)?;
                if (0x21..=0x7e).contains(&second) {
                    let code = rows[usize::from(first - 0x21)][usize::from(second - 0x21)];
                    if code != 0 {
                        return Some((code, 2));
                    }
                }
            }
            return Some((first.into(), 1));
        }
        let index = usize::from(first - 128);
        if let Some(Some(lead)) = self.lead_bytes.get(index) {
            let second = usize::from(*bytes.get(1)?);
            let (code, length) = match lead {
                TerminalLeadByte::Pair(row) => (row[second], 2),
                TerminalLeadByte::Triple(rows) => match rows.get(second) {
                    Some(Some(row)) => (row[usize::from(*bytes.get(2)?)], 3),
                    _ => (0, 1),
                },
            };
            if code != 0 {
                return Some((code, length));
            }
        }
        Some((self.single_bytes[index], 1))
    }

    pub(crate) fn encoder(self) -> TerminalEncoder {
        let mut bytes = HashMap::new();
        if let Some(jp) = self.iso_2022_jp {
            for (index, code) in jp.roman.iter().copied().enumerate() {
                if code >= 128 && char::from_u32(code).is_some() {
                    bytes.insert(code, index as u32);
                }
            }
            for (index, row) in jp.kanji.iter().enumerate() {
                for (trailing, code) in row.iter().copied().enumerate() {
                    if code >= 128 && char::from_u32(code).is_some() {
                        let encoded = ((0x21 + index as u32) << 8) | (0x21 + trailing as u32);
                        bytes.entry(code).or_insert(encoded);
                    }
                }
            }
            return TerminalEncoder {
                bytes,
                iso_2022_jp: true,
            };
        }
        for (index, code) in self.single_bytes.iter().copied().enumerate() {
            if code >= 128 && char::from_u32(code).is_some() {
                bytes.entry(code).or_insert(128 + index as u32);
            }
        }
        for (index, lead) in self.lead_bytes.iter().enumerate() {
            let prefix = 128 + index as u32;
            match lead {
                Some(TerminalLeadByte::Pair(row)) => {
                    register_trailing_bytes(&mut bytes, prefix, row)
                }
                Some(TerminalLeadByte::Triple(rows)) => {
                    for (second, row) in rows.iter().enumerate() {
                        if let Some(row) = row {
                            register_trailing_bytes(&mut bytes, (prefix << 8) | second as u32, row);
                        }
                    }
                }
                None => {}
            }
        }
        TerminalEncoder {
            bytes,
            iso_2022_jp: false,
        }
    }
}

fn register_trailing_bytes(bytes: &mut HashMap<u32, u32>, prefix: u32, row: &[u32; 256]) {
    for (trailing, code) in row.iter().copied().enumerate() {
        if code >= 128 && char::from_u32(code).is_some() {
            let encoded = (prefix << 8) | trailing as u32;
            bytes
                .entry(code)
                .and_modify(|previous| *previous = (*previous).min(encoded))
                .or_insert(encoded);
        }
    }
}

/// Byte sequences used for rendering text on an ASCII-compatible terminal.
pub struct TerminalEncoder {
    bytes: HashMap<u32, u32>,
    iso_2022_jp: bool,
}

impl TerminalEncoder {
    pub(crate) fn encodes(&self, character: char) -> bool {
        character.is_ascii() || self.bytes.contains_key(&(character as u32))
    }

    pub(crate) fn display_escape(character: char) -> String {
        let code = character as u32;
        if code <= 0xffff {
            format!("\\u{code:04X}")
        } else {
            format!("\\U{code:06X}")
        }
    }

    pub fn display_text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let Some((first, _)) = text
            .char_indices()
            .find(|(_, character)| !self.encodes(*character))
        else {
            return Cow::Borrowed(text);
        };
        let mut rendered = text[..first].to_owned();
        for character in text[first..].chars() {
            if self.encodes(character) {
                rendered.push(character);
            } else {
                rendered.push_str(&Self::display_escape(character));
            }
        }
        Cow::Owned(rendered)
    }

    pub fn encode_display(&self, utf8: Vec<u8>) -> Vec<u8> {
        if utf8.is_ascii() {
            return utf8;
        }
        let Ok(text) = std::str::from_utf8(&utf8) else {
            return utf8;
        };
        if self.iso_2022_jp {
            return self.encode_iso_2022_jp(text);
        }
        let mut encoded = Vec::with_capacity(utf8.len());
        for character in text.chars() {
            if character.is_ascii() {
                encoded.push(character as u8);
            } else if let Some(bytes) = self.bytes.get(&(character as u32)) {
                encoded.extend(
                    bytes
                        .to_be_bytes()
                        .into_iter()
                        .skip_while(|byte| *byte == 0),
                );
            } else {
                encoded.push(b'?');
            }
        }
        encoded
    }

    fn encode_iso_2022_jp(&self, text: &str) -> Vec<u8> {
        let mut encoded = Vec::with_capacity(text.len());
        let mut charset = TerminalCharset::Ascii;
        for character in text.chars() {
            let (next, code) = if character.is_ascii() {
                (TerminalCharset::Ascii, u32::from(character))
            } else {
                match self.bytes.get(&(character as u32)).copied() {
                    Some(code) if code < 128 => (TerminalCharset::Roman, code),
                    Some(code) => (TerminalCharset::Kanji, code),
                    None => (TerminalCharset::Ascii, u32::from(b'?')),
                }
            };
            if charset != next {
                encoded.extend_from_slice(next.escape());
                charset = next;
            }
            if code >= 256 {
                encoded.push((code >> 8) as u8);
            }
            encoded.push(code as u8);
        }
        if charset != TerminalCharset::Ascii {
            encoded.extend_from_slice(TerminalCharset::Ascii.escape());
        }
        encoded
    }
}

pub enum TerminalCoding {
    Keyboard(Option<TerminalDecoder>),
    Display(Option<Rc<TerminalEncoder>>),
}
