//! The one error type of the crate.

/// Why an index could not be built, opened or read.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    /// Reading or writing the index file failed.
    #[error("volume index I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The file is not an index, or is one of another format version. Callers
    /// treat it as "no index" and rebuild.
    #[error("not a volume index of this format: {0}")]
    Unsupported(String),
    /// The file claims to be an index but its contents contradict the format.
    #[error("corrupt volume index: {0}")]
    Corrupt(String),
    /// The rows handed to the builder exceed a limit of the format.
    #[error("volume index limit exceeded: {0}")]
    TooLarge(&'static str),
    /// The caller's cancellation probe fired between two build phases.
    #[error("volume index build cancelled")]
    Cancelled,
}

impl IndexError {
    pub(crate) fn corrupt(reason: impl Into<String>) -> Self {
        Self::Corrupt(reason.into())
    }
}
