// SPDX-License-Identifier: MIT OR Apache-2.0

use core::num::NonZeroU64;
use core::ops::Range;

use alloc::vec::Vec;

use crate::error::{NtfsError, Result};
use crate::file::NtfsFile;
use crate::io::{Read, Seek};
use crate::ntfs::Ntfs;

/// Consecutive File Records, read from the filesystem at once.
///
/// [`Ntfs::file`] reads the filesystem for every record and allocates a buffer for it.
/// Going through the entire MFT, or through many records lying close together, is faster
/// with this structure: it reads a range of records in one go and reuses its buffers.
#[derive(Debug)]
pub struct NtfsFileRecords<'n> {
    ntfs: &'n Ntfs,
    /// The File Record Numbers of the records in `data`.
    numbers: Range<u64>,
    /// The records as stored on the filesystem, without any fixup.
    data: Vec<u8>,
    /// Where in `data` each piece of the MFT begins, and its filesystem position.
    pieces: Vec<(usize, NonZeroU64)>,
    /// The record returned last, whose buffer takes the next one.
    file: Option<NtfsFile<'n>>,
}

impl<'n> NtfsFileRecords<'n> {
    /// Creates a structure that holds no records yet.
    pub fn new(ntfs: &'n Ntfs) -> Self {
        Self {
            ntfs,
            numbers: 0..0,
            data: Vec::new(),
            pieces: Vec::new(),
            file: None,
        }
    }

    /// Reads the File Records with the given numbers. They replace the ones read before.
    ///
    /// All of them must exist in the MFT, or the function fails and no record is held.
    pub fn read<T>(&mut self, fs: &mut T, numbers: Range<u64>) -> Result<()>
    where
        T: Read + Seek,
    {
        self.numbers = 0..0;
        self.pieces.clear();

        let size = u64::from(self.ntfs.file_record_size());
        let length = numbers
            .end
            .checked_sub(numbers.start)
            .and_then(|count| usize::try_from(count.checked_mul(size)?).ok())
            .ok_or(NtfsError::InvalidFileRecordNumber {
                file_record_number: numbers.start,
            })?;
        self.data.resize(length, 0);

        let Self {
            ntfs, data, pieces, ..
        } = self;
        ntfs.with_mft_map(fs, |map, fs| {
            map.read_records(ntfs, fs, numbers.clone(), data, |start, position| {
                pieces.push((start, position));
            })
        })?;
        self.numbers = numbers;

        Ok(())
    }

    /// Returns the [`NtfsFile`] of one of the File Records read last.
    pub fn file(&mut self, file_record_number: u64) -> Result<&NtfsFile<'n>> {
        let not_held = NtfsError::InvalidFileRecordNumber { file_record_number };
        if !self.numbers.contains(&file_record_number) {
            return Err(not_held);
        }

        let size = self.ntfs.file_record_size() as usize;
        let start = (file_record_number - self.numbers.start) as usize * size;
        let data = &self.data[start..start + size];
        let position = self
            .pieces
            .iter()
            .rev()
            .find(|(piece_start, _)| *piece_start <= start)
            .and_then(|(piece_start, position)| position.checked_add((start - piece_start) as u64));
        let Some(position) = position else {
            return Err(not_held);
        };

        match &mut self.file {
            Some(file) => file.replace_record_data(data, position, file_record_number)?,
            None => {
                self.file = Some(NtfsFile::from_record_data(
                    self.ntfs,
                    data.to_vec(),
                    position,
                    file_record_number,
                )?);
            }
        }
        self.file.as_ref().ok_or(not_held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_read_at_once_equal_the_ones_read_alone() {
        let mut testfs1 = crate::helpers::tests::testfs1();
        let ntfs = Ntfs::new(&mut testfs1).unwrap();
        let mft = ntfs.file(&mut testfs1, 0).unwrap();
        let length = mft
            .data(&mut testfs1, "")
            .unwrap()
            .unwrap()
            .to_attribute()
            .unwrap()
            .value_length();
        let count = length / u64::from(ntfs.file_record_size());
        assert!(count > 500);

        let mut records = NtfsFileRecords::new(&ntfs);
        assert!(records.file(0).is_err());
        for numbers in [0..count, 3..4, 17..90, count - 1..count, 5..5] {
            records.read(&mut testfs1, numbers.clone()).unwrap();
            for number in numbers.clone() {
                // Slots that were never used carry no valid record.
                match (records.file(number), ntfs.file(&mut testfs1, number)) {
                    (Ok(held), Ok(alone)) => {
                        assert_eq!(held.record_data(), alone.record_data());
                        assert_eq!(held.position(), alone.position());
                        assert_eq!(held.file_record_number(), number);
                    }
                    (held, alone) => assert_eq!(
                        held.map(drop).unwrap_err().to_string(),
                        alone.map(drop).unwrap_err().to_string()
                    ),
                }
            }
            assert!(records.file(numbers.end).is_err());
        }

        // A range reaching beyond the MFT is not read in part.
        assert!(records.read(&mut testfs1, 0..count + 1).is_err());
        assert!(records.file(0).is_err());
        #[allow(clippy::reversed_empty_ranges)]
        let reversed = 4..3;
        assert!(records.read(&mut testfs1, reversed).is_err());
    }
}
