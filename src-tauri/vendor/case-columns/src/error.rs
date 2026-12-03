//! The one error type of the crate.

/// Why a file could not be built, written, opened or read.
#[derive(Debug, thiserror::Error)]
pub enum ColumnError {
    /// Reading or writing the file failed.
    #[error("column file I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The file is not one of this kind, or is of another format version.
    /// Callers treat it as absent and build it again.
    #[error("not a {0}")]
    Unsupported(String),
    /// The file claims to be of this kind but contradicts the format.
    #[error("corrupt column file: {0}")]
    Corrupt(String),
    /// The rows handed to a builder exceed a limit of the format.
    #[error("column file limit exceeded: {0}")]
    TooLarge(&'static str),
    /// The caller's cancellation probe fired between two build phases.
    #[error("column file build cancelled")]
    Cancelled,
}

impl ColumnError {
    pub(crate) fn corrupt(reason: impl Into<String>) -> Self {
        Self::Corrupt(reason.into())
    }
}
