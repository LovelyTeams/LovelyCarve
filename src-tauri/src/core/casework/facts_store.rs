//! File-level derived facts in the evidence directory's `facts.db`: content hashes (MD5, SHA-1,
//! SHA-256, and SM3) and Magika content type.
//!
//! The user starts individual or batch operations from the file list. Write results in brief batch
//! upserts. Case persistence avoids expensive recomputation and preserves findings that may already
//! be referenced. Without a case, keep results in the session.
//!
//! - Merge hashes per algorithm. Computing SM3 later leaves the existing MD5 in place.
//! - Content identification is one finding per node. A rerun replaces that node's finding and keeps
//!   those for other nodes.
//!
//! The store holds one row per file of what is particular to it: a digest is stored as its bytes
//! (a value that is not lowercase hex keeps its text), and of a type identification only the score
//! and file length; the rest of a report (label, MIME type, group, description, extensions) is the
//! same for every file of that type and stored once. A batch is written in node id order.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::types::{Value, ValueRef};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::core::analysis::identify::magika_ident::TypeIdentReport;
use crate::core::casework::case_paths::{self, EvidenceDb};
use crate::core::casework::evidence_db::{self, StoreSchema};

const SCHEMA: StoreSchema = StoreSchema {
    db: EvidenceDb::Facts,
    // ASCII "LCFX".
    application_id: 0x4C43_4658,
    version: 2,
    ddl: r#"
        CREATE TABLE file_digest (
            node_id     TEXT PRIMARY KEY,
            md5         BLOB,
            sha1        BLOB,
            sha256      BLOB,
            sm3         BLOB
        ) WITHOUT ROWID;

        CREATE TABLE type_kind (
            kind_id     INTEGER PRIMARY KEY,
            -- The report without its score and file length.
            kind_json   TEXT NOT NULL UNIQUE
        );

        CREATE TABLE file_type (
            node_id     TEXT PRIMARY KEY,
            kind_id     INTEGER NOT NULL REFERENCES type_kind (kind_id),
            score       REAL NOT NULL,
            file_len    INTEGER NOT NULL
        ) WITHOUT ROWID;
    "#,
    busy_timeout: Duration::from_secs(10),
};

/// Page cache of a merging connection: a batch of a whole volume touches many pages.
const MERGE_CACHE_KIB: i64 = 16 * 1024;

/// Persisted hashes for one file. Each algorithm is optional and calculated on demand.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredDigest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sm3: Option<String>,
}

/// What a type identification shares with every file of its type.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TypeKind {
    label: String,
    mime_type: String,
    group: String,
    description: String,
    extensions: Vec<String>,
    is_text: bool,
    inferred: bool,
}

/// A digest as it is stored: its bytes when it is lowercase hex, its text otherwise.
fn digest_value(text: Option<&str>) -> Value {
    match text {
        None => Value::Null,
        Some(text) => {
            let lowercase_hex = text.len().is_multiple_of(2)
                && text
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
            match hex::decode(text) {
                Ok(bytes) if lowercase_hex => Value::Blob(bytes),
                _ => Value::Text(text.to_string()),
            }
        }
    }
}

fn digest_text(value: ValueRef<'_>) -> rusqlite::Result<Option<String>> {
    match value {
        ValueRef::Null => Ok(None),
        ValueRef::Blob(bytes) => Ok(Some(hex::encode(bytes))),
        ValueRef::Text(text) => Ok(Some(String::from_utf8_lossy(text).into_owned())),
        ValueRef::Integer(_) | ValueRef::Real(_) => Err(rusqlite::Error::InvalidColumnType(
            1,
            "digest".to_string(),
            value.data_type(),
        )),
    }
}

fn node_placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(",")
}

fn digest_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, StoredDigest)> {
    Ok((
        row.get(0)?,
        StoredDigest {
            md5: digest_text(row.get_ref(1)?)?,
            sha1: digest_text(row.get_ref(2)?)?,
            sha256: digest_text(row.get_ref(3)?)?,
            sm3: digest_text(row.get_ref(4)?)?,
        },
    ))
}

fn type_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, TypeIdentReport)> {
    let node_id: String = row.get(0)?;
    let kind_json: String = row.get(1)?;
    let kind = serde_json::from_str::<TypeKind>(&kind_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let score: f64 = row.get(2)?;
    let file_len: i64 = row.get(3)?;
    Ok((
        node_id,
        TypeIdentReport {
            label: kind.label,
            mime_type: kind.mime_type,
            group: kind.group,
            description: kind.description,
            extensions: kind.extensions,
            is_text: kind.is_text,
            // Stored from an f32, so this is exact.
            score: score as f32,
            inferred: kind.inferred,
            file_len: u64::try_from(file_len).unwrap_or(0),
        },
    ))
}

fn collect<T>(
    rows: impl Iterator<Item = rusqlite::Result<(String, T)>>,
) -> anyhow::Result<HashMap<String, T>> {
    rows.collect::<Result<HashMap<_, _>, _>>()
        .map_err(Into::into)
}

fn open_merger(case_dir: &Path, image_id: &str) -> anyhow::Result<Connection> {
    let conn = evidence_db::open_writer(case_dir, image_id, &SCHEMA)?;
    conn.pragma_update(None, "cache_size", -MERGE_CACHE_KIB)?;
    Ok(conn)
}

/// `entries` in node id order, so a batch walks the table's pages in order.
fn sorted<T>(entries: HashMap<String, T>) -> Vec<(String, T)> {
    let mut entries: Vec<(String, T)> = entries.into_iter().collect();
    entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    entries
}

// ── Hashes ──

/// All persisted hashes for the evidence. Return an empty result when `facts.db` is absent.
pub fn digests_load(
    case_dir: &Path,
    image_id: &str,
) -> anyhow::Result<HashMap<String, StoredDigest>> {
    let Some(conn) = evidence_db::open_reader(case_dir, image_id, &SCHEMA)? else {
        return Ok(HashMap::new());
    };
    let mut statement = conn.prepare("SELECT node_id, md5, sha1, sha256, sm3 FROM file_digest")?;
    let rows = statement.query_map([], digest_from_row)?;
    collect(rows)
}

/// Persisted hashes for the given nodes. The caller limits the batch size.
pub fn digests_load_nodes(
    case_dir: &Path,
    image_id: &str,
    node_ids: &[String],
) -> anyhow::Result<HashMap<String, StoredDigest>> {
    if node_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let Some(conn) = evidence_db::open_reader(case_dir, image_id, &SCHEMA)? else {
        return Ok(HashMap::new());
    };
    let mut statement = conn.prepare(&format!(
        "SELECT node_id, md5, sha1, sha256, sm3 FROM file_digest WHERE node_id IN ({})",
        node_placeholders(node_ids.len())
    ))?;
    let rows = statement.query_map(params_from_iter(node_ids.iter()), digest_from_row)?;
    collect(rows)
}

/// Merge new digests by algorithm and return how many files were written.
pub fn digests_merge(
    case_dir: &Path,
    image_id: &str,
    entries: HashMap<String, StoredDigest>,
) -> anyhow::Result<usize> {
    let written = entries.len();
    let conn = open_merger(case_dir, image_id)?;
    let tx = evidence_db::write_transaction(&conn)?;
    {
        let mut statement = tx.prepare(
            "INSERT INTO file_digest (node_id, md5, sha1, sha256, sm3)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (node_id) DO UPDATE SET
                md5 = COALESCE(excluded.md5, file_digest.md5),
                sha1 = COALESCE(excluded.sha1, file_digest.sha1),
                sha256 = COALESCE(excluded.sha256, file_digest.sha256),
                sm3 = COALESCE(excluded.sm3, file_digest.sm3)",
        )?;
        for (node_id, digest) in sorted(entries) {
            statement.execute(params![
                node_id,
                digest_value(digest.md5.as_deref()),
                digest_value(digest.sha1.as_deref()),
                digest_value(digest.sha256.as_deref()),
                digest_value(digest.sm3.as_deref()),
            ])?;
        }
    }
    tx.commit()?;
    Ok(written)
}

// ── Content identification ──

const TYPE_COLUMNS: &str = "t.node_id, k.kind_json, t.score, t.file_len
     FROM file_type t JOIN type_kind k ON k.kind_id = t.kind_id";

/// All persisted content identifications for the evidence.
pub fn types_load(
    case_dir: &Path,
    image_id: &str,
) -> anyhow::Result<HashMap<String, TypeIdentReport>> {
    let Some(conn) = evidence_db::open_reader(case_dir, image_id, &SCHEMA)? else {
        return Ok(HashMap::new());
    };
    let mut statement = conn.prepare(&format!("SELECT {TYPE_COLUMNS}"))?;
    let rows = statement.query_map([], type_from_row)?;
    collect(rows)
}

/// Persisted content identifications for the given nodes.
pub fn types_load_nodes(
    case_dir: &Path,
    image_id: &str,
    node_ids: &[String],
) -> anyhow::Result<HashMap<String, TypeIdentReport>> {
    if node_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let Some(conn) = evidence_db::open_reader(case_dir, image_id, &SCHEMA)? else {
        return Ok(HashMap::new());
    };
    let mut statement = conn.prepare(&format!(
        "SELECT {TYPE_COLUMNS} WHERE t.node_id IN ({})",
        node_placeholders(node_ids.len())
    ))?;
    let rows = statement.query_map(params_from_iter(node_ids.iter()), type_from_row)?;
    collect(rows)
}

/// Write content identifications, replacing each affected node's previous finding, and return how
/// many files were written.
pub fn types_merge(
    case_dir: &Path,
    image_id: &str,
    entries: HashMap<String, TypeIdentReport>,
) -> anyhow::Result<usize> {
    let written = entries.len();
    let conn = open_merger(case_dir, image_id)?;
    let tx = evidence_db::write_transaction(&conn)?;
    {
        let mut find_kind = tx.prepare("SELECT kind_id FROM type_kind WHERE kind_json = ?1")?;
        let mut add_kind = tx.prepare("INSERT INTO type_kind (kind_json) VALUES (?1)")?;
        let mut upsert = tx.prepare(
            "INSERT INTO file_type (node_id, kind_id, score, file_len)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (node_id) DO UPDATE SET
                kind_id = excluded.kind_id,
                score = excluded.score,
                file_len = excluded.file_len",
        )?;
        let mut kinds: HashMap<String, i64> = HashMap::new();
        for (node_id, report) in sorted(entries) {
            let kind_json = serde_json::to_string(&TypeKind {
                label: report.label,
                mime_type: report.mime_type,
                group: report.group,
                description: report.description,
                extensions: report.extensions,
                is_text: report.is_text,
                inferred: report.inferred,
            })?;
            let kind_id = match kinds.get(&kind_json) {
                Some(&kind_id) => kind_id,
                None => {
                    let found: Option<i64> = find_kind
                        .query_row([&kind_json], |row| row.get(0))
                        .optional()?;
                    let kind_id = match found {
                        Some(kind_id) => kind_id,
                        None => {
                            add_kind.execute([&kind_json])?;
                            tx.last_insert_rowid()
                        }
                    };
                    kinds.insert(kind_json, kind_id);
                    kind_id
                }
            };
            upsert.execute(params![
                node_id,
                kind_id,
                f64::from(report.score),
                i64::try_from(report.file_len).unwrap_or(i64::MAX),
            ])?;
        }
    }
    tx.commit()?;
    Ok(written)
}

/// Drops the evidence's `facts.db` when it is not one this build reads (an earlier format): its
/// hashes and types are computed again when asked for. Called when the case opens.
pub fn heal(case_dir: &Path, image_id: &str) {
    if let Err(error) = evidence_db::open_reader(case_dir, image_id, &SCHEMA) {
        tracing::info!("facts: dropping unreadable file facts of {image_id}: {error:#}");
        let path = case_paths::evidence_db_path(case_dir, image_id, EvidenceDb::Facts);
        if let Err(error) = case_paths::remove_database_files(&path) {
            tracing::warn!("facts: remove {}: {error}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(seed: u8) -> StoredDigest {
        let hex = |len: usize| -> String {
            (0..len)
                .map(|at| format!("{:02x}", seed.wrapping_add(at as u8)))
                .collect()
        };
        StoredDigest {
            md5: Some(hex(16)),
            sha1: Some(hex(20)),
            sha256: Some(hex(32)),
            sm3: Some(hex(32)),
        }
    }

    #[test]
    fn missing_store_loads_empty_without_creating_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(digests_load(dir.path(), "img").expect("load").is_empty());
        assert!(types_load_nodes(dir.path(), "img", &["n".into()])
            .expect("load")
            .is_empty());
        assert!(!dir.path().join("evidence").exists());
    }

    #[test]
    fn digests_merge_field_wise_and_load_by_node() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            digests_merge(
                dir.path(),
                "img",
                HashMap::from([("a".to_string(), digest(1))])
            )
            .expect("merge"),
            1
        );
        let md5_only = StoredDigest {
            md5: Some("00ff".into()),
            ..StoredDigest::default()
        };
        // Not lowercase hex: kept as text, read back as written.
        let sm3_only = StoredDigest {
            sm3: Some("ABCD-not-hex".into()),
            ..StoredDigest::default()
        };
        digests_merge(
            dir.path(),
            "img",
            HashMap::from([("b".to_string(), md5_only)]),
        )
        .expect("md5");
        digests_merge(
            dir.path(),
            "img",
            HashMap::from([("b".to_string(), sm3_only)]),
        )
        .expect("sm3");
        let loaded = digests_load(dir.path(), "img").expect("load");
        assert_eq!(loaded.len(), 2);
        assert_eq!(
            loaded["b"],
            StoredDigest {
                md5: Some("00ff".into()),
                sm3: Some("ABCD-not-hex".into()),
                ..StoredDigest::default()
            }
        );
        let filtered =
            digests_load_nodes(dir.path(), "img", &["a".into(), "missing".into()]).expect("nodes");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered["a"], digest(1));
        assert!(dir
            .path()
            .join("evidence")
            .join("img")
            .join("facts.db")
            .is_file());
    }

    #[test]
    fn type_reports_replace_per_node_and_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = |label: &str, score: f32, file_len: u64| TypeIdentReport {
            label: label.to_string(),
            mime_type: "application/octet-stream".to_string(),
            group: "document".to_string(),
            description: label.to_string(),
            extensions: vec![label.to_string()],
            is_text: false,
            score,
            inferred: true,
            file_len,
        };
        types_merge(
            dir.path(),
            "img",
            HashMap::from([
                ("a".to_string(), report("pdf", 0.25, 10)),
                ("b".to_string(), report("pdf", 0.987_654_3, 20)),
            ]),
        )
        .expect("merge");
        assert_eq!(
            types_merge(
                dir.path(),
                "img",
                HashMap::from([("a".to_string(), report("zip", 1.0, 11))])
            )
            .expect("replace"),
            1
        );
        let loaded = types_load(dir.path(), "img").expect("load");
        assert_eq!(loaded["a"].label, "zip");
        assert_eq!((loaded["a"].score, loaded["a"].file_len), (1.0, 11));
        let b = &loaded["b"];
        assert_eq!(
            (
                b.label.as_str(),
                b.score,
                b.file_len,
                b.inferred,
                b.extensions.as_slice()
            ),
            ("pdf", 0.987_654_3, 20, true, ["pdf".to_string()].as_slice())
        );
        // One row per distinct type report.
        let conn = evidence_db::open_reader(dir.path(), "img", &SCHEMA)
            .expect("reader")
            .expect("store");
        let kinds: i64 = conn
            .query_row("SELECT COUNT(*) FROM type_kind", [], |row| row.get(0))
            .expect("kinds");
        assert_eq!(kinds, 2);
    }

    #[test]
    fn heal_drops_a_store_of_an_earlier_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = case_paths::evidence_db_path(dir.path(), "img", EvidenceDb::Facts);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let old = Connection::open(&path).expect("old");
        old.execute_batch("PRAGMA application_id = 1279477336; PRAGMA user_version = 1;")
            .expect("old stamp");
        drop(old);
        heal(dir.path(), "img");
        assert!(!path.exists());
        // A store of this build stays.
        digests_merge(
            dir.path(),
            "img",
            HashMap::from([("a".to_string(), digest(1))]),
        )
        .expect("merge");
        heal(dir.path(), "img");
        assert_eq!(digests_load(dir.path(), "img").expect("load").len(), 1);
    }
}
