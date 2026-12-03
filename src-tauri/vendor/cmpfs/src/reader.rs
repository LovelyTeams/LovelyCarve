//! A compressed file, read from any offset.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

use crate::{
    BLOCK_SIZE, CmpfsError, HEADER_SIZE, Header, Result, Storage, be_u32, decode_block,
    decode_inline, le_u32,
};

/// Largest decoded file.
const MAX_SIZE: usize = 512 * 1024 * 1024;

/// Most blocks whose compressed bytes are read from the resource fork at once.
const READ_BLOCKS: usize = 32;

/// The logical bytes of a transparently compressed file.
///
/// A payload in the attribute is decoded when the file is opened. The blocks
/// of a resource fork are independent of each other, so a read decodes only
/// the blocks it covers: damage in one block fails the reads that need it.
pub struct Reader<F> {
    size: usize,
    position: u64,
    /// `None` when `decoded` is the whole file.
    blocks: Option<Blocks<F>>,
    /// The bytes decoded last, and the part of the file they are.
    decoded: Vec<u8>,
    range: Range<usize>,
}

impl<F: Read + Seek> Reader<F> {
    /// Open a file from its `com.apple.decmpfs` attribute.
    ///
    /// `resource_fork` is required when [`Header::storage`] returns
    /// [`Storage::ResourceFork`] and ignored otherwise.
    pub fn open(xattr: &[u8], resource_fork: Option<F>) -> Result<Self> {
        let header = Header::parse(xattr)?;
        let size = usize::try_from(header.uncompressed_size).map_err(|_| {
            CmpfsError::CorruptedData(format!(
                "uncompressed size {} exceeds this platform's address space",
                header.uncompressed_size
            ))
        })?;
        if size > MAX_SIZE {
            return Err(CmpfsError::CorruptedData(
                "decoded file exceeds 512 MiB memory budget".into(),
            ));
        }
        let kind = header.compression_type;
        let mut reader = Self {
            size,
            position: 0,
            blocks: None,
            decoded: Vec::new(),
            range: 0..0,
        };
        match header.storage() {
            Storage::Xattr => {
                let payload = xattr.get(HEADER_SIZE..).ok_or(CmpfsError::Truncated {
                    need: HEADER_SIZE,
                    have: xattr.len(),
                })?;
                reader.decoded = decode_inline(kind, payload, size)?;
                reader.range = 0..size;
            }
            Storage::ResourceFork => {
                let fork = resource_fork.ok_or(CmpfsError::MissingResourceFork(kind))?;
                reader.blocks = Some(Blocks::open(fork, kind, size)?);
            }
            Storage::Dataless => return Err(CmpfsError::Dataless(kind)),
            Storage::Unknown => return Err(CmpfsError::Unsupported(kind)),
        }
        Ok(reader)
    }

    /// Uncompressed size of the file.
    pub(crate) fn size(&self) -> usize {
        self.size
    }

    /// Fill `buffer` from the current position on, up to the end of the file.
    pub(crate) fn fill(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let start = usize::try_from(self.position).map_or(self.size, |at| at.min(self.size));
        let end = start.saturating_add(buffer.len()).min(self.size);
        let mut position = start;
        while position < end {
            if let Some(blocks) = &mut self.blocks
                && !self.range.contains(&position)
            {
                let block = position / BLOCK_SIZE;
                let from = block * BLOCK_SIZE;
                let length = (self.size - from).min(BLOCK_SIZE);
                let last = (end - 1) / BLOCK_SIZE;
                // A block needs a spare byte behind it to decode in place.
                match buffer[position - start..].get_mut(..=length) {
                    Some(output) if position == from => {
                        blocks.decode(block, last, output)?;
                        position += length;
                        continue;
                    }
                    _ => {
                        self.range = 0..0;
                        self.decoded.resize(BLOCK_SIZE + 1, 0);
                        blocks.decode(block, last, &mut self.decoded[..=length])?;
                        self.range = from..from + length;
                    }
                }
            }
            let until = self.range.end.min(end);
            buffer[position - start..until - start].copy_from_slice(
                &self.decoded[position - self.range.start..until - self.range.start],
            );
            position = until;
        }
        self.position += (position - start) as u64;
        Ok(position - start)
    }
}

impl<F: Read + Seek> Read for Reader<F> {
    /// Fills `buffer`, except at the end of the file.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.fill(buffer).map_err(|error| match error {
            CmpfsError::Io(error) => error,
            error => io::Error::new(io::ErrorKind::InvalidData, error),
        })
    }
}

impl<F> Seek for Reader<F> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.position = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => (self.size as u64).checked_add_signed(offset),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the file"))?;
        Ok(self.position)
    }
}

/// The compressed blocks in a resource fork.
struct Blocks<F> {
    fork: F,
    fork_len: usize,
    /// The compression type.
    kind: u32,
    table: Vec<u8>,
    /// Where the block offsets in `table` count from.
    base: usize,
    /// Compressed bytes read last, and the part of the fork they are.
    compressed: Vec<u8>,
    range: Range<usize>,
}

impl<F: Read + Seek> Blocks<F> {
    fn open(mut fork: F, kind: u32, size: usize) -> Result<Self> {
        let fork_len = usize::try_from(fork.seek(SeekFrom::End(0))?).unwrap_or(usize::MAX);
        let count = size.div_ceil(BLOCK_SIZE);
        let mut blocks = Self {
            fork,
            fork_len,
            kind,
            table: Vec::new(),
            base: 0,
            compressed: Vec::new(),
            range: 0..0,
        };
        match kind {
            // Zlib blocks behind a resource-fork header.
            //
            // The fork opens with a big-endian offset to its resource data,
            // which starts with its own big-endian length; the block table
            // follows. libarchive writes `0x100` there and reads the table
            // back at a hardcoded 260 (`RSRC_H_SIZE`,
            // `archive_write_disk_posix.c`); apfs-fuse follows the stored
            // offset (`Decmpfs.cpp`). Following it agrees with libarchive on
            // every fork Apple writes and tolerates a different header size.
            4 => {
                let data_offset = be_u32(&blocks.bytes(0, 4)?, 0)? as usize;
                blocks.base = data_offset.checked_add(4).ok_or_else(|| {
                    CmpfsError::CorruptedData("resource data offset overflows".into())
                })?;
                let declared = le_u32(&blocks.bytes(blocks.base, 4)?, 0)? as usize;
                if declared != count {
                    return Err(CmpfsError::CorruptedData(format!(
                        "resource fork declares {declared} blocks, {size} bytes needs {count}"
                    )));
                }
                blocks.table = blocks.bytes(blocks.base.saturating_add(4), count * 8)?;
            }
            // Blocks delimited by a table of little-endian offsets at the
            // start of the fork, each block running to the next offset.
            //
            // This layout is also used by libfsapfs; its compression.c
            // confirms the RAW/LZFSE stored markers.
            8 | 10 | 12 => {
                let length = (count + 1) * 4;
                if fork_len < length {
                    return Err(CmpfsError::CorruptedData(
                        "truncated resource-fork offset table".into(),
                    ));
                }
                blocks.table = blocks.bytes(0, length)?;
            }
            // LZBITMAP (14) has no Rust decoder; reported rather than guessed.
            other => return Err(CmpfsError::Unsupported(other)),
        }
        Ok(blocks)
    }

    fn bytes(&mut self, offset: usize, length: usize) -> Result<Vec<u8>> {
        let need = offset.saturating_add(length);
        if need > self.fork_len {
            return Err(CmpfsError::Truncated {
                need,
                have: self.fork_len,
            });
        }
        let mut bytes = vec![0; length];
        self.fork.seek(SeekFrom::Start(offset as u64))?;
        self.fork.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// Where the compressed bytes of `block` lie in the fork, rejecting a
    /// length no block can have.
    ///
    /// Both references cap this at `BLOCK_SIZE + 1`: a stored block is one
    /// marker byte plus a full block, and a compressed one is smaller still.
    fn locate(&self, block: usize) -> Result<Range<usize>> {
        let (start, length) = if self.kind == 4 {
            let offset = le_u32(&self.table, block * 8)? as usize;
            let start = self
                .base
                .checked_add(offset)
                .ok_or_else(|| CmpfsError::CorruptedData("block offset overflows".into()))?;
            (start, le_u32(&self.table, block * 8 + 4)? as usize)
        } else {
            let start = le_u32(&self.table, block * 4)? as usize;
            let end = le_u32(&self.table, block * 4 + 4)? as usize;
            let length = end.checked_sub(start).ok_or_else(|| {
                CmpfsError::CorruptedData(format!(
                    "block {block} offsets run backwards: {start} > {end}"
                ))
            })?;
            if start < self.table.len() {
                return Err(CmpfsError::CorruptedData(
                    "resource-fork payload overlaps its offset table".into(),
                ));
            }
            (start, length)
        };
        if length > BLOCK_SIZE + 1 {
            return Err(CmpfsError::CorruptedData(format!(
                "block length {length} exceeds {}",
                BLOCK_SIZE + 1
            )));
        }
        let end = start
            .checked_add(length)
            .ok_or_else(|| CmpfsError::CorruptedData("block extends past address space".into()))?;
        if end > self.fork_len {
            return Err(CmpfsError::TruncatedResourceFork {
                need: end,
                have: self.fork_len,
            });
        }
        Ok(start..end)
    }

    /// Decode `block` into `output`, one byte longer than the block. Compressed
    /// bytes are read for the blocks up to `last` together, never beyond them:
    /// a read reports only the faults of what it asked for.
    fn decode(&mut self, block: usize, last: usize, output: &mut [u8]) -> Result<()> {
        let wanted = self.locate(block)?;
        if wanted.start < self.range.start || wanted.end > self.range.end {
            let mut end = wanted.end;
            for next in block + 1..=last.min(block + READ_BLOCKS - 1) {
                match self.locate(next) {
                    Ok(following) if following.start == end => end = following.end,
                    // Reported when the read reaches that block.
                    Ok(_) | Err(_) => break,
                }
            }
            self.range = 0..0;
            let length = end - wanted.start;
            if self.compressed.len() < length {
                self.compressed.resize(length, 0);
            }
            self.fork.seek(SeekFrom::Start(wanted.start as u64))?;
            self.fork.read_exact(&mut self.compressed[..length])?;
            self.range = wanted.start..end;
        }
        let base = self.range.start;
        let data = &self.compressed[wanted.start - base..wanted.end - base];
        let decoded = decode_block(self.kind, data, output)?;
        let expected = output.len() - 1;
        if decoded != expected {
            return Err(CmpfsError::CorruptedData(format!(
                "block {block} decoded {decoded} bytes, expected {expected}"
            )));
        }
        Ok(())
    }
}
