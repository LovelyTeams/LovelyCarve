//! The `Entry` class: one directory entry as its directory listed it.

use lovelycarve_lib::core::filesystem::tree::{
    fs_tree::{FsNode, NodeKind},
    path_resolution::volume_root,
};
use pyo3::{intern, prelude::*, types::PyString};

#[pyclass(frozen, module = "lovelycarve._native", name = "Entry")]
pub(crate) struct Entry {
    /// The node's ID, meaningful only within its image. Paths read it and
    /// the name for every entry, so both are Python strings from the start.
    #[pyo3(get)]
    id: Py<PyString>,
    #[pyo3(get)]
    name: Py<PyString>,
    node: FsNode,
}

impl Entry {
    pub(crate) fn new(py: Python<'_>, node: FsNode) -> Self {
        Self {
            id: PyString::new(py, &node.id).unbind(),
            name: PyString::new(py, &node.name).unbind(),
            node,
        }
    }

    pub(crate) fn list(py: Python<'_>, nodes: Vec<FsNode>) -> Vec<Self> {
        nodes.into_iter().map(|node| Self::new(py, node)).collect()
    }
}

#[pymethods]
impl Entry {
    /// `dir`, `file`, `symlink`, or `unallocated` for a partition without a
    /// readable filesystem.
    #[getter]
    fn kind<'py>(&self, py: Python<'py>) -> &Bound<'py, PyString> {
        match self.node.kind {
            NodeKind::Dir => intern!(py, "dir"),
            NodeKind::File => intern!(py, "file"),
            NodeKind::Symlink => intern!(py, "symlink"),
            NodeKind::Unallocated => intern!(py, "unallocated"),
        }
    }

    #[getter]
    fn size(&self) -> u64 {
        self.node.size
    }

    #[getter]
    fn deleted(&self) -> bool {
        self.node.deleted
    }

    #[getter]
    fn inode(&self) -> Option<u64> {
        self.node.inode
    }

    #[getter]
    fn link_target(&self) -> Option<&str> {
        self.node.link_target.as_deref()
    }

    /// The reader's timestamp strings: modified, accessed, metadata changed,
    /// created and birth.
    #[getter]
    #[allow(clippy::type_complexity)]
    fn timestamps(
        &self,
    ) -> (
        Option<&str>,
        Option<&str>,
        Option<&str>,
        Option<&str>,
        Option<&str>,
    ) {
        let times = &self.node.timestamps;
        (
            times.modified.as_deref(),
            times.accessed.as_deref(),
            times.mft_changed.as_deref(),
            times.created.as_deref(),
            times.birth.as_deref(),
        )
    }

    /// Whether the entry is the root directory of a volume: a partition, a
    /// logical volume, an APFS volume, a btrfs subvolume or a container.
    #[getter]
    fn volume_root(&self) -> bool {
        volume_root(&self.node.id)
    }

    fn __repr__(&self, py: Python<'_>) -> String {
        format!(
            "Entry(id={:?}, name={:?}, kind={:?})",
            self.node.id,
            self.node.name,
            self.kind(py).to_string()
        )
    }
}
