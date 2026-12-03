//! Search hit chunks: the hits of one global search, or of one stretch of
//! it, in hit sequence order.
//!
//! What belongs to the file a hit was found in — node id, volume, path,
//! name, size, kind and digests — is stored once per distinct file (a
//! source) and each hit names its source. Encodings and patterns are
//! dictionaries. Per hit remain the sequence number, the offset, the match
//! length and count, and the context text, which is kept in compressed
//! blocks; the context preview is stored only where the caller could not
//! derive it from the context.

mod builder;
mod reader;

pub use builder::{BuiltChunk, ChunkBuilder};
pub use reader::{Chunk, HitReader, HitView};

use crate::file::Kind;

/// Extension of a hit chunk file, without the dot.
pub const FILE_EXTENSION: &str = "lch";
/// Version of the format this crate reads and writes.
pub const FORMAT_VERSION: u32 = 2;
/// Most hits one chunk holds.
pub const MAX_ROWS: usize = u32::MAX as usize - 1;

pub(crate) const KIND: Kind = Kind {
    magic: *b"LCHITCHK",
    version: FORMAT_VERSION,
    name: "search hit chunk",
};

/// Section ids of format version 2.
pub(crate) mod section {
    use crate::columns::SparseIds;
    use crate::packed::PackedIds;

    pub const META: u32 = 1;
    /// Hit sequence number per row, strictly ascending.
    pub const SEQ: u32 = 2;
    /// Source id per row.
    pub const SOURCE: u32 = 3;
    /// Per source: node id, volume, path, name, kind, MD5, SHA-256 (offsets
    /// and bytes each), then the size.
    pub const SOURCE_STRINGS: [(u32, u32); 7] = [
        (4, 5),
        (6, 7),
        (8, 9),
        (10, 11),
        (13, 14),
        (15, 16),
        (17, 18),
    ];
    pub const SOURCE_SIZE: u32 = 12;
    pub const OFFSET: u32 = 19;
    pub const MATCH_LEN: u32 = 20;
    pub const MATCH_COUNT: u32 = 21;
    pub const ENCODING: u32 = 22;
    pub const ENCODING_TEXT: (u32, u32) = (23, 24);
    pub const PATTERN: u32 = 25;
    pub const PATTERN_TEXT: (u32, u32) = (26, 27);
    pub const PATTERN_KIND: (u32, u32) = (28, 29);
    pub const CONTEXT: PackedIds = PackedIds::from(30);
    pub const PREVIEW: SparseIds = SparseIds {
        rows: 34,
        offsets: 35,
        bytes: 36,
    };
}

/// The fields of one hit handed to [`ChunkBuilder::push`].
#[derive(Clone, Copy, Debug)]
pub struct HitFields<'a> {
    pub seq: u64,
    pub node_id: &'a str,
    pub volume_key: &'a str,
    pub file_path: &'a str,
    pub file_name: &'a str,
    pub file_size: u64,
    pub source_kind: &'a str,
    pub md5: &'a str,
    pub sha256: &'a str,
    pub file_offset: u64,
    pub match_len: u64,
    pub match_count: u64,
    pub encoding: &'a str,
    pub pattern: &'a str,
    pub pattern_kind: &'a str,
    pub context: &'a str,
    /// `None` when the preview is what the reader derives from `context`.
    pub preview: Option<&'a str>,
}

/// One text field of a source, for [`Chunk::source_text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceText {
    NodeId = 0,
    VolumeKey = 1,
    FilePath = 2,
    FileName = 3,
    SourceKind = 4,
    Md5 = 5,
    Sha256 = 6,
}

/// The file a hit was found in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub node_id: String,
    pub volume_key: String,
    pub file_path: String,
    pub file_name: String,
    pub file_size: u64,
    pub source_kind: String,
    pub md5: String,
    pub sha256: String,
}

/// One hit as it was pushed, its source by id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub seq: u64,
    pub source: u32,
    pub file_offset: u64,
    pub match_len: u64,
    pub match_count: u64,
    pub encoding: String,
    pub pattern: String,
    pub pattern_kind: String,
    pub context: String,
    pub preview: Option<String>,
}

/// Rows whose preview is explicitly empty (a sparse column does not store
/// empty values).
pub(crate) const EMPTY_PREVIEWS: u32 = 37;

#[cfg(test)]
mod tests;
