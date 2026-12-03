//! Persistent storage for global search.
//!
//! Each search has a task row and run state in `global_search_history`. Hits go in
//! `global_search_hits` with increasing `hit_seq` values for incremental refresh and server-side
//! deduplication.
//!
//! - **Task history.** Insert the row as `running` at startup and change it to its terminal state
//!   at completion. Deleting the task deletes the search and its hits.
//! - **Server paging.** Fetch hits through LIMIT/OFFSET and use a matching COUNT to compute
//!   `total`. SQL applies lowercase LIKE filters to hit content, file name, path, and pattern.
//!   Deduplicate by file node_id, MD5 or SHA-256 with a window function that selects the first hit
//!   in each group.
//! - **Hit file digests.** CalcHash fills MD5 and SHA-256 after the scan; the MD5 pass of hash
//!   deduplication fills the MD5 of the hit files that have none yet
//!   ([`unhashed_file_sources`]).
//! - **Incremental updates.** `after_seq` selects hits after that cursor. The frontend polls and
//!   appends them while scanning.
//!
//! Both tables live in `search.db` under the evidence directory. Active searches write their start
//! rows, hit batches, and final states to this per-evidence database. Searches on separate evidence
//! do not queue for the same write lock. Removing the evidence deletes its database. Searches read
//! immutable published volume indexes and can start and persist results during an index import.
//!
//! Task listing, paging, and export do not create a database or schema or write unconditionally.
//! Return empty results when the database is absent, and wait only briefly for the write lock when
//! repairing orphaned running rows.

mod lifecycle;
pub use lifecycle::{
    append_hits, create_running, delete, finish, history_get, history_list, set_source_hashes,
};
mod query;
pub use query::{export_rows, page, unhashed_file_sources};

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::core::casework::case_paths::EvidenceDb;
use crate::core::casework::evidence_db::{self, StoreSchema};
use crate::core::common::error::Failure;

/// Maximum retained searches per image. Delete older tasks beyond this limit.
pub const HISTORY_MAX_PER_IMAGE: usize = 20;

/// Failure reason for converting orphaned `running` rows to `failed`.
const ORPHANED_ERROR: &str = "应用重启导致搜索中断";

/// `search.db` schema.
const SCHEMA: StoreSchema = StoreSchema {
    db: EvidenceDb::Search,
    // ASCII "LCSR".
    application_id: 0x4C43_5352,
    version: 1,
    ddl: r#"
        CREATE TABLE global_search_history (
            search_id TEXT PRIMARY KEY,
            keywords_json TEXT NOT NULL DEFAULT '[]',
            regexes_json TEXT NOT NULL DEFAULT '[]',
            codepages_json TEXT NOT NULL DEFAULT '[]',
            match_case INTEGER NOT NULL DEFAULT 0,
            search_deleted INTEGER NOT NULL DEFAULT 1,
            search_empty_space INTEGER NOT NULL DEFAULT 0,
            calc_hash INTEGER NOT NULL DEFAULT 0,
            scope_json TEXT NOT NULL DEFAULT '{}',
            status TEXT NOT NULL DEFAULT 'running',
            error TEXT,
            started_ms INTEGER NOT NULL,
            finished_ms INTEGER,
            files_total INTEGER NOT NULL DEFAULT 0,
            files_scanned INTEGER NOT NULL DEFAULT 0,
            matched_file_count INTEGER NOT NULL DEFAULT 0,
            total_matches INTEGER NOT NULL DEFAULT 0,
            record_count INTEGER NOT NULL DEFAULT 0,
            read_errors INTEGER NOT NULL DEFAULT 0,
            truncated INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX global_search_history_by_start ON global_search_history (started_ms DESC);

        CREATE TABLE global_search_hits (
            search_id TEXT NOT NULL,
            hit_seq INTEGER NOT NULL,
            node_id TEXT NOT NULL DEFAULT '',
            volume_key TEXT NOT NULL DEFAULT '',
            file_path TEXT NOT NULL DEFAULT '',
            file_path_low TEXT NOT NULL DEFAULT '',
            file_name TEXT NOT NULL DEFAULT '',
            file_name_low TEXT NOT NULL DEFAULT '',
            file_size INTEGER NOT NULL DEFAULT 0,
            file_offset INTEGER NOT NULL DEFAULT 0,
            match_len INTEGER NOT NULL DEFAULT 0,
            encoding TEXT NOT NULL DEFAULT '',
            pattern TEXT NOT NULL DEFAULT '',
            pattern_low TEXT NOT NULL DEFAULT '',
            pattern_kind TEXT NOT NULL DEFAULT 'keyword',
            match_count INTEGER NOT NULL DEFAULT 0,
            context_preview TEXT NOT NULL DEFAULT '',
            context_full TEXT NOT NULL DEFAULT '',
            context_low TEXT NOT NULL DEFAULT '',
            md5 TEXT NOT NULL DEFAULT '',
            sha256 TEXT NOT NULL DEFAULT '',
            source_kind TEXT NOT NULL DEFAULT 'file',
            PRIMARY KEY (search_id, hit_seq)
        );
        CREATE INDEX global_search_hits_by_node ON global_search_hits (search_id, node_id);
        CREATE INDEX global_search_hits_by_sha ON global_search_hits (search_id, sha256);
    "#,
    // Only short search transactions write here, so normal contention should clear before the
    // timeout.
    busy_timeout: Duration::from_secs(60),
};

/// Maximum write-lock wait for repairing orphans. If it expires, present the search as interrupted
/// in the current list and retry persistence on a later poll.
const ORPHAN_FIX_BUSY_WAIT: Duration = Duration::from_millis(250);

// ── Snake-case wire types shared with src/lib/ipc/search.ts ──

/// One hit row. `hit_seq` is the increasing sequence within a search and serves as its incremental
/// cursor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GlobalSearchHit {
    pub hit_seq: u64,
    pub node_id: String,
    pub volume_key: String,
    pub file_path: String,
    pub file_name: String,
    pub file_size: u64,
    /// Hit byte offset in the source file or unallocated node.
    pub file_offset: u64,
    pub match_len: u64,
    pub encoding: String,
    pub pattern: String,
    /// `keyword` | `regex`。
    pub pattern_kind: String,
    /// Total hits in the source, even if displayed hits reach the per-file cap.
    pub match_count: u64,
    pub context_preview: String,
    pub context_full: String,
    pub md5: String,
    pub sha256: String,
    /// `file` | `unallocated` | `diskgap`。
    pub source_kind: String,
}

/// Search metadata used by the history list and task tree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GlobalSearchMeta {
    pub search_id: String,
    pub image_id: String,
    pub keywords: Vec<String>,
    pub regexes: Vec<String>,
    pub codepages: Vec<String>,
    pub match_case: bool,
    pub search_deleted: bool,
    pub search_empty_space: bool,
    pub calc_hash: bool,
    /// Raw partition, tag, or tree-node scope JSON for display.
    pub scope_json: String,
    /// `running` | `success` | `cancelled` | `failed`。
    pub status: String,
    pub error: Option<String>,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    pub files_total: u64,
    pub files_scanned: u64,
    pub matched_file_count: u64,
    pub total_matches: u64,
    pub record_count: u64,
    pub read_errors: u64,
    pub truncated: bool,
}

/// Deduplication key for hit paging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlobalSearchDistinct {
    #[default]
    None,
    /// Keep the first hit per file `node_id`.
    File,
    /// Keep the first hit per MD5 and fall back to file-based deduplication for unhashed rows.
    Md5,
    /// Keep the first hit per SHA-256 and fall back to file-based deduplication for unhashed rows.
    Sha256,
}

impl GlobalSearchDistinct {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::File => "file",
            Self::Md5 => "md5",
            Self::Sha256 => "sha256",
        }
    }

    pub fn parse(value: Option<&str>) -> anyhow::Result<Self> {
        match value.unwrap_or("none") {
            "none" | "" => Ok(Self::None),
            "file" => Ok(Self::File),
            "md5" => Ok(Self::Md5),
            "sha256" => Ok(Self::Sha256),
            other => anyhow::bail!(Failure::invalid_input(format!("未知去重模式：{other}"))),
        }
    }
}

/// Hit-page query. `after_seq` and `skip` can be combined. Incremental polling uses `skip=0`.
#[derive(Debug, Clone)]
pub struct GlobalSearchPageQuery {
    pub search_id: String,
    pub skip: u64,
    pub limit: u64,
    pub keyword: Option<String>,
    pub distinct: GlobalSearchDistinct,
    pub after_seq: Option<u64>,
}

/// `total` is the number of matching rows after filtering and deduplication, independent of page
/// size. The frontend uses it to display and track completion.
#[derive(Debug, Clone, Serialize)]
pub struct GlobalSearchPage {
    pub search_id: String,
    pub items: Vec<GlobalSearchHit>,
    pub total: u64,
}

const HIT_COLUMNS: &str = "hit_seq, node_id, volume_key, file_path, file_name, file_size,
       file_offset, match_len, encoding, pattern, pattern_kind, match_count,
       context_preview, context_full, md5, sha256, source_kind";

// ── Connections and schema ──

/// Open the evidence item's `search.db` for writing, creating it if needed.
fn open_store(case_dir: &Path, image_id: &str) -> anyhow::Result<Connection> {
    evidence_db::open_writer(case_dir, image_id, &SCHEMA)
}

/// Connect to an existing database without creating it or running DDL. Return `None` if the
/// evidence has never been searched.
fn open_existing(
    case_dir: &Path,
    image_id: &str,
    busy_timeout: Duration,
) -> anyhow::Result<Option<Connection>> {
    evidence_db::open_existing(case_dir, image_id, &SCHEMA, busy_timeout)
}

/// Reader connection for task listing, hit paging, and export.
fn open_reader(case_dir: &Path, image_id: &str) -> anyhow::Result<Option<Connection>> {
    evidence_db::open_reader(case_dir, image_id, &SCHEMA)
}

const META_COLUMNS: &str = "search_id, keywords_json, regexes_json, codepages_json,
    match_case, search_deleted, search_empty_space, calc_hash, scope_json,
    status, error, started_ms, finished_ms,
    files_total, files_scanned, matched_file_count, total_matches,
    record_count, read_errors, truncated";

// ── Hit persistence and queries ──

/// Reuse one writer connection for all hit batches in a scan. A dense search can flush hundreds of
/// batches, and the drain thread avoids reopening the database or running schema setup each time.
pub struct HitWriter {
    conn: Connection,
    search_id: String,
}

impl HitWriter {
    pub fn open(case_dir: &Path, image_id: &str, search_id: &str) -> anyhow::Result<Self> {
        Ok(Self {
            conn: open_store(case_dir, image_id)?,
            search_id: search_id.to_string(),
        })
    }

    /// Write hits in one transaction with caller-assigned `hit_seq` values. `INSERT OR REPLACE`
    /// overwrites rows with matching sequence numbers when rerunning a search ID. On failure, roll
    /// back the batch. Retrying with the same sequence numbers is idempotent.
    pub fn append(&mut self, hits: &[GlobalSearchHit]) -> anyhow::Result<()> {
        if hits.is_empty() {
            return Ok(());
        }
        let tx = evidence_db::write_transaction(&self.conn)?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO global_search_hits (
                    search_id, hit_seq, node_id, volume_key,
                    file_path, file_path_low, file_name, file_name_low,
                    file_size, file_offset, match_len, encoding,
                    pattern, pattern_low, pattern_kind, match_count,
                    context_preview, context_full, context_low,
                    md5, sha256, source_kind
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
            )?;
            for hit in hits {
                stmt.execute(rusqlite::params![
                    self.search_id,
                    hit.hit_seq as i64,
                    hit.node_id,
                    hit.volume_key,
                    hit.file_path,
                    hit.file_path.to_lowercase(),
                    hit.file_name,
                    hit.file_name.to_lowercase(),
                    to_sqlite(hit.file_size),
                    to_sqlite(hit.file_offset),
                    to_sqlite(hit.match_len),
                    hit.encoding,
                    hit.pattern,
                    hit.pattern.to_lowercase(),
                    hit.pattern_kind,
                    to_sqlite(hit.match_count),
                    hit.context_preview,
                    hit.context_full,
                    hit.context_preview.to_lowercase(),
                    hit.md5,
                    hit.sha256,
                    hit.source_kind,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Add MD5 and SHA-256 values to every hit from each source in one transaction. Each tuple is
    /// `(node_id, md5, sha256)`; an empty digest leaves the stored one, so the MD5 pass keeps a
    /// SHA-256 that CalcHash stored. Roll back the whole batch on failure. Retrying the updates by
    /// source is idempotent.
    pub fn set_source_hashes(&mut self, hashes: &[(String, String, String)]) -> anyhow::Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let tx = evidence_db::write_transaction(&self.conn)?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE global_search_hits
                 SET md5 = CASE WHEN ?3 = '' THEN md5 ELSE ?3 END,
                     sha256 = CASE WHEN ?4 = '' THEN sha256 ELSE ?4 END
                 WHERE search_id = ?1 AND node_id = ?2",
            )?;
            for (node_id, md5, sha256) in hashes {
                stmt.execute(rusqlite::params![self.search_id, node_id, md5, sha256])
                    .with_context(|| "update hit hashes")?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
impl HitWriter {
    /// Simulate persistence failure by putting this connection in `query_only` mode.
    pub(crate) fn set_read_only(&self, read_only: bool) {
        self.conn
            .pragma_update(None, "query_only", read_only)
            .expect("toggle query_only");
    }
}

// ── Row mapping ──

fn meta_from_row(row: &rusqlite::Row<'_>, image_id: &str) -> rusqlite::Result<GlobalSearchMeta> {
    Ok(GlobalSearchMeta {
        search_id: row.get(0)?,
        image_id: image_id.to_string(),
        keywords: decode_json_column(row.get::<_, String>(1)?, 1, "keywords")?,
        regexes: decode_json_column(row.get::<_, String>(2)?, 2, "regexes")?,
        codepages: decode_json_column(row.get::<_, String>(3)?, 3, "codepages")?,
        match_case: row.get(4)?,
        search_deleted: row.get(5)?,
        search_empty_space: row.get(6)?,
        calc_hash: row.get(7)?,
        scope_json: row.get(8)?,
        status: row.get(9)?,
        error: row.get(10)?,
        started_ms: row.get(11)?,
        finished_ms: row.get(12)?,
        files_total: from_sqlite(row.get(13)?),
        files_scanned: from_sqlite(row.get(14)?),
        matched_file_count: from_sqlite(row.get(15)?),
        total_matches: from_sqlite(row.get(16)?),
        record_count: from_sqlite(row.get(17)?),
        read_errors: from_sqlite(row.get(18)?),
        truncated: row.get(19)?,
    })
}

fn hit_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GlobalSearchHit> {
    Ok(GlobalSearchHit {
        hit_seq: from_sqlite(row.get(0)?),
        node_id: row.get(1)?,
        volume_key: row.get(2)?,
        file_path: row.get(3)?,
        file_name: row.get(4)?,
        file_size: from_sqlite(row.get(5)?),
        file_offset: from_sqlite(row.get(6)?),
        match_len: from_sqlite(row.get(7)?),
        encoding: row.get(8)?,
        pattern: row.get(9)?,
        pattern_kind: row.get(10)?,
        match_count: from_sqlite(row.get(11)?),
        context_preview: row.get(12)?,
        context_full: row.get(13)?,
        md5: row.get(14)?,
        sha256: row.get(15)?,
        source_kind: row.get(16)?,
    })
}

fn decode_json_column<T: serde::de::DeserializeOwned>(
    value: String,
    index: usize,
    label: &str,
) -> rusqlite::Result<T> {
    serde_json::from_str(&value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("decode global search {label}: {error}"),
            )),
        )
    })
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn to_sqlite(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

fn from_sqlite(value: i64) -> u64 {
    value.max(0) as u64
}

/// Test fixtures shared by search storage and engine tests.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn sample_meta(search_id: &str, status: &str) -> GlobalSearchMeta {
        GlobalSearchMeta {
            search_id: search_id.to_string(),
            image_id: "image-1".to_string(),
            keywords: vec!["password".to_string()],
            regexes: vec![r"\d{4}".to_string()],
            codepages: vec!["UTF-8".to_string(), "GBK".to_string()],
            match_case: false,
            search_deleted: true,
            search_empty_space: false,
            calc_hash: false,
            scope_json: "{}".to_string(),
            status: status.to_string(),
            error: None,
            started_ms: 1000,
            finished_ms: None,
            files_total: 10,
            files_scanned: 0,
            matched_file_count: 0,
            total_matches: 0,
            record_count: 0,
            read_errors: 0,
            truncated: false,
        }
    }

    pub(crate) fn sample_hit(seq: u64, node: &str, context: &str) -> GlobalSearchHit {
        GlobalSearchHit {
            hit_seq: seq,
            node_id: node.to_string(),
            volume_key: "part:0".to_string(),
            file_path: format!("part:0:/etc/{node}"),
            file_name: node.to_string(),
            file_size: 128,
            file_offset: seq * 10,
            match_len: 8,
            encoding: "ASCII".to_string(),
            pattern: "password".to_string(),
            pattern_kind: "keyword".to_string(),
            match_count: 3,
            context_preview: context.to_string(),
            context_full: context.to_string(),
            md5: String::new(),
            sha256: String::new(),
            source_kind: "file".to_string(),
        }
    }

    pub(crate) fn page_query(search_id: &str) -> GlobalSearchPageQuery {
        GlobalSearchPageQuery {
            search_id: search_id.to_string(),
            skip: 0,
            limit: 100,
            keyword: None,
            distinct: GlobalSearchDistinct::None,
            after_seq: None,
        }
    }
}

#[cfg(test)]
mod tests;
