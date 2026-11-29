//! Text codecs for the Visual FoxPro file and runtime boundary.

use std::fmt;

// Upper halves of the Microsoft DOS code pages registered with Unicode.
// https://www.unicode.org/Public/MAPPINGS/VENDORS/MICSFT/PC/
const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ',
    'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ',
    'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕',
    '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦',
    '╠', '═', '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐',
    '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±',
    '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{00a0}',
];

const CP850_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ',
    'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', 'ø', '£', 'Ø', '×', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ',
    'ª', 'º', '¿', '®', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', 'Á', 'Â', 'À', '©',
    '╣', '║', '╗', '╝', '¢', '¥', '┐', '└', '┴', '┬', '├', '─', '┼', 'ã', 'Ã', '╚', '╔', '╩', '╦',
    '╠', '═', '╬', '¤', 'ð', 'Ð', 'Ê', 'Ë', 'È', 'ı', 'Í', 'Î', 'Ï', '┘', '┌', '█', '▄', '¦', 'Ì',
    '▀', 'Ó', 'ß', 'Ô', 'Ò', 'õ', 'Õ', 'µ', 'þ', 'Þ', 'Ú', 'Û', 'Ù', 'ý', 'Ý', '¯', '´',
    '\u{00ad}', '±', '‗', '¾', '¶', '§', '÷', '¸', '°', '¨', '·', '¹', '³', '²', '■', '\u{00a0}',
];

const WINDOWS_1252_C1: [char; 32] = [
    '€', '\u{0081}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{008d}', 'Ž',
    '\u{008f}', '\u{0090}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{009d}',
    'ž', 'Ÿ',
];

/// Code pages supported by the strict, lossless codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum CodePage {
    Cp437 = 437,
    Cp850 = 850,
    Windows1252 = 1252,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodePageError {
    Unsupported(u16),
    UndefinedByte {
        code_page: CodePage,
        offset: usize,
        byte: u8,
    },
    Unrepresentable {
        code_page: CodePage,
        /// Byte offset in the UTF-8 input.
        offset: usize,
        character: char,
    },
}

impl fmt::Display for CodePageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Unsupported(id) => write!(formatter, "unsupported code page {id}"),
            Self::UndefinedByte {
                code_page,
                offset,
                byte,
            } => write!(
                formatter,
                "undefined byte {byte:#04x} at offset {offset} in code page {}",
                code_page as u16
            ),
            Self::Unrepresentable {
                code_page,
                offset,
                character,
            } => write!(
                formatter,
                "U+{:04X} at UTF-8 byte offset {offset} is unrepresentable in code page {}",
                u32::from(character),
                code_page as u16
            ),
        }
    }
}

impl std::error::Error for CodePageError {}

impl TryFrom<u16> for CodePage {
    type Error = CodePageError;

    fn try_from(id: u16) -> Result<Self, Self::Error> {
        match id {
            437 => Ok(Self::Cp437),
            850 => Ok(Self::Cp850),
            1252 => Ok(Self::Windows1252),
            _ => Err(CodePageError::Unsupported(id)),
        }
    }
}

impl CodePage {
    /// Decode text without substitutes. DOS control bytes decode as controls.
    pub fn decode(self, bytes: &[u8]) -> Result<String, CodePageError> {
        bytes
            .iter()
            .enumerate()
            .map(|(offset, &byte)| match self {
                Self::Cp437 => Ok(decode_dos_byte(byte, &CP437_HIGH)),
                Self::Cp850 => Ok(decode_dos_byte(byte, &CP850_HIGH)),
                Self::Windows1252 if !undefined_windows_1252(byte) => {
                    Ok(decode_windows_1252_byte(byte))
                }
                Self::Windows1252 => Err(CodePageError::UndefinedByte {
                    code_page: self,
                    offset,
                    byte,
                }),
            })
            .collect()
    }

    /// Encode exact scalars without fallback, transliteration or normalization.
    pub fn encode(self, text: &str) -> Result<Vec<u8>, CodePageError> {
        text.char_indices()
            .map(|(offset, character)| {
                let byte = match self {
                    Self::Cp437 => encode_dos_char(character, &CP437_HIGH),
                    Self::Cp850 => encode_dos_char(character, &CP850_HIGH),
                    Self::Windows1252 => encode_windows_1252_char(character)
                        .filter(|&byte| !undefined_windows_1252(byte)),
                };
                byte.ok_or(CodePageError::Unrepresentable {
                    code_page: self,
                    offset,
                    character,
                })
            })
            .collect()
    }
}

fn decode_dos_byte(byte: u8, high: &[char; 128]) -> char {
    match byte {
        0x00..=0x7f => char::from(byte),
        _ => high[usize::from(byte - 0x80)],
    }
}

fn encode_dos_char(character: char, high: &[char; 128]) -> Option<u8> {
    if character.is_ascii() {
        Some(character as u8)
    } else {
        high.iter()
            .position(|&candidate| candidate == character)
            .map(|index| 0x80 + index as u8)
    }
}

fn undefined_windows_1252(byte: u8) -> bool {
    matches!(byte, 0x81 | 0x8d | 0x8f | 0x90 | 0x9d)
}

fn decode_windows_1252_byte(byte: u8) -> char {
    match byte {
        0x80..=0x9F => WINDOWS_1252_C1[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

fn encode_windows_1252_char(character: char) -> Option<u8> {
    if matches!(character, '\u{0000}'..='\u{007f}' | '\u{00a0}'..='\u{00ff}') {
        Some(character as u8)
    } else {
        WINDOWS_1252_C1
            .iter()
            .position(|&value| value == character)
            .map(|index| 0x80 + index as u8)
    }
}

/// Decode a string using the Windows-1252 code page.
/// Undefined byte slots are preserved as their corresponding C1 controls.
pub fn decode_windows_1252(bytes: &[u8]) -> String {
    bytes
        .iter()
        .copied()
        .map(decode_windows_1252_byte)
        .collect()
}

/// Encode the legacy Windows-1252 byte view, including round-tripped undefined bytes.
pub fn encode_windows_1252(text: &str) -> Option<Vec<u8>> {
    text.chars().map(encode_windows_1252_char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_distinct_text_at_the_same_byte_positions() {
        let bytes = [0x1b, 0x41, 0x9b, 0xb5, 0xe0];
        for (page, expected) in [
            (CodePage::Cp437, "\u{001b}A¢╡α"),
            (CodePage::Cp850, "\u{001b}AøÁÓ"),
            (CodePage::Windows1252, "\u{001b}A›µà"),
        ] {
            assert_eq!(CodePage::try_from(page as u16).unwrap(), page);
            assert_eq!(page.decode(&bytes).unwrap(), expected);
            assert_eq!(page.encode(expected).unwrap(), bytes);
        }
    }

    #[test]
    fn round_trips_every_defined_byte() {
        let bytes: Vec<_> = (0..=u8::MAX).collect();
        for page in [CodePage::Cp437, CodePage::Cp850] {
            assert_eq!(page.encode(&page.decode(&bytes).unwrap()).unwrap(), bytes);
        }
        let standard: Vec<_> = bytes
            .iter()
            .copied()
            .filter(|&byte| !undefined_windows_1252(byte))
            .collect();
        let page = CodePage::Windows1252;
        assert_eq!(
            page.encode(&page.decode(&standard).unwrap()).unwrap(),
            standard
        );
        assert_eq!(
            encode_windows_1252(&decode_windows_1252(&bytes)).unwrap(),
            bytes
        );
    }

    #[test]
    fn reports_unsupported_and_unrepresentable_inputs() {
        assert_eq!(CodePage::try_from(0), Err(CodePageError::Unsupported(0)));
        assert_eq!(
            CodePage::Windows1252.decode(&[b'A', 0x81]),
            Err(CodePageError::UndefinedByte {
                code_page: CodePage::Windows1252,
                offset: 1,
                byte: 0x81,
            })
        );
        assert!(CodePage::Windows1252.encode("\u{0081}").is_err());
        assert_eq!(
            CodePage::Cp437.encode("é€"),
            Err(CodePageError::Unrepresentable {
                code_page: CodePage::Cp437,
                offset: 2,
                character: '€',
            })
        );
    }
}
