//! Manual file tags, such as important, suspicious, and excluded, in the ledger's `tag` table.
//!
//! Tags are examiner work product and belong in the ledger backup. Removing evidence cascades to
//! its tags. The UI writes additions and removals per node on the current page, with whole-set
//! replacement kept for compatibility. Without a case, tags stay in frontend local storage. Tags
//! are free text validated against frontend tag choices, which can grow without a schema change.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Context;
use rusqlite::{params, params_from_iter, Connection};

use crate::core::casework::case_ledger::{self, evidence_id};
use crate::core::casework::case_paths;

fn open_ledger(case_dir: &Path) -> anyhow::Result<Connection> {
    case_ledger::open(&case_paths::ledger_path(case_dir))
}

fn collect(
    conn: &Connection,
    sql: &str,
    binds: impl IntoIterator<Item = String>,
) -> anyhow::Result<HashMap<String, String>> {
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map(params_from_iter(binds), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    rows.collect::<Result<HashMap<_, _>, _>>()
        .map_err(Into::into)
}

fn total(conn: &Connection, evidence: i64) -> anyhow::Result<usize> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM tag WHERE evidence_id = ?1",
        params![evidence],
        |row| row.get(0),
    )?;
    usize::try_from(count).context("tag count")
}

/// All tags for an evidence item, keyed by node ID.
pub fn load(case_dir: &Path, image_id: &str) -> anyhow::Result<HashMap<String, String>> {
    let conn = open_ledger(case_dir)?;
    collect(
        &conn,
        "SELECT t.node_id, t.label FROM tag t JOIN evidence e ON e.id = t.evidence_id
         WHERE e.uid = ?",
        [image_id.to_string()],
    )
}

/// Tags for the requested nodes. The caller bounds the batch.
pub fn load_nodes(
    case_dir: &Path,
    image_id: &str,
    node_ids: &[String],
) -> anyhow::Result<HashMap<String, String>> {
    if node_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let conn = open_ledger(case_dir)?;
    let placeholders = std::iter::repeat_n("?", node_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    collect(
        &conn,
        &format!(
            "SELECT t.node_id, t.label FROM tag t JOIN evidence e ON e.id = t.evidence_id
             WHERE e.uid = ? AND t.node_id IN ({placeholders})"
        ),
        std::iter::once(image_id.to_string()).chain(node_ids.iter().cloned()),
    )
}

/// Delete `delete_node_ids` and insert `upserts` in one transaction. Return the evidence item's
/// total tag count, or `None` if it is absent from the case.
pub fn apply_changes(
    case_dir: &Path,
    image_id: &str,
    upserts: HashMap<String, String>,
    delete_node_ids: Vec<String>,
) -> anyhow::Result<Option<usize>> {
    let conn = open_ledger(case_dir)?;
    let tx = case_ledger::write_transaction(&conn)?;
    let Some(evidence) = evidence_id(&tx, image_id)? else {
        return Ok(None);
    };
    {
        let mut delete = tx.prepare("DELETE FROM tag WHERE evidence_id = ?1 AND node_id = ?2")?;
        for node_id in delete_node_ids {
            delete.execute(params![evidence, node_id])?;
        }
        let now = case_ledger::now();
        let mut upsert = tx.prepare(
            "INSERT INTO tag (evidence_id, node_id, label, tagged_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (evidence_id, node_id) DO UPDATE SET
                label = excluded.label, tagged_at = excluded.tagged_at",
        )?;
        for (node_id, label) in upserts {
            upsert.execute(params![evidence, node_id, label, now])?;
        }
    }
    let count = total(&tx, evidence)?;
    tx.commit()?;
    Ok(Some(count))
}

/// Replace the evidence item's complete tag set with `entries`. Pass an empty set to clear it. If
/// the evidence is absent from the case, return
/// `None`。
pub fn save(
    case_dir: &Path,
    image_id: &str,
    entries: HashMap<String, String>,
) -> anyhow::Result<Option<usize>> {
    let conn = open_ledger(case_dir)?;
    let tx = case_ledger::write_transaction(&conn)?;
    let Some(evidence) = evidence_id(&tx, image_id)? else {
        return Ok(None);
    };
    tx.execute("DELETE FROM tag WHERE evidence_id = ?1", params![evidence])?;
    {
        let now = case_ledger::now();
        let mut insert = tx.prepare(
            "INSERT INTO tag (evidence_id, node_id, label, tagged_at) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (node_id, label) in entries {
            insert.execute(params![evidence, node_id, label, now])?;
        }
    }
    let count = total(&tx, evidence)?;
    tx.commit()?;
    Ok(Some(count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::casework::case_ledger::test_support;
    use crate::core::casework::case_ledger_evidence::test_support::add;

    fn tags(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(node, tag)| (node.to_string(), tag.to_string()))
            .collect()
    }

    fn case_with(image_id: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = test_support::ledger(dir.path());
        add(&conn, image_id);
        dir
    }

    #[test]
    fn save_replaces_and_apply_changes_merges() {
        let dir = case_with("img");
        assert_eq!(
            save(dir.path(), "img", tags(&[("a", "重点"), ("b", "可疑")])).expect("save"),
            Some(2)
        );
        assert_eq!(
            save(dir.path(), "img", tags(&[("a", "已排除")])).expect("replace"),
            Some(1)
        );
        assert_eq!(
            apply_changes(
                dir.path(),
                "img",
                tags(&[("new", "重点"), ("a", "可疑")]),
                vec!["missing".to_string()],
            )
            .expect("apply"),
            Some(2)
        );
        let loaded = load(dir.path(), "img").expect("load");
        assert_eq!(loaded, tags(&[("a", "可疑"), ("new", "重点")]));
        assert_eq!(
            load_nodes(dir.path(), "img", &["new".into(), "nope".into()]).expect("nodes"),
            tags(&[("new", "重点")])
        );
        assert_eq!(
            apply_changes(
                dir.path(),
                "img",
                HashMap::new(),
                vec!["a".into(), "new".into()]
            )
            .expect("delete all"),
            Some(0)
        );
        assert!(load(dir.path(), "img").expect("load").is_empty());
    }

    #[test]
    fn evidence_outside_the_case_is_not_written() {
        let dir = case_with("img");
        assert_eq!(
            apply_changes(dir.path(), "other", tags(&[("a", "重点")]), Vec::new()).expect("apply"),
            None
        );
        assert!(load(dir.path(), "other").expect("load").is_empty());
    }
}
