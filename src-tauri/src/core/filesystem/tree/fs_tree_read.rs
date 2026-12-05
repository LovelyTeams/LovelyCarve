//! Public read/stat facade for filesystem tree nodes.
//!
//! `FsSession` owns the detailed per-filesystem dispatch and request-scoped
//! volume cache. This module keeps the externally used `fs_tree::read_*` and
//! `fs_tree::file_stat` wrappers small while preserving their old paths through
//! re-exports from `fs_tree`, and holds the session's ranged readers
//! ([`FsSession::read_range_direct`], [`FsSession::stream_file_range`]).

use std::sync::Arc;

use crate::core::common::error::Failure;
use crate::core::filesystem::docker::host_docker;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::fs_dispatch::RangeRead;
use crate::core::filesystem::image_runs;
use crate::core::filesystem::range_read;
use crate::core::filesystem::tree::fs_tree::{FsSession, FsStat};
use crate::core::filesystem::volumes::ad1 as ad1_volume;
use crate::core::filesystem::volumes::docker as docker_volume;
use crate::core::filesystem::volumes::folder as folder_volume;
use crate::core::filesystem::volumes::refs::{open_refs_source, parse_refs_snap_id};
use crate::core::filesystem::volumes::sevenz as sevenz_volume;
use crate::core::filesystem::volumes::tar as tar_volume;
use crate::core::filesystem::volumes::zip as zip_volume;

pub fn read_file(image: &Arc<EvidenceSession>, node_id: &str) -> anyhow::Result<Vec<u8>> {
    read_file_limited(image, node_id, 128 * 1024 * 1024)
}

pub fn read_file_limited(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    max_bytes: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut session = FsSession::new(image);
    session.read_file_limited(node_id, max_bytes)
}

/// Read a bounded logical range from a file without materialising the whole
/// file. Nodes with random access (see [`FsSession::read_range_direct`]) seek
/// directly; the others still stream and skip the preceding bytes, with memory
/// bounded and the visitor aborting as soon as the requested range is complete.
/// Callers scanning many files should hold one `FsSession` and use
/// `FsSession::read_file_range` instead — that caches the volume per root.
pub fn read_file_range(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    offset: u64,
    length: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut session = FsSession::new(image);
    session.read_file_range(node_id, offset, length)
}

pub fn file_stat(image: &Arc<EvidenceSession>, node_id: &str) -> anyhow::Result<FsStat> {
    let mut session = FsSession::new(image);
    session.file_stat(node_id)
}

pub fn stream_file_chunks<F>(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    chunk_size: usize,
    mut visitor: F,
) -> anyhow::Result<u64>
where
    F: FnMut(&[u8]) -> anyhow::Result<()>,
{
    let image = image.filesystem_session(node_id);
    image.require_source()?;
    if crate::core::filesystem::volumes::lvm::parse_lvm_id(node_id).is_some() {
        let volume = crate::core::filesystem::volumes::lvm::logical_volume_for_id(image, node_id)?;
        let layout = volume.readable_layout()?;
        let mut offset = 0u64;
        while offset < layout.size {
            let bytes = layout.read(image.as_ref(), offset, chunk_size.max(1))?;
            if bytes.is_empty() {
                anyhow::bail!("LVM LV ended before EOF");
            }
            visitor(&bytes)?;
            offset += bytes.len() as u64;
        }
        return Ok(offset);
    }
    if let Some(id) = host_docker::parse_host_docker_id(node_id) {
        return host_docker::stream_file(image, &id, chunk_size, visitor);
    }

    if let Some(path) = docker_volume::parse_docker_id(node_id) {
        return docker_volume::stream_file(image, &path, chunk_size, visitor);
    }

    if let Some(rel) = folder_volume::parse_folder_id(node_id) {
        return folder_volume::stream_file(image, &rel, chunk_size, visitor);
    }

    if let Some(rel) = tar_volume::parse_tar_id(node_id) {
        return tar_volume::stream_file(image, &rel, chunk_size, visitor);
    }

    if let Some(rel) = zip_volume::parse_zip_id(node_id) {
        return zip_volume::stream_file(image, &rel, chunk_size, visitor);
    }

    if let Some(rel) = sevenz_volume::parse_sevenz_id(node_id) {
        return sevenz_volume::stream_file(image, &rel, chunk_size, visitor);
    }

    if let Some(id) = ad1_volume::parse_ad1_id(node_id) {
        return ad1_volume::stream_file(image, id, chunk_size, visitor);
    }

    if let Some(runs) = image_runs::of_node(node_id) {
        return image_runs::stream(image, &runs, chunk_size, visitor);
    }

    if let Some((source, path, stream)) = parse_refs_snap_id(node_id) {
        return open_refs_source(image, source)?.stream_named_stream(
            &path,
            &stream,
            chunk_size,
            |chunk| visitor(chunk),
        );
    }

    let mut visitor = visitor;
    match crate::core::filesystem::fs_dispatch::dispatch(image, node_id)? {
        Some(volume) => volume.stream_file(node_id, chunk_size, &mut visitor),
        None => anyhow::bail!(Failure::unsupported(format!(
            "unsupported filesystem node id: {node_id}"
        ))),
    }
}

/// Visitor marker that stops the fallback stream once the range is delivered.
#[derive(Debug, thiserror::Error)]
#[error("requested file range delivered")]
struct RangeDelivered;

/// Opens a file of a folder or archive source once and runs `run` with its size
/// and a positioned reader over it. `Ok(None)` means `node_id` is no such file;
/// `Ok(Some(false))` that it only decodes from its start.
fn with_logical_reader(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    run: &mut dyn FnMut(u64, RangeRead<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<Option<bool>> {
    if let Some(rel) = folder_volume::parse_folder_id(node_id) {
        return folder_volume::with_range_reader(image, &rel, run).map(Some);
    }
    if let Some(rel) = tar_volume::parse_tar_id(node_id) {
        return tar_volume::with_range_reader(image, &rel, run).map(Some);
    }
    if let Some(rel) = zip_volume::parse_zip_id(node_id) {
        return zip_volume::with_range_reader(image, &rel, run).map(Some);
    }
    Ok(None)
}

impl FsSession<'_> {
    /// Random-access read of `[offset, offset + length)` (end-of-file
    /// truncated) for nodes that support it: image ranges (see
    /// [`image_runs`]), AD1 files (independent zlib chunks), files of a folder
    /// or archive that are not compressed, and volumes implementing
    /// `Volume::read_range`. `Ok(None)` means the node can only be streamed
    /// from its start.
    pub fn read_range_direct(
        &mut self,
        node_id: &str,
        offset: u64,
        length: usize,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        if crate::core::filesystem::volumes::lvm::parse_lvm_id(node_id).is_some() {
            let image = self.image().filesystem_session(node_id);
            let volume =
                crate::core::filesystem::volumes::lvm::logical_volume_for_id(image, node_id)?;
            return volume
                .readable_layout()?
                .read(image.as_ref(), offset, length)
                .map(Some);
        }
        if let Some(id) = host_docker::parse_host_docker_id(node_id) {
            let source_id = host_docker::source_file_id(self.image(), &id)?;
            return self.read_range_direct(&source_id, offset, length);
        }
        let mut bytes = None;
        let logical = with_logical_reader(self.image(), node_id, &mut |size, read_at| {
            bytes = Some(range_read::read_range(read_at, size, offset, length)?);
            Ok(())
        })?;
        if logical.is_some() {
            return Ok(bytes);
        }
        if let Some(id) = ad1_volume::parse_ad1_id(node_id) {
            return ad1_volume::read_range(self.image(), id, offset, length).map(Some);
        }
        if let Some(path) = docker_volume::parse_docker_id(node_id) {
            let image = self.image().filesystem_session(node_id);
            return docker_volume::read_range(image, &path, offset, length).map(Some);
        }
        if let Some(runs) = image_runs::of_node(node_id) {
            let image = self.image().filesystem_session(node_id);
            return image_runs::read_range(image, &runs, offset, length).map(Some);
        }
        match self.volume(node_id)? {
            Some(volume) => volume.read_range(node_id, offset, length),
            None => Ok(None),
        }
    }

    /// Open `node_id` once and run `run` with a positioned reader over it:
    /// `read_at(offset, buffer)` fills the caller's buffer from logical
    /// `offset` and returns the bytes read, fewer than `buffer.len()` only at
    /// end of file. `Ok(None)` means the node has no reader that fills a
    /// buffer in place and `run` was not called (the node may still support
    /// [`Self::read_range_direct`]); an error opening the node is returned
    /// before `run` is called. A scan that reuses one buffer reads through
    /// this without allocating or copying per read, and resolves the file's
    /// data map once however many blocks it reads.
    pub fn with_range_reader<T>(
        &mut self,
        node_id: &str,
        run: impl FnOnce(RangeRead<'_>) -> T,
    ) -> anyhow::Result<Option<T>> {
        // The volume calls back at most once; `run` moves out of its slot then.
        let mut run = Some(run);
        let mut output = None;
        let mut call_once = |read_at: RangeRead<'_>| -> anyhow::Result<()> {
            if let Some(run) = run.take() {
                output = Some(run(read_at));
            }
            Ok(())
        };
        let logical =
            with_logical_reader(self.image(), node_id, &mut |_, read_at| call_once(read_at))?;
        if logical.is_some() {
            return Ok(output);
        }
        // The other nodes `read_range_direct` serves before it reaches a
        // volume have no in-place reader.
        if crate::core::filesystem::volumes::lvm::parse_lvm_id(node_id).is_some()
            || ad1_volume::parse_ad1_id(node_id).is_some()
            || docker_volume::parse_docker_id(node_id).is_some()
        {
            return Ok(None);
        }
        if let Some(runs) = image_runs::of_node(node_id) {
            let image = self.image().filesystem_session(node_id);
            let mut read_at = |offset: u64, buffer: &mut [u8]| {
                image_runs::read_into(image, &runs, offset, buffer)
            };
            call_once(&mut read_at)?;
            return Ok(output);
        }
        let Some(volume) = self.volume(node_id)? else {
            return Ok(None);
        };
        let supported = volume.with_range_reader(node_id, &mut call_once)?;
        Ok(if supported { output } else { None })
    }

    /// The byte ranges `(offset, length)` of `node_id` that hold stored data,
    /// ascending and non-overlapping; every byte outside them reads as zero
    /// without touching the image (sparse runs, holes, unwritten tails).
    /// `Ok(None)` means the node does not report its zero ranges.
    pub fn data_ranges(&mut self, node_id: &str) -> anyhow::Result<Option<Vec<(u64, u64)>>> {
        if crate::core::filesystem::volumes::lvm::parse_lvm_id(node_id).is_some()
            || folder_volume::parse_folder_id(node_id).is_some()
            || ad1_volume::parse_ad1_id(node_id).is_some()
            || docker_volume::parse_docker_id(node_id).is_some()
            || image_runs::of_node(node_id).is_some()
        {
            return Ok(None);
        }
        match self.volume(node_id)? {
            Some(volume) => volume.data_ranges(node_id),
            None => Ok(None),
        }
    }

    /// Stream the logical bytes `[offset, offset + length)` of `node_id` in
    /// `chunk_size` slabs (end-of-file truncated) and return how many bytes
    /// were delivered. Nodes with an in-place reader (see
    /// [`Self::with_range_reader`]) are opened once; other seekable nodes (see
    /// [`Self::read_range_direct`]) read slab by slab. The rest stream from the
    /// file start and skip the prefix, which costs O(offset). A visitor error
    /// stops the stream and is returned unchanged.
    pub fn stream_file_range<F>(
        &mut self,
        node_id: &str,
        offset: u64,
        length: u64,
        chunk_size: usize,
        mut visitor: F,
    ) -> anyhow::Result<u64>
    where
        F: FnMut(&[u8]) -> anyhow::Result<()>,
    {
        let end = offset.saturating_add(length);
        if offset >= end {
            return Ok(0);
        }
        if let Some(id) = host_docker::parse_host_docker_id(node_id) {
            let source_id = host_docker::source_file_id(self.image(), &id)?;
            return self.stream_file_range(&source_id, offset, length, chunk_size, visitor);
        }
        let streamed = self.with_range_reader(node_id, |read_at| {
            range_read::stream(read_at, offset, end, chunk_size, &mut visitor)
        })?;
        if let Some(delivered) = streamed {
            return delivered;
        }
        let slab = u64::try_from(chunk_size.max(1))?;
        let mut position = offset;
        while position < end {
            let want = usize::try_from(slab.min(end - position))?;
            let bytes = match self.read_range_direct(node_id, position, want)? {
                Some(bytes) => bytes,
                None if position == offset => {
                    return self.stream_range_skipping(node_id, offset, end, chunk_size, visitor);
                }
                None => anyhow::bail!("node stopped supporting ranged reads: {node_id}"),
            };
            if bytes.is_empty() {
                break;
            }
            visitor(&bytes)?;
            position += bytes.len() as u64;
            if bytes.len() < want {
                break;
            }
        }
        Ok(position - offset)
    }

    /// [`Self::stream_file_range`] for nodes without random access: stream from
    /// the start, hand over only the bytes inside `[offset, end)` and stop once
    /// the range is complete.
    fn stream_range_skipping<F>(
        &mut self,
        node_id: &str,
        offset: u64,
        end: u64,
        chunk_size: usize,
        mut visitor: F,
    ) -> anyhow::Result<u64>
    where
        F: FnMut(&[u8]) -> anyhow::Result<()>,
    {
        let mut stream_offset = 0u64;
        let mut delivered = 0u64;
        let result = self.stream_file(node_id, chunk_size, |chunk| {
            let chunk_end = stream_offset + chunk.len() as u64;
            if chunk_end > offset && stream_offset < end {
                let from = usize::try_from(offset.saturating_sub(stream_offset))?;
                let to = usize::try_from(end.min(chunk_end) - stream_offset)?;
                visitor(&chunk[from..to])?;
                delivered += (to - from) as u64;
            }
            stream_offset = chunk_end;
            if stream_offset >= end {
                return Err(RangeDelivered.into());
            }
            Ok(())
        });
        match result {
            Ok(_) => Ok(delivered),
            Err(err) if err.downcast_ref::<RangeDelivered>().is_some() => Ok(delivered),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::sync::Arc;

    use crate::core::filesystem::deleted::parse_run_id;
    use crate::core::filesystem::evidence_session::EvidenceSession;
    use crate::core::filesystem::range_read::assert_reads_alike;
    use crate::core::filesystem::tree::fs_tree::FsSession;

    use super::read_file_range;

    fn collect_range(
        session: &mut FsSession<'_>,
        node_id: &str,
        offset: u64,
        length: u64,
    ) -> (u64, Vec<u8>) {
        let mut collected = Vec::new();
        let delivered = session
            .stream_file_range(node_id, offset, length, 64 * 1024, |chunk| {
                collected.extend_from_slice(chunk);
                Ok(())
            })
            .expect("stream file range");
        (delivered, collected)
    }

    /// A ZIP holding `data` as `data/range.bin`, compressed with `method`.
    fn zip_evidence(
        directory: &std::path::Path,
        data: &[u8],
        method: zip::CompressionMethod,
    ) -> Arc<EvidenceSession> {
        let path = directory.join(format!("{method}.zip"));
        let mut archive =
            zip::ZipWriter::new(std::fs::File::create(&path).expect("create archive"));
        let options = zip::write::SimpleFileOptions::default().compression_method(method);
        archive
            .start_file("data/range.bin", options)
            .expect("start member");
        archive.write_all(data).expect("write member");
        archive.finish().expect("finish archive");
        Arc::new(EvidenceSession::open(&path).expect("open ZIP evidence"))
    }

    #[test]
    fn files_of_folders_and_archives_read_at_any_offset() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data = (0..200_000)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let folder = temp.path().join("folder/data");
        std::fs::create_dir_all(&folder).expect("create folder");
        std::fs::write(folder.join("range.bin"), &data).expect("write file");
        let tar = temp.path().join("evidence.tar");
        let mut archive = tar::Builder::new(std::fs::File::create(&tar).expect("create archive"));
        archive
            .append_path_with_name(folder.join("range.bin"), "data/range.bin")
            .expect("append member");
        archive.finish().expect("finish archive");
        let stored = zip_evidence(temp.path(), &data, zip::CompressionMethod::Stored);

        let open =
            |path: &std::path::Path| Arc::new(EvidenceSession::open(path).expect("open evidence"));
        let name = hex::encode("data/range.bin");
        for (image, node_id) in [
            (open(&temp.path().join("folder")), format!("folder:{name}")),
            (open(&tar), format!("tar:{name}")),
            (stored, format!("zip:{name}")),
        ] {
            assert_reads_alike(&mut FsSession::new(&image), &node_id, &data);
        }
    }

    #[test]
    fn ranged_stream_skips_the_prefix_of_unseekable_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data = (0..3_000_000)
            .map(|index| (index % 253) as u8)
            .collect::<Vec<_>>();
        let image = zip_evidence(temp.path(), &data, zip::CompressionMethod::Deflated);
        let node_id = format!("zip:{}", hex::encode("data/range.bin"));
        let mut session = FsSession::new(&image);
        assert!(session
            .read_range_direct(&node_id, 0, 1)
            .expect("probe")
            .is_none());

        let (delivered, bytes) = collect_range(&mut session, &node_id, 1_048_000, 1_500_000);
        assert_eq!(delivered, 1_500_000);
        assert_eq!(bytes, data[1_048_000..2_548_000]);

        let (delivered, bytes) = collect_range(&mut session, &node_id, 2_900_000, 1_000_000);
        assert_eq!(delivered, 100_000);
        assert_eq!(bytes, data[2_900_000..]);
    }

    #[test]
    fn ranged_stream_reads_contiguous_image_spans_directly() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("disk.raw");
        let data = (0..(2 * 1024 * 1024 + 123))
            .map(|index| (index % 241) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&path, &data).expect("write raw fixture");
        let image = Arc::new(EvidenceSession::open(&path).expect("open raw image"));
        let span_start = 4096usize;
        let node_id = format!("diskgap:{span_start:#x}:{:#x}", 1_000_000);
        let mut session = FsSession::new(&image);

        let (delivered, bytes) = collect_range(&mut session, &node_id, 10_000, 500_000);
        assert_eq!(delivered, 500_000);
        assert_eq!(bytes, data[span_start + 10_000..span_start + 510_000]);

        // The span end truncates like end of file.
        let (delivered, bytes) = collect_range(&mut session, &node_id, 900_000, 500_000);
        assert_eq!(delivered, 100_000);
        assert_eq!(bytes, data[span_start + 900_000..span_start + 1_000_000]);
        assert_eq!(
            read_file_range(&image, &node_id, 900_000, 500_000).expect("ranged read"),
            bytes
        );
    }

    #[test]
    fn deleted_files_in_pieces_read_alike_on_every_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("disk.raw");
        let data = (0..100_000)
            .map(|index| (index % 239) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&path, &data).expect("write raw fixture");
        let image = Arc::new(EvidenceSession::open(&path).expect("open raw image"));
        let mut session = FsSession::new(&image);
        let node_id = "deleted:run:part:0:fat:706172743a30:32\
                       :0xc000:0x3000:0x200:0x400:0x8000:0x123";
        let content = [
            &data[0xc000..0xf000],
            &data[0x200..0x600],
            &data[0x8000..0x8123],
        ]
        .concat();

        let whole = session.read_file_limited(node_id, usize::MAX);
        assert_eq!(whole.expect("whole file"), content);
        let mut streamed = Vec::new();
        let delivered = session.stream_file(node_id, 1000, |chunk| {
            streamed.extend_from_slice(chunk);
            Ok(())
        });
        assert_eq!(delivered.expect("stream"), content.len() as u64);
        assert_eq!(streamed, content);
        for (offset, length) in [
            (0, 1),
            (0x2fff, 2),
            (0x3000, 0x400),
            (0x2ff0, 0x1000),
            (content.len(), 1),
        ] {
            let end = (offset + length).min(content.len());
            let range = session.read_file_range(node_id, offset as u64, length);
            assert_eq!(range.expect("range"), content[offset..end]);
            let mut buffer = vec![0xa5; length];
            let read = session.with_range_reader(node_id, |read_at| {
                read_at(offset as u64, &mut buffer).expect("in-place read")
            });
            let read = read.expect("open in place").expect("in-place reader");
            assert_eq!(buffer[..read], content[offset..end]);
        }
        let stat = session.file_stat(node_id).expect("stat");
        assert_eq!(stat.size, content.len() as u64);
        assert_eq!(Some(stat.data_runs), parse_run_id(node_id));

        // Nothing follows a piece the image holds only a part of.
        let cut = "deleted:run:part:0:0x18600:0x1000:0x200:0x400";
        let whole = session.read_file_limited(cut, usize::MAX);
        assert_eq!(whole.expect("cut file"), data[0x18600..]);
    }

    #[test]
    fn in_place_reads_and_data_ranges_agree_with_streamed_bytes_on_ntfs() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("vendor/vhd/tests/data/ntfs_fixed.vhd");
        let image = Arc::new(EvidenceSession::open(&path).expect("open NTFS VHD fixture"));
        let partition = image
            .partitions
            .iter()
            .find(|partition| partition.kind == crate::core::evidence::image::PartitionKind::Ntfs)
            .expect("NTFS partition")
            .id;
        let mut session = FsSession::new(&image);
        // $MFT, the sparse $BadClus:$Bad and the named stream $Secure:$SDS.
        for node_id in [
            format!("ntfs:part:{partition}:0"),
            format!("ntfs-ads:part:{partition}:8:{}", hex::encode("$Bad")),
            format!("ntfs-ads:part:{partition}:9:{}", hex::encode("$SDS")),
        ] {
            let mut streamed = Vec::new();
            session
                .stream_file(&node_id, 64 * 1024, |chunk| {
                    streamed.extend_from_slice(chunk);
                    Ok(())
                })
                .expect("stream");
            assert!(!streamed.is_empty(), "{node_id}");
            // The reader fills a buffer that still holds other bytes.
            let in_place = session
                .with_range_reader(&node_id, |read_at| -> anyhow::Result<Vec<u8>> {
                    let mut out = Vec::new();
                    let mut buffer = vec![0xA5u8; 4099];
                    let mut offset = 0u64;
                    loop {
                        buffer.fill(0xA5);
                        let read = read_at(offset, &mut buffer)?;
                        out.extend_from_slice(&buffer[..read]);
                        offset += read as u64;
                        if read < buffer.len() {
                            return Ok(out);
                        }
                    }
                })
                .expect("open in place")
                .expect("NTFS streams have an in-place reader")
                .expect("read in place");
            assert_eq!(in_place.len(), streamed.len(), "{node_id}");
            assert!(in_place == streamed, "{node_id}: in-place bytes differ");

            let ranges = session
                .data_ranges(&node_id)
                .expect("data ranges")
                .expect("an uncompressed NTFS stream reports its data ranges");
            let mut stored = vec![false; streamed.len()];
            for (start, len) in ranges {
                stored[start as usize..(start + len) as usize].fill(true);
            }
            assert!(
                streamed
                    .iter()
                    .zip(&stored)
                    .all(|(byte, stored)| *stored || *byte == 0),
                "{node_id}: data outside the reported ranges"
            );
        }
        // $BadClus:$Bad covers the volume and stores nothing.
        let bad = format!("ntfs-ads:part:{partition}:8:{}", hex::encode("$Bad"));
        assert_eq!(
            session.data_ranges(&bad).expect("data ranges"),
            Some(Vec::new())
        );
    }

    #[test]
    fn ranged_read_is_bounded_and_checks_overflow() {
        let temp = tempfile::tempdir().expect("tempdir");
        let data = (0..(2 * 1024 * 1024 + 257))
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        std::fs::write(temp.path().join("range.bin"), &data).expect("write range fixture");
        let image = Arc::new(EvidenceSession::open(temp.path()).expect("open folder evidence"));
        let node_id = format!("folder:{}", hex::encode("range.bin"));

        let offset = 1024 * 1024 - 11;
        let actual = read_file_range(&image, &node_id, offset as u64, 100)
            .expect("read range across stream chunks");
        assert_eq!(actual, data[offset..offset + 100]);
        assert!(read_file_range(&image, &node_id, u64::MAX, 2).is_err());
    }
}
