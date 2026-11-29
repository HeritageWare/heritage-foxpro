//! Read physical FoxPro memo text blocks shared by project and form files.

pub(super) const HEADER_SIZE: usize = 512;

pub(super) struct Blocks<'a> {
    bytes: &'a [u8],
    pub block_size: usize,
}

pub(super) enum BlockError {
    Invalid(&'static str),
    TextLimit,
}

impl<'a> Blocks<'a> {
    pub(super) fn optional(bytes: &'a [u8]) -> Result<Option<Self>, &'static str> {
        (!bytes.is_empty()).then(|| Self::new(bytes)).transpose()
    }

    pub(super) fn new(bytes: &'a [u8]) -> Result<Self, &'static str> {
        let header = bytes.get(..HEADER_SIZE).ok_or("truncated file header")?;
        let block_size = usize::from(u16::from_be_bytes([header[6], header[7]]));
        if block_size == 0 {
            return Err("zero block size");
        }
        Ok(Self { bytes, block_size })
    }

    pub(super) fn text(&self, block: u32, limit: usize) -> Result<&'a [u8], BlockError> {
        self.read(block, limit, true)
    }

    pub(super) fn payload(&self, block: u32, limit: usize) -> Result<&'a [u8], BlockError> {
        self.read(block, limit, false)
    }

    fn read(&self, block: u32, limit: usize, text: bool) -> Result<&'a [u8], BlockError> {
        let offset = usize::try_from(block)
            .ok()
            .and_then(|block| block.checked_mul(self.block_size))
            .filter(|&offset| offset >= HEADER_SIZE)
            .ok_or(BlockError::Invalid("offset outside the memo record area"))?;
        let tail = self
            .bytes
            .get(offset..)
            .ok_or(BlockError::Invalid("offset outside the file"))?;
        let [kind, length, ..] = tail.as_chunks::<4>().0 else {
            return Err(BlockError::Invalid("truncated block header"));
        };
        if text && u32::from_be_bytes(*kind) != 1 {
            return Err(BlockError::Invalid("expected a text block"));
        }
        let length =
            usize::try_from(u32::from_be_bytes(*length)).map_err(|_| BlockError::TextLimit)?;
        if length > limit {
            return Err(BlockError::TextLimit);
        }
        tail[8..]
            .get(..length)
            .ok_or(BlockError::Invalid("truncated block text"))
    }
}

pub(super) fn empty() -> Vec<u8> {
    let mut bytes = vec![0; HEADER_SIZE];
    bytes[..4].copy_from_slice(&1_u32.to_be_bytes());
    bytes[6..8].copy_from_slice(&(HEADER_SIZE as u16).to_be_bytes());
    bytes
}

pub(super) fn append(bytes: &mut Vec<u8>, text: &[u8], limit: usize) -> Result<u32, String> {
    let block_size = Blocks::new(bytes)?.block_size;
    let block = bytes.len().div_ceil(block_size);
    let offset = block * block_size;
    let end = (offset + 8 + text.len()).div_ceil(block_size) * block_size;
    if end > limit {
        return Err("memo size limit exceeded".into());
    }
    bytes.resize(offset, 0);
    bytes.extend_from_slice(&1_u32.to_be_bytes());
    bytes.extend_from_slice(&(text.len() as u32).to_be_bytes());
    bytes.extend_from_slice(text);
    bytes.resize(end, 0);
    bytes[..4].copy_from_slice(&((end / block_size) as u32).to_be_bytes());
    Ok(block as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_memo_accepts_empty_input_and_rejects_a_short_header() {
        assert!(matches!(Blocks::optional(&[]), Ok(None)));
        assert!(matches!(
            Blocks::optional(&[0; HEADER_SIZE - 1]),
            Err("truncated file header")
        ));
    }

    #[test]
    fn valid_header_does_not_allow_a_block_outside_the_file() {
        let bytes = empty();
        let blocks = Blocks::optional(&bytes).unwrap().unwrap();
        assert!(matches!(
            blocks.payload(2, 1024),
            Err(BlockError::Invalid("offset outside the file"))
        ));
    }
}
