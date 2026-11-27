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
    pub(super) fn new(bytes: &'a [u8]) -> Result<Self, &'static str> {
        let header = bytes.get(..HEADER_SIZE).ok_or("truncated file header")?;
        let block_size = usize::from(u16::from_be_bytes([header[6], header[7]]));
        if block_size == 0 {
            return Err("zero block size");
        }
        Ok(Self { bytes, block_size })
    }

    pub(super) fn text(&self, block: u32, limit: usize) -> Result<&'a [u8], BlockError> {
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
        if u32::from_be_bytes(*kind) != 1 {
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
