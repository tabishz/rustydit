//! Per-tab file encodings (the status-bar Encoding picker).
//!
//! The buffer itself is always UTF-8 `String`; an encoding only
//! decides how bytes are decoded on open and encoded on save.
//! UTF-8 is the default. Decoding is lossy (unmappable sequences
//! become U+FFFD); encoding replaces unmappable characters with
//! `?`. UTF-16 writes a BOM, and all decoders accept one.

/// A file encoding a tab can be saved in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-8 (default; no BOM written).
    Utf8,
    /// UTF-16 little-endian (BOM written).
    Utf16Le,
    /// UTF-16 big-endian (BOM written).
    Utf16Be,
    /// ISO 8859-1 (Latin-1): bytes 0x00-0xFF map to U+0000-U+00FF.
    Latin1,
    /// ASCII: bytes >= 0x80 decode to U+FFFD, non-ASCII encodes
    /// to `?`.
    Ascii,
}

impl Encoding {
    /// Every encoding offered by the picker, default first.
    pub const ALL: [Encoding; 5] = [
        Encoding::Utf8,
        Encoding::Utf16Le,
        Encoding::Utf16Be,
        Encoding::Latin1,
        Encoding::Ascii,
    ];

    /// Status-bar / picker label.
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16Le => "UTF-16LE",
            Encoding::Utf16Be => "UTF-16BE",
            Encoding::Latin1 => "ISO 8859-1",
            Encoding::Ascii => "ASCII",
        }
    }

    /// Decodes `bytes` (BOM for this encoding stripped when
    /// present; unmappable sequences become U+FFFD).
    pub fn decode(self, bytes: &[u8]) -> String {
        match self {
            Encoding::Utf8 => {
                let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
                String::from_utf8_lossy(bytes).into_owned()
            }
            Encoding::Utf16Le => decode_utf16(bytes, true),
            Encoding::Utf16Be => decode_utf16(bytes, false),
            Encoding::Latin1 => bytes.iter().map(|&b| b as char).collect(),
            Encoding::Ascii => bytes
                .iter()
                .map(|&b| if b < 0x80 { b as char } else { '\u{FFFD}' })
                .collect(),
        }
    }

    /// Encodes `text` (unmappable characters become `?`;
    /// UTF-16 output starts with a BOM).
    pub fn encode(self, text: &str) -> Vec<u8> {
        match self {
            Encoding::Utf8 => text.as_bytes().to_vec(),
            Encoding::Utf16Le => encode_utf16(text, true),
            Encoding::Utf16Be => encode_utf16(text, false),
            Encoding::Latin1 => text
                .chars()
                .map(|c| {
                    if (c as u32) <= 0xFF {
                        c as u32 as u8
                    } else {
                        b'?'
                    }
                })
                .collect(),
            Encoding::Ascii => text
                .chars()
                .map(|c| {
                    if (c as u32) < 0x80 {
                        c as u32 as u8
                    } else {
                        b'?'
                    }
                })
                .collect(),
        }
    }

    /// Decodes file bytes, picking the encoding from a BOM when
    /// one is present and falling back to lossy UTF-8 otherwise.
    /// Returns the text plus the encoding it was decoded as.
    pub fn decode_auto(bytes: &[u8]) -> (String, Encoding) {
        if bytes.starts_with(&[0xFF, 0xFE]) {
            (Encoding::Utf16Le.decode(bytes), Encoding::Utf16Le)
        } else if bytes.starts_with(&[0xFE, 0xFF]) {
            (Encoding::Utf16Be.decode(bytes), Encoding::Utf16Be)
        } else {
            (Encoding::Utf8.decode(bytes), Encoding::Utf8)
        }
    }
}

/// Decodes UTF-16 (either byte order), stripping a matching BOM.
/// A trailing odd byte and unpaired surrogates become U+FFFD.
fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let bom: [u8; 2] = if little_endian {
        [0xFF, 0xFE]
    } else {
        [0xFE, 0xFF]
    };
    let bytes = bytes.strip_prefix(&bom).unwrap_or(bytes);
    let mut units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    if bytes.len() % 2 == 1 {
        units.push(0xFFFD);
    }
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Encodes UTF-16 with a BOM prefix.
fn encode_utf16(text: &str, little_endian: bool) -> Vec<u8> {
    let mut out: Vec<u8> = if little_endian {
        vec![0xFF, 0xFE]
    } else {
        vec![0xFE, 0xFF]
    };
    for unit in text.encode_utf16() {
        let bytes = if little_endian {
            unit.to_le_bytes()
        } else {
            unit.to_be_bytes()
        };
        out.extend_from_slice(&bytes);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_roundtrip_and_bom_strip() {
        let text = "héllo — ünïcode";
        assert_eq!(Encoding::Utf8.decode(&Encoding::Utf8.encode(text)), text);
        let mut bommed = vec![0xEF, 0xBB, 0xBF];
        bommed.extend_from_slice(text.as_bytes());
        assert_eq!(Encoding::Utf8.decode(&bommed), text);
        // No BOM is written for plain UTF-8.
        assert_eq!(Encoding::Utf8.encode("a"), b"a");
    }

    #[test]
    fn utf16_roundtrip_with_bom_both_orders() {
        let text = "héllo 😀";
        for enc in [Encoding::Utf16Le, Encoding::Utf16Be] {
            let bytes = enc.encode(text);
            assert_eq!(enc.decode(&bytes), text, "{}", enc.label());
        }
        assert_eq!(Encoding::Utf16Le.encode("a"), vec![0xFF, 0xFE, b'a', 0]);
        assert_eq!(Encoding::Utf16Be.encode("a"), vec![0xFE, 0xFF, 0, b'a']);
    }

    #[test]
    fn utf16_decode_tolerates_damage() {
        // Odd trailing byte -> replacement char, no panic.
        assert_eq!(Encoding::Utf16Le.decode(&[b'a', 0, 0x61]), "a\u{FFFD}");
        // Unpaired surrogate -> replacement char.
        assert_eq!(Encoding::Utf16Le.decode(&[0x00, 0xD8]), "\u{FFFD}");
        // BOM-only input decodes empty.
        assert_eq!(Encoding::Utf16Be.decode(&[0xFE, 0xFF]), "");
    }

    #[test]
    fn latin1_and_ascii_lossy_rules() {
        assert_eq!(Encoding::Latin1.decode(&[0x63, 0x61, 0x66, 0xE9]), "café");
        assert_eq!(Encoding::Latin1.encode("café €"), b"caf\xe9 ?");
        assert_eq!(Encoding::Latin1.encode("Ā"), b"?");
        assert_eq!(
            Encoding::Ascii.decode(&[b'a', 0xC3, 0xA9]),
            "a\u{FFFD}\u{FFFD}"
        );
        assert_eq!(Encoding::Ascii.encode("café"), b"caf?");
    }

    #[test]
    fn decode_auto_sniffs_boms() {
        let (text, enc) = Encoding::decode_auto(&Encoding::Utf16Le.encode("hé"));
        assert_eq!((text.as_str(), enc), ("hé", Encoding::Utf16Le));
        let (text, enc) = Encoding::decode_auto(&Encoding::Utf16Be.encode("hé"));
        assert_eq!((text.as_str(), enc), ("hé", Encoding::Utf16Be));
        let (text, enc) = Encoding::decode_auto("plain".as_bytes());
        assert_eq!((text.as_str(), enc), ("plain", Encoding::Utf8));
        // Invalid UTF-8 without a BOM degrades lossily as UTF-8.
        let (text, enc) = Encoding::decode_auto(&[0x61, 0xFF, 0x62]);
        assert_eq!((text.as_str(), enc), ("a\u{FFFD}b", Encoding::Utf8));
    }
}
