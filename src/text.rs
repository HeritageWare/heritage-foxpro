const EXTENDED: [char; 32] = [
    '€', '\u{0081}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{008d}', 'Ž',
    '\u{008f}', '\u{0090}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{009d}',
    'ž', 'Ÿ',
];

/// Decode a string using the Windows-1252 code page.
pub fn decode_windows_1252(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&byte| match byte {
            0x80..=0x9F => EXTENDED[usize::from(byte - 0x80)],
            _ => char::from(byte),
        })
        .collect()
}

pub(crate) fn encode_windows_1252(text: &str) -> Option<Vec<u8>> {
    text.chars()
        .map(|ch| {
            if matches!(ch, '\u{0000}'..='\u{007f}' | '\u{00a0}'..='\u{00ff}') {
                Some(ch as u8)
            } else {
                EXTENDED
                    .iter()
                    .position(|&value| value == ch)
                    .map(|index| 0x80 + index as u8)
            }
        })
        .collect()
}
