//! Exceptions, and the translation of reader failures into them.

use lovelycarve_lib::core::{
    common::error::{code_of, ErrorCode},
    evidence::image::{BadRegion as SourceRegion, ReadFaultReport},
    filesystem::tree::path_resolution::{display_path, PathError},
};
use pyo3::{
    create_exception,
    exceptions::{
        PyFileNotFoundError, PyNotADirectoryError, PyOSError, PyPermissionError, PyValueError,
    },
    prelude::*,
    types::PyTuple,
};

create_exception!(
    lovelycarve,
    Error,
    PyOSError,
    "A failure of the evidence readers."
);
create_exception!(
    lovelycarve,
    UnsupportedFormatError,
    Error,
    "The evidence uses a format, version or feature the readers do not support."
);
create_exception!(
    lovelycarve,
    CorruptDataError,
    Error,
    "Evidence structures failed validation, or a read came back short."
);
create_exception!(
    lovelycarve,
    ReadFaultError,
    Error,
    "The source could not supply some bytes of a read; `bad_regions` lists them."
);
create_exception!(
    lovelycarve,
    LockedVolumeError,
    Error,
    "The volume is encrypted and has not been unlocked."
);

/// A span of the image that the source could not supply.
#[pyclass(frozen, eq, hash, module = "lovelycarve", name = "BadRegion")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BadRegion {
    /// Offset of the span in the image's logical bytes.
    #[pyo3(get)]
    offset: u64,
    /// Length of the span in bytes.
    #[pyo3(get)]
    length: u64,
}

#[pymethods]
impl BadRegion {
    #[new]
    fn new(offset: u64, length: u64) -> Self {
        Self { offset, length }
    }

    fn __repr__(&self) -> String {
        format!("BadRegion(offset={}, length={})", self.offset, self.length)
    }
}

impl From<&SourceRegion> for BadRegion {
    fn from(region: &SourceRegion) -> Self {
        Self {
            offset: region.offset,
            length: region.len,
        }
    }
}

/// A read that would hand out synthesized bytes, refused by the strict
/// read-fault policy.
#[derive(Debug, thiserror::Error)]
#[error(
    "source read faults: {} bytes in {} regions could not be read",
    .report.synthetic_bytes,
    .report.bad_regions.len()
)]
pub(crate) struct ReadFault {
    pub(crate) report: ReadFaultReport,
}

/// A path goes on below an entry that is not a directory.
#[derive(Debug, thiserror::Error)]
#[error("Not a directory")]
pub(crate) struct NotADirectory;

/// The `NotADirectoryError` a host path raises in the same place.
pub(crate) fn not_a_directory(py: Python<'_>, path: &str) -> PyErr {
    match errno(py, "ENOTDIR") {
        Ok(code) => {
            PyNotADirectoryError::new_err((code, NotADirectory.to_string(), path.to_owned()))
        }
        Err(error) => error,
    }
}

/// The platform's value of the `errno` constant `name`.
fn errno(py: Python<'_>, name: &str) -> PyResult<i32> {
    py.import("errno")?.getattr(name)?.extract()
}

/// The image was closed.
#[derive(Debug, thiserror::Error)]
#[error("I/O operation on closed image")]
pub(crate) struct Closed;

/// A failure of the readers as its exception: a closed image, a refused
/// read fault, or the typed kind the readers gave the failure.
pub(crate) fn reader_error(py: Python<'_>, error: anyhow::Error) -> PyErr {
    if error.is::<Closed>() {
        return PyValueError::new_err(Closed.to_string());
    }
    if let Some(fault) = error.downcast_ref::<ReadFault>() {
        return read_fault_error(py, fault);
    }
    let message = format!("{error:#}");
    match code_of(&error) {
        Some(ErrorCode::NotFound) => PyFileNotFoundError::new_err(message),
        Some(ErrorCode::PermissionDenied) => PyPermissionError::new_err(message),
        Some(ErrorCode::UnsupportedFormat | ErrorCode::FfiUnavailable) => {
            UnsupportedFormatError::new_err(message)
        }
        Some(ErrorCode::CorruptData) => CorruptDataError::new_err(message),
        Some(
            ErrorCode::Cancelled
            | ErrorCode::SourceChanged
            | ErrorCode::ResourceLimit
            | ErrorCode::TaskPanicked
            | ErrorCode::InvalidInput
            | ErrorCode::CaseLocked
            | ErrorCode::Io
            | ErrorCode::Internal,
        )
        | None => Error::new_err(message),
    }
}

fn read_fault_error(py: Python<'_>, fault: &ReadFault) -> PyErr {
    let error = ReadFaultError::new_err(fault.to_string());
    let regions = fault
        .report
        .bad_regions
        .iter()
        .map(BadRegion::from)
        .collect::<Vec<_>>();
    let attached = PyTuple::new(py, regions)
        .and_then(|regions| error.value(py).setattr("bad_regions", regions));
    match attached {
        Ok(()) => error,
        Err(attribute) => attribute,
    }
}

/// A path that does not resolve, as the exception the same failure of a
/// host path raises. `path` names the path that was asked for.
pub(crate) fn path_error(py: Python<'_>, error: &PathError, path: &str) -> PyErr {
    // The volume entry starts every location of a Python path.
    let link_path = |link: &[(String, String)]| display_path(link.get(1..).unwrap_or_default());
    match error {
        PathError::NotFound { .. } => match errno(py, "ENOENT") {
            Ok(code) => {
                PyFileNotFoundError::new_err((code, "No such file or directory", path.to_owned()))
            }
            Err(error) => error,
        },
        PathError::MissingTarget { link } => PyFileNotFoundError::new_err(format!(
            "{path}: the volume holds no target for the symbolic link {}",
            link_path(link)
        )),
        PathError::WindowsTarget { link, target } => PyFileNotFoundError::new_err(format!(
            "{path}: the symbolic link {} points to the Windows path {target}, which names no volume of this image",
            link_path(link)
        )),
        PathError::TooManyLinks { .. } => match errno(py, "ELOOP") {
            Ok(code) => Error::new_err((code, "Too many levels of symbolic links", path.to_owned())),
            Err(error) => error,
        },
        PathError::Ambiguous { name, folded, .. } => Error::new_err(format!(
            "{path}: several entries are named {name:?}{}; address each one through the paths iterdir() returns",
            if *folded { " once case is ignored" } else { "" }
        )),
    }
}
