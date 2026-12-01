//! Where an opened index keeps its bytes: a read-only file mapping, or the
//! heap.

use std::fs::File;

use zerocopy::IntoBytes;

/// The bytes of one index. Either way the first byte is aligned to at least
/// 8, so sections, which start on 8-byte boundaries, can be read as arrays.
pub(crate) enum Backing {
    Mapped(memmap2::Mmap),
    Owned(AlignedBytes),
}

impl Backing {
    pub(crate) fn owned(bytes: &[u8]) -> Self {
        Self::Owned(AlignedBytes::copy_of(bytes))
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::Mapped(map) => map,
            Self::Owned(owned) => owned.bytes(),
        }
    }
}

/// Maps `file` read-only.
#[allow(unsafe_code)]
pub(crate) fn map_file(file: &File) -> std::io::Result<Backing> {
    // SAFETY: a mapping is only sound while nobody changes the file under it.
    // An index file is written once into a staging directory, flushed, moved
    // into place and never written again; a rebuild produces a new file under
    // a new name. The mapping is read-only, and every offset read from it is
    // bounds-checked before use, so a file damaged before it was mapped gives
    // errors, not undefined behaviour.
    let map = unsafe { memmap2::Mmap::map(file) }?;
    Ok(Backing::Mapped(map))
}

/// Heap bytes aligned like a mapping: stored as whole 8-byte words.
pub(crate) struct AlignedBytes {
    words: Vec<u64>,
    len: usize,
}

impl AlignedBytes {
    fn copy_of(bytes: &[u8]) -> Self {
        let mut words = vec![0u64; bytes.len().div_ceil(8)];
        if let Some(target) = words.as_mut_bytes().get_mut(..bytes.len()) {
            target.copy_from_slice(bytes);
        }
        Self {
            words,
            len: bytes.len(),
        }
    }

    fn bytes(&self) -> &[u8] {
        self.words.as_bytes().get(..self.len).unwrap_or_default()
    }
}
