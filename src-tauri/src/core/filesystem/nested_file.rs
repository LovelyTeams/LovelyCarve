//! [`NestedFile`] reads served from a loaded evidence session.
//!
//! An image stored inside evidence reads its container through the parent's
//! ranged file reads, one [`SessionThread`] over the parent per nested
//! container; the container's reader queues its reads behind it. The thread
//! keeps the parent session alive until the last file handle of the container
//! is dropped; unloading the parent unloads its nested images first.

use std::sync::{Arc, OnceLock};

use anyhow::Context;
use tokio_util::sync::CancellationToken;

use crate::core::common::error::Failure;
use crate::core::common::ids::{ImageId, NodeId};
use crate::core::evidence::image::{DiskImage, OpenObserver};
use crate::core::evidence::nested::{NestedContainer, NestedDirectory, NestedFile, NestedOrigin};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::session_thread::SessionThread;
use crate::core::filesystem::tree::fs_tree::{FsNode, FsSession, NodeKind};

/// Largest read one request serves; longer reads are split.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

/// Open the image `origin` names inside `parent` as evidence `id`, read in place.
pub fn open_image(
    id: ImageId,
    parent: &Arc<EvidenceSession>,
    origin: NestedOrigin,
    progress: OpenObserver<'_>,
    cancel: &CancellationToken,
) -> anyhow::Result<DiskImage> {
    let container = open_container(parent, &origin)?;
    DiskImage::open_nested(id, origin, container, parent.disk_image(), progress, cancel)
}

/// Open the file `origin` names inside `parent` as a nested container. The
/// file must be a regular file whose filesystem supports random access.
pub fn open_container(
    parent: &Arc<EvidenceSession>,
    origin: &NestedOrigin,
) -> anyhow::Result<NestedContainer> {
    parent.require_source()?;
    let reader = SessionThread::spawn(Arc::clone(parent), "nested-evidence")?;
    let directory = origin
        .directory_id
        .clone()
        .map(|id| Arc::new(ParentDirectory::new(reader.clone(), id)));
    let listed = match &directory {
        Some(directory) => directory.entry_with_id(&origin.node_id)?,
        None => None,
    };
    if let Some(entry) = &listed {
        anyhow::ensure!(
            entry.kind == NodeKind::File,
            Failure::invalid_input(format!("{} is not a regular file", entry.name))
        );
    }
    let name = listed
        .map(|entry| entry.name)
        .unwrap_or_else(|| origin.name.clone());
    let file = ParentFile::open(reader, origin.node_id.clone(), name)?;
    let directory = directory.map(|directory| directory as Arc<dyn NestedDirectory>);
    Ok(NestedContainer::new(file, directory))
}

/// One ranged read of `node`, failing where the parent synthesized bytes.
fn read(
    session: &mut FsSession<'_>,
    node: &NodeId,
    offset: u64,
    length: usize,
) -> anyhow::Result<Vec<u8>> {
    let (bytes, faults) = session
        .image()
        .collect_read_faults(|| session.read_range_direct(node, offset, length));
    let bytes = bytes?.with_context(|| {
        Failure::unsupported("the filesystem holding this file has no random access")
    })?;
    anyhow::ensure!(
        !faults.read_faults_detected,
        Failure::corrupt(format!(
            "the parent evidence synthesized {} bytes of unreadable source sectors in this range",
            faults.synthetic_bytes
        ))
    );
    Ok(bytes)
}

/// A file of the parent evidence, read on the parent's thread.
struct ParentFile {
    reader: SessionThread,
    node: NodeId,
    name: String,
    len: u64,
}

impl ParentFile {
    fn open(reader: SessionThread, node: NodeId, name: String) -> anyhow::Result<Arc<Self>> {
        let len = {
            let node = node.clone();
            reader.run(move |session| session.file_stat(&node).map(|stat| stat.size))?
        };
        let file = Arc::new(Self {
            reader,
            node,
            name,
            len,
        });
        // Fail now, not at the first container read, when the file cannot be
        // read at an offset.
        if len > 0 {
            let mut probe = [0u8; 1];
            file.read_at(len - 1, &mut probe)
                .with_context(|| format!("read {}", file.name))?;
        }
        Ok(file)
    }
}

impl NestedFile for ParentFile {
    fn name(&self) -> &str {
        &self.name
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> anyhow::Result<usize> {
        let available = usize::try_from(self.len.saturating_sub(offset))
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let mut filled = 0usize;
        while filled < available {
            let length = (available - filled).min(MAX_REQUEST_BYTES);
            let position = offset + filled as u64;
            let node = self.node.clone();
            let bytes = self
                .reader
                .run(move |session| read(session, &node, position, length))?;
            anyhow::ensure!(
                bytes.len() == length,
                Failure::corrupt(format!(
                    "{} returned {} of {length} bytes at offset {position}",
                    self.name,
                    bytes.len()
                ))
            );
            buffer[filled..filled + length].copy_from_slice(&bytes);
            filled += length;
        }
        Ok(filled)
    }
}

/// The parent directory of a nested container, listed once.
struct ParentDirectory {
    reader: SessionThread,
    id: NodeId,
    entries: OnceLock<Vec<FsNode>>,
}

impl ParentDirectory {
    fn new(reader: SessionThread, id: NodeId) -> Self {
        Self {
            reader,
            id,
            entries: OnceLock::new(),
        }
    }

    fn entries(&self) -> anyhow::Result<&[FsNode]> {
        if let Some(entries) = self.entries.get() {
            return Ok(entries);
        }
        let directory = self.id.clone();
        let listed = self
            .reader
            .run(move |session| session.children_for_mount(&directory))?;
        Ok(self.entries.get_or_init(|| listed))
    }

    fn entry_with_id(&self, id: &NodeId) -> anyhow::Result<Option<FsNode>> {
        Ok(self
            .entries()?
            .iter()
            .find(|entry| entry.id == id.as_str())
            .cloned())
    }
}

impl NestedDirectory for ParentDirectory {
    fn file_names(&self) -> anyhow::Result<Vec<String>> {
        Ok(self
            .entries()?
            .iter()
            .filter(|entry| entry.kind == NodeKind::File)
            .map(|entry| entry.name.clone())
            .collect())
    }

    fn open(&self, name: &str) -> anyhow::Result<Option<Arc<dyn NestedFile>>> {
        let files = || {
            self.entries()
                .map(|entries| entries.iter().filter(|entry| entry.kind == NodeKind::File))
        };
        let exact = files()?.find(|entry| entry.name == name);
        let entry = match exact {
            Some(entry) => Some(entry),
            None => {
                let mut matches = files()?.filter(|entry| entry.name.eq_ignore_ascii_case(name));
                match (matches.next(), matches.next()) {
                    (Some(entry), None) => Some(entry),
                    (Some(_), Some(_)) => anyhow::bail!(Failure::invalid_input(format!(
                        "several files in the directory match {name} ignoring case"
                    ))),
                    (None, _) => None,
                }
            }
        };
        let Some(entry) = entry else {
            return Ok(None);
        };
        let file = ParentFile::open(
            self.reader.clone(),
            NodeId::new(entry.id.clone()),
            entry.name.clone(),
        )?;
        Ok(Some(file))
    }
}

#[cfg(test)]
#[path = "nested_file_tests.rs"]
mod tests;
