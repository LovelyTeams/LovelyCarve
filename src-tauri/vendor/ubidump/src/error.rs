use thiserror::Error;

#[derive(Error, Debug)]
/// UBIFS dumper error type.
pub enum UbiDumpError {
    /// I/O error.
    #[error("I/O错误: {0}")]
    Io(#[from] std::io::Error),

    /// Parse error.
    #[error("解析错误: {0}")]
    ParseError(String),

    /// CRC validation error.
    #[error("CRC校验错误: 预期 {expected}, 实际 {actual}")]
    CrcError {
        /// Expected CRC.
        expected: u32,
        /// Computed CRC.
        actual: u32,
    },

    /// Invalid magic number.
    #[error("魔术数字错误: 预期 {expected}, 实际 {actual}")]
    MagicError {
        /// Expected magic number.
        expected: u32,
        /// Actual magic number.
        actual: u32,
    },

    /// Volume not found.
    #[error("卷未找到: {0}")]
    VolumeNotFound(u32),

    /// Compression error.
    #[error("压缩/解压缩错误: {0}")]
    CompressError(String),

    /// Unimplemented feature.
    #[error("未实现功能: {0}")]
    NotImplemented(String),
}

/// UBIFS dumper result type.
pub type Result<T> = std::result::Result<T, UbiDumpError>;
