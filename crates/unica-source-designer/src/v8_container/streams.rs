//! Byte-preserving access for editing one named stream. Every referenced page
//! must have a single owner, including stream headers and the table itself.
use super::{read_block_header, BLOCK_HEADER, FILE_HEADER, TERMINATOR};
use std::collections::BTreeMap;
use std::ops::Range;

#[derive(Debug)]
struct Page {
    offset: usize,
    capacity: usize,
    used: usize,
}

impl Page {
    fn payload(&self) -> Range<usize> {
        let start = self.offset + BLOCK_HEADER;
        start..start + self.used
    }
}

#[derive(Debug)]
pub struct Stream {
    pages: Vec<Page>,
}

fn write_hex(bytes: &mut [u8], pos: usize, value: usize) -> Result<(), &'static str> {
    let n = u32::try_from(value).map_err(|_| "V8 stream is too large")?;
    let field = bytes
        .get_mut(pos..pos + 8)
        .ok_or("truncated V8 block header")?;
    field.copy_from_slice(format!("{n:08x}").as_bytes());
    Ok(())
}

impl Stream {
    pub fn read(&self, bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
        let mut data = Vec::new();
        for page in &self.pages {
            data.extend_from_slice(bytes.get(page.payload()).ok_or("truncated V8 stream")?);
        }
        Ok(data)
    }

    /// Keep existing pages, names and the other streams at their original offsets.
    /// A growing final physical page can grow in place. Else append a continuation.
    pub fn overwrite(&self, bytes: &mut Vec<u8>, contents: &[u8]) -> Result<(), &'static str> {
        let first = self.pages.first().ok_or("missing V8 stream page")?;
        let final_page = self.pages.last().ok_or("missing V8 stream page")?;
        if contents.len() >= TERMINATOR as usize || bytes.len() >= TERMINATOR as usize {
            return Err("V8 stream is too large");
        }
        let original_len: usize = self.pages.iter().map(|p| p.used).sum();
        let mut rest = contents;
        if original_len != contents.len() {
            write_hex(bytes, first.offset + 2, contents.len())?;
        }
        for page in &self.pages {
            let start = page.offset + BLOCK_HEADER;
            let end = start + page.capacity;
            let mut capacity = page.capacity;
            if page.offset == final_page.offset && end == bytes.len() && rest.len() > capacity {
                capacity = rest.len();
                let new_end = start
                    .checked_add(capacity)
                    .filter(|&x| x < TERMINATOR as usize)
                    .ok_or("V8 stream is too large")?;
                bytes.resize(new_end, 0);
                write_hex(bytes, page.offset + 11, capacity)?;
            }
            let storage = bytes
                .get_mut(start..start + capacity)
                .ok_or("truncated V8 stream")?;
            let used = capacity.min(rest.len());
            storage[..used].copy_from_slice(&rest[..used]);
            if used < page.used {
                storage[used..page.used].fill(0);
            }
            rest = &rest[used..];
            if rest.is_empty() {
                if page.offset != final_page.offset {
                    write_hex(bytes, page.offset + 20, TERMINATOR as usize)?;
                    for obsolete in self
                        .pages
                        .iter()
                        .skip_while(|p| p.offset != page.offset)
                        .skip(1)
                    {
                        bytes
                            .get_mut(obsolete.payload())
                            .ok_or("truncated V8 stream")?
                            .fill(0);
                    }
                }
                break;
            }
        }
        if !rest.is_empty() {
            let next = bytes.len();
            let end = next
                .checked_add(BLOCK_HEADER)
                .and_then(|n| n.checked_add(rest.len()))
                .filter(|&x| x < TERMINATOR as usize)
                .ok_or("V8 stream is too large")?;
            write_hex(bytes, final_page.offset + 20, next)?;
            bytes.reserve(end - next);
            bytes.extend_from_slice(
                format!(
                    "\r\n{:08x} {:08x} {TERMINATOR:08x} \r\n",
                    rest.len(),
                    rest.len()
                )
                .as_bytes(),
            );
            bytes.extend_from_slice(rest);
        }
        Ok(())
    }
}

struct Directory<'a> {
    bytes: &'a [u8],
    occupied: BTreeMap<usize, usize>,
}

impl Directory<'_> {
    fn claim(&mut self, start: usize, end: usize) -> Result<(), &'static str> {
        if end > self.bytes.len()
            || self
                .occupied
                .range(..end)
                .next_back()
                .is_some_and(|(_, &previous_end)| previous_end > start)
        {
            return Err("overlapping or truncated V8 pages");
        }
        self.occupied.insert(start, end);
        Ok(())
    }

    fn chain(&mut self, mut offset: usize) -> Result<Stream, &'static str> {
        let mut remaining = None;
        let mut pages = Vec::new();
        loop {
            let header =
                read_block_header(self.bytes, offset).map_err(|_| "invalid V8 block header")?;
            let begin = offset
                .checked_add(BLOCK_HEADER)
                .ok_or("invalid V8 block offset")?;
            let end = begin
                .checked_add(header.page_size)
                .ok_or("invalid V8 page size")?;
            self.claim(offset, end)?;
            let frame = &self.bytes[offset..begin];
            if frame[10] != b' '
                || frame[19] != b' '
                || frame[28] != b' '
                || [2..10, 11..19, 20..28]
                    .iter()
                    .any(|r| !frame[r.clone()].iter().all(u8::is_ascii_hexdigit))
            {
                return Err("invalid V8 page fields");
            }
            let left = remaining.unwrap_or(header.data_size);
            if left > self.bytes.len() {
                return Err("invalid V8 stream length");
            }
            let size = header.page_size.min(left);
            pages.push(Page {
                offset,
                capacity: header.page_size,
                used: size,
            });
            if left == size {
                if header.next_page != TERMINATOR {
                    return Err("trailing V8 continuation");
                }
                return Ok(Stream { pages });
            }
            if size == 0 || header.next_page == TERMINATOR {
                return Err("incomplete V8 stream");
            }
            offset = header.next_page as usize;
            remaining = Some(left - size);
        }
    }
}

pub fn writable_streams(bytes: &[u8]) -> Result<BTreeMap<String, Stream>, &'static str> {
    if bytes.get(..4) != Some(TERMINATOR.to_le_bytes().as_slice()) {
        return Err("unsupported V8 container with a free list");
    }
    let mut directory = Directory {
        bytes,
        occupied: BTreeMap::from([(0, FILE_HEADER)]),
    };
    let toc = directory.chain(FILE_HEADER)?.read(bytes)?;
    let (records, trailing) = toc.as_chunks::<12>();
    if !trailing.is_empty() {
        return Err("invalid V8 table length");
    }
    let mut streams = BTreeMap::new();
    for record in records {
        let offset =
            |i| u32::from_le_bytes([record[i], record[i + 1], record[i + 2], record[i + 3]]);
        let (head, data, marker) = (offset(0), offset(4), offset(8));
        if marker != TERMINATOR || head == TERMINATOR || data == TERMINATOR {
            return Err("invalid V8 directory record");
        }
        let attr = directory.chain(head as usize)?.read(bytes)?;
        let tail = attr.get(20..).ok_or("truncated V8 entry name")?;
        let (chars, odd) = tail.as_chunks::<2>();
        let units = chars
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect::<Vec<_>>();
        let end = units
            .iter()
            .position(|&v| v == 0)
            .ok_or("unterminated V8 entry name")?;
        if !odd.is_empty() || end == 0 || units[end..].iter().any(|&v| v != 0) {
            return Err("invalid V8 entry name");
        }
        let name = String::from_utf16(&units[..end]).map_err(|_| "invalid V8 entry name")?;
        if streams
            .insert(name, directory.chain(data as usize)?)
            .is_some()
        {
            return Err("duplicate V8 stream");
        }
    }
    Ok(streams)
}
