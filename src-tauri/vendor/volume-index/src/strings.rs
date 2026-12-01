//! String columns: element offsets plus one run of bytes.

use crate::error::IndexError;

/// A string column being built. `offsets` has one more element than the
/// column has strings; string `i` is `bytes[offsets[i]..offsets[i + 1]]`.
#[derive(Clone, Debug)]
pub(crate) struct StringColumn {
    offsets: Vec<u64>,
    bytes: Vec<u8>,
}

impl Default for StringColumn {
    fn default() -> Self {
        Self {
            offsets: vec![0],
            bytes: Vec::new(),
        }
    }
}

impl StringColumn {
    pub(crate) fn with_capacity(strings: usize, bytes: usize) -> Self {
        let mut offsets = Vec::with_capacity(strings + 1);
        offsets.push(0);
        Self {
            offsets,
            bytes: Vec::with_capacity(bytes),
        }
    }

    /// Makes room for `strings` more strings of `bytes` bytes in total.
    pub(crate) fn reserve(&mut self, strings: usize, bytes: usize) {
        self.offsets.reserve(strings);
        self.bytes.reserve(bytes);
    }

    pub(crate) fn push(&mut self, text: &[u8]) {
        self.bytes.extend_from_slice(text);
        self.offsets.push(self.bytes.len() as u64);
    }

    pub(crate) fn len(&self) -> usize {
        self.offsets.len() - 1
    }

    /// String `index`; empty when `index` is out of range.
    pub(crate) fn get(&self, index: usize) -> &[u8] {
        let bounds = self
            .offsets
            .get(index)
            .zip(self.offsets.get(index + 1))
            .map(|(&start, &end)| start as usize..end as usize);
        bounds
            .and_then(|range| self.bytes.get(range))
            .unwrap_or_default()
    }

    /// The column with its strings rearranged: string `i` of the result is
    /// string `order[i]` of `self`.
    pub(crate) fn permuted(&self, order: &[u32]) -> Self {
        let mut permuted = Self::with_capacity(order.len(), self.bytes.len());
        for &index in order {
            permuted.push(self.get(index as usize));
        }
        permuted
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The offsets as the file stores them: 4 bytes each while the bytes fit,
    /// 8 otherwise.
    pub(crate) fn file_offsets(&self) -> FileOffsets {
        if u32::try_from(self.bytes.len()).is_ok() {
            FileOffsets::Narrow(self.offsets.iter().map(|&offset| offset as u32).collect())
        } else {
            FileOffsets::Wide(self.offsets.clone())
        }
    }
}

/// Offsets of a string column in their on-disk width.
pub(crate) enum FileOffsets {
    Narrow(Vec<u32>),
    Wide(Vec<u64>),
}

/// The offsets of a string column read from a file.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Offsets<'a> {
    Narrow(&'a [u32]),
    Wide(&'a [u64]),
}

impl Offsets<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Narrow(offsets) => offsets.len(),
            Self::Wide(offsets) => offsets.len(),
        }
    }

    fn at(&self, index: usize) -> Option<usize> {
        match self {
            Self::Narrow(offsets) => offsets.get(index).map(|&offset| offset as usize),
            Self::Wide(offsets) => offsets
                .get(index)
                .and_then(|&offset| usize::try_from(offset).ok()),
        }
    }
}

/// A string column read from a file. Lookups check the stored offsets, so a
/// damaged file gives an error instead of a panic.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StrSection<'a> {
    offsets: Offsets<'a>,
    bytes: &'a [u8],
}

impl<'a> StrSection<'a> {
    /// Pairs offsets with their bytes. The last offset must be the byte
    /// count; the offsets in between are checked on access.
    pub(crate) fn new(offsets: Offsets<'a>, bytes: &'a [u8]) -> Result<Self, IndexError> {
        if offsets.len() == 0 || offsets.at(offsets.len() - 1) != Some(bytes.len()) {
            return Err(IndexError::corrupt(
                "string offsets do not end at the string bytes",
            ));
        }
        Ok(Self { offsets, bytes })
    }

    /// A column with no strings.
    pub(crate) fn empty() -> Self {
        Self {
            offsets: Offsets::Narrow(&[0]),
            bytes: &[],
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    pub(crate) fn bytes_of(&self, index: usize) -> Result<&'a [u8], IndexError> {
        self.offsets
            .at(index)
            .zip(self.offsets.at(index + 1))
            .and_then(|(start, end)| self.bytes.get(start..end))
            .ok_or_else(|| IndexError::corrupt("string offset out of range"))
    }

    pub(crate) fn str_of(&self, index: usize) -> Result<&'a str, IndexError> {
        std::str::from_utf8(self.bytes_of(index)?)
            .map_err(|_| IndexError::corrupt("string is not UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_permute_and_read_back() {
        let mut column = StringColumn::default();
        for text in ["b", "", "证据", "a"] {
            column.push(text.as_bytes());
        }
        assert_eq!(column.len(), 4);
        assert_eq!(column.get(2), "证据".as_bytes());
        assert_eq!(column.get(9), b"");
        let permuted = column.permuted(&[3, 0, 2, 1]);
        let FileOffsets::Narrow(offsets) = permuted.file_offsets() else {
            panic!("small columns use 4-byte offsets");
        };
        let section =
            StrSection::new(Offsets::Narrow(&offsets), permuted.bytes()).expect("section");
        let read: Vec<&str> = (0..section.len())
            .map(|index| section.str_of(index).expect("string"))
            .collect();
        assert_eq!(read, vec!["a", "b", "证据", ""]);
        assert!(section.bytes_of(4).is_err());
    }

    #[test]
    fn damaged_offsets_are_errors() {
        let bytes = b"abcdef";
        assert!(StrSection::new(Offsets::Narrow(&[0, 3, 5]), bytes).is_err());
        assert!(StrSection::new(Offsets::Narrow(&[]), bytes).is_err());
        let section = StrSection::new(Offsets::Wide(&[0, 9, 2, 6]), bytes).expect("section");
        assert!(section.bytes_of(0).is_err(), "offset past the bytes");
        assert!(section.bytes_of(1).is_err(), "offsets going backwards");
        assert_eq!(section.bytes_of(2).expect("string"), b"cdef");
        let invalid = [0xFFu8, 0xFE];
        let section = StrSection::new(Offsets::Narrow(&[0, 2]), &invalid).expect("section");
        assert!(section.str_of(0).is_err());
        assert_eq!(StrSection::empty().len(), 0);
    }
}
