//! ext4 volume adapter and extent-backed ranged reads.
use super::*;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::volumes::ext4::{journal_version_of, open_ext4_in_session};

// ---- ext4 ---------------------------------------------------------------

pub(super) struct Ext4Adapter;
pub(super) struct Ext4Vol {
    pub(super) volume: crate::core::filesystem::volumes::ext4::Ext4Volume,
}

impl FsAdapter for Ext4Adapter {
    fn name(&self) -> &'static str {
        "ext4"
    }
    fn open<'a>(
        &self,
        image: &'a Arc<EvidenceSession>,
        id: &str,
    ) -> Result<Option<Box<dyn Volume + 'a>>> {
        let Some((source, _inode)) = parse_ext4_id(canonical_ext4_id(id)) else {
            return Ok(None);
        };
        Ok(Some(Box::new(Ext4Vol {
            volume: open_ext4_in_session(image, source)?,
        })))
    }
}

impl Ext4Vol {
    /// The regular file `id` reads: the live inode, or the journal version a
    /// journal-recovered id names.
    fn regular_file(&self, id: &str) -> Result<crate::core::filesystem::volumes::ext4::Ext4Inode> {
        let inode = self.volume.node_inode(id)?;
        if inode.kind() != NodeKind::File {
            anyhow::bail!("node is not a regular file");
        }
        Ok(inode)
    }
}

impl Volume for Ext4Vol {
    fn children(
        &self,
        _image: &Arc<EvidenceSession>,
        id: &str,
        _opts: ChildrenOptions,
    ) -> Result<Vec<FsNode>> {
        // A removed directory that the journal recovered lists what it held
        // then. One found in the unused space of a block names the live inode,
        // which may belong to another file by now: it lists nothing.
        if journal_version_of(id).is_some() {
            return self.volume.removed_directory_children(id);
        }
        let Some((_, inode)) = parse_ext4_id(id) else {
            return Ok(Vec::new());
        };
        self.volume.children(inode, true)
    }
    fn read_file(&self, id: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let inode = self.regular_file(id)?;
        self.volume.read_inode_data(&inode, max_bytes)
    }
    fn read_range(&self, id: &str, offset: u64, length: usize) -> Result<Option<Vec<u8>>> {
        let inode = self.regular_file(id)?;
        self.volume
            .read_inode_range(&inode, offset, length)
            .map(Some)
    }
    fn with_range_reader(
        &self,
        id: &str,
        run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
    ) -> Result<bool> {
        let inode = self.regular_file(id)?;
        self.volume.with_range_reader(&inode, run).map(|()| true)
    }
    fn data_ranges(&self, id: &str) -> Result<Option<Vec<(u64, u64)>>> {
        let inode = self.regular_file(id)?;
        self.volume.data_ranges(&inode).map(Some)
    }
    fn file_stat(&self, id: &str, node_id: &str) -> Result<FsStat> {
        let inode = self.volume.node_inode(id)?;
        let data_runs = if inode.kind() == NodeKind::File {
            self.volume.physical_data_runs(&inode)?
        } else {
            Vec::new()
        };
        let sample = if inode.kind() == NodeKind::File {
            self.volume.read_inode_data(&inode, 4096)?
        } else {
            Vec::new()
        };
        Ok(build_stat(
            node_id,
            inode.size,
            Some(inode.number),
            Some(inode.mode),
            &sample,
            data_runs,
        ))
    }
    fn stream_file(
        &self,
        id: &str,
        chunk_size: usize,
        visitor: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<u64> {
        let inode = self.regular_file(id)?;
        self.volume.stream_inode_data(&inode, chunk_size, visitor)
    }
}
