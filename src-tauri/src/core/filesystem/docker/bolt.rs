//! Read-only reader for bbolt (BoltDB) files, the metadata store of containerd.
//!
//! A bbolt file is a copy-on-write B+tree of fixed-size pages. Pages 0 and 1
//! are meta pages; the valid one with the higher transaction id names the
//! root bucket of the last committed transaction. A bucket is a B+tree of
//! branch and leaf pages whose leaf elements hold key/value pairs or the
//! headers of nested buckets; a small bucket is stored inline, as a leaf page
//! inside its parent's value. A page may span `overflow` following pages.
//!
//! Every offset is bounds checked against the file. A page that reappears
//! inside one bucket tree (a cycle) or a tree deeper than [`MAX_TREE_DEPTH`]
//! is reported as corrupt instead of looping.

use std::collections::HashSet;

use anyhow::{anyhow, bail, ensure, Result};

use crate::core::common::error::Failure;

const MAGIC: u32 = 0xED0C_DAED;
const VERSION: u32 = 2;
const PAGE_HEADER: usize = 16;
const ELEMENT: usize = 16;
const BRANCH_PAGE: u16 = 0x01;
const LEAF_PAGE: u16 = 0x02;
const META_PAGE: u16 = 0x04;
const BUCKET_ELEMENT: u32 = 0x01;
const BUCKET_HEADER: usize = 16;
/// Meta fields covered by the FNV-1a checksum: magic, version, page size,
/// flags, root bucket, freelist, page high-water mark and transaction id.
const META_CHECKED: usize = 56;
const DEFAULT_PAGE_SIZE: usize = 4096;
const MAX_TREE_DEPTH: usize = 64;

/// An opened bbolt file. The bytes stay borrowed; nothing is copied.
pub(in crate::core) struct BoltDb<'a> {
    data: &'a [u8],
    page_size: usize,
    root: u64,
}

/// A bucket: a page-backed B+tree, or a leaf page stored inline in a value.
#[derive(Clone, Copy)]
pub(in crate::core) struct Bucket<'a> {
    data: &'a [u8],
    page_size: usize,
    root: BucketRoot<'a>,
}

#[derive(Clone, Copy)]
enum BucketRoot<'a> {
    Page(u64),
    Inline(&'a [u8]),
}

/// One entry of a bucket, in key order.
pub(in crate::core) struct Entry<'a> {
    pub(in crate::core) key: &'a [u8],
    pub(in crate::core) value: Value<'a>,
}

pub(in crate::core) enum Value<'a> {
    Data(&'a [u8]),
    Bucket(Bucket<'a>),
}

struct Meta {
    page_size: usize,
    root: u64,
    txid: u64,
}

impl<'a> BoltDb<'a> {
    pub(in crate::core) fn open(data: &'a [u8]) -> Result<Self> {
        let first = read_meta(data, 0);
        // The second meta page sits one page further; without a valid first
        // meta page its size is unknown, so assume bbolt's default.
        let page_size = first
            .as_ref()
            .map_or(DEFAULT_PAGE_SIZE, |meta| meta.page_size);
        let second = read_meta(data, page_size);
        let meta = match (first, second) {
            (Ok(first), Ok(second)) if second.txid > first.txid => second,
            (Ok(meta), _) | (Err(_), Ok(meta)) => meta,
            (Err(error), Err(_)) => return Err(error),
        };
        Ok(Self {
            data,
            page_size: meta.page_size,
            root: meta.root,
        })
    }

    pub(in crate::core) fn root(&self) -> Bucket<'a> {
        Bucket {
            data: self.data,
            page_size: self.page_size,
            root: BucketRoot::Page(self.root),
        }
    }
}

fn read_meta(data: &[u8], offset: usize) -> Result<Meta> {
    let page = data
        .get(offset..offset.saturating_add(PAGE_HEADER + META_CHECKED + 8))
        .ok_or_else(|| anyhow!(Failure::corrupt("bbolt meta page is truncated")))?;
    ensure!(
        read_u16(page, 8)? & META_PAGE != 0,
        Failure::corrupt("bbolt meta page has the wrong type")
    );
    let meta = &page[PAGE_HEADER..];
    ensure!(
        read_u32(meta, 0)? == MAGIC && read_u32(meta, 4)? == VERSION,
        Failure::corrupt("not a bbolt version 2 file")
    );
    ensure!(
        fnv1a64(&meta[..META_CHECKED]) == read_u64(meta, META_CHECKED)?,
        Failure::corrupt("bbolt meta checksum mismatch")
    );
    let page_size = usize::try_from(read_u32(meta, 8)?)?;
    ensure!(
        page_size.is_power_of_two() && (512..=1 << 20).contains(&page_size),
        Failure::corrupt(format!("invalid bbolt page size {page_size}"))
    );
    Ok(Meta {
        page_size,
        root: read_u64(meta, 16)?,
        txid: read_u64(meta, 48)?,
    })
}

impl<'a> Bucket<'a> {
    /// Every entry of the bucket in key order.
    pub(in crate::core) fn entries(&self) -> Result<Vec<Entry<'a>>> {
        let mut entries = Vec::new();
        match self.root {
            BucketRoot::Inline(page) => {
                ensure!(
                    read_u16(page, 8)? & LEAF_PAGE != 0,
                    Failure::corrupt("inline bbolt bucket is not a leaf page")
                );
                self.leaf_entries(page, &mut entries)?;
            }
            BucketRoot::Page(root) => {
                let mut visited = HashSet::new();
                // Children go on the stack in reverse, so leaves come off in key order.
                let mut pending = vec![(root, 0usize)];
                while let Some((page_id, depth)) = pending.pop() {
                    ensure!(
                        depth < MAX_TREE_DEPTH,
                        Failure::corrupt("bbolt bucket tree is too deep")
                    );
                    ensure!(
                        visited.insert(page_id),
                        Failure::corrupt(format!(
                            "bbolt page {page_id} appears twice in one bucket"
                        ))
                    );
                    let page = self.page(page_id)?;
                    let flags = read_u16(page, 8)?;
                    if flags & LEAF_PAGE != 0 {
                        self.leaf_entries(page, &mut entries)?;
                    } else if flags & BRANCH_PAGE != 0 {
                        let mut children = branch_children(page)?;
                        children.reverse();
                        pending.extend(children.into_iter().map(|child| (child, depth + 1)));
                    } else {
                        bail!(Failure::corrupt(format!(
                            "bbolt page {page_id} is neither a branch nor a leaf"
                        )));
                    }
                }
            }
        }
        Ok(entries)
    }

    /// The value stored under `key`.
    pub(in crate::core) fn get(&self, key: &[u8]) -> Result<Option<Value<'a>>> {
        Ok(self
            .entries()?
            .into_iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.value))
    }

    /// The nested bucket stored under `key`; `None` when it is missing or plain data.
    pub(in crate::core) fn bucket(&self, key: &[u8]) -> Result<Option<Bucket<'a>>> {
        Ok(match self.get(key)? {
            Some(Value::Bucket(bucket)) => Some(bucket),
            Some(Value::Data(_)) | None => None,
        })
    }

    fn page(&self, page_id: u64) -> Result<&'a [u8]> {
        let out_of_range = || {
            anyhow!(Failure::corrupt(format!(
                "bbolt page {page_id} lies outside the file"
            )))
        };
        let start = usize::try_from(page_id)
            .ok()
            .and_then(|page_id| page_id.checked_mul(self.page_size))
            .ok_or_else(out_of_range)?;
        let header = self
            .data
            .get(start..start.saturating_add(PAGE_HEADER))
            .ok_or_else(out_of_range)?;
        let length = usize::try_from(read_u32(header, 12)?)?
            .checked_add(1)
            .and_then(|pages| pages.checked_mul(self.page_size))
            .ok_or_else(out_of_range)?;
        self.data
            .get(start..start.saturating_add(length))
            .filter(|page| page.len() == length)
            .ok_or_else(out_of_range)
    }

    fn leaf_entries(&self, page: &'a [u8], entries: &mut Vec<Entry<'a>>) -> Result<()> {
        let overflow = || anyhow!(Failure::corrupt("bbolt element lies outside its page"));
        for index in 0..usize::from(read_u16(page, 10)?) {
            let element = PAGE_HEADER + index * ELEMENT;
            let flags = read_u32(page, element)?;
            let key_start = element
                .checked_add(usize::try_from(read_u32(page, element + 4)?)?)
                .ok_or_else(overflow)?;
            let key_end = key_start
                .checked_add(usize::try_from(read_u32(page, element + 8)?)?)
                .ok_or_else(overflow)?;
            let value_end = key_end
                .checked_add(usize::try_from(read_u32(page, element + 12)?)?)
                .ok_or_else(overflow)?;
            let key = page.get(key_start..key_end).ok_or_else(overflow)?;
            let value = page.get(key_end..value_end).ok_or_else(overflow)?;
            let value = if flags & BUCKET_ELEMENT != 0 {
                Value::Bucket(self.nested(value)?)
            } else {
                Value::Data(value)
            };
            entries.push(Entry { key, value });
        }
        Ok(())
    }

    fn nested(&self, header: &'a [u8]) -> Result<Bucket<'a>> {
        ensure!(
            header.len() >= BUCKET_HEADER,
            Failure::corrupt("bbolt bucket header is truncated")
        );
        let root = match read_u64(header, 0)? {
            0 => BucketRoot::Inline(&header[BUCKET_HEADER..]),
            page_id => BucketRoot::Page(page_id),
        };
        Ok(Bucket {
            data: self.data,
            page_size: self.page_size,
            root,
        })
    }
}

fn branch_children(page: &[u8]) -> Result<Vec<u64>> {
    (0..usize::from(read_u16(page, 10)?))
        .map(|index| read_u64(page, PAGE_HEADER + index * ELEMENT + 8))
        .collect()
}

/// Go's `binary.Uvarint`: little-endian base-128, at most ten bytes.
pub(in crate::core) fn uvarint(bytes: &[u8]) -> Result<u64> {
    let mut value = 0u64;
    for (index, byte) in bytes.iter().take(10).enumerate() {
        let part = u64::from(byte & 0x7F);
        ensure!(
            index < 9 || *byte <= 1,
            Failure::corrupt("uvarint overflows 64 bits")
        );
        value |= part << (7 * index);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    bail!(Failure::corrupt("truncated uvarint"))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01B3)
    })
}

fn field<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N]> {
    bytes
        .get(offset..offset.saturating_add(N))
        .and_then(|raw| raw.try_into().ok())
        .ok_or_else(|| anyhow!(Failure::corrupt("bbolt page is truncated")))
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    field(bytes, offset).map(u16::from_le_bytes)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    field(bytes, offset).map(u32::from_le_bytes)
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64> {
    field(bytes, offset).map(u64::from_le_bytes)
}

#[cfg(test)]
#[path = "bolt_tests.rs"]
pub(in crate::core) mod tests;
