//! NTFS volume adapter and ranged reads.
use super::*;
use crate::core::filesystem::evidence_session::EvidenceSession;

// ---- NTFS ---------------------------------------------------------------

pub(super) struct NtfsAdapter;

pub(super) struct NtfsVol<'a> {
    pub(super) source: NtfsSource,
    pub(super) volume: NtfsVolume<'a>,
}

impl FsAdapter for NtfsAdapter {
    fn name(&self) -> &'static str {
        "ntfs"
    }
    fn open<'a>(
        &self,
        image: &'a Arc<EvidenceSession>,
        id: &str,
    ) -> Result<Option<Box<dyn Volume + 'a>>> {
        let Some((source, _, _)) = parse_ntfs_stream(id) else {
            return Ok(None);
        };
        let volume = open_ntfs_for_source(image, source)?;
        Ok(Some(Box::new(NtfsVol { source, volume })))
    }
}

impl Volume for NtfsVol<'_> {
    fn children(
        &self,
        image: &Arc<EvidenceSession>,
        id: &str,
        opts: ChildrenOptions,
    ) -> Result<Vec<FsNode>> {
        let (record, stream) = stream_of(id)?;
        if !stream.is_empty() {
            return Ok(Vec::new());
        }
        if !opts.include_deleted_ntfs {
            return self.volume.children(record);
        }
        let snapshot = ntfs_deleted_snapshot_for_listing(image, &self.volume, self.source);
        self.volume
            .children_with_deleted(record, snapshot.as_deref())
    }
    fn read_file(&self, id: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let (record, stream) = stream_of(id)?;
        self.volume.read_data_stream(record, &stream, max_bytes)
    }
    fn read_range(&self, id: &str, offset: u64, length: usize) -> Result<Option<Vec<u8>>> {
        let (record, stream) = stream_of(id)?;
        self.volume
            .read_data_stream_range(record, &stream, offset, length)
            .map(Some)
    }
    fn with_range_reader(
        &self,
        id: &str,
        run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
    ) -> Result<bool> {
        let (record, stream) = stream_of(id)?;
        self.volume
            .with_stream_reader(record, &stream, run)
            .map(|()| true)
    }
    fn data_ranges(&self, id: &str) -> Result<Option<Vec<(u64, u64)>>> {
        let (record, stream) = stream_of(id)?;
        self.volume.stream_data_ranges(record, &stream)
    }
    fn file_stat(&self, id: &str, node_id: &str) -> Result<FsStat> {
        let (record, stream) = stream_of(id)?;
        if stream.is_empty() {
            self.volume.file_stat(record, node_id)
        } else {
            self.volume.named_stream_stat(record, &stream, node_id)
        }
    }
    fn stream_file(
        &self,
        id: &str,
        chunk_size: usize,
        visitor: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<u64> {
        let (record, stream) = stream_of(id)?;
        self.volume
            .stream_data_stream(record, &stream, chunk_size, visitor)
    }
}

/// The volume, file record and data stream a node id stands for: the unnamed
/// stream of a file, or the named one of an `ntfs-ads:` pseudo-file.
pub(super) fn parse_ntfs_stream(id: &str) -> Option<(NtfsSource, u64, String)> {
    match parse_ntfs_id(id) {
        Some((source, record)) => Some((source, record, String::new())),
        None => parse_ntfs_ads_id(id),
    }
}

fn stream_of(id: &str) -> Result<(u64, String)> {
    parse_ntfs_stream(id)
        .map(|(_, record, stream)| (record, stream))
        .ok_or_else(|| anyhow::anyhow!("ntfs id reparse failed: {id}"))
}

pub(super) fn ntfs_root_key(source: NtfsSource) -> String {
    match source {
        NtfsSource::Partition(part_id) => format!("ntfs:part:{part_id}"),
        NtfsSource::Lvm { part_id, lv_index } => format!("ntfs:lvm:{part_id}:{lv_index}"),
    }
}
