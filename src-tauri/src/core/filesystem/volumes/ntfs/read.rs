//! Filesystem file reads, ranges, streaming and metadata.
use super::*;

impl<'a> NtfsVolume<'a> {
    pub fn read_file(&self, record_number: u64, max_bytes: usize) -> Result<Vec<u8>> {
        self.read_data_stream(record_number, "", max_bytes)
    }

    /// Reads up to `max_bytes` from one named `$DATA` stream of the given
    /// MFT record. Pass `""` to read the unnamed default stream — same path
    /// as [`Self::read_file`]. Named streams (NTFS ADS) work on both file
    /// and directory records, so this method does not enforce the
    /// "is_directory" guard when `stream_name` is non-empty.
    pub fn read_data_stream(
        &self,
        record_number: u64,
        stream_name: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let mut fs = self.reader();
        let file = self
            .ntfs
            .file(&mut fs, record_number)
            .map_err(|err| anyhow!("NTFS file record {record_number}: {err}"))?;
        if stream_name.is_empty() && file.is_directory() {
            anyhow::bail!("NTFS node {record_number} is not a regular file");
        }
        let data_item = file
            .data(&mut fs, stream_name)
            .ok_or_else(|| missing_stream_error(record_number, stream_name))?
            .map_err(|err| anyhow!("NTFS $DATA attribute: {err}"))?;
        let data_attribute = data_item
            .to_attribute()
            .map_err(|err| anyhow!("NTFS $DATA to_attribute: {err}"))?;
        reject_unreadable_attribute(data_attribute.flags(), record_number)?;
        let total = data_attribute.value_length();
        let target_len = total.min(max_bytes as u64) as usize;
        let mut value = super::logical_stream::LogicalStream::new(
            &data_attribute,
            &file,
            &mut fs,
            self.ntfs.cluster_size(),
            record_number,
        )?;

        let mut out = Vec::with_capacity(target_len);
        let mut buf = vec![0u8; STREAM_CHUNK_FLOOR];
        while out.len() < target_len {
            let want = (target_len - out.len()).min(buf.len());
            let read = value
                .read(&mut fs, &mut buf[..want])
                .map_err(|err| anyhow!("NTFS read: {err}"))?;
            if read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read]);
        }
        Ok(out)
    }

    pub fn stream_file<F>(&self, record_number: u64, chunk_size: usize, visitor: F) -> Result<u64>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        self.stream_data_stream(record_number, "", chunk_size, visitor)
    }

    /// Streams one named `$DATA` stream of the given MFT record in
    /// `chunk_size` slabs, invoking `visitor` for each slab. Pass `""` to
    /// stream the unnamed default stream (same path as [`Self::stream_file`]).
    pub fn stream_data_stream<F>(
        &self,
        record_number: u64,
        stream_name: &str,
        chunk_size: usize,
        mut visitor: F,
    ) -> Result<u64>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        let mut fs = self.reader();
        let file = self
            .ntfs
            .file(&mut fs, record_number)
            .map_err(|err| anyhow!("NTFS file record {record_number}: {err}"))?;
        if stream_name.is_empty() && file.is_directory() {
            anyhow::bail!("NTFS node {record_number} is not a regular file");
        }
        let data_item = file
            .data(&mut fs, stream_name)
            .ok_or_else(|| missing_stream_error(record_number, stream_name))?
            .map_err(|err| anyhow!("NTFS $DATA attribute: {err}"))?;
        let data_attribute = data_item
            .to_attribute()
            .map_err(|err| anyhow!("NTFS $DATA to_attribute: {err}"))?;
        reject_unreadable_attribute(data_attribute.flags(), record_number)?;
        let mut value = super::logical_stream::LogicalStream::new(
            &data_attribute,
            &file,
            &mut fs,
            self.ntfs.cluster_size(),
            record_number,
        )?;

        // Only the content is left to read: it goes straight to the backend.
        fs.direct = value.is_plain();
        // The buffer never exceeds the stream: a whole-volume scan asks for
        // multi-megabyte slabs, and nearly every file is far smaller than one.
        let slab = usize::try_from(value.len())
            .unwrap_or(usize::MAX)
            .clamp(STREAM_SLAB_MIN, chunk_size.max(STREAM_CHUNK_FLOOR));
        let mut buf = vec![0u8; slab];
        let mut total = 0u64;
        loop {
            let read = value
                .read(&mut fs, &mut buf)
                .map_err(|err| anyhow!("NTFS stream read: {err}"))?;
            if read == 0 {
                break;
            }
            visitor(&buf[..read])?;
            total += read as u64;
        }
        Ok(total)
    }

    /// Reads `length` bytes of the unnamed `$DATA` stream starting at logical
    /// `offset`, seeking through the data runs instead of streaming the
    /// preceding bytes. Returns fewer bytes (possibly none) at end of stream.
    pub fn read_range(&self, record_number: u64, offset: u64, length: usize) -> Result<Vec<u8>> {
        self.read_data_stream_range(record_number, "", offset, length)
    }

    /// Seek directly within a named ADS, including connected and LZNT1 data.
    pub fn read_data_stream_range(
        &self,
        record_number: u64,
        stream_name: &str,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.with_data_stream_reader(record_number, stream_name, &mut |stream_len, read_at| {
            let available = usize::try_from(stream_len.saturating_sub(offset)).unwrap_or(length);
            out.resize(length.min(available), 0);
            let filled = read_at(offset, &mut out)?;
            out.truncate(filled);
            Ok(())
        })?;
        Ok(out)
    }

    /// Opens the unnamed `$DATA` stream once and hands `run` a positioned
    /// reader over it: `read_at(offset, buffer)` fills `buffer` from logical
    /// `offset` and returns the bytes read, fewer than `buffer.len()` only at
    /// end of stream. Reads that continue where the previous one stopped do
    /// not seek, so a caller walking a file block by block resolves the
    /// record and its data runs once instead of once per block. A caller that
    /// jumps around has the runs looked up (see [`super::layout`]).
    pub fn with_range_reader(
        &self,
        record_number: u64,
        run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
    ) -> Result<()> {
        self.with_stream_reader(record_number, "", run)
    }

    /// [`Self::with_range_reader`] for one named `$DATA` stream (`""` is the
    /// unnamed default stream).
    pub fn with_stream_reader(
        &self,
        record_number: u64,
        stream_name: &str,
        run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
    ) -> Result<()> {
        self.with_data_stream_reader(record_number, stream_name, &mut |_, read_at| run(read_at))
    }

    /// Opens one `$DATA` stream and calls `run` with its length and a
    /// positioned reader (see [`Self::with_range_reader`]).
    fn with_data_stream_reader(
        &self,
        record_number: u64,
        stream_name: &str,
        run: &mut dyn FnMut(u64, RangeRead<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut fs = self.reader();
        if let Some(layout) = self.layout_if_reopened(record_number, stream_name) {
            fs.direct = true;
            return run(layout.len(), &mut |offset, buffer| {
                layout.read_into(&mut fs, offset, buffer)
            });
        }
        let file = self
            .ntfs
            .file(&mut fs, record_number)
            .map_err(|err| anyhow!("NTFS file record {record_number}: {err}"))?;
        if stream_name.is_empty() && file.is_directory() {
            anyhow::bail!("NTFS node {record_number} is not a regular file");
        }
        let data_item = file
            .data(&mut fs, stream_name)
            .ok_or_else(|| missing_stream_error(record_number, stream_name))?
            .map_err(|err| anyhow!("NTFS $DATA attribute: {err}"))?;
        let data_attribute = data_item
            .to_attribute()
            .map_err(|err| anyhow!("NTFS $DATA to_attribute: {err}"))?;
        reject_unreadable_attribute(data_attribute.flags(), record_number)?;
        let mut value = super::logical_stream::LogicalStream::new(
            &data_attribute,
            &file,
            &mut fs,
            self.ntfs.cluster_size(),
            record_number,
        )?;
        let stream_len = value.len();
        // Only the content is left to read: it goes straight to the backend.
        fs.direct = value.is_plain();
        // Where the stream stands; `None` after a failed seek or read.
        let mut position = Some(0u64);
        // Set once a read jumps that is not the first one.
        let mut layout = None;
        let mut may_map = value.is_plain();
        let mut read_at = |offset: u64, buffer: &mut [u8]| -> Result<usize> {
            let left = usize::try_from(stream_len.saturating_sub(offset)).unwrap_or(usize::MAX);
            let wanted = buffer.len().min(left);
            if wanted == 0 {
                return Ok(0);
            }
            if may_map && position != Some(offset) && position != Some(0) {
                may_map = false;
                layout = self.layout(record_number, stream_name);
            }
            if let Some(layout) = &layout {
                return layout.read_into(&mut fs, offset, buffer);
            }
            if position != Some(offset) {
                position = None;
                value
                    .seek(&mut fs, SeekFrom::Start(offset))
                    .map_err(|err| anyhow!("NTFS stream seek to {offset}: {err}"))?;
            }
            let mut filled = 0usize;
            while filled < wanted {
                let read = match value.read(&mut fs, &mut buffer[filled..wanted]) {
                    Ok(read) => read,
                    Err(err) => {
                        position = None;
                        return Err(anyhow!("NTFS stream read: {err}"));
                    }
                };
                if read == 0 {
                    break;
                }
                filled += read;
            }
            position = Some(offset + filled as u64);
            Ok(filled)
        };
        run(stream_len, &mut read_at)
    }

    /// The byte ranges `(offset, length)` of one `$DATA` stream that are backed
    /// by stored data, in ascending order and merged where they touch. Every
    /// byte outside them reads as zero without touching the image: sparse
    /// runs and the tail past the initialized size. `Ok(None)` means the
    /// stream is decoded rather than mapped (LZNT1 or WOF compression), so
    /// its zero ranges are not known from the run list.
    pub fn stream_data_ranges(
        &self,
        record_number: u64,
        stream_name: &str,
    ) -> Result<Option<Vec<(u64, u64)>>> {
        let mut fs = self.reader();
        let file = self
            .ntfs
            .file(&mut fs, record_number)
            .map_err(|err| anyhow!("NTFS file record {record_number}: {err}"))?;
        if stream_name.is_empty() && file.is_directory() {
            anyhow::bail!("NTFS node {record_number} is not a regular file");
        }
        let data_item = file
            .data(&mut fs, stream_name)
            .ok_or_else(|| missing_stream_error(record_number, stream_name))?
            .map_err(|err| anyhow!("NTFS $DATA attribute: {err}"))?;
        let data_attribute = data_item
            .to_attribute()
            .map_err(|err| anyhow!("NTFS $DATA to_attribute: {err}"))?;
        reject_unreadable_attribute(data_attribute.flags(), record_number)?;
        if data_attribute
            .flags()
            .contains(NtfsAttributeFlags::COMPRESSED)
        {
            return Ok(None);
        }
        // A WOF file's unnamed stream is sparse on disk; its content comes
        // from the compressed backing stream.
        if stream_name.is_empty()
            && super::reparse::read_reparse(&file, &mut fs)?
                .is_some_and(|point| point.tag == super::reparse::WOF_TAG)
        {
            return Ok(None);
        }
        let length = data_attribute.value_length();
        let Some(storage) = data_attribute.storage_info()? else {
            // Resident: the whole value sits in the record.
            return Ok(Some(if length == 0 {
                Vec::new()
            } else {
                vec![(0, length)]
            }));
        };
        let initialized = storage.initialized_size.min(length);
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for extent in data_attribute.data_extents(&mut fs)? {
            if extent.logical_offset >= initialized {
                break;
            }
            if extent.data_position.value().is_none() {
                continue;
            }
            let len = extent
                .allocated_size
                .min(initialized - extent.logical_offset);
            match ranges.last_mut() {
                Some((start, run)) if *start + *run == extent.logical_offset => *run += len,
                _ => ranges.push((extent.logical_offset, len)),
            }
        }
        Ok(Some(ranges))
    }
}
