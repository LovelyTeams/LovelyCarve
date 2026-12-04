//! Global search engine for scope resolution, streaming scans, and persisted hits.
//!
//! Each search runs as a background task. Resolve its partition, tag, or tree-node scope to files
//! and optional unallocated space. Stream each source through [`MatcherSet`], which combines
//! keywords and regular expressions with selected encodings. Persist hits immediately through
//! [`global_search_store`] for server-side paging and report progress by callback.
//!
//! - **Scope**: files come from the current index of each volume the ledger
//!   records (opened read-only; published indexes never change). A partition
//!   scope selects indexes by their volume key; an LVM partition's index holds
//!   its logical volumes, which never get an index of their own. A tag scope
//!   takes the nodes `tag_store` tags with a selected tag; a tree-node scope
//!   resolves a directory (a logical volume's root included) to the
//!   half-open `full_path_low` prefix subtree on the index that holds it,
//!   like the flat file list's Subtree scope. The summary names the volumes in
//!   scope without a complete index: files of theirs are not searched.
//! - **Deleted files.** Include deleted rows by default. `search_deleted=false` excludes
//!   `is_delete=1`.
//! - **Unallocated space.** With `search_empty_space=true`, scan unallocated cluster nodes
//!   (`unalloc:`) and partition-table gaps (`diskgap:`). Use `parse_virtual_unalloc_id` to read raw
//!   image bytes. Skip these sources for tag or tree-node scopes.
//! - **Docker on the host.** Resolve container file nodes to underlying volume nodes once while
//!   building the scope. Build the overlay once on the main image. Workers read the underlying
//!   nodes and attribute hits to the container nodes.
//! - **CalcHash.** After scanning, use workers to stream matching sources a second time and add MD5
//!   and SHA-256 digests.
//! - **Hash deduplication.** On a finished search, [`hash_hit_files`] adds the MD5 of every hit
//!   file that has none, reusing the evidence's digest store. Both passes keep the digests of files
//!   in that store too, where the file list shows them, and store none for a read that met
//!   unreadable sectors filled with zeroes.
//! - **Scan mechanics.** See [`crate::core::search::global_search_scan`]. Workers claim units
//!   dynamically, use positioned reads on segments of large sources when available, and capture
//!   context while scanning. Give each worker its own wrapped-image handle (EWF, VMDK, VHD, VHDX,
//!   or PMFX). A read fault aborts only that source.

mod scope;
pub use scope::resolve_encodings;
use scope::*;
mod scan;
pub use scan::run_global_search;
use scan::*;
mod hash;
use hash::*;
mod backfill;
pub use backfill::{hash_hit_files, HitHashParams, HitHashSummary};

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::core::casework::case_ledger_volumes::{
    indexed_volumes, unindexed_volumes, IndexGaps, IndexedVolume,
};
use crate::core::casework::tag_store;
use crate::core::catalog::volume_index::{self, FileScope, IndexReader, NodeRow};
use crate::core::common::ids::VolumeKey;
use crate::core::evidence::image::ImageFormat;
use crate::core::filesystem::docker::host_docker;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::FsSession;
use crate::core::filesystem::tree::fs_tree_nodes::{disk_gap_nodes, fs_unalloc_nodes};
use crate::core::filesystem::tree::unreadable::UnreadableDirectories;
use crate::core::search::global_search_scan::{
    hole_guard, plan_chunk, scan_worker, zero_skip_len, CloseOnDrop, PlanChunk, ScanLayout,
    ScanPool, ScanSource, ScanStats, SourceOutcome, Throttle, WorkQueue, WAITING_WORKERS,
};
use crate::core::search::global_search_store::{GlobalSearchHit, HitWriter};
use crate::core::search::keyword::keyword_search::{MatcherSet, SearchEncoding};

/// Number of hits written per batch, which bounds transaction size and visibility latency.
const HIT_FLUSH_EVERY: usize = 500;
/// Throttle database flushes and progress events.
const FLUSH_THROTTLE: Duration = Duration::from_millis(150);
/// Upper bound on scan workers. The pool runs one worker per logical core;
/// this only reins in machines with a great many cores, since every worker
/// holds its own volume handles and reopens a container image.
const MAX_SEARCH_WORKERS: usize = 64;
/// Upper bound on CalcHash workers: the pool size the hash pass has always
/// had. It reads every matched source once more, without a [`Throttle`].
const MAX_HASH_WORKERS: usize = 16;
const DEFAULT_PER_FILE_CAP: u32 = 100;
const DEFAULT_GLOBAL_CAP: u32 = 200_000;
/// Chunk size for the CalcHash second pass.
const HASH_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Sources to update per CalcHash transaction.
const HASH_WRITEBACK_BATCH: usize = 256;
/// Pending hit limit after a write failure. Keep failed batches and retry with the next flush. If
/// the backlog exceeds this limit, stop and fail the search because writes are persistently
/// failing.
const HIT_RETRY_BACKLOG: usize = 20 * HIT_FLUSH_EVERY;
/// Pending source limit after a CalcHash write failure, analogous to the hit limit.
const HASH_RETRY_BACKLOG: usize = 8 * HASH_WRITEBACK_BATCH;

fn default_true() -> bool {
    true
}

fn default_per_file_cap() -> u32 {
    DEFAULT_PER_FILE_CAP
}

fn default_global_cap() -> u32 {
    DEFAULT_GLOBAL_CAP
}

/// Search scope: partition, tag, or tree node.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct GlobalSearchScope {
    /// Volume indexes by key (`part:N` includes its logical volumes); empty =
    /// the whole image.
    #[serde(default)]
    pub partitions: Vec<String>,
    /// Selected tag strings. LovelyCarve stores a mapping from node to tag.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Selected tree nodes. A directory expands to its subtree, while a file resolves to one file.
    #[serde(default)]
    pub tree_nodes: Vec<String>,
}

/// Complete search parameters in the snake_case wire format.
#[derive(Debug, Clone, Deserialize)]
pub struct GlobalSearchOptions {
    /// Keywords, one per line.
    #[serde(default)]
    pub keys: Vec<String>,
    /// Regular expressions, one per line.
    #[serde(default)]
    pub regexes: Vec<String>,
    /// Encoding labels; an empty list means all encodings.
    #[serde(default)]
    pub codepages: Vec<String>,
    /// Whether to match case.
    #[serde(default)]
    pub match_case: bool,
    /// Whether to scan deleted files. Defaults to true.
    #[serde(default = "default_true")]
    pub search_deleted: bool,
    /// Whether to scan unallocated space.
    #[serde(default)]
    pub search_empty_space: bool,
    /// Whether to add MD5 and SHA-256 for sources with hits.
    #[serde(default)]
    pub calc_hash: bool,
    #[serde(default)]
    pub scope: GlobalSearchScope,
    #[serde(default = "default_per_file_cap")]
    pub per_file_cap: u32,
    /// Stop at the first hit in each source.
    #[serde(default)]
    pub stop_after_first: bool,
    #[serde(default = "default_global_cap")]
    pub global_cap: u32,
}

/// Progress callback for scanned and total units, accumulated hits, and sources with hits. Workers
/// share its `Sync` reference.
pub type ProgressSink<'a> = &'a (dyn Fn(u64, u64, u64, u64) + Sync);

/// Engine input. The command layer compiles patterns and encodings once.
pub struct GlobalSearchParams<'a> {
    pub image: &'a Arc<EvidenceSession>,
    pub case_dir: &'a Path,
    pub image_id: &'a str,
    pub search_id: &'a str,
    pub options: &'a GlobalSearchOptions,
    /// Combined pattern order, keywords followed by regexes, matching `MatcherSet` indexes.
    pub patterns: &'a [String],
    pub keyword_count: usize,
    pub matchers: &'a MatcherSet,
    pub cancel_flag: &'a CancellationToken,
    pub on_progress: ProgressSink<'a>,
    pub tuning: ScanTuning,
}

/// Overrides of the scan's thread counts, for benchmarks and tests. The
/// default leaves both to the engine: one worker per logical core, of which
/// as many scan as keeps a fixed number of them waiting on reads.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanTuning {
    /// Scan workers.
    pub workers: Option<usize>,
    /// Workers the scan aims to have waiting on reads rather than computing,
    /// which is also the fewest that scan at a time. Equal to `workers`,
    /// every worker always scans.
    pub readers: Option<usize>,
}

/// Scan summary in wire format.
#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct GlobalSearchSummary {
    pub search_id: String,
    /// `success` | `cancelled` | `failed`。
    pub status: String,
    pub keyword_list: Vec<String>,
    pub regex_list: Vec<String>,
    pub codepages: Vec<String>,
    pub matched_file_count: u64,
    pub total_matches: u64,
    pub record_count: u64,
    pub elapsed_ms: u64,
    pub files_scanned: u64,
    pub files_total: u64,
    /// Files that could not be read, and directories in scope whose files the
    /// index lacks because the directory could not be.
    pub read_errors: u64,
    /// Those directories.
    #[serde(skip_serializing_if = "UnreadableDirectories::is_empty")]
    pub unreadable: UnreadableDirectories,
    /// The volumes in scope without a complete index, whose files were not
    /// all searched.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unindexed: Vec<VolumeKey>,
    pub truncated: bool,
}

#[cfg(test)]
mod tests;
