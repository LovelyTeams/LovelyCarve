//! Evidence containers read in place from a file of another loaded evidence item.
//!
//! A disk image found inside evidence — an E01 on the NTFS volume of another
//! E01, a VMDK inside a disk image — opens as evidence of its own without
//! being exported first. Its container reader pulls bytes through
//! [`NestedFile`], which the filesystem layer implements over the parent's
//! ranged file reads; companion files (further EWF segments, split RAW
//! members, VMDK extents, VHDX and QCOW parents) are found by name in the same
//! directory through [`NestedDirectory`]. A `nested://` locator names the
//! parent evidence and the file's node, so a case records such an image and
//! reopens it through its parent.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::core::common::error::Failure;
use crate::core::common::ids::{ImageId, NodeId};

/// Path prefix of images opened from a file inside another evidence item.
pub const NESTED_PREFIX: &str = "nested://";

/// Logical bytes of one file inside a loaded evidence item.
///
/// Reads deliver the file's logical bytes and never synthesize data: when the
/// parent zero-filled unreadable source sectors inside the requested range,
/// `read_at` fails, so the nested container's reader records the damage in its
/// own address space instead of decoding fabricated bytes.
pub trait NestedFile: Send + Sync {
    /// File name within its directory.
    fn name(&self) -> &str;
    /// Logical length in bytes.
    fn len(&self) -> u64;
    /// Whether the file holds no bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Fill `buffer` from `offset` and return the bytes read: fewer than
    /// requested only at end of file.
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> anyhow::Result<usize>;
}

impl std::fmt::Debug for dyn NestedFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NestedFile")
            .field("name", &self.name())
            .field("len", &self.len())
            .finish()
    }
}

/// The directory holding a nested container, where companion files are looked
/// up by the names the container's format records.
pub trait NestedDirectory: Send + Sync {
    /// Names of the regular files in the directory.
    fn file_names(&self) -> anyhow::Result<Vec<String>>;
    /// The regular file called `name`, or `None` when there is none. An exact
    /// match wins; otherwise a single ASCII case-insensitive match is used.
    fn open(&self, name: &str) -> anyhow::Result<Option<Arc<dyn NestedFile>>>;
}

/// The selected file of a nested container and, when known, its directory.
#[derive(Clone)]
pub struct NestedContainer {
    pub file: Arc<dyn NestedFile>,
    pub directory: Option<Arc<dyn NestedDirectory>>,
    /// Lengths of the container's files opened so far, by lower-cased name.
    opened: Arc<parking_lot::Mutex<BTreeMap<String, u64>>>,
}

impl std::fmt::Debug for NestedContainer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NestedContainer")
            .field("file", &self.file)
            .field("directory", &self.directory.is_some())
            .finish()
    }
}

impl NestedContainer {
    pub fn new(file: Arc<dyn NestedFile>, directory: Option<Arc<dyn NestedDirectory>>) -> Self {
        let opened = BTreeMap::from([(file.name().to_ascii_lowercase(), file.len())]);
        Self {
            file,
            directory,
            opened: Arc::new(parking_lot::Mutex::new(opened)),
        }
    }

    /// The same container read from `file`, a file of the same directory
    /// (the descriptor of a VMDK extent, say).
    pub(crate) fn with_file(&self, file: Arc<dyn NestedFile>) -> Self {
        self.opened
            .lock()
            .insert(file.name().to_ascii_lowercase(), file.len());
        Self {
            file,
            directory: self.directory.clone(),
            opened: Arc::clone(&self.opened),
        }
    }

    /// Total length of the files the container's reader opened.
    pub(crate) fn opened_bytes(&self) -> u64 {
        self.opened
            .lock()
            .values()
            .fold(0u64, |total, length| total.saturating_add(*length))
    }

    /// Names of the files beside the container; empty when its directory is unknown.
    pub(crate) fn sibling_names(&self) -> anyhow::Result<Vec<String>> {
        match &self.directory {
            Some(directory) => directory.file_names(),
            None => Ok(Vec::new()),
        }
    }

    /// Open a companion file the container's format refers to by `reference`.
    /// References must name a file beside the container.
    pub(crate) fn companion(&self, reference: &str) -> anyhow::Result<Arc<dyn NestedFile>> {
        let name = companion_name(reference)?;
        let directory = self.directory.as_ref().with_context(|| {
            Failure::not_found(format!(
                "{name} is needed beside {}, but its directory is unknown",
                self.file.name()
            ))
        })?;
        let file = directory.open(name)?.with_context(|| {
            Failure::not_found(format!(
                "{name} is needed beside {} but is not in its directory",
                self.file.name()
            ))
        })?;
        self.opened
            .lock()
            .insert(file.name().to_ascii_lowercase(), file.len());
        Ok(file)
    }
}

/// The file name a container reference points at. A leading `./` is accepted;
/// references into other directories are not.
fn companion_name(reference: &str) -> anyhow::Result<&str> {
    let trimmed = reference
        .trim()
        .trim_start_matches("./")
        .trim_start_matches(".\\");
    anyhow::ensure!(
        !trimmed.is_empty()
            && trimmed != "."
            && trimmed != ".."
            && !trimmed.contains(['/', '\\', ':']),
        Failure::unsupported(format!(
            "companion file {reference} is not beside the container"
        ))
    );
    Ok(trimmed)
}

/// Where a nested image comes from: the parent evidence, the file's node and
/// the directory its companion files are resolved in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NestedOrigin {
    pub parent_image_id: ImageId,
    pub node_id: NodeId,
    #[serde(default)]
    pub directory_id: Option<NodeId>,
    pub name: String,
}

impl NestedOrigin {
    /// Whether `path` is a `nested://` locator.
    pub fn is_locator(path: &str) -> bool {
        path.get(..NESTED_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(NESTED_PREFIX))
    }

    /// `nested://<parent>/<directory>/<node>/<name>`. Node ids are hex-encoded
    /// (`-` for an unknown directory) so the locator survives the
    /// case-insensitive evidence path comparison; the name is for display.
    pub fn locator(&self) -> String {
        let directory = self
            .directory_id
            .as_ref()
            .map_or_else(|| "-".to_owned(), |id| hex::encode(id.as_bytes()));
        let name: String = self
            .name
            .chars()
            .map(|character| match character {
                '/' | '\\' => '_',
                other => other,
            })
            .collect();
        format!(
            "{NESTED_PREFIX}{}/{directory}/{}/{name}",
            self.parent_image_id,
            hex::encode(self.node_id.as_bytes())
        )
    }

    /// Parse a locator written by [`Self::locator`].
    pub fn parse(locator: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            Self::is_locator(locator),
            Failure::invalid_input(format!("not a nested evidence locator: {locator}"))
        );
        let rest = &locator[NESTED_PREFIX.len()..];
        let malformed = || Failure::invalid_input(format!("malformed nested locator: {locator}"));
        let mut parts = rest.splitn(4, ['/', '\\']);
        let parent = parts
            .next()
            .filter(|part| !part.is_empty())
            .with_context(malformed)?;
        let directory = parts.next().with_context(malformed)?;
        let node = parts.next().with_context(malformed)?;
        let name = parts.next().unwrap_or_default();
        let decode = |text: &str| -> anyhow::Result<NodeId> {
            let bytes = hex::decode(text).with_context(malformed)?;
            let id = String::from_utf8(bytes).with_context(malformed)?;
            anyhow::ensure!(!id.is_empty(), malformed());
            Ok(NodeId::new(id))
        };
        Ok(Self {
            parent_image_id: ImageId::new(parent),
            node_id: decode(node)?,
            directory_id: match directory {
                "-" => None,
                text => Some(decode(text)?),
            },
            name: name.to_owned(),
        })
    }
}

/// Members of a split container read back to back as one file.
pub(crate) struct ConcatFile {
    name: String,
    /// Each member with the logical offset it starts at.
    members: Vec<(u64, Arc<dyn NestedFile>)>,
    len: u64,
}

impl ConcatFile {
    pub(crate) fn new(members: Vec<Arc<dyn NestedFile>>) -> anyhow::Result<Self> {
        let name = members
            .first()
            .context("split container has no members")?
            .name()
            .to_owned();
        let mut start = 0u64;
        let mut placed = Vec::with_capacity(members.len());
        for member in members {
            let length = member.len();
            placed.push((start, member));
            start = start
                .checked_add(length)
                .context(Failure::corrupt("split container length overflows"))?;
        }
        Ok(Self {
            name,
            members: placed,
            len: start,
        })
    }
}

impl NestedFile for ConcatFile {
    fn name(&self) -> &str {
        &self.name
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> anyhow::Result<usize> {
        let mut filled = 0usize;
        while filled < buffer.len() {
            let position = offset.saturating_add(filled as u64);
            if position >= self.len {
                break;
            }
            let index = self
                .members
                .partition_point(|(start, _)| *start <= position)
                .saturating_sub(1);
            let Some((start, member)) = self.members.get(index) else {
                break;
            };
            let local = position - start;
            let available = member.len().saturating_sub(local);
            if available == 0 {
                // An empty member; the next one starts at the same offset.
                anyhow::ensure!(
                    index + 1 < self.members.len(),
                    "split container ends inside {}",
                    member.name()
                );
                continue;
            }
            let want = usize::try_from(available)
                .unwrap_or(usize::MAX)
                .min(buffer.len() - filled);
            let read = member.read_at(local, &mut buffer[filled..filled + want])?;
            anyhow::ensure!(
                read == want,
                Failure::corrupt(format!(
                    "{} ended {} bytes early",
                    member.name(),
                    want - read
                ))
            );
            filled += read;
        }
        Ok(filled)
    }
}

/// `Read + Seek` over a [`NestedFile`], for readers that parse through a cursor.
pub(crate) struct NestedCursor {
    file: Arc<dyn NestedFile>,
    position: u64,
}

impl NestedCursor {
    pub(crate) fn new(file: Arc<dyn NestedFile>) -> Self {
        Self { file, position: 0 }
    }
}

impl Read for NestedCursor {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self
            .file
            .read_at(self.position, buffer)
            .map_err(io::Error::other)?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for NestedCursor {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(position) => i128::from(position),
            SeekFrom::Current(delta) => i128::from(self.position) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.file.len()) + i128::from(delta),
        };
        self.position = u64::try_from(position).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek before the file start")
        })?;
        Ok(self.position)
    }
}

/// Positioned reads over a [`NestedFile`] for the `positioned-io` readers
/// (QCOW, VDI) and the EWF segment backing.
#[derive(Clone)]
pub(crate) struct NestedReadAt(pub(crate) Arc<dyn NestedFile>);

impl positioned_io::ReadAt for NestedReadAt {
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read_at(position, buffer).map_err(io::Error::other)
    }
}

impl positioned_io::Size for NestedReadAt {
    fn size(&self) -> io::Result<Option<u64>> {
        Ok(Some(self.0.len()))
    }
}

impl positioned_io2::ReadAt for NestedReadAt {
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read_at(position, buffer).map_err(io::Error::other)
    }
}

impl ewf::SegmentBacking for NestedReadAt {
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        self.0.read_at(offset, buffer).map_err(io::Error::other)
    }

    fn len(&self) -> u64 {
        self.0.len()
    }
}

#[cfg(test)]
#[path = "nested_tests.rs"]
pub(crate) mod tests;
