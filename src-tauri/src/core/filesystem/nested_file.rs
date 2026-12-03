//! [`NestedFile`] reads served from a loaded evidence session.
//!
//! An image stored inside evidence reads its container through the parent's
//! ranged file reads. One worker thread per nested container owns an
//! [`FsSession`] over the parent, so every read reuses the opened volume
//! instead of parsing it again, and the container's reader queues its reads
//! behind it. The worker keeps the parent session alive until the last file
//! handle of the container is dropped; unloading the parent unloads its nested
//! images first.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};

use anyhow::Context;
use tokio_util::sync::CancellationToken;

use crate::core::common::error::Failure;
use crate::core::common::ids::{ImageId, NodeId};
use crate::core::evidence::image::{DiskImage, OpenObserver};
use crate::core::evidence::nested::{NestedContainer, NestedDirectory, NestedFile, NestedOrigin};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{FsNode, FsSession, NodeKind};

/// Stack of the worker: filesystem readers recurse as deep as on the
/// command threads.
const WORKER_STACK_BYTES: usize = 16 * 1024 * 1024;

/// Largest read one worker request serves; longer reads are split.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

const STOPPED: &str = "the reader of the parent evidence did not answer";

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
    let service = ReadService::spawn(Arc::clone(parent))?;
    let directory = origin
        .directory_id
        .clone()
        .map(|id| Arc::new(ParentDirectory::new(service.clone(), id)));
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
    let file = ParentFile::open(service, origin.node_id.clone(), name)?;
    let directory = directory.map(|directory| directory as Arc<dyn NestedDirectory>);
    Ok(NestedContainer::new(file, directory))
}

enum Request {
    Read {
        node: NodeId,
        offset: u64,
        length: usize,
        reply: SyncSender<anyhow::Result<Vec<u8>>>,
    },
    Size {
        node: NodeId,
        reply: SyncSender<anyhow::Result<u64>>,
    },
    Children {
        directory: NodeId,
        reply: SyncSender<anyhow::Result<Vec<FsNode>>>,
    },
}

/// Handle on the worker serving one nested container's reads.
#[derive(Clone)]
struct ReadService {
    requests: SyncSender<Request>,
}

impl ReadService {
    fn spawn(parent: Arc<EvidenceSession>) -> anyhow::Result<Self> {
        let (requests, receiver) = sync_channel(32);
        std::thread::Builder::new()
            .name("nested-evidence".into())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || serve(&parent, &receiver))
            .context("start the nested evidence reader")?;
        Ok(Self { requests })
    }

    fn call<T>(
        &self,
        request: impl FnOnce(SyncSender<anyhow::Result<T>>) -> Request,
    ) -> anyhow::Result<T> {
        let (reply, answer) = sync_channel(1);
        self.requests
            .send(request(reply))
            .map_err(|_| anyhow::anyhow!(Failure::io(STOPPED)))?;
        answer
            .recv()
            .map_err(|_| anyhow::anyhow!(Failure::io(STOPPED)))?
    }
}

fn serve(parent: &Arc<EvidenceSession>, receiver: &Receiver<Request>) {
    let mut session = FsSession::new(parent);
    while let Ok(request) = receiver.recv() {
        // A panicking request drops its reply sender, which its caller sees
        // as a failed read; start over with fresh volume handles.
        if catch_unwind(AssertUnwindSafe(|| handle(&mut session, request))).is_err() {
            tracing::warn!("nested evidence reader recovered from a panic");
            session = FsSession::new(parent);
        }
    }
}

fn handle(session: &mut FsSession<'_>, request: Request) {
    match request {
        Request::Read {
            node,
            offset,
            length,
            reply,
        } => deliver(reply, read(session, &node, offset, length)),
        Request::Size { node, reply } => {
            deliver(reply, session.file_stat(&node).map(|stat| stat.size));
        }
        Request::Children { directory, reply } => {
            deliver(reply, session.children_for_mount(&directory));
        }
    }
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

fn deliver<T>(reply: SyncSender<anyhow::Result<T>>, result: anyhow::Result<T>) {
    if reply.send(result).is_err() {
        tracing::debug!("nested evidence request abandoned by its caller");
    }
}

/// A file of the parent evidence, read through the worker.
struct ParentFile {
    service: ReadService,
    node: NodeId,
    name: String,
    len: u64,
}

impl ParentFile {
    fn open(service: ReadService, node: NodeId, name: String) -> anyhow::Result<Arc<Self>> {
        let len = service.call(|reply| Request::Size {
            node: node.clone(),
            reply,
        })?;
        let file = Arc::new(Self {
            service,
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
            let bytes = self.service.call(|reply| Request::Read {
                node: self.node.clone(),
                offset: position,
                length,
                reply,
            })?;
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
    service: ReadService,
    id: NodeId,
    entries: OnceLock<Vec<FsNode>>,
}

impl ParentDirectory {
    fn new(service: ReadService, id: NodeId) -> Self {
        Self {
            service,
            id,
            entries: OnceLock::new(),
        }
    }

    fn entries(&self) -> anyhow::Result<&[FsNode]> {
        if let Some(entries) = self.entries.get() {
            return Ok(entries);
        }
        let listed = self.service.call(|reply| Request::Children {
            directory: self.id.clone(),
            reply,
        })?;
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
            self.service.clone(),
            NodeId::new(entry.id.clone()),
            entry.name.clone(),
        )?;
        Ok(Some(file))
    }
}

#[cfg(test)]
#[path = "nested_file_tests.rs"]
mod tests;
