//! Structural validation for a bounded FXP header and procedure-directory profile.

const HEADER_SIZE: usize = 16;
const ENTRY_SIZE: usize = 8;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_PROCEDURES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub version: u8,
    pub flags: u8,
    pub procedures: Vec<std::ops::Range<usize>>,
}

/// Validate a little-endian header and fixed-width directory of code spans.
pub fn validate(bytes: &[u8]) -> Result<Header, &'static str> {
    if !(HEADER_SIZE..=MAX_BYTES).contains(&bytes.len()) {
        return Err("FXP header is truncated or exceeds the input limit");
    }
    if bytes[..2] != [0xfe, 0xf2] {
        return Err("invalid FXP signature");
    }
    let read = |offset: usize| {
        u32::from_le_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .expect("validated field"),
        ) as usize
    };
    let directory = read(4);
    let count = read(8);
    let code = read(12);
    if count > MAX_PROCEDURES || directory < HEADER_SIZE || code >= bytes.len() {
        return Err("invalid FXP directory or code start");
    }
    let end = directory
        .checked_add(count * ENTRY_SIZE)
        .ok_or("invalid FXP directory size")?;
    if end > code {
        return Err("FXP procedure directory overlaps code");
    }
    let mut procedures = Vec::with_capacity(count);
    for offset in (directory..end).step_by(ENTRY_SIZE) {
        let start = read(offset);
        let length = read(offset + 4);
        let end = start
            .checked_add(length)
            .ok_or("invalid FXP procedure size")?;
        if start < code || length == 0 || end > bytes.len() {
            return Err("FXP procedure is outside the code span");
        }
        procedures.push(start..end);
    }
    let mut ordered = procedures.clone();
    ordered.sort_by_key(|span| span.start);
    if ordered.windows(2).any(|pair| pair[0].end > pair[1].start) {
        return Err("FXP procedures overlap");
    }
    Ok(Header {
        version: bytes[2],
        flags: bytes[3],
        procedures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_synthetic_procedure_spans() {
        let mut bytes = vec![0xfe, 0xf2, 9, 0];
        for value in [16_u32, 1, 24, 24, 2] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&[0, 1]);
        let header = validate(&bytes).unwrap();
        assert_eq!(header.version, 9);
        assert_eq!(header.procedures.len(), 1);
        assert_eq!(header.procedures[0], 24..26);
        for length in 0..bytes.len() {
            assert!(validate(&bytes[..length]).is_err());
        }
        bytes[16] = 23;
        assert!(validate(&bytes).is_err());
    }
    #[test]
    fn rejects_bad_signature_directory_overlap_and_overlapping_code() {
        let mut bytes = vec![0xfe, 0xf2, 9, 0];
        for value in [16_u32, 2, 32, 32, 3, 34, 2] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&[0; 4]);
        assert_eq!(validate(&bytes), Err("FXP procedures overlap"));
        bytes[24] = 35;
        bytes[28] = 1;
        assert!(validate(&bytes).is_ok());
        bytes[12] = 31;
        assert_eq!(
            validate(&bytes),
            Err("FXP procedure directory overlaps code")
        );
        bytes[4] = 15;
        assert_eq!(validate(&bytes), Err("invalid FXP directory or code start"));
        bytes[0] = 0;
        assert_eq!(validate(&bytes), Err("invalid FXP signature"));
    }
}
