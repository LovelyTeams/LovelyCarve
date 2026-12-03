//! Hit chunk files: writing one, naming it in the manifest, opening the
//! chunks of a search with the digests stored for its sources since, merging
//! both into one chunk, and deleting retired files.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Context;
use case_columns::hits::{Chunk, ChunkBuilder, HitFields, HitReader};
use rusqlite::{params, Connection};

use super::{from_sqlite, to_sqlite, GlobalSearchHit};
use crate::core::casework::{case_paths, evidence_db};
use crate::core::catalog::snapshot::volume_snapshot::PartialOutput;
use crate::core::search::global_search_scan::preview_of;

/// One chunk row of the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChunkRecord {
    pub chunk: i64,
    pub file: String,
    pub first_seq: u64,
    pub last_seq: u64,
    pub rows: u64,
}

/// The builder fields of `hit`. The preview is left out when it is what the
/// context gives.
fn fields(hit: &GlobalSearchHit) -> HitFields<'_> {
    let derived = preview_of(&hit.context_full) == hit.context_preview;
    HitFields {
        seq: hit.hit_seq,
        node_id: &hit.node_id,
        volume_key: &hit.volume_key,
        file_path: &hit.file_path,
        file_name: &hit.file_name,
        file_size: hit.file_size,
        source_kind: &hit.source_kind,
        md5: &hit.md5,
        sha256: &hit.sha256,
        file_offset: hit.file_offset,
        match_len: hit.match_len,
        match_count: hit.match_count,
        encoding: &hit.encoding,
        pattern: &hit.pattern,
        pattern_kind: &hit.pattern_kind,
        context: &hit.context_full,
        preview: (!derived).then_some(hit.context_preview.as_str()),
    }
}

/// Writes `builder` to `staging/`, checks it and moves it into the search
/// directory. Returns the file name.
fn write_chunk(case_dir: &Path, image_id: &str, builder: ChunkBuilder) -> anyhow::Result<String> {
    let built = builder.finish().context("lay out hit chunk")?;
    let token = case_paths::new_token();
    let staging = case_paths::staging_dir(case_dir);
    std::fs::create_dir_all(&staging)
        .with_context(|| format!("create staging directory {}", staging.display()))?;
    let staged = staging.join(format!(
        "hits-{token}.{}",
        case_columns::hits::FILE_EXTENSION
    ));
    let written = PartialOutput::new(&staged);
    if let Err(error) = built.write_to(&staged) {
        if matches!(&error, case_columns::ColumnError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists)
        {
            written.keep();
        }
        return Err(
            anyhow::Error::new(error).context(format!("write hit chunk {}", staged.display()))
        );
    }
    Chunk::open(&staged)
        .and_then(|chunk| chunk.verify())
        .with_context(|| format!("check hit chunk {}", staged.display()))?;
    let directory = case_paths::search_dir(case_dir, image_id);
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create search directory {}", directory.display()))?;
    let name = case_paths::hit_file_name(&token);
    std::fs::rename(&staged, directory.join(&name))
        .with_context(|| format!("move hit chunk into {}", directory.display()))?;
    written.keep();
    Ok(name)
}

/// Deletes chunk files of an evidence; a file still mapped by a reader is
/// collected when the case next opens.
pub(super) fn remove_files(case_dir: &Path, image_id: &str, files: &[String]) {
    let directory = case_paths::search_dir(case_dir, image_id);
    for file in files {
        let path = directory.join(file);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::debug!("global search: remove {} deferred: {error}", path.display())
            }
        }
    }
}

/// Writes `hits` (ascending sequence numbers) as the next chunk of the
/// search and names it. Nothing is left behind when this fails.
pub(super) fn publish_chunk(
    conn: &Connection,
    case_dir: &Path,
    image_id: &str,
    search_id: &str,
    hits: &[GlobalSearchHit],
) -> anyhow::Result<()> {
    let (Some(first), Some(last)) = (hits.first(), hits.last()) else {
        return Ok(());
    };
    let mut builder = ChunkBuilder::new(Vec::new());
    for hit in hits {
        builder.push(&fields(hit)).context("lay out hit chunk")?;
    }
    let file = write_chunk(case_dir, image_id, builder)?;
    let named = evidence_db::write_transaction(conn)
        .map_err(anyhow::Error::from)
        .and_then(|tx| {
            tx.execute(
                "INSERT INTO global_search_chunk (search_id, chunk, file, first_seq, last_seq, rows)
                 VALUES (?1,
                         (SELECT COALESCE(MAX(chunk), -1) + 1 FROM global_search_chunk WHERE search_id = ?1),
                         ?2, ?3, ?4, ?5)",
                params![
                    search_id,
                    file,
                    to_sqlite(first.hit_seq),
                    to_sqlite(last.hit_seq),
                    to_sqlite(hits.len() as u64)
                ],
            )?;
            tx.commit()?;
            Ok(())
        });
    if let Err(error) = named {
        remove_files(case_dir, image_id, std::slice::from_ref(&file));
        return Err(error.context("store hit chunk"));
    }
    Ok(())
}

pub(super) fn chunk_records(
    conn: &Connection,
    search_id: &str,
) -> anyhow::Result<Vec<ChunkRecord>> {
    let mut statement = conn.prepare(
        "SELECT chunk, file, first_seq, last_seq, rows FROM global_search_chunk
         WHERE search_id = ?1 ORDER BY chunk",
    )?;
    let records = statement
        .query_map([search_id], |row| {
            Ok(ChunkRecord {
                chunk: row.get(0)?,
                file: row.get(1)?,
                first_seq: from_sqlite(row.get(2)?),
                last_seq: from_sqlite(row.get(3)?),
                rows: from_sqlite(row.get(4)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(records)
}

/// Deletes the chunk and digest rows of `search_id` and returns the files.
pub(super) fn delete_search_rows(
    conn: &Connection,
    search_id: &str,
) -> anyhow::Result<Vec<String>> {
    let files = chunk_records(conn, search_id)?
        .into_iter()
        .map(|record| record.file)
        .collect();
    conn.execute(
        "DELETE FROM global_search_chunk WHERE search_id = ?1",
        [search_id],
    )?;
    conn.execute(
        "DELETE FROM global_search_digest WHERE search_id = ?1",
        [search_id],
    )?;
    Ok(files)
}

/// The searches with a chunk that is missing or not a chunk this build
/// reads.
pub(super) fn unreadable_searches(
    conn: &Connection,
    directory: &Path,
) -> anyhow::Result<Vec<String>> {
    let mut statement = conn.prepare("SELECT search_id, file FROM global_search_chunk")?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut searches: Vec<String> = Vec::new();
    for (search_id, file) in rows {
        if !searches.contains(&search_id) && Chunk::open(&directory.join(&file)).is_err() {
            searches.push(search_id);
        }
    }
    Ok(searches)
}

/// Every chunk file the manifest names.
pub(super) fn named_files(conn: &Connection) -> anyhow::Result<Vec<String>> {
    let mut statement = conn.prepare("SELECT file FROM global_search_chunk")?;
    let files = statement
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(files)
}

/// Digests stored for sources since their hits were written, by node id:
/// (md5, sha256). An empty one leaves the digest the hits were written with.
pub(super) type Digests = HashMap<String, (String, String)>;

fn stored_digests(conn: &Connection, search_id: &str) -> anyhow::Result<Digests> {
    let mut statement =
        conn.prepare("SELECT node_id, md5, sha256 FROM global_search_digest WHERE search_id = ?1")?;
    let digests = statement
        .query_map([search_id], |row| {
            Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
        })?
        .collect::<Result<Digests, _>>()?;
    Ok(digests)
}

/// `hit` with the digests stored for its source.
pub(super) fn with_digests<'a>(mut hit: HitFields<'a>, digests: &'a Digests) -> HitFields<'a> {
    if let Some((md5, sha256)) = digests.get(hit.node_id) {
        if !md5.is_empty() {
            hit.md5 = md5;
        }
        if !sha256.is_empty() {
            hit.sha256 = sha256;
        }
    }
    hit
}

/// The chunks of one search, opened, in sequence order, and the digests not
/// merged into them yet.
pub(super) struct SearchChunks {
    pub records: Vec<ChunkRecord>,
    pub chunks: Vec<Chunk>,
    pub digests: Digests,
}

impl SearchChunks {
    /// Opens the chunks the manifest names for `search_id`. A merge that
    /// replaced them between reading the manifest and opening the files is
    /// retried once.
    pub(super) fn open(
        conn: &Connection,
        case_dir: &Path,
        image_id: &str,
        search_id: &str,
    ) -> anyhow::Result<Self> {
        let directory = case_paths::search_dir(case_dir, image_id);
        let mut last_error = None;
        for _ in 0..2 {
            // One snapshot: a merge moves the digests into the chunks in one transaction.
            let snapshot = conn.unchecked_transaction()?;
            let records = chunk_records(&snapshot, search_id)?;
            let digests = stored_digests(&snapshot, search_id)?;
            drop(snapshot);
            let opened: Result<Vec<Chunk>, _> = records
                .iter()
                .map(|record| Chunk::open(&directory.join(&record.file)))
                .collect();
            match opened {
                Ok(chunks) => {
                    return Ok(Self {
                        records,
                        chunks,
                        digests,
                    })
                }
                Err(case_columns::ColumnError::Io(error))
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    last_error = Some(error);
                }
                Err(error) => return Err(anyhow::Error::new(error).context("open hit chunk")),
            }
        }
        Err(
            anyhow::Error::new(last_error.unwrap_or_else(|| std::io::ErrorKind::NotFound.into()))
                .context("open hit chunks"),
        )
    }
}

/// The hit at `row` of a chunk, with its source and its stored preview (or
/// the one its context gives), and the digests stored for the source since.
pub(super) fn hit_at(
    reader: &mut HitReader<'_>,
    row: u32,
    digests: &Digests,
) -> anyhow::Result<GlobalSearchHit> {
    let hit = with_digests(reader.fields(row)?, digests);
    Ok(GlobalSearchHit {
        hit_seq: hit.seq,
        node_id: hit.node_id.to_owned(),
        volume_key: hit.volume_key.to_owned(),
        file_path: hit.file_path.to_owned(),
        file_name: hit.file_name.to_owned(),
        file_size: hit.file_size,
        file_offset: hit.file_offset,
        match_len: hit.match_len,
        encoding: hit.encoding.to_owned(),
        pattern: hit.pattern.to_owned(),
        pattern_kind: hit.pattern_kind.to_owned(),
        match_count: hit.match_count,
        context_preview: match hit.preview {
            Some(preview) => preview.to_owned(),
            None => preview_of(hit.context),
        },
        context_full: hit.context.to_owned(),
        md5: hit.md5.to_owned(),
        sha256: hit.sha256.to_owned(),
        source_kind: hit.source_kind.to_owned(),
    })
}

/// Merges the chunks of a search and the digests stored for its sources into
/// one chunk, so pages read both from it. Nothing changes when there is one
/// chunk or less and no digest to merge, or when the chunks changed meanwhile
/// (the search was deleted). Returns the retired files.
pub(super) fn merge(
    conn: &Connection,
    case_dir: &Path,
    image_id: &str,
    search_id: &str,
) -> anyhow::Result<Vec<String>> {
    let search = SearchChunks::open(conn, case_dir, image_id, search_id)?;
    if search.chunks.len() <= 1 && search.digests.is_empty() {
        return Ok(Vec::new());
    }
    // Rows are copied as stored: a derived preview stays derived.
    let mut builder = ChunkBuilder::new(Vec::new());
    for chunk in &search.chunks {
        let view = chunk.view();
        let mut reader = view.reader();
        for row in 0..view.row_count() {
            builder
                .push(&with_digests(reader.fields(row)?, &search.digests))
                .context("lay out merged hit chunk")?;
        }
    }
    let (Some(first), Some(last)) = (search.records.first(), search.records.last()) else {
        return Ok(Vec::new());
    };
    let (first_seq, last_seq) = (first.first_seq, last.last_seq);
    let rows: u64 = search.records.iter().map(|record| record.rows).sum();
    let old: Vec<String> = search
        .records
        .iter()
        .map(|record| record.file.clone())
        .collect();
    let merged_digests = search.digests;
    // Unmap the retired chunks: Windows deletes no mapped file.
    drop(search.chunks);
    let file = write_chunk(case_dir, image_id, builder)?;
    let swapped = evidence_db::write_transaction(conn)
        .map_err(anyhow::Error::from)
        .and_then(|tx| {
            let current: Vec<String> = chunk_records(&tx, search_id)?
                .into_iter()
                .map(|record| record.file)
                .collect();
            if current != old {
                return Ok(false);
            }
            tx.execute("DELETE FROM global_search_chunk WHERE search_id = ?1", [search_id])?;
            tx.execute(
                "INSERT INTO global_search_chunk (search_id, chunk, file, first_seq, last_seq, rows)
                 VALUES (?1, 0, ?2, ?3, ?4, ?5)",
                params![search_id, file, to_sqlite(first_seq), to_sqlite(last_seq), to_sqlite(rows)],
            )?;
            // Digests stored while the chunk was written stay, on top of the merged ones.
            if stored_digests(&tx, search_id)? == merged_digests {
                tx.execute("DELETE FROM global_search_digest WHERE search_id = ?1", [search_id])?;
            }
            tx.commit()?;
            Ok(true)
        });
    match swapped {
        Ok(true) => Ok(old),
        Ok(false) => {
            remove_files(case_dir, image_id, std::slice::from_ref(&file));
            Ok(Vec::new())
        }
        Err(error) => {
            remove_files(case_dir, image_id, std::slice::from_ref(&file));
            Err(error.context("merge hit chunks"))
        }
    }
}

/// Deletes every file in `directory` that `named` does not list.
pub(super) fn sweep(directory: &Path, named: &[String]) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !named.contains(&name) {
            if let Err(error) = std::fs::remove_file(entry.path()) {
                tracing::warn!("global search: remove {}: {error}", entry.path().display());
            }
        }
    }
}
