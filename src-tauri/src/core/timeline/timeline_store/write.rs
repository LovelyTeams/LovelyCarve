//! write implementation.
use super::*;

// ── Projection writes for rebuilds and plugin completion ──

/// Insert a batch in one transaction. The caller divides large projections into batches so the
/// write lock is released between batches and completion hooks can get a turn.
pub fn insert_rows(conn: &Connection, rows: &[TimelineInsertRow]) -> anyhow::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let tx = evidence_db::write_transaction(conn)?;
    write_rows(&tx, rows)?;
    tx.commit()?;
    Ok(())
}

/// Insert projection rows within the caller's transaction.
pub(super) fn write_rows(conn: &Connection, rows: &[TimelineInsertRow]) -> anyhow::Result<()> {
    let mut statement = conn.prepare_cached(
        "INSERT INTO timeline (
            oid, tid, \"delete\", tl_time, from_app, type, tl_flag, content, extra
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
    )?;
    for row in rows {
        let params: [&dyn ToSql; 9] = [
            &row.oid,
            &row.tid,
            &row.deleted,
            &row.tl_time,
            &row.from_app,
            &row.data_type,
            &row.tl_flag,
            &row.content,
            &row.extra,
        ];
        statement.execute(params.as_slice())?;
    }
    Ok(())
}

/// Clear existing rows before rebuilding to make the operation idempotent. DELETE without a WHERE
/// clause truncates the table.
pub fn clear(conn: &Connection) -> anyhow::Result<()> {
    conn.execute("DELETE FROM timeline", [])?;
    Ok(())
}

/// Delete the projection for one source run and return the count.
pub(super) fn delete_run(conn: &Connection, tid: &str) -> anyhow::Result<u64> {
    let removed = conn.execute("DELETE FROM timeline WHERE tid = ?1", [tid])?;
    Ok(removed as u64)
}

/// Publish a plugin run's projection in one IMMEDIATE transaction. Confirm the timeline is built
/// and idle, remove rows for this tid and the replaced run, insert the new rows, then set the event
/// watermark to `max(current, completed_at)`.
///
/// The write lock orders this hook against `meta_begin`. If a rebuild starts first, skip the hook.
/// If the hook commits first, rebuild clears and reprojects its rows without duplicating them. The
/// watermark never goes backward for out-of-order tasks. A failed hook leaves the watermark behind
/// and makes the timeline stale. Return the inserted row count, or `None` if skipped.
pub fn project_run_rows(
    conn: &Connection,
    tid: &str,
    replaced: &[String],
    rows: &[TimelineInsertRow],
    completed_at: &str,
) -> anyhow::Result<Option<u64>> {
    let tx = evidence_db::write_transaction(conn)?;
    let Some(meta) = meta_get(&tx)? else {
        return Ok(None);
    };
    if meta.status == "running" {
        return Ok(None);
    }
    delete_run(&tx, tid)?;
    for old in replaced {
        delete_run(&tx, old)?;
    }
    write_rows(&tx, rows)?;
    tx.execute(
        "UPDATE timeline_build SET source_event_watermark = MAX(source_event_watermark, ?1)
         WHERE singleton = 1",
        [completed_at],
    )?;
    tx.commit()?;
    Ok(Some(rows.len() as u64))
}

/// Delete rows for the given tids in one transaction as part of task removal. Skip an unbuilt
/// timeline and let a later rebuild handle it. Return the deleted row count.
pub fn delete_runs(conn: &Connection, tids: &[String]) -> anyhow::Result<u64> {
    let tx = evidence_db::write_transaction(conn)?;
    if meta_get(&tx)?.is_none() {
        return Ok(0);
    }
    let mut removed = 0;
    for tid in tids {
        removed += delete_run(&tx, tid)?;
    }
    tx.commit()?;
    Ok(removed)
}

// ── Timeline build metadata ──

pub fn meta_get(conn: &Connection) -> anyhow::Result<Option<TimelineMetaRow>> {
    conn.query_row(
        "SELECT status, error, started_ms, finished_ms, file_rows, event_rows,
                source_file_watermark, source_event_watermark
         FROM timeline_build WHERE singleton = 1",
        [],
        |row| {
            Ok(TimelineMetaRow {
                status: row.get(0)?,
                error: row.get(1)?,
                started_ms: row.get(2)?,
                finished_ms: row.get(3)?,
                file_rows: row.get::<_, i64>(4)? as u64,
                event_rows: row.get::<_, i64>(5)? as u64,
                source_file_watermark: row.get(6)?,
                source_event_watermark: row.get(7)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

/// Persist `running` before rebuilding so the new state is visible immediately.
pub fn meta_begin(conn: &Connection, started_ms: i64) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO timeline_build (singleton, status, started_ms)
         VALUES (1, 'running', ?1)
         ON CONFLICT (singleton) DO UPDATE SET
            status = 'running', error = NULL, started_ms = excluded.started_ms,
            finished_ms = NULL, file_rows = 0, event_rows = 0",
        rusqlite::params![started_ms],
    )
    .with_context(|| "begin timeline build")?;
    Ok(())
}

/// Persist the terminal state, counts, and source watermarks used for staleness.
pub fn meta_finish(
    conn: &Connection,
    meta: &TimelineMetaRow,
    finished_ms: i64,
) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE timeline_build SET
            status = ?1, error = ?2, finished_ms = ?3,
            file_rows = ?4, event_rows = ?5,
            source_file_watermark = ?6, source_event_watermark = ?7
         WHERE singleton = 1",
        rusqlite::params![
            meta.status,
            meta.error,
            finished_ms,
            meta.file_rows as i64,
            meta.event_rows as i64,
            meta.source_file_watermark,
            meta.source_event_watermark,
        ],
    )
    .with_context(|| "finish timeline build")?;
    Ok(())
}
