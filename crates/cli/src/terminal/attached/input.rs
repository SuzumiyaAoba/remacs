//! Incremental decoding for an attached terminal's byte stream.
use remacs_runtime::editor::CHAR_META;
use remacs_runtime::frontend::{TerminalCharset, TerminalDecoder, TerminalDesignation, TerminalMetaMode};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Default)]
pub(super) struct Decoder {
    bytes: VecDeque<u8>,
    meta_mode: TerminalMetaMode,
    quit_char: Option<u8>,
    escape_since: Option<Instant>,
    control_string: bool,
    control_escape: bool,
    ansi_sequence: Option<AnsiSequence>,
    charset: TerminalCharset,
    paste: Option<Vec<u8>>,
    raw_prefix: Vec<u8>,
    raw_prefix_charset: Option<TerminalCharset>,
}

enum AnsiSequence {
    Prefix,
    Body,
}

pub(super) enum Input {
    Key { code: i128, quit: bool, raw: Vec<u8>, charset_before: TerminalCharset },
    Paste { bytes: Vec<u8>, raw_prefix: Vec<u8>, charset_before: TerminalCharset },
}

impl Decoder {
    pub(super) fn extend(&mut self, bytes: &[u8]) {
        self.bytes.extend(bytes);
    }

    pub(super) fn has_buffered_bytes(&self) -> bool {
        !self.bytes.is_empty() || self.paste.is_some() || !self.raw_prefix.is_empty()
    }

    pub(super) fn set_meta_mode(&mut self, mode: TerminalMetaMode) {
        self.meta_mode = mode;
    }

    pub(super) fn set_quit_char(&mut self, code: u8) {
        self.quit_char = Some(code);
    }

    pub(super) fn clear(&mut self) {
        *self = Self {
            meta_mode: self.meta_mode,
            quit_char: self.quit_char,
            ..Self::default()
        };
    }

    pub(super) fn reset_charset(&mut self, pending: &mut VecDeque<Input>) {
        self.charset = TerminalCharset::Ascii;
        self.ansi_sequence = None;
        self.raw_prefix_charset = None;
        // Queued events retain their decoded values, but their charset
        // checkpoints belong to the previous keyboard coding system.
        for event in pending {
            match event {
                Input::Key { charset_before, .. } | Input::Paste { charset_before, .. } => {
                    *charset_before = TerminalCharset::Ascii;
                }
            }
        }
    }

    pub(super) fn restore_pending_bytes(&mut self, pending: &mut VecDeque<Input>) {
        if pending.is_empty() && self.paste.is_none() && self.raw_prefix.is_empty() {
            return;
        }
        // Quit polling may have decoded a designation in bytes we are
        // putting back. Resume from the charset before the first such byte.
        if let Some(charset) = pending.front().map(|event| match event {
            Input::Key { charset_before, .. } | Input::Paste { charset_before, .. } => *charset_before,
        }).or(self.raw_prefix_charset.take()) {
            self.charset = charset;
        }
        let mut bytes = VecDeque::new();
        for input in pending.drain(..) {
            match input {
                Input::Key { raw, .. } => bytes.extend(raw),
                Input::Paste { bytes: text, raw_prefix, .. } => {
                    bytes.extend(raw_prefix);
                    bytes.extend(PASTE_START);
                    bytes.extend(text);
                    bytes.extend(PASTE_END);
                }
            }
        }
        bytes.extend(self.raw_prefix.drain(..));
        if let Some(partial) = self.paste.take() {
            bytes.extend(PASTE_START);
            bytes.extend(partial);
        }
        bytes.append(&mut self.bytes);
        self.bytes = bytes;
    }

    pub(super) fn next_raw(&mut self) -> Option<Input> {
        let byte = self.bytes.pop_front()?;
        self.escape_since = None;
        self.control_string = false;
        self.control_escape = false;
        self.ansi_sequence = None;
        let code = match self.meta_mode {
            TerminalMetaMode::Strip => i128::from(byte & 0x7f),
            TerminalMetaMode::Meta if byte >= 0x80 => i128::from(byte & 0x7f) | CHAR_META,
            _ => i128::from(byte),
        };
        Some(Input::Key {
            code,
            quit: code == i128::from(self.quit_char.unwrap_or(7)),
            raw: Vec::new(),
            charset_before: self.charset,
        })
    }

    pub(super) fn next(
        &mut self,
        no_more_input: bool,
        raw_escape_prefixes: &[u8],
        paste_enabled: bool,
        keyboard_decoder: Option<&TerminalDecoder>,
        capture_raw: bool,
    ) -> Option<Input> {
        self.decode(no_more_input, raw_escape_prefixes, paste_enabled, keyboard_decoder, capture_raw, true)
    }

    pub(super) fn next_character(&mut self, keyboard_decoder: Option<&TerminalDecoder>) -> Option<Input> {
        self.decode(false, &[], false, keyboard_decoder, false, false)
    }

    fn decode(
        &mut self,
        no_more_input: bool,
        raw_escape_prefixes: &[u8],
        paste_enabled: bool,
        keyboard_decoder: Option<&TerminalDecoder>,
        capture_raw: bool,
        join_escape: bool,
    ) -> Option<Input> {
        if self.paste.is_some() {
            return self.read_paste();
        }
        if let Some(decoder) = keyboard_decoder {
            while !self.control_string && self.ansi_sequence.is_none() {
                match decoder.designation(self.bytes.make_contiguous()) {
                    TerminalDesignation::Unchanged => break,
                    TerminalDesignation::Incomplete => return None,
                    TerminalDesignation::Select(charset, length) => {
                        let designation = self.bytes.drain(..length);
                        if capture_raw {
                            self.raw_prefix_charset.get_or_insert(self.charset);
                            self.raw_prefix.extend(designation);
                        }
                        self.charset = charset;
                        self.escape_since = None;
                    }
                }
            }
        }
        let bytes = self.bytes.make_contiguous();
        let in_control_string = self.control_string;
        let (code, count) = if in_control_string {
            let (key, count) = character(bytes, keyboard_decoder, TerminalCharset::Ascii)?;
            if key == 7 || (key == b'\\' as i128 && self.control_escape) {
                self.control_string = false;
            }
            self.control_escape = key == 27;
            (key, count)
        } else if let Some(state) = &self.ansi_sequence {
            let key = *bytes.first()?;
            self.ansi_sequence = match state {
                AnsiSequence::Prefix => Some(AnsiSequence::Body),
                AnsiSequence::Body if (0x20..=0x3f).contains(&key) => Some(AnsiSequence::Body),
                AnsiSequence::Body => None,
            };
            (i128::from(key), 1)
        } else if !join_escape && bytes.first() == Some(&27) {
            (27, 1)
        } else if bytes.first() == Some(&27) {
            let since = self.escape_since.get_or_insert_with(Instant::now);
            let expired = no_more_input && since.elapsed() >= Duration::from_millis(25);
            if paste_enabled && bytes.starts_with(PASTE_START) {
                self.bytes.drain(..PASTE_START.len());
                self.escape_since = None;
                self.paste = Some(Vec::new());
                return self.read_paste();
            }
            if paste_enabled && PASTE_START.starts_with(bytes) && !expired {
                return None;
            }
            if matches!(
                bytes,
                [27, b'P', b'0'..=b'?', ..] | [27, b']', b'0'..=b'9', ..]
            ) {
                // Preserve the string terminator ESC \\ for Lisp
                // terminal queries as two events, rather than M-\\.
                self.control_string = true;
                self.control_escape = false;
                (27, 1)
            } else if self.charset != TerminalCharset::Ascii
                && matches!(bytes.get(1), Some(b'[' | b'O'))
            {
                self.ansi_sequence = Some(AnsiSequence::Prefix);
                (27, 1)
            } else {
                escape(bytes, expired, raw_escape_prefixes, keyboard_decoder, self.meta_mode)?
            }
        } else {
            key_character(bytes, keyboard_decoder, self.charset, self.meta_mode)?
        };
        self.escape_since = None;
        let mut raw = std::mem::take(&mut self.raw_prefix);
        let consumed = self.bytes.drain(..count);
        if capture_raw {
            raw.extend(consumed);
        }
        Some(Input::Key {
            code,
            quit: code == i128::from(self.quit_char.unwrap_or(7)) && !in_control_string,
            raw,
            charset_before: self.raw_prefix_charset.take().unwrap_or(self.charset),
        })
    }

    fn read_paste(&mut self) -> Option<Input> {
        let bytes = self.bytes.make_contiguous();
        let end = bytes
            .windows(PASTE_END.len())
            .position(|part| part == PASTE_END);
        let consume = end.unwrap_or_else(|| bytes.len().saturating_sub(PASTE_END.len() - 1));
        self.paste
            .as_mut()
            .unwrap()
            .extend_from_slice(&bytes[..consume]);
        if let Some(end) = end {
            self.bytes.drain(..end + PASTE_END.len());
            return self.paste.take().map(|bytes| Input::Paste {
                bytes,
                raw_prefix: std::mem::take(&mut self.raw_prefix),
                charset_before: self.raw_prefix_charset.take().unwrap_or(self.charset),
            });
        }
        self.bytes.drain(..consume);
        None
    }
}

fn character(
    bytes: &[u8],
    keyboard_decoder: Option<&TerminalDecoder>,
    charset: TerminalCharset,
) -> Option<(i128, usize)> {
    if let Some(decoder) = keyboard_decoder {
        return decoder
            .character(bytes, charset)
            .map(|(code, size)| (i128::from(code), size));
    }
    let first = *bytes.first()?;
    let count = match first {
        0x00..=0x7f => return Some((i128::from(first), 1)),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return Some((i128::from(first), 1)),
    };
    let input = &bytes[..bytes.len().min(count)];
    match std::str::from_utf8(input) {
        Ok(text) => Some((text.chars().next()? as i128, count)),
        // A malformed sequence leaves each original byte available to
        // read-event. An incomplete sequence still waits for more input.
        Err(error) => error.error_len().map(|_| (i128::from(first), 1)),
    }
}

fn key_character(
    bytes: &[u8],
    keyboard_decoder: Option<&TerminalDecoder>,
    charset: TerminalCharset,
    meta_mode: TerminalMetaMode,
) -> Option<(i128, usize)> {
    let byte = *bytes.first()?;
    if byte >= 0x80 {
        let low_bits = i128::from(byte & 0x7f);
        match meta_mode {
            TerminalMetaMode::Strip => return Some((low_bits, 1)),
            TerminalMetaMode::Meta => return Some((low_bits | CHAR_META, 1)),
            TerminalMetaMode::Encoded | TerminalMetaMode::EightBit => {}
        }
    }
    let (code, count) = character(bytes, keyboard_decoder, charset)?;
    let code = if meta_mode == TerminalMetaMode::Encoded && (0x80..=0xff).contains(&code) {
        (code & 0x7f) | CHAR_META
    } else {
        code
    };
    Some((code, count))
}

fn escape(
    bytes: &[u8],
    expired: bool,
    raw_escape_prefixes: &[u8],
    keyboard_decoder: Option<&TerminalDecoder>,
    meta_mode: TerminalMetaMode,
) -> Option<(i128, usize)> {
    let Some(&second) = bytes.get(1) else {
        return expired.then_some((27, 1));
    };
    match second {
        // The terminal's input-decode-map translates these raw keys.
        b'O' | b'[' | 27 => Some((27, 1)),
        b']' | b'P' if bytes.len() == 2 && !expired => None,
        byte if raw_escape_prefixes.contains(&byte) => Some((27, 1)),
        _ => key_character(&bytes[1..], keyboard_decoder, TerminalCharset::Ascii, meta_mode)
            .map(|(key, count)| (key | CHAR_META, count + 1))
            .or_else(|| expired.then_some((27, 1))),
    }
}

#[cfg(test)]
mod tests {
    use super::{Decoder, Input, TerminalCharset};

    #[test]
    fn raw_reads_recover_prefetched_bytes_in_order() {
        let mut decoder = Decoder::default();
        decoder.extend(b"\xc3\xa9\xe6");
        let event = decoder.next(false, &[], false, None, true).unwrap();
        assert!(matches!(event, Input::Key { code: 233, .. }));
        let mut pending = std::collections::VecDeque::from([event]);
        decoder.restore_pending_bytes(&mut pending);
        for expected in [195, 169, 230] {
            assert!(matches!(decoder.next_raw(),
                Some(Input::Key { code, .. }) if code == expected));
        }
        assert!(pending.is_empty());
        assert!(decoder.next_raw().is_none());
        decoder.extend("日".as_bytes());
        assert!(matches!(decoder.next(false, &[], false, None, false),
            Some(Input::Key { code: 26085, .. })));
    }

    #[test]
    fn raw_reads_recover_a_designation_before_prefetched_paste() {
        let mut decoder = Decoder::default();
        // The ISO-2022 decoder consumed this designation before the paste.
        decoder.raw_prefix.extend_from_slice(b"\x1b$B");
        decoder.extend(b"\x1b[200~text\x1b[201~x");
        let paste = decoder.next(false, &[], true, None, true).unwrap();
        let mut pending = std::collections::VecDeque::from([paste]);
        decoder.restore_pending_bytes(&mut pending);
        let mut recovered = Vec::new();
        while let Some(Input::Key { code, .. }) = decoder.next_raw() {
            recovered.push(code as u8);
        }
        assert_eq!(recovered, b"\x1b$B\x1b[200~text\x1b[201~x");
    }

    #[test]
    fn restoring_prefetched_bytes_rewinds_the_speculative_charset() {
        let mut decoder = Decoder::default();
        decoder.raw_prefix_charset = Some(TerminalCharset::Ascii);
        decoder.raw_prefix.extend_from_slice(b"\x1b$B");
        decoder.charset = TerminalCharset::Kanji;
        decoder.extend(b"\x1b[200~text\x1b[201~");
        let event = decoder.next(false, &[], true, None, true).unwrap();
        decoder.charset = TerminalCharset::Roman;
        decoder.raw_prefix_charset = Some(TerminalCharset::Kanji);
        decoder.raw_prefix.extend_from_slice(b"\x1b(J");

        decoder.restore_pending_bytes(&mut std::collections::VecDeque::from([event]));
        assert!(decoder.charset == TerminalCharset::Ascii);
        assert!(decoder.raw_prefix_charset.is_none());
    }

    #[test]
    fn restoring_prefetched_bytes_keeps_the_new_keyboard_charset() {
        let mut decoder = Decoder::default();
        decoder.charset = TerminalCharset::Kanji;
        decoder.extend(b"q\x1b[200~text\x1b[201~");
        let mut pending = std::collections::VecDeque::from([
            decoder.next(false, &[], true, None, true).unwrap(),
            decoder.next(false, &[], true, None, true).unwrap(),
        ]);
        decoder.reset_charset(&mut pending);
        decoder.restore_pending_bytes(&mut pending);
        assert!(decoder.charset == TerminalCharset::Ascii);
        assert!(matches!(decoder.next_raw(), Some(Input::Key { code: 113, .. })));
    }

    #[test]
    fn high_bit_keyboard_modes_survive_queue_reset() {
        use super::{CHAR_META, TerminalMetaMode};
        let mut decoder = Decoder::default();
        for (mode, expected) in [
            (TerminalMetaMode::Strip, i128::from(b'a')),
            (TerminalMetaMode::Meta, i128::from(b'a') | CHAR_META),
            (TerminalMetaMode::EightBit, i128::from('é' as u32)),
        ] {
            decoder.set_meta_mode(mode);
            decoder.clear();
            if mode == TerminalMetaMode::EightBit {
                decoder.extend("é".as_bytes());
            } else {
                decoder.extend(&[0xe1]);
            }
            assert!(matches!(
                decoder.next(false, &[], false, None, false),
                Some(Input::Key { code, .. }) if code == expected
            ));
        }
    }

    #[test]
    fn encoded_meta_uses_decoded_character() {
        use super::{CHAR_META, TerminalMetaMode};
        let mut decoder = Decoder::default();
        decoder.set_meta_mode(TerminalMetaMode::Encoded);
        decoder.extend(&[0xc3]);
        assert!(decoder.next(false, &[], false, None, false).is_none());
        decoder.extend(&[0xa9]);
        assert!(matches!(
            decoder.next(false, &[], false, None, false),
            Some(Input::Key { code, .. }) if code == (105 | CHAR_META)
        ));
        decoder.extend("日".as_bytes());
        assert!(matches!(
            decoder.next(false, &[], false, None, false),
            Some(Input::Key { code, .. }) if code == '日' as i128
        ));
    }

    #[test]
    fn custom_quit_byte_survives_queue_reset() {
        let mut decoder = Decoder::default();
        decoder.set_quit_char(24);
        decoder.clear();
        decoder.extend(&[7, 24]);
        assert!(matches!(
            decoder.next(false, &[], false, None, false),
            Some(Input::Key { code: 7, quit: false, .. })
        ));
        assert!(matches!(
            decoder.next(false, &[], false, None, false),
            Some(Input::Key { code: 24, quit: true, .. })
        ));
    }

    #[test]
    fn bracketed_paste_preserves_bytes_across_reads() {
        let mut decoder = Decoder::default();
        decoder.extend(b"\x1b[20");
        assert!(decoder.next(false, &[], true, None, false).is_none());
        decoder.extend(b"0~\xe6\x97");
        assert!(decoder.next(false, &[], true, None, false).is_none());
        decoder.extend(b"\xa5\r\x07\x1b[201");
        assert!(decoder.next(false, &[], true, None, false).is_none());
        decoder.extend(b"~q");
        let Some(Input::Paste { bytes, .. }) = decoder.next(false, &[], true, None, false) else {
            panic!("missing paste");
        };
        assert_eq!(bytes, b"\xe6\x97\xa5\r\x07");
        assert!(matches!(
            decoder.next(false, &[], true, None, false),
            Some(Input::Key { code, quit: false, .. }) if code == i128::from(b'q')
        ));
    }
}
