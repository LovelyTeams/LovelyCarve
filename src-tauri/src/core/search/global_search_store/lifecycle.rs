//! Task rows: start, finish, listing, deletion and orphan repair.
use super::*;

// ── Task metadata operations ──

/// Insert the `running` row immediately so the search is visible in history at startup.
pub fn create_running(case_dir: &Path, meta: &GlobalSearchMeta) -> anyhow::Result<()> {
    let conn = open_store(case_dir, &meta.image_id)?;
    conn.execute(
        "INSERT OR REPLACE INTO global_search_history (
            search_id, keywords_json, regexes_json, codepages_json,
            match_case, search_deleted, search_empty_space, calc_hash, scope_json,
            status, error, started_ms, finished_ms,
            files_total, files_scanned, matched_file_count, total_matches,
            record_count, read_errors, truncated
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
        rusqlite::params![
            meta.search_id,
            serde_json::to_string(&meta.keywords)?,
            serde_json::to_string(&meta.regexes)?,
            serde_json::to_string(&meta.codepages)?,
            meta.match_case,
            meta.search_deleted,
            meta.search_empty_space,
            meta.calc_hash,
            meta.scope_json,
            meta.status,
            meta.error,
            meta.started_ms,
            meta.finished_ms,
            to_sqlite(meta.files_total),
            to_sqlite(meta.files_scanned),
            to_sqlite(meta.matched_file_count),
            to_sqlite(meta.total_matches),
            to_sqlite(meta.record_count),
            to_sqlite(meta.read_errors),
            meta.truncated,
        ],
    )
    .with_context(|| "insert global search history row")?;
    Ok(())
}

/// Finalize the terminal status and counts. Derive `record_count` from the stored hits, prune
/// searches beyond [`HISTORY_MAX_PER_IMAGE`] with their hits, and merge the chunks of this search,
/// with the digests stored for its files, into one.
///
/// If the task row was already deleted, remove later hits as well. An active search can survive the
/// deletion wait of ten seconds or lose its task row to history pruning. Do not leave orphaned
/// hits.
pub fn finish(case_dir: &Path, meta: &GlobalSearchMeta) -> anyhow::Result<()> {
    let conn = open_store(case_dir, &meta.image_id)?;
    let tx = evidence_db::write_transaction(&conn)?;
    let record_count: i64 = tx.query_row(
        "SELECT COALESCE(SUM(rows), 0) FROM global_search_chunk WHERE search_id = ?1",
        rusqlite::params![meta.search_id],
        |row| row.get(0),
    )?;
    let updated = tx.execute(
        "UPDATE global_search_history SET
            status = ?2, error = ?3, finished_ms = ?4, files_total = ?5,
            files_scanned = ?6, matched_file_count = ?7, total_matches = ?8,
            record_count = ?9, read_errors = ?10, truncated = ?11
         WHERE search_id = ?1",
        rusqlite::params![
            meta.search_id,
            meta.status,
            meta.error,
            meta.finished_ms,
            to_sqlite(meta.files_total),
            to_sqlite(meta.files_scanned),
            to_sqlite(meta.matched_file_count),
            to_sqlite(meta.total_matches),
            record_count,
            to_sqlite(meta.read_errors),
            meta.truncated,
        ],
    )?;
    if !meta.unindexed.is_empty() {
        tx.execute(
            "UPDATE global_search_history
             SET scope_json = json_set(scope_json, '$.unindexed', json(?2))
             WHERE search_id = ?1",
            rusqlite::params![meta.search_id, serde_json::to_string(&meta.unindexed)?],
        )?;
    }
    let mut retired = Vec::new();
    if updated == 0 {
        retired.extend(chunks::delete_search_rows(&tx, &meta.search_id)?);
    }
    // Keep only the newest N searches per evidence, including active ones.
    let stale: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT search_id FROM global_search_history
             ORDER BY started_ms DESC, search_id DESC
             LIMIT -1 OFFSET ?1",
        )?;
        let rows = stmt.query_map(rusqlite::params![HISTORY_MAX_PER_IMAGE as i64], |row| {
            row.get::<_, String>(0)
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for search_id in &stale {
        retired.extend(chunks::delete_search_rows(&tx, search_id)?);
        tx.execute(
            "DELETE FROM global_search_history WHERE search_id = ?1",
            rusqlite::params![search_id],
        )?;
    }
    tx.commit()?;
    chunks::remove_files(case_dir, &meta.image_id, &retired);
    if updated > 0 && !stale.contains(&meta.search_id) {
        merge_chunks(&conn, case_dir, &meta.image_id, &meta.search_id);
    }
    Ok(())
}

/// Merges the chunks of a finished search and the digests stored for its files into one chunk. A
/// failed merge changes nothing: pages read the chunks and digests as they are.
fn merge_chunks(conn: &Connection, case_dir: &Path, image_id: &str, search_id: &str) {
    match chunks::merge(conn, case_dir, image_id, search_id) {
        Ok(retired) => chunks::remove_files(case_dir, image_id, &retired),
        Err(error) => tracing::warn!("global search {search_id}: merge hit chunks: {error:#}"),
    }
}

/// Moves the digests stored since a search finished into its hit chunk, so pages need no digest
/// rows. Failures are logged: pages then read the digests apart.
pub fn fold_digests(case_dir: &Path, image_id: &str, search_id: &str) {
    match open_existing(case_dir, image_id, SCHEMA.busy_timeout) {
        Ok(Some(conn)) => merge_chunks(&conn, case_dir, image_id, search_id),
        Ok(None) => {}
        Err(error) => tracing::warn!("global search {search_id}: merge digests: {error:#}"),
    }
}

/// List searches from newest to oldest, with running tasks first.
///
/// Read rows before calling `live_search_ids`. Searches register live before writing a `running`
/// row and persist their terminal status before unregistering. A running row missing from the live
/// set is an orphan from restart or failed finalization. Mark it `failed`. Re-read after the repair
/// so work that finished in the meantime shows its actual terminal state and unpersisted repairs
/// still display as interrupted.
pub fn history_list(
    case_dir: &Path,
    image_id: &str,
    limit: u32,
    live_search_ids: impl FnOnce() -> HashSet<String>,
) -> anyhow::Result<Vec<GlobalSearchMeta>> {
    let rows = read_history(case_dir, image_id, limit)?;
    let live = live_search_ids();
    let orphaned: Vec<String> = rows
        .iter()
        .filter(|meta| meta.status == "running" && !live.contains(&meta.search_id))
        .map(|meta| meta.search_id.clone())
        .collect();
    if orphaned.is_empty() {
        return Ok(rows);
    }
    let finished_ms = now_ms();
    match fail_orphaned_running(case_dir, image_id, &orphaned, finished_ms) {
        Ok(()) => {}
        Err(error)
            if error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                == Some(rusqlite::ErrorCode::DatabaseBusy) =>
        {
            tracing::debug!("global search orphan fixup deferred, store busy image={image_id}");
        }
        Err(error) => {
            tracing::warn!("global search orphan fixup failed image={image_id}: {error:#}");
        }
    }
    let mut rows = read_history(case_dir, image_id, limit)?;
    for meta in &mut rows {
        if meta.status == "running" && orphaned.contains(&meta.search_id) {
            meta.status = "failed".to_string();
            meta.error = Some(ORPHANED_ERROR.to_string());
            meta.finished_ms = Some(finished_ms);
        }
    }
    Ok(rows)
}

pub(super) fn read_history(
    case_dir: &Path,
    image_id: &str,
    limit: u32,
) -> anyhow::Result<Vec<GlobalSearchMeta>> {
    let Some(conn) = open_reader(case_dir, image_id)? else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT {META_COLUMNS} FROM global_search_history
         ORDER BY (status = 'running') DESC, started_ms DESC
         LIMIT ?1"
    ))?;
    let rows = stmt.query_map(rusqlite::params![i64::from(limit)], |row| {
        meta_from_row(row, image_id)
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Fetch one metadata row.
pub fn history_get(
    case_dir: &Path,
    image_id: &str,
    search_id: &str,
) -> anyhow::Result<Option<GlobalSearchMeta>> {
    let Some(conn) = open_reader(case_dir, image_id)? else {
        return Ok(None);
    };
    conn.query_row(
        &format!("SELECT {META_COLUMNS} FROM global_search_history WHERE search_id = ?1"),
        rusqlite::params![search_id],
        |row| meta_from_row(row, image_id),
    )
    .optional()
    .map_err(Into::into)
}

/// Delete a search with its hits and digests.
pub fn delete(case_dir: &Path, image_id: &str, search_id: &str) -> anyhow::Result<bool> {
    let Some(conn) = open_existing(case_dir, image_id, SCHEMA.busy_timeout)? else {
        return Ok(false);
    };
    let tx = evidence_db::write_transaction(&conn)?;
    let retired = chunks::delete_search_rows(&tx, search_id)?;
    let changed = tx.execute(
        "DELETE FROM global_search_history WHERE search_id = ?1",
        rusqlite::params![search_id],
    )?;
    tx.commit()?;
    chunks::remove_files(case_dir, image_id, &retired);
    Ok(changed > 0)
}

/// Mark orphaned `running` rows selected by [`history_list`] as `failed`. Keep the
/// `status = 'running'` predicate so tasks that finished after selection retain their actual
/// result.
pub(super) fn fail_orphaned_running(
    case_dir: &Path,
    image_id: &str,
    orphaned: &[String],
    finished_ms: i64,
) -> anyhow::Result<()> {
    let Some(conn) = open_existing(case_dir, image_id, ORPHAN_FIX_BUSY_WAIT)? else {
        return Ok(());
    };
    let placeholders = vec!["?"; orphaned.len()].join(",");
    let sql = format!(
        "UPDATE global_search_history SET status = 'failed', error = ?1, finished_ms = ?2
         WHERE status = 'running' AND search_id IN ({placeholders})"
    );
    let mut binds: Vec<&dyn rusqlite::ToSql> = vec![&ORPHANED_ERROR, &finished_ms];
    binds.extend(orphaned.iter().map(|id| id as &dyn rusqlite::ToSql));
    conn.execute(&sql, binds.as_slice())?;
    Ok(())
}

/// Stores one batch of hits as a chunk at once. Scans use [`HitWriter`].
pub fn append_hits(
    case_dir: &Path,
    image_id: &str,
    search_id: &str,
    hits: &[GlobalSearchHit],
) -> anyhow::Result<()> {
    if hits.is_empty() {
        return Ok(());
    }
    let mut writer = HitWriter::open(case_dir, image_id, search_id)?;
    writer.append(hits)?;
    writer.flush()
}

/// Stores the MD5 and SHA-256 of one source. Scans use [`HitWriter`].
pub fn set_source_hashes(
    case_dir: &Path,
    image_id: &str,
    search_id: &str,
    node_id: &str,
    md5: &str,
    sha256: &str,
) -> anyhow::Result<()> {
    HitWriter::open(case_dir, image_id, search_id)?.set_source_hashes(&[(
        node_id.to_string(),
        md5.to_string(),
        sha256.to_string(),
    )])
}
