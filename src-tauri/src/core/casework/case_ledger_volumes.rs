//! Volume publications in the ledger: the index file each `(evidence, volume)`
//! currently serves.
//!
//! A volume is published in one short transaction, [`publish`], after its
//! index file has been moved into the volume directory. The file is the whole
//! publication: the walk's rows laid out as a columnar index. A build older
//! than the one on record never replaces it.
//!
//! Volume files are addressed by the name on record; any other file in a
//! volume directory is an earlier generation and is reclaimed when the case
//! opens (`core::casework::case`).
//!
//! The `volume` table keeps the columns of the two-file layout it was created
//! with (`snapshot_file`, `index_file`, `index_built_at`). A publication
//! writes the index file's name into both file columns and the walk's time
//! into both time columns; a row that does not look like that is of the
//! earlier layout and is not a publication this build can serve.

use std::path::{Path, PathBuf};

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};

use crate::core::casework::case_ledger::{self, evidence_id};
use crate::core::casework::case_paths;
use crate::core::catalog::snapshot::volume_snapshot::{browsable_volume_keys, volume_size_for_key};
use crate::core::common::ids::VolumeKey;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::unreadable::UnreadableDirectories;

/// What a volume currently serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeRecord {
    pub image_id: String,
    pub volume_key: String,
    /// Position in the image's filesystem array (`fs_all`), for MetaAddr
    /// addressing.
    pub vol_id: i64,
    /// Size of the source volume when it was walked; compared with the loaded
    /// image to tell a stale publication.
    pub source_size: u64,
    pub fingerprint: String,
    /// The index file's name in the volume directory.
    pub index_file: String,
    /// When the walk behind the index started, RFC 3339.
    pub built_at: String,
    pub entry_count: u64,
    pub truncated: bool,
}

/// The input of [`publish`].
#[derive(Debug, Clone)]
pub struct VolumePublication {
    pub image_id: String,
    pub volume_key: String,
    pub vol_id: i64,
    pub source_size: u64,
    pub fingerprint: String,
    pub index_file: String,
    pub built_at: String,
    pub entry_count: u64,
    pub truncated: bool,
}

/// What [`publish`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishOutcome {
    /// Published; `retired` names the files no record refers to any more.
    Published {
        record: Box<VolumeRecord>,
        retired: Vec<String>,
    },
    /// The record already holds a newer walk; this one is void.
    Superseded,
    /// The evidence is no longer in the case.
    EvidenceGone,
}

const COLUMNS: &str = "e.uid, v.volume_key, v.vol_id, v.source_size, v.fingerprint, \
v.snapshot_file, v.built_at, v.entry_count, v.truncated, v.index_file, v.index_built_at";

/// One row of the `volume` table, in either layout.
struct StoredVolume {
    record: VolumeRecord,
    snapshot_file: String,
    index_file: Option<String>,
    index_built_at: Option<String>,
}

impl StoredVolume {
    /// Whether the row is a publication of the one-file layout: both file
    /// columns name the same columnar index, built by the walk on record.
    fn is_publication(&self) -> bool {
        self.index_file.as_deref() == Some(self.snapshot_file.as_str())
            && self.index_built_at.as_deref() == Some(self.record.built_at.as_str())
            && Path::new(&self.snapshot_file)
                .extension()
                .is_some_and(|extension| extension == case_paths::INDEX_EXTENSION)
    }

    /// Every file the row names.
    fn files(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.snapshot_file).chain(self.index_file.as_ref())
    }
}

fn stored_from_row(row: &Row<'_>) -> rusqlite::Result<StoredVolume> {
    let source_size: i64 = row.get(3)?;
    let entry_count: i64 = row.get(7)?;
    let snapshot_file: String = row.get(5)?;
    Ok(StoredVolume {
        record: VolumeRecord {
            image_id: row.get(0)?,
            volume_key: row.get(1)?,
            vol_id: row.get(2)?,
            source_size: u64::try_from(source_size).unwrap_or(0),
            fingerprint: row.get(4)?,
            index_file: snapshot_file.clone(),
            built_at: row.get(6)?,
            entry_count: u64::try_from(entry_count).unwrap_or(0),
            truncated: row.get(8)?,
        },
        snapshot_file,
        index_file: row.get(9)?,
        index_built_at: row.get(10)?,
    })
}

fn stored(
    conn: &Connection,
    image_id: &str,
    volume_key: &str,
) -> anyhow::Result<Option<StoredVolume>> {
    conn.query_row(
        &format!(
            "SELECT {COLUMNS} FROM volume v JOIN evidence e ON e.id = v.evidence_id
             WHERE e.uid = ?1 AND v.volume_key = ?2"
        ),
        params![image_id, volume_key],
        stored_from_row,
    )
    .optional()
    .map_err(Into::into)
}

/// Every publication, in evidence registration order, then by volume key.
pub fn list(conn: &Connection) -> anyhow::Result<Vec<VolumeRecord>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM volume v JOIN evidence e ON e.id = v.evidence_id
         ORDER BY e.id, v.volume_key"
    ))?;
    let rows = statement.query_map([], stored_from_row)?;
    let mut records = Vec::new();
    for row in rows {
        let row = row?;
        if row.is_publication() {
            records.push(row.record);
        }
    }
    Ok(records)
}

/// The publications of one evidence, by volume key.
pub fn list_for(conn: &Connection, image_id: &str) -> anyhow::Result<Vec<VolumeRecord>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM volume v JOIN evidence e ON e.id = v.evidence_id
         WHERE e.uid = ?1 ORDER BY v.volume_key"
    ))?;
    let rows = statement.query_map(params![image_id], stored_from_row)?;
    let mut records = Vec::new();
    for row in rows {
        let row = row?;
        if row.is_publication() {
            records.push(row.record);
        }
    }
    Ok(records)
}

pub fn get(
    conn: &Connection,
    image_id: &str,
    volume_key: &str,
) -> anyhow::Result<Option<VolumeRecord>> {
    Ok(stored(conn, image_id, volume_key)?
        .filter(StoredVolume::is_publication)
        .map(|row| row.record))
}

/// Records a volume's new index file.
pub fn publish(
    tx: &Transaction<'_>,
    publication: &VolumePublication,
) -> anyhow::Result<PublishOutcome> {
    let Some(evidence) = evidence_id(tx, &publication.image_id)? else {
        return Ok(PublishOutcome::EvidenceGone);
    };
    let previous = stored(tx, &publication.image_id, &publication.volume_key)?;
    // A row of the earlier layout serves nothing, so it never stands in the way.
    if previous.as_ref().is_some_and(|previous| {
        previous.is_publication() && previous.record.built_at > publication.built_at
    }) {
        return Ok(PublishOutcome::Superseded);
    }
    let mut retired: Vec<String> = Vec::new();
    for file in previous.iter().flat_map(StoredVolume::files) {
        if *file != publication.index_file && !retired.contains(file) {
            retired.push(file.clone());
        }
    }
    tx.execute(
        "INSERT INTO volume (evidence_id, volume_key, vol_id, source_size, fingerprint,
                             snapshot_file, built_at, entry_count, truncated,
                             index_file, index_built_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?6, ?7)
         ON CONFLICT (evidence_id, volume_key) DO UPDATE SET
            vol_id = excluded.vol_id,
            source_size = excluded.source_size,
            fingerprint = excluded.fingerprint,
            snapshot_file = excluded.snapshot_file,
            built_at = excluded.built_at,
            entry_count = excluded.entry_count,
            truncated = excluded.truncated,
            index_file = excluded.index_file,
            index_built_at = excluded.index_built_at",
        params![
            evidence,
            publication.volume_key,
            publication.vol_id,
            i64::try_from(publication.source_size).context("source volume size exceeds i64")?,
            publication.fingerprint,
            publication.index_file,
            publication.built_at,
            i64::try_from(publication.entry_count).context("volume entry count exceeds i64")?,
            publication.truncated,
        ],
    )?;
    let record = get(tx, &publication.image_id, &publication.volume_key)?
        .context("published volume row vanished")?;
    Ok(PublishOutcome::Published {
        record: Box::new(record),
        retired,
    })
}

/// A volume's index file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedVolume {
    pub volume_key: String,
    pub vol_id: i64,
    /// The index file's full path.
    pub index: PathBuf,
    /// When the walk behind the index started.
    pub built_at: String,
    /// Size of the source volume when it was walked.
    pub source_size: u64,
    /// The walk stopped at its entry cap.
    pub truncated: bool,
}

/// What a read over the volume indexes of an evidence lacks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexGaps {
    /// The volumes without a complete index.
    pub unindexed: Vec<VolumeKey>,
    /// The directories the indexes lack.
    pub unreadable: UnreadableDirectories,
}

/// The volumes of an evidence that have an index, by volume key. Reads the
/// ledger only; a case directory without one (a temporary directory outside
/// any case) has none.
pub fn indexed_volumes(case_dir: &Path, image_id: &str) -> anyhow::Result<Vec<IndexedVolume>> {
    let ledger_path = case_paths::ledger_path(case_dir);
    if !ledger_path.is_file() {
        return Ok(Vec::new());
    }
    let conn = case_ledger::open(&ledger_path)?;
    Ok(list_for(&conn, image_id)?
        .into_iter()
        .map(|record| IndexedVolume {
            index: case_paths::volume_dir(case_dir, image_id, &record.volume_key)
                .join(&record.index_file),
            volume_key: record.volume_key,
            vol_id: record.vol_id,
            built_at: record.built_at,
            source_size: record.source_size,
            truncated: record.truncated,
        })
        .collect())
}

/// The volumes of `image` whose files `indexed` does not list in full: those
/// without an index, and those whose index is truncated or of an earlier state
/// of the volume. Offline evidence has no volumes but the indexed ones.
pub fn unindexed_volumes(image: &EvidenceSession, indexed: &[IndexedVolume]) -> Vec<VolumeKey> {
    let offline = image.is_index_only();
    let mut volumes = if offline {
        let keys = indexed.iter().map(|volume| &*volume.volume_key);
        keys.map(VolumeKey::from).collect()
    } else {
        browsable_volume_keys(image)
    };
    volumes.retain(|key| {
        !indexed.iter().any(|volume| {
            *key == volume.volume_key
                && !volume.truncated
                && (offline || volume.source_size == volume_size_for_key(image, key))
        })
    });
    volumes
}

/// Deletes a volume's row, of either layout. Returns whether there was one.
pub fn delete(tx: &Transaction<'_>, image_id: &str, volume_key: &str) -> anyhow::Result<bool> {
    let deleted = tx.execute(
        "DELETE FROM volume
         WHERE evidence_id = (SELECT id FROM evidence WHERE uid = ?1) AND volume_key = ?2",
        params![image_id, volume_key],
    )?;
    Ok(deleted > 0)
}

/// Deletes every row of the earlier two-file layout: this build serves none
/// of them. Returns how many there were.
pub fn delete_unserved(tx: &Transaction<'_>) -> anyhow::Result<usize> {
    let mut unserved: Vec<(String, String)> = Vec::new();
    {
        let mut statement = tx.prepare(&format!(
            "SELECT {COLUMNS} FROM volume v JOIN evidence e ON e.id = v.evidence_id"
        ))?;
        let rows = statement.query_map([], stored_from_row)?;
        for row in rows {
            let row = row?;
            if !row.is_publication() {
                unserved.push((row.record.image_id, row.record.volume_key));
            }
        }
    }
    for (image_id, volume_key) in &unserved {
        delete(tx, image_id, volume_key)?;
    }
    Ok(unserved.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::casework::case_ledger::{test_support, write_transaction};
    use crate::core::casework::case_ledger_evidence::test_support::add;

    fn publication(built_at: &str, index_file: &str, fingerprint: &str) -> VolumePublication {
        VolumePublication {
            image_id: "img".into(),
            volume_key: "part:1".into(),
            vol_id: 0,
            source_size: 4096,
            fingerprint: fingerprint.into(),
            index_file: index_file.into(),
            built_at: built_at.into(),
            entry_count: 10,
            truncated: false,
        }
    }

    fn published(conn: &Connection, publication: &VolumePublication) -> PublishOutcome {
        let tx = write_transaction(conn).expect("tx");
        let outcome = publish(&tx, publication).expect("publish");
        tx.commit().expect("commit");
        outcome
    }

    #[test]
    fn a_newer_walk_replaces_the_file_and_an_older_one_is_void() {
        let directory = tempfile::tempdir().expect("tempdir");
        let conn = test_support::ledger(directory.path());
        add(&conn, "img");

        let first = publication("2026-10-09T01:00:00.000Z", "index-a.lcx", "fp");
        let PublishOutcome::Published { record, retired } = published(&conn, &first) else {
            panic!("the first walk publishes");
        };
        assert!(retired.is_empty());
        assert_eq!(
            *record,
            VolumeRecord {
                image_id: "img".into(),
                volume_key: "part:1".into(),
                vol_id: 0,
                source_size: 4096,
                fingerprint: "fp".into(),
                index_file: "index-a.lcx".into(),
                built_at: "2026-10-09T01:00:00.000Z".into(),
                entry_count: 10,
                truncated: false,
            }
        );
        assert_eq!(get(&conn, "img", "part:1").expect("get"), Some(*record));

        let second = publication("2026-10-09T02:00:00.000Z", "index-b.lcx", "fp-2");
        let PublishOutcome::Published { record, retired } = published(&conn, &second) else {
            panic!("a newer walk publishes");
        };
        assert_eq!(retired, vec!["index-a.lcx".to_string()]);
        assert_eq!(record.index_file, "index-b.lcx");
        assert_eq!(list(&conn).expect("list"), vec![*record]);

        // An older build never replaces a newer one.
        assert_eq!(published(&conn, &first), PublishOutcome::Superseded);
        assert_eq!(
            get(&conn, "img", "part:1")
                .expect("get")
                .map(|record| record.index_file),
            Some("index-b.lcx".to_string())
        );
    }

    #[test]
    fn a_volume_is_indexed_by_a_whole_index_of_its_present_state() {
        use crate::core::filesystem::volumes::exfat::test_support::{damaged_volume, evidence};
        let (_directory, image) = evidence(&damaged_volume());
        let size = volume_size_for_key(&image, "part:0");
        let indexed = |truncated, source_size| IndexedVolume {
            volume_key: "part:0".into(),
            vol_id: 0,
            index: PathBuf::new(),
            built_at: String::new(),
            source_size,
            truncated,
        };
        for (indexes, covered) in [
            (vec![], false),
            (vec![indexed(true, size)], false),
            (vec![indexed(false, size + 1)], false),
            (vec![indexed(false, size)], true),
        ] {
            let unindexed = unindexed_volumes(&image, &indexes);
            assert_eq!(unindexed.is_empty(), covered, "{indexes:?}: {unindexed:?}");
        }
    }

    #[test]
    fn rows_of_the_two_file_layout_are_not_served_and_are_replaced() {
        let directory = tempfile::tempdir().expect("tempdir");
        let conn = test_support::ledger(directory.path());
        add(&conn, "img");
        conn.execute(
            "INSERT INTO volume (evidence_id, volume_key, vol_id, source_size, fingerprint,
                                 snapshot_file, built_at, entry_count, truncated,
                                 index_file, index_built_at)
             SELECT id, 'part:1', 0, 4096, 'fp', 'tree-a.dirz', '2026-10-09T01:00:00.000Z', 10, 0,
                    'index-a.db', '2026-10-09T01:00:00.000Z'
             FROM evidence WHERE uid = 'img'",
            [],
        )
        .expect("an earlier row");
        assert_eq!(get(&conn, "img", "part:1").expect("get"), None);
        assert!(list(&conn).expect("list").is_empty());
        assert!(list_for(&conn, "img").expect("list").is_empty());

        // A walk of the same volume takes the row over and retires both files.
        let walk = publication("2026-10-09T02:00:00.000Z", "index-b.lcx", "fp");
        let PublishOutcome::Published { retired, .. } = published(&conn, &walk) else {
            panic!("publishes");
        };
        assert_eq!(
            retired,
            vec!["tree-a.dirz".to_string(), "index-a.db".to_string()]
        );
        assert_eq!(list(&conn).expect("list").len(), 1);
    }

    #[test]
    fn unserved_rows_are_swept_and_deleted_evidence_refuses() {
        let directory = tempfile::tempdir().expect("tempdir");
        let conn = test_support::ledger(directory.path());
        add(&conn, "img");
        conn.execute(
            "INSERT INTO volume (evidence_id, volume_key, vol_id, source_size, fingerprint,
                                 snapshot_file, built_at, entry_count, truncated)
             SELECT id, 'part:2', 1, 4096, 'fp', 'tree-c.dirz', '2026-10-09T01:00:00.000Z', 3, 0
             FROM evidence WHERE uid = 'img'",
            [],
        )
        .expect("an earlier row without an index");
        let kept = publication("2026-10-09T02:00:00.000Z", "index-b.lcx", "fp");
        published(&conn, &kept);

        let tx = write_transaction(&conn).expect("tx");
        assert_eq!(delete_unserved(&tx).expect("sweep"), 1);
        assert_eq!(delete_unserved(&tx).expect("sweep again"), 0);
        tx.commit().expect("commit");
        assert_eq!(list(&conn).expect("list").len(), 1);

        let tx = write_transaction(&conn).expect("tx");
        assert!(delete(&tx, "img", "part:1").expect("delete"));
        assert!(!delete(&tx, "img", "part:1").expect("delete again"));
        crate::core::casework::case_ledger_evidence::delete(&tx, "img").expect("delete evidence");
        tx.commit().expect("commit");
        assert_eq!(published(&conn, &kept), PublishOutcome::EvidenceGone);
    }
}
