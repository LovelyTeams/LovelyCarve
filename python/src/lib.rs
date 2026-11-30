//! Read-only Python bindings over the evidence readers: images, volumes,
//! directory entries and file bytes. No application state, host
//! initialization, case, CLI or command dispatch.

mod entry;
mod errors;
mod file;
mod image;
mod readers;
mod stream;

use pyo3::prelude::*;

/// The largest single native read; Python splits larger requests.
pub(crate) const MAX_READ: usize = 64 * 1024 * 1024;

#[pymodule]
fn _native(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    module.add_class::<image::Image>()?;
    module.add_class::<entry::Entry>()?;
    module.add_class::<file::File>()?;
    module.add_class::<errors::BadRegion>()?;
    module.add("Error", py.get_type::<errors::Error>())?;
    module.add(
        "UnsupportedFormatError",
        py.get_type::<errors::UnsupportedFormatError>(),
    )?;
    module.add(
        "CorruptDataError",
        py.get_type::<errors::CorruptDataError>(),
    )?;
    module.add("ReadFaultError", py.get_type::<errors::ReadFaultError>())?;
    module.add(
        "LockedVolumeError",
        py.get_type::<errors::LockedVolumeError>(),
    )?;
    module.add("MAX_READ", MAX_READ)?;
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
