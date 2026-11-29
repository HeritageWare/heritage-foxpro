//! Native ascending IDX and compound CDX trees, with machine-collated keys.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum KeyKind {
    Character,
    Number,
    Date,
    Logical,
}

const PAGE: usize = 512;
const MAX_BYTES: usize = 32 * 1024 * 1024;
pub(in crate::runtime) const MAX_TAGS: usize = 32;
pub(in crate::runtime) const MAX_RECORDS: usize = 250_000;

#[derive(Clone, Debug)]
pub(in crate::runtime) struct Index {
    pub(in crate::runtime) name: String,
    pub(in crate::runtime) expression: String,
    pub(in crate::runtime) path: PathBuf,
    pub(in crate::runtime) compound: bool,
    pub(in crate::runtime) kind: KeyKind,
    pub(in crate::runtime) width: usize,
    pub(in crate::runtime) entries: Vec<(Vec<u8>, usize)>,
    pub(in crate::runtime) ranks: Vec<usize>,
}

pub(in crate::runtime) fn encode(indexes: &[&Index]) -> Result<Vec<u8>, String> {
    if indexes.is_empty() || indexes.len() > MAX_TAGS {
        return Err("invalid index count".into());
    }
    let compact = indexes[0].compound;
    if (!compact && indexes.len() != 1) || indexes.iter().any(|index| index.compound != compact) {
        return Err("incompatible indexes share one filename".into());
    }
    let mut image = Vec::new();
    if compact {
        image.resize(PAGE * 2, 0);
        let mut tags = Vec::new();
        for index in indexes {
            let mut key = index.name.as_bytes().to_vec();
            key.resize(10, b' ');
            let offset = image.len();
            tree(
                &mut image,
                true,
                index.width,
                &index.expression,
                index
                    .entries
                    .iter()
                    .map(|(key, row)| (key.as_slice(), (row + 1) as u32)),
            )?;
            tags.push((key, offset as u32));
        }
        tags.sort_by(|left, right| left.0.cmp(&right.0));
        let root = pages(
            &mut image,
            true,
            10,
            tags.iter().map(|(key, offset)| (key.as_slice(), *offset)),
        )?;
        header(&mut image[..PAGE * 2], root, 10, "", 0xe0, 0);
    } else {
        let index = indexes[0];
        tree(
            &mut image,
            false,
            index.width,
            &index.expression,
            index
                .entries
                .iter()
                .map(|(key, row)| (key.as_slice(), (row + 1) as u32)),
        )?;
    }
    Ok(image)
}

fn tree<'a>(
    image: &mut Vec<u8>,
    compact: bool,
    width: usize,
    expression: &str,
    entries: impl ExactSizeIterator<Item = (&'a [u8], u32)>,
) -> Result<(), String> {
    if expression.len() >= if compact { 512 } else { 220 } || !(1..=240).contains(&width) {
        return Err("index expression or key length exceeded".into());
    }
    let start = allocate(image, if compact { 2 } else { 1 })?;
    let root = pages(image, compact, width, entries)?;
    let length = image.len();
    header(
        &mut image[start..start + if compact { 2 * PAGE } else { PAGE }],
        root,
        width,
        expression,
        if compact { 0x60 } else { 0 },
        if compact { 0 } else { length as u32 },
    );
    Ok(())
}

fn header(bytes: &mut [u8], root: u32, width: usize, expression: &str, options: u8, size: u32) {
    put32(bytes, 0, root);
    put32(bytes, 4, u32::MAX);
    put32(bytes, 8, size);
    put16(bytes, 12, width as u16);
    bytes[14] = options;
    if bytes.len() == 2 * PAGE {
        bytes[15] = 1;
        put16(bytes, 504, (expression.len() + 1) as u16);
        put16(bytes, 510, (expression.len() + 1) as u16);
        bytes[512..512 + expression.len()].copy_from_slice(expression.as_bytes());
    } else {
        bytes[16..16 + expression.len()].copy_from_slice(expression.as_bytes());
    }
}

fn pages<'a>(
    image: &mut Vec<u8>,
    compact: bool,
    width: usize,
    mut entries: impl ExactSizeIterator<Item = (&'a [u8], u32)>,
) -> Result<u32, String> {
    let leaf_capacity = if compact {
        (PAGE - 24) / (width + 5)
    } else {
        (PAGE - 12) / (width + 4)
    };
    let leaf_count = entries.len().div_ceil(leaf_capacity).max(1);
    let start = allocate(image, leaf_count)?;
    let mut level = Vec::with_capacity(leaf_count);
    for index in 0..leaf_count {
        let offset = start + index * PAGE;
        let page = &mut image[offset..offset + PAGE];
        let count = entries.len().min(leaf_capacity);
        links(page, start, index, leaf_count, count, 2);
        if compact {
            put16(page, 12, (PAGE - 24 - count * (width + 5)) as u16);
            put32(page, 14, 0x00ff_ffff);
            page[18..24].copy_from_slice(&[255, 255, 24, 8, 8, 5]);
        }
        let mut last = None;
        for (i, (key, record)) in entries.by_ref().take(count).enumerate() {
            if compact {
                let info = 24 + i * 5;
                let key_at = PAGE - (i + 1) * width;
                page[info..info + 3].copy_from_slice(&record.to_le_bytes()[..3]);
                page[key_at..key_at + width].copy_from_slice(key);
            } else {
                let at = 12 + i * (width + 4);
                page[at..at + width].copy_from_slice(key);
                page[at + width..at + width + 4].copy_from_slice(&record.to_be_bytes());
            }
            last = Some((key, record));
        }
        level.push((last, offset as u32));
    }
    let stride = width + if compact { 8 } else { 4 };
    let capacity = (PAGE - 12) / stride;
    while level.len() > 1 {
        let count = level.len().div_ceil(capacity);
        let start = allocate(image, count)?;
        let mut parents = Vec::with_capacity(count);
        for (index, group) in level.chunks(capacity).enumerate() {
            let offset = start + index * PAGE;
            let page = &mut image[offset..offset + PAGE];
            links(page, start, index, count, group.len(), 0);
            for (i, &(last, child)) in group.iter().enumerate() {
                let (key, record) = last.expect("a non-root node has a key");
                let at = 12 + i * stride;
                page[at..at + width].copy_from_slice(key);
                if compact {
                    page[at + width..at + width + 4].copy_from_slice(&record.to_be_bytes());
                    page[at + width + 4..at + stride].copy_from_slice(&child.to_be_bytes());
                } else {
                    put32(page, at + width, child);
                }
            }
            parents.push((group.last().expect("nonempty group").0, offset as u32));
        }
        level = parents;
    }
    let root = level[0].1;
    image[root as usize] |= 1;
    Ok(root)
}

fn allocate(image: &mut Vec<u8>, pages: usize) -> Result<usize, String> {
    let start = image.len();
    let end = start + pages * PAGE;
    if end > MAX_BYTES {
        return Err("index file size limit exceeded".into());
    }
    image.resize(end, 0);
    Ok(start)
}

fn links(page: &mut [u8], start: usize, index: usize, pages: usize, count: usize, attr: u16) {
    put16(page, 0, attr);
    put16(page, 2, count as u16);
    put32(
        page,
        4,
        if index == 0 {
            u32::MAX
        } else {
            (start + (index - 1) * PAGE) as u32
        },
    );
    put32(
        page,
        8,
        if index + 1 == pages {
            u32::MAX
        } else {
            (start + (index + 1) * PAGE) as u32
        },
    );
}

pub(in crate::runtime) fn idx_expression(bytes: &[u8]) -> Result<&str, String> {
    if bytes.len() < 2 * PAGE
        || bytes.len() > MAX_BYTES
        || bytes[14] != 0
        || !(1..=240).contains(&le16(bytes, 12))
        || le32(bytes, 8) as usize != bytes.len()
        || aligned(bytes, le32(bytes, 0) as usize, PAGE).is_none_or(|page| page[0] & 1 == 0)
    {
        return Err("expected an ascending, unfiltered IDX".into());
    }
    expression(&bytes[16..236])
}

pub(in crate::runtime) fn cdx_expressions(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    let err = || "unsupported or invalid ascending CDX tag table".to_owned();
    if bytes.len() < 3 * PAGE
        || bytes.len() > MAX_BYTES
        || bytes[14] != 0xe0
        || le16(bytes, 12) != 10
    {
        return Err(err());
    }
    let mut node = le32(bytes, 0) as usize;
    for _ in 0..16 {
        let page = aligned(bytes, node, PAGE).ok_or_else(err)?;
        if page[0] & 2 != 0 {
            break;
        }
        node = u32::from_be_bytes(page[26..30].try_into().expect("fixed slice")) as usize;
    }
    let mut tags = Vec::new();
    while node != u32::MAX as usize {
        let page = aligned(bytes, node, PAGE).ok_or_else(err)?;
        let count = le16(page, 2) as usize;
        let stride = page[23] as usize;
        let record_bits = page[20];
        let dup_bits = page[21];
        let trail_bits = page[22];
        if page[0] & 2 == 0
            || count == 0
            || tags.len() + count > MAX_TAGS
            || !(3..=6).contains(&stride)
            || record_bits == 0
            || record_bits > 32
            || usize::from(record_bits) + usize::from(dup_bits) + usize::from(trail_bits)
                > stride * 8
            || dup_bits > 8
            || trail_bits > 8
            || 24 + count * stride > PAGE
        {
            return Err(err());
        }
        let mut key = [b' '; 10];
        let mut end = PAGE;
        for i in 0..count {
            let mut raw = [0; 8];
            raw[..stride].copy_from_slice(&page[24 + i * stride..24 + (i + 1) * stride]);
            let code = u64::from_le_bytes(raw);
            let offset = (code & ((1_u64 << record_bits) - 1)) as usize;
            let duplicate = ((code >> record_bits) & ((1_u64 << dup_bits) - 1)) as usize;
            let trailing =
                ((code >> (record_bits + dup_bits)) & ((1_u64 << trail_bits) - 1)) as usize;
            let length = 10_usize.checked_sub(duplicate + trailing).ok_or_else(err)?;
            end = end
                .checked_sub(length)
                .filter(|&end| end >= 24 + count * stride)
                .ok_or_else(err)?;
            key[duplicate..10 - trailing].copy_from_slice(&page[end..end + length]);
            key[10 - trailing..].fill(b' ');
            let tag = std::str::from_utf8(&key).map_err(|_| err())?.trim_end();
            if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(err());
            }
            let head = aligned(bytes, offset, PAGE * 2).ok_or_else(err)?;
            if head[14] != 0x60
                || le16(head, 502) != 0
                || tags
                    .iter()
                    .any(|(name, _): &(String, String)| name.eq_ignore_ascii_case(tag))
            {
                return Err(err());
            }
            let from = 512 + le16(head, 508) as usize;
            let end = from + le16(head, 510) as usize;
            let key_expr = expression(head.get(from..end).ok_or_else(err)?)?;
            tags.push((tag.to_ascii_uppercase(), key_expr.to_owned()));
        }
        node = le32(page, 8) as usize;
    }
    Ok(tags)
}

fn expression(bytes: &[u8]) -> Result<&str, String> {
    let length = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    let expr =
        std::str::from_utf8(&bytes[..length]).map_err(|_| "index expression requires ASCII")?;
    if expr.is_empty() || !expr.is_ascii() {
        return Err("invalid index expression".into());
    }
    Ok(expr)
}

fn aligned(bytes: &[u8], at: usize, length: usize) -> Option<&[u8]> {
    at.is_multiple_of(PAGE)
        .then(|| bytes.get(at..at.checked_add(length)?))
        .flatten()
}

fn put16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("fixed slice"))
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("fixed slice"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str, compound: bool) -> Index {
        Index {
            name: name.to_owned(),
            expression: "NAME".to_owned(),
            path: PathBuf::from(if compound { "items.cdx" } else { "items.idx" }),
            compound,
            kind: KeyKind::Character,
            width: 12,
            entries: (0..150)
                .map(|position| (format!("Name{position:08}").into_bytes(), position))
                .collect(),
            ranks: Vec::new(),
        }
    }

    #[test]
    fn writes_multi_page_idx_with_big_endian_record_and_little_endian_child() {
        let data = encode(&[&sample("NAME", false)]).unwrap();
        assert_eq!(idx_expression(&data).unwrap(), "NAME");
        assert_eq!(le32(&data, 8) as usize, data.len());
        let root = le32(&data, 0) as usize;
        assert_eq!(le16(&data, root), 1);
        let first_child = le32(&data, root + 24) as usize;
        let first_leaf = &data[first_child..first_child + PAGE];
        assert_eq!(le16(first_leaf, 0), 2);
        assert_eq!(&first_leaf[12..24], b"Name00000000");
        assert_eq!(&first_leaf[24..28], &1_u32.to_be_bytes());
        assert_eq!(le32(first_leaf, 8) as usize, first_child + PAGE);
    }

    #[test]
    fn writes_sorted_compound_tag_table_and_rejects_invalid_tag_pointers() {
        let mut data = encode(&[&sample("SECOND", true), &sample("FIRST", true)]).unwrap();
        assert_eq!(
            cdx_expressions(&data).unwrap(),
            [
                ("FIRST".to_owned(), "NAME".to_owned()),
                ("SECOND".to_owned(), "NAME".to_owned()),
            ]
        );
        let root = le32(&data, 0) as usize;
        data[root + 24] = 1;
        assert!(cdx_expressions(&data).is_err());
    }
}
