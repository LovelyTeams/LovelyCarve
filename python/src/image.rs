//! The `Image` class: one opened evidence item, its metadata, its reader
//! threads and the operations Python paths are built on.

use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError, RwLock},
};

use anyhow::Context;
use lovelycarve_lib::core::{
    common::error::Failure,
    evidence::image::{DiskImage, ReadFaultReport},
    filesystem::{
        evidence_session::EvidenceSession,
        tree::{
            fs_tree::{ChildrenOptions, FsNode, FsSession, NodeKind},
            path_resolution::{case_rule, CaseRule, LastLink, PathError, PathResolution},
        },
    },
};
use pyo3::{
    exceptions::PyValueError,
    prelude::*,
    types::{PyBytes, PyDict, PyList},
};
use serde::Serialize;

use crate::{
    entry::Entry,
    errors::{
        not_a_directory, path_error, reader_error, BadRegion, Closed, NotADirectory, ReadFault,
    },
    file::File,
    readers::Readers,
    stream::Streams,
    MAX_READ,
};

/// What a read that hits unreadable source bytes does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FaultPolicy {
    /// Fail with the regions instead of handing out synthesized bytes.
    Strict,
    /// Return zeros for them and record the regions on the image.
    ZeroFill,
}

/// Entries an ID lookup examines before it gives up.
const LOCATE_LIMIT: usize = 1_000_000;

/// An image while it is open.
pub(crate) struct Open {
    pub(crate) session: Arc<EvidenceSession>,
    pub(crate) policy: FaultPolicy,
    readers: Readers,
    pub(crate) streams: Streams,
}

impl Open {
    /// Run `operation` on a reader thread under the image's fault policy.
    pub(crate) fn run<T, F>(&self, operation: F) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: for<'session> FnOnce(&mut FsSession<'session>) -> anyhow::Result<T> + Send + 'static,
    {
        let policy = self.policy;
        self.readers.run(move |volumes| {
            let image = volumes.image();
            checked(image, policy, || operation(volumes))
        })
    }
}

/// Run `operation` and collect the source faults it hits. Under the strict
/// policy any synthesized byte fails the operation with its regions, even
/// when the operation itself failed on the zeros.
pub(crate) fn checked<T>(
    image: &EvidenceSession,
    policy: FaultPolicy,
    operation: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let (result, report) = image.collect_read_faults(operation);
    match policy {
        FaultPolicy::Strict if report.read_faults_detected => Err(ReadFault { report }.into()),
        FaultPolicy::Strict | FaultPolicy::ZeroFill => result,
    }
}

/// An image, open or closed; files keep it to reach its readers.
pub(crate) struct ImageCore {
    state: RwLock<Option<Arc<Open>>>,
    /// The regions recorded when the image closed.
    closed_regions: Mutex<Vec<BadRegion>>,
}

impl ImageCore {
    pub(crate) fn open(&self) -> anyhow::Result<Arc<Open>> {
        self.state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| Closed.into())
    }

    fn close(&self) {
        let open = self
            .state
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(open) = open {
            *self
                .closed_regions
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = open
                .session
                .bad_regions()
                .iter()
                .map(BadRegion::from)
                .collect();
            open.readers.shut_down();
            open.streams.shut_down();
        }
    }
}

fn listing(deleted: bool, unallocated: bool) -> ChildrenOptions {
    ChildrenOptions {
        include_deleted_ntfs: deleted,
        include_unallocated_nodes: unallocated,
    }
}

/// The everyday listing: live entries only.
const BROWSE: ChildrenOptions = ChildrenOptions {
    include_deleted_ntfs: false,
    include_unallocated_nodes: false,
};

/// Every entry a directory can show: deleted entries and virtual files too.
const EVERYTHING: ChildrenOptions = ChildrenOptions {
    include_deleted_ntfs: true,
    include_unallocated_nodes: true,
};

/// A serialized enum's wire name, such as `fat12` or `ewf`.
fn wire_name(value: &impl Serialize) -> PyResult<String> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| PyValueError::new_err("metadata value without a name"))
}

/// The entry at the end of `location`, listed by its parent directory: among
/// the live entries first, and only then among deleted entries and virtual
/// files, whose listing can cost a scan of the whole volume.
fn entry_at(
    volumes: &mut FsSession<'_>,
    location: &[(String, String)],
) -> anyhow::Result<Option<FsNode>> {
    let Some((_, id)) = location.last() else {
        return Ok(None);
    };
    let parent = match location.len() {
        1 => String::new(),
        length => location[length - 2].1.clone(),
    };
    for options in [BROWSE, EVERYTHING] {
        if let Some(node) = volumes
            .children_with_options(&parent, options)?
            .into_iter()
            .find(|node| node.id == *id)
        {
            return Ok(Some(node));
        }
        if parent.is_empty() {
            break;
        }
    }
    Ok(None)
}

type Location = Vec<(String, String)>;

#[pyclass(frozen, module = "lovelycarve._native", name = "Image")]
pub(crate) struct Image {
    core: Arc<ImageCore>,
}

impl Image {
    fn run<T, F>(&self, py: Python<'_>, operation: F) -> PyResult<T>
    where
        T: Send + 'static,
        F: for<'session> FnOnce(&mut FsSession<'session>) -> anyhow::Result<T> + Send + 'static,
    {
        py.detach(|| self.core.open()?.run(operation))
            .map_err(|error| reader_error(py, error))
    }

    fn opened(&self, py: Python<'_>) -> PyResult<Arc<Open>> {
        self.core.open().map_err(|error| reader_error(py, error))
    }
}

#[pymethods]
impl Image {
    /// Open the image at `path`. With `zero_fill`, unreadable source bytes
    /// read as zeros and are recorded; otherwise they fail the read.
    #[new]
    fn new(py: Python<'_>, path: PathBuf, zero_fill: bool) -> PyResult<Self> {
        let policy = if zero_fill {
            FaultPolicy::ZeroFill
        } else {
            FaultPolicy::Strict
        };
        let session = py
            .detach(move || {
                let image = DiskImage::open(&path)?;
                let regions = image.bad_regions();
                if policy == FaultPolicy::Strict && !regions.is_empty() {
                    return Err(ReadFault {
                        report: ReadFaultReport::from_regions(regions),
                    }
                    .into());
                }
                anyhow::Ok(Arc::new(EvidenceSession::from(image)))
            })
            .map_err(|error| reader_error(py, error))?;
        let open = Open {
            readers: Readers::new(Arc::clone(&session)),
            streams: Streams::new(),
            session,
            policy,
        };
        Ok(Self {
            core: Arc::new(ImageCore {
                state: RwLock::new(Some(Arc::new(open))),
                closed_regions: Mutex::new(Vec::new()),
            }),
        })
    }

    #[getter]
    fn closed(&self) -> bool {
        self.core.open().is_err()
    }

    /// Release the image. Calls already running finish first.
    fn close(&self, py: Python<'_>) {
        py.detach(|| self.core.close());
    }

    /// Image metadata and its partitions.
    fn info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let open = self.opened(py)?;
        let info = open.session.info();
        let metadata = PyDict::new(py);
        metadata.set_item("path", &info.path)?;
        metadata.set_item("format", wire_name(&info.source_format)?)?;
        metadata.set_item("size", info.size_bytes)?;
        metadata.set_item("sector_size", info.sector_size)?;
        metadata.set_item(
            "partition_table",
            info.table_scheme.as_ref().map(wire_name).transpose()?,
        )?;
        metadata.set_item("disk_id", info.disk_id.as_deref())?;
        let sector = info.sector_size as u64;
        let partitions = PyList::empty(py);
        for partition in &info.partitions {
            let item = PyDict::new(py);
            item.set_item("id", partition.id)?;
            item.set_item("kind", wire_name(&partition.kind)?)?;
            item.set_item("offset", partition.start_lba.saturating_mul(sector))?;
            item.set_item("length", partition.length_lba.saturating_mul(sector))?;
            item.set_item("label", partition.label.as_deref())?;
            item.set_item(
                "guid",
                partition.unique_guid.map(|guid| PyBytes::new(py, &guid)),
            )?;
            item.set_item("member_of", partition.member_of)?;
            // Firmware segments and unlocked volumes read through views of
            // their own: their bytes are not this span of the image.
            let view = open
                .session
                .filesystem_session(&format!("part:{}", partition.id));
            item.set_item("in_image", Arc::ptr_eq(view, &open.session))?;
            partitions.append(item)?;
        }
        metadata.set_item("partitions", partitions)?;
        Ok(metadata)
    }

    /// The entries of the image root: its volumes.
    fn roots(&self, py: Python<'_>) -> PyResult<Vec<Entry>> {
        self.children(py, String::new(), false, false)
    }

    /// The entries of the directory `parent`.
    fn children(
        &self,
        py: Python<'_>,
        parent: String,
        deleted: bool,
        unallocated: bool,
    ) -> PyResult<Vec<Entry>> {
        let nodes = self.run(py, move |volumes| {
            volumes.children_with_options(&parent, listing(deleted, unallocated))
        })?;
        Ok(Entry::list(py, nodes))
    }

    /// Resolve `components` below the volume at `current[0]`, starting from
    /// `current`, and return the location reached with its entry. `path`
    /// names the path in errors.
    fn resolve(
        &self,
        py: Python<'_>,
        current: Location,
        components: Vec<String>,
        follow: bool,
        path: String,
    ) -> PyResult<(Location, Option<Entry>)> {
        let last_link = if follow {
            LastLink::Follow
        } else {
            LastLink::Keep
        };
        let result = py.detach(|| {
            self.core.open()?.run(move |volumes| {
                let mut resolution = PathResolution::below(&current, &components, last_link, 1);
                while let Some(mut lookup) = resolution.next_lookup() {
                    if resolution
                        .entry()
                        .is_some_and(|entry| entry.kind != NodeKind::Dir)
                    {
                        return Err(NotADirectory.into());
                    }
                    for node in volumes.children_with_options(lookup.parent(), BROWSE)? {
                        lookup.offer(node);
                    }
                    let case = if lookup.needs_case_rule() {
                        case_rule(volumes.image(), lookup.parent())?
                    } else {
                        CaseRule::Sensitive
                    };
                    resolution.enter(lookup, case)?;
                }
                let resolved = resolution.finish();
                let node = match resolved.node {
                    Some(node) => Some(node),
                    None => entry_at(volumes, &resolved.location)?,
                };
                Ok((resolved.location, node))
            })
        });
        match result {
            Ok((location, node)) => Ok((location, node.map(|node| Entry::new(py, node)))),
            Err(error) if error.is::<NotADirectory>() => Err(not_a_directory(py, &path)),
            Err(error) => Err(match error.downcast_ref::<PathError>() {
                Some(unresolved) => path_error(py, unresolved, &path),
                None => reader_error(py, error),
            }),
        }
    }

    /// Whether names in the directory `parent` ignore case.
    fn ignores_case(&self, py: Python<'_>, parent: String) -> PyResult<bool> {
        self.run(py, move |volumes| {
            Ok(case_rule(volumes.image(), &parent)? == CaseRule::Insensitive)
        })
    }

    /// Search the volume at `root` breadth-first for the node `node_id`,
    /// deleted entries and virtual files included.
    fn locate(
        &self,
        py: Python<'_>,
        root: (String, String),
        node_id: String,
    ) -> PyResult<Option<(Location, Entry)>> {
        let found = self.run(py, move |volumes| {
            let mut queue = VecDeque::from([vec![root]]);
            let mut visited = HashSet::new();
            let mut examined = 0usize;
            while let Some(location) = queue.pop_front() {
                let Some((_, parent)) = location.last() else {
                    continue;
                };
                if !visited.insert(parent.clone()) {
                    continue;
                }
                // An unreadable directory hides only its own subtree.
                let Ok(children) = volumes.children_with_options(parent, EVERYTHING) else {
                    continue;
                };
                for node in children {
                    examined += 1;
                    anyhow::ensure!(
                        examined <= LOCATE_LIMIT,
                        Failure::resource_limit(format!(
                            "node {node_id} not found among the first {LOCATE_LIMIT} entries"
                        ))
                    );
                    let mut child = location.clone();
                    child.push((node.name.clone(), node.id.clone()));
                    if node.id == node_id {
                        return Ok(Some((child, node)));
                    }
                    if node.kind == NodeKind::Dir {
                        queue.push_back(child);
                    }
                }
            }
            Ok(None)
        })?;
        Ok(found.map(|(location, node)| (location, Entry::new(py, node))))
    }

    /// Content details of a file: mode, MIME type, leading bytes, entropy of
    /// a sample and its data runs.
    fn details<'py>(&self, py: Python<'py>, node_id: String) -> PyResult<Bound<'py, PyDict>> {
        let stat = self.run(py, move |volumes| volumes.file_stat(&node_id))?;
        let details = PyDict::new(py);
        details.set_item("size", stat.size)?;
        details.set_item("mode", stat.mode)?;
        details.set_item("mime", stat.mime)?;
        details.set_item("magic_hex", stat.magic_hex)?;
        details.set_item("entropy", stat.entropy)?;
        let runs = stat
            .data_runs
            .iter()
            .map(|run| (run.logical_offset, run.physical_offset, run.length))
            .collect::<Vec<_>>();
        details.set_item("data_runs", runs)?;
        Ok(details)
    }

    /// Open the file `node_id` for reading.
    fn open_file(&self, py: Python<'_>, node_id: String) -> PyResult<File> {
        let node = node_id.clone();
        let size = self.run(py, move |volumes| Ok(volumes.file_stat(&node)?.size))?;
        Ok(File::new(Arc::clone(&self.core), node_id, size))
    }

    /// Read at most `length` bytes of the image's logical bytes at `offset`,
    /// fewer only past its end.
    fn read<'py>(
        &self,
        py: Python<'py>,
        offset: u64,
        length: usize,
    ) -> PyResult<Bound<'py, PyBytes>> {
        if length > MAX_READ {
            return Err(PyValueError::new_err(
                "a single read is limited to 64 MiB; read larger spans in parts",
            ));
        }
        let open = self.opened(py)?;
        let bytes = py
            .detach(|| {
                checked(&open.session, open.policy, || {
                    let expected =
                        open.session.len().saturating_sub(offset).min(length as u64) as usize;
                    let bytes = open
                        .session
                        .read_range(offset, expected)
                        .with_context(|| format!("read {expected} bytes at offset {offset}"))?;
                    anyhow::ensure!(
                        bytes.len() == expected,
                        Failure::corrupt(format!(
                            "unexpected short read: expected {expected} bytes, received {}",
                            bytes.len()
                        ))
                    );
                    Ok(bytes)
                })
            })
            .map_err(|error| reader_error(py, error))?;
        Ok(PyBytes::new(py, &bytes))
    }

    /// The regions the source could not supply so far.
    fn bad_regions(&self) -> Vec<BadRegion> {
        match self.core.open() {
            Ok(open) => open
                .session
                .bad_regions()
                .iter()
                .map(BadRegion::from)
                .collect(),
            Err(_) => self
                .core
                .closed_regions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }
}
