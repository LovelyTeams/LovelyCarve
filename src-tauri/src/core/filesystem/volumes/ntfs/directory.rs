//! Directory traversal and filesystem node projection.
use ntfs::NtfsFile;

use super::records::RecordWindow;
use super::*;
use crate::core::common::error::Failure;

/// The records of a directory's entries are read together where they lie in the
/// same piece of the `$MFT` and not far apart.
const LISTING_PIECE_BYTES: u64 = 32 * 1024;
const LISTING_GAP: u64 = 8;

/// A directory index entry.
struct Listed {
    record: u64,
    sequence: u16,
    /// As stored. Names that differ in damaged characters read alike.
    name: Vec<u8>,
    /// What the index tells about the file.
    node: FsNode,
    /// Whether the file record was read and still belongs to the entry.
    confirmed: bool,
}

impl Listed {
    /// Completes the node from `file`, the file record the entry refers to.
    fn confirm(&mut self, fs: &mut PartitionReader<'_>, file: &NtfsFile<'_>) {
        if self.sequence != 0 && self.sequence != file.sequence_number() {
            tracing::debug!("NTFS record {} was reused since it was listed", self.record);
            return;
        }
        self.confirmed = true;
        match super::reparse::read_link(file, fs) {
            Ok(Some(target)) => {
                self.node.kind = NodeKind::Symlink;
                self.node.size = 0;
                self.node.link_target = Some(target);
            }
            Ok(None) => {}
            Err(err) => tracing::warn!("NTFS reparse record {}: {err}", self.record),
        }
        if self.node.kind != NodeKind::File {
            return;
        }
        if let Some(Ok(item)) = file.data(fs, "") {
            if let Ok(attribute) = item.to_attribute() {
                self.node.size = attribute.value_length();
            }
        }
    }
}

/// Directories first, then by case-insensitive name.
fn sort_listing(nodes: &mut [FsNode]) {
    nodes.sort_by_cached_key(|node| (node.kind != NodeKind::Dir, node.name.to_lowercase()));
}

impl<'a> NtfsVolume<'a> {
    /// Resolve exact evidence names, preserving case-distinct directories.
    /// Reparse targets are returned as records and are never traversed implicitly.
    pub fn find_record_by_path(&self, path: &str) -> Result<u64> {
        let mut current = ROOT_RECORD;
        let components: Vec<_> = path
            .split(['/', '\\'])
            .filter(|component| !component.is_empty() && *component != ".")
            .collect();
        for (index, component) in components.iter().copied().enumerate() {
            anyhow::ensure!(
                component != "..",
                "NTFS path must not escape through parent components"
            );
            let children = self.children(current)?;
            let node = children
                .iter()
                .find(|node| node.name == component)
                .ok_or_else(|| {
                    anyhow!(Failure::not_found(format!(
                        "NTFS path component not found: {component}"
                    )))
                })?;
            current = node
                .inode
                .ok_or_else(|| anyhow!("NTFS path component has no record"))?;
            if index + 1 < components.len() {
                anyhow::ensure!(
                    node.kind == NodeKind::Dir,
                    "NTFS path traverses a non-directory or reparse point: {component}"
                );
            }
        }
        Ok(current)
    }
    pub fn root_children(&self) -> Result<Vec<FsNode>> {
        self.children_with_deleted(ROOT_RECORD, None)
    }

    /// Active directory listing only — never merges deleted MFT entries.
    /// Used internally by [`Self::children_with_deleted`] and by tests.
    pub fn children(&self, record_number: u64) -> Result<Vec<FsNode>> {
        let mut fs = self.reader();
        let file = self
            .ntfs
            .file(&mut fs, record_number)
            .map_err(|err| anyhow!("NTFS file record {record_number}: {err}"))?;
        // Deleted directories can retain the directory flag after $INDEX_ROOT
        // is removed. Their remaining index blocks may already be reused, so
        // only the deleted-record snapshot supplies children for these records.
        if !file.is_directory() || !file.flags().contains(NtfsFileFlags::IN_USE) {
            return Ok(Vec::new());
        }
        let index = file
            .directory_index(&mut fs)
            .map_err(|err| anyhow!("NTFS directory index: {err}"))?;
        let mut iter = index.entries();
        let parent_id = self.source.directory_id(record_number);
        let mut listed = Vec::new();

        while let Some(entry) = iter.next(&mut fs) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    tracing::debug!("NTFS index entry skipped: {err}");
                    continue;
                }
            };
            let key = match entry.key() {
                Some(Ok(key)) => key,
                Some(Err(err)) => {
                    tracing::debug!("NTFS index entry key error: {err}");
                    continue;
                }
                None => continue,
            };
            // Skip pure DOS 8.3 aliases — they duplicate the canonical Win32 entry.
            if matches!(key.namespace(), NtfsFileNamespace::Dos) {
                continue;
            }
            let name = key.name().to_string_lossy();
            if name == "." {
                continue;
            }
            let reference = entry.file_reference();
            let record = reference.file_record_number();
            let (kind, size) = if key.is_directory() {
                (NodeKind::Dir, 0)
            } else {
                (NodeKind::File, key.data_size())
            };
            listed.push(Listed {
                record,
                sequence: reference.sequence_number(),
                name: key.name().0.to_vec(),
                node: FsNode {
                    id: self.source.node_id(record),
                    name,
                    parent_id: Some(parent_id.clone()),
                    kind,
                    size,
                    deleted: false,
                    inode: Some(record),
                    timestamps: file_name_timestamps(&key),
                    link_target: None,
                    has_snapshot: false,
                },
                confirmed: false,
            });
        }

        self.confirm_listed(&mut fs, &mut listed);
        let mut seen = HashSet::with_capacity(listed.len());
        let mut out: Vec<FsNode> = listed
            .into_iter()
            .filter_map(|entry| {
                (entry.confirmed && seen.insert((entry.record, entry.name))).then_some(entry.node)
            })
            .collect();
        sort_listing(&mut out);
        Ok(out)
    }

    /// Completes the nodes of `listed` from their file records.
    ///
    /// The entries come by name while the records lie anywhere in the `$MFT`.
    /// Reading those in order, neighbours together, spares hard disks and
    /// compressed images from going back and forth.
    fn confirm_listed(&self, fs: &mut PartitionReader<'_>, listed: &mut [Listed]) {
        let record_size = u64::from(self.ntfs.file_record_size().max(1));
        let piece = (LISTING_PIECE_BYTES / record_size).max(1);
        let mut order: Vec<(u64, usize)> = listed
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.record, index))
            .collect();
        order.sort_unstable();
        let mut window = RecordWindow::new(&self.ntfs);
        for together in order.chunk_by(|(before, _), (after, _)| {
            after - before <= LISTING_GAP && after / piece == before / piece
        }) {
            let (Some(&(first, _)), Some(&(last, _))) = (together.first(), together.last()) else {
                continue;
            };
            window.read(fs, first..last + 1);
            for &(record, index) in together {
                let entry = &mut listed[index];
                if let Err(err) = window.with_file(fs, record, |fs, file| entry.confirm(fs, file)) {
                    tracing::debug!("NTFS index entry without its file record: {err}");
                }
            }
        }
    }

    /// Directory listing that also attaches every cached deleted MFT record
    /// whose `$FILE_NAME` parent reference matches `record_number`. The
    /// active listing skips indexes belonging to deleted directories. A
    /// snapshot's child references do not prove that the parent is deleted;
    /// unreadable records and damaged live directory indexes remain errors.
    pub fn children_with_deleted(
        &self,
        record_number: u64,
        snapshot: Option<&NtfsDeletedSnapshot>,
    ) -> Result<Vec<FsNode>> {
        let mut out = self.children(record_number)?;

        if let Some(snap) = snapshot {
            let already: HashSet<u64> = out.iter().filter_map(|node| node.inode).collect();
            for raw in snap.for_parent(record_number) {
                if already.contains(&raw.record_number) {
                    continue;
                }
                out.push(self.fs_node_from_deleted(raw, record_number));
            }
            sort_listing(&mut out);
        }

        Ok(out)
    }
}
