//! The V8 block header used by platform help and Designer's ordinary forms.
pub const BLOCK_HEADER: usize = 31;
pub const FILE_HEADER: usize = 16;
pub const TERMINATOR: u32 = 0x7fff_ffff;

#[derive(Debug, PartialEq, Eq)]
pub enum ContainerError {
    TruncatedBlock,
    BadBlockHeader,
}

pub struct BlockHeader {
    pub data_size: usize,
    pub page_size: usize,
    pub next_page: u32,
}

pub fn read_block_header(bytes: &[u8], offset: usize) -> Result<BlockHeader, ContainerError> {
    let end = offset
        .checked_add(BLOCK_HEADER)
        .ok_or(ContainerError::TruncatedBlock)?;
    let raw = bytes
        .get(offset..end)
        .ok_or(ContainerError::TruncatedBlock)?;
    if &raw[..2] != b"\r\n" || &raw[BLOCK_HEADER - 2..] != b"\r\n" {
        return Err(ContainerError::BadBlockHeader);
    }
    let text = std::str::from_utf8(&raw[2..BLOCK_HEADER - 2])
        .map_err(|_| ContainerError::BadBlockHeader)?;
    let mut fields = text.split(' ');
    let mut next = || {
        u32::from_str_radix(fields.next().ok_or(ContainerError::BadBlockHeader)?, 16)
            .map_err(|_| ContainerError::BadBlockHeader)
    };
    Ok(BlockHeader {
        data_size: next()? as usize,
        page_size: next()? as usize,
        next_page: next()?,
    })
}

pub mod streams;
