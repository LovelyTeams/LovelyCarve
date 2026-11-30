//! The `File` class: reads of one file node.
//!
//! A file whose filesystem reads ranges directly is read at any offset on the
//! image's reader threads. Any other file is read through a stream, which
//! skips forward without restarting and starts again only when a read goes
//! back before its position.

use std::sync::{Arc, Mutex, PoisonError};

use lovelycarve_lib::core::common::error::Failure;
use pyo3::{exceptions::PyValueError, prelude::*, types::PyBytes};

use crate::{errors::reader_error, image::ImageCore, stream::Stream, MAX_READ};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    /// Not read yet.
    Unknown,
    /// The filesystem reads ranges of this file directly.
    Ranged,
    /// The file is readable only from its start.
    Sequential,
}

struct FileState {
    access: Access,
    stream: Option<Stream>,
}

#[pyclass(frozen, module = "lovelycarve._native", name = "File")]
pub(crate) struct File {
    image: Arc<ImageCore>,
    node: String,
    size: u64,
    state: Mutex<FileState>,
}

impl File {
    pub(crate) fn new(image: Arc<ImageCore>, node: String, size: u64) -> Self {
        Self {
            image,
            node,
            size,
            state: Mutex::new(FileState {
                access: Access::Unknown,
                stream: None,
            }),
        }
    }

    fn read_range(&self, position: u64, length: usize) -> anyhow::Result<Vec<u8>> {
        let open = self.image.open()?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(state.access, Access::Unknown | Access::Ranged) {
            let node = self.node.clone();
            match open.run(move |volumes| volumes.read_range_direct(&node, position, length))? {
                Some(bytes) => {
                    state.access = Access::Ranged;
                    return Ok(bytes);
                }
                None => state.access = Access::Sequential,
            }
        }
        let mut stream = match state.stream.take() {
            Some(stream) if stream.position() <= position => stream,
            Some(_) | None => open.streams.start(
                &open.session,
                &self.node,
                position,
                self.size.saturating_sub(position),
                open.policy,
            )?,
        };
        let bytes = stream
            .skip(position - stream.position())
            .and_then(|()| stream.take(length))?;
        state.stream = Some(stream);
        Ok(bytes)
    }
}

#[pymethods]
impl File {
    /// The file's size in bytes, as its metadata gives it when opened.
    #[getter]
    fn size(&self) -> u64 {
        self.size
    }

    /// Read `length` bytes at `position`: exactly that many before the end
    /// of the file, fewer only where the file ends.
    fn read<'py>(
        &self,
        py: Python<'py>,
        position: u64,
        length: usize,
    ) -> PyResult<Bound<'py, PyBytes>> {
        if length > MAX_READ {
            return Err(PyValueError::new_err(
                "a single read is limited to 64 MiB; read larger spans in parts",
            ));
        }
        let expected = self.size.saturating_sub(position).min(length as u64) as usize;
        if expected == 0 {
            return Ok(PyBytes::new(py, &[]));
        }
        let bytes = py
            .detach(|| {
                let bytes = self.read_range(position, expected)?;
                anyhow::ensure!(
                    bytes.len() == expected,
                    Failure::corrupt(format!(
                        "unexpected short read: expected {expected} bytes at offset {position}, received {}",
                        bytes.len()
                    ))
                );
                Ok(bytes)
            })
            .map_err(|error| reader_error(py, error))?;
        Ok(PyBytes::new(py, &bytes))
    }

    /// Release the stream the file may hold.
    fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stream = None;
    }
}
