//! The hash pass over the files a search hit: CalcHash's MD5 and SHA-256 after the scan, and the
//! MD5 pass of hash deduplication ([`super::backfill`]). A digest is stored on its source's hits
//! and, for files, in the evidence's digest store (`facts.db`), which the file list shows.
//!
//! A read that met unreadable sectors filled with zeroes yields no digest: the bytes it covered are
//! not the file's, so neither store may keep it as the file's hash.
use std::collections::HashMap;

use super::*;
use crate::core::casework::facts_store::{self, StoredDigest};
use crate::core::common::error::Failure;
use crate::core::common::hash::{HashAlgo, MultiHashOutput, MultiHasher};

/// One source to hash.
pub(super) struct HashSource {
    /// The node its hits name.
    pub node_id: String,
    /// The node read for it (the backing filesystem node of a host Docker file); `None` when it
    /// is `node_id`.
    pub read_id: Option<String>,
    /// A file, whose digest the file list keeps too; regions such as unallocated space are not.
    pub file: bool,
}

impl HashSource {
    fn read_id(&self) -> &str {
        self.read_id.as_deref().unwrap_or(&self.node_id)
    }
}

/// What reading one source gave.
pub(super) enum HashOutcome {
    Digest(MultiHashOutput),
    /// The read met unreadable sectors filled with zeroes.
    ReadFaults,
    /// The source could not be read.
    Failed,
}

/// The digests of one source, ready to store. `sha256` is empty when the pass did not compute it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SourceDigest {
    pub node_id: String,
    pub md5: String,
    pub sha256: String,
    pub file: bool,
}

impl SourceDigest {
    /// `None` when the pass produced no MD5.
    pub(super) fn of(source: &HashSource, digest: MultiHashOutput) -> Option<Self> {
        let md5 = digest.md5.filter(|md5| !md5.is_empty())?;
        Some(Self {
            node_id: source.node_id.clone(),
            md5,
            sha256: digest.sha256.unwrap_or_default(),
            file: source.file,
        })
    }
}

/// Where a pass stores digests besides the hits: the evidence's digest store, written only while
/// the source evidence is the one that was opened.
#[derive(Clone, Copy)]
pub(super) struct DigestStore<'a> {
    pub image: &'a EvidenceSession,
    pub case_dir: &'a Path,
    pub image_id: &'a str,
}

/// Stream each source on `workers` threads and hand every outcome, in completion order, to `sink`
/// on the calling thread. A sink error stops the workers and is returned once they have stopped;
/// so is a worker that cannot open the image. A cancelled pass returns `Ok` with what it reported
/// so far.
pub(super) fn hash_sources(
    image: &Arc<EvidenceSession>,
    sources: &[HashSource],
    algorithms: &[HashAlgo],
    workers: usize,
    cancel: &CancellationToken,
    mut sink: impl FnMut(usize, HashOutcome) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if sources.is_empty() {
        return Ok(());
    }
    let reopen_path = worker_reopen_path(image);
    let next_source = AtomicUsize::new(0);
    let stop_flag = AtomicBool::new(false);
    let open_error = std::sync::Mutex::new(None::<anyhow::Error>);
    let (tx, rx) = sync_channel::<(usize, HashOutcome)>(workers.saturating_mul(4).max(4));
    thread::scope(|scope| {
        for _ in 0..workers.min(sources.len()).max(1) {
            let tx = tx.clone();
            let next_source = &next_source;
            let stop_flag = &stop_flag;
            let open_error = &open_error;
            scope.spawn(move || {
                let worker = match worker_image(image, reopen_path) {
                    Ok(worker) => worker,
                    Err(error) => {
                        recover_poison(open_error.lock()).get_or_insert(error);
                        stop_flag.store(true, Ordering::Relaxed);
                        return;
                    }
                };
                let mut session = FsSession::new(&worker);
                loop {
                    if cancel.is_cancelled() || stop_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    let index = next_source.fetch_add(1, Ordering::Relaxed);
                    let Some(source) = sources.get(index) else {
                        return;
                    };
                    let Some(outcome) =
                        hash_source(&worker, &mut session, source, algorithms, cancel)
                    else {
                        return;
                    };
                    if tx.send((index, outcome)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(tx);
        let mut failure: Option<anyhow::Error> = None;
        for (index, outcome) in rx {
            if failure.is_none() {
                if let Err(error) = sink(index, outcome) {
                    failure = Some(error);
                    stop_flag.store(true, Ordering::Relaxed);
                }
            }
        }
        // Every worker has dropped its sender, so none touches the slot any more.
        match (failure, recover_poison(open_error.lock()).take()) {
            (Some(error), _) => Err(error),
            (None, Some(error)) => Err(error.context("打开检材以计算命中文件哈希失败")),
            (None, None) => Ok(()),
        }
    })
}

/// Stream one source through the requested hashers. `None` when the cancellation cut the read
/// short.
fn hash_source(
    image: &EvidenceSession,
    session: &mut FsSession<'_>,
    source: &HashSource,
    algorithms: &[HashAlgo],
    cancel: &CancellationToken,
) -> Option<HashOutcome> {
    let mut hasher = MultiHasher::new(algorithms);
    let (read, faults) = image.collect_read_faults(|| {
        session.stream_file(source.read_id(), HASH_CHUNK_BYTES, |chunk| {
            anyhow::ensure!(
                !cancel.is_cancelled(),
                Failure::cancelled("命中文件哈希已取消")
            );
            hasher.update(chunk);
            Ok(())
        })
    });
    match read {
        Err(_) if cancel.is_cancelled() => None,
        Err(error) => {
            tracing::warn!(
                "global_search hash failed node={}: {error:#}",
                source.node_id
            );
            Some(HashOutcome::Failed)
        }
        Ok(_) if faults.read_faults_detected => {
            tracing::warn!(
                "global_search hash skipped node={}: {} synthesized bytes",
                source.node_id,
                faults.synthetic_bytes
            );
            Some(HashOutcome::ReadFaults)
        }
        Ok(_) => Some(HashOutcome::Digest(hasher.finalize())),
    }
}

/// Store a batch on its hits and, for files, in the evidence's digest store. Both writes are
/// upserts, so a batch retried after a failure is stored once.
pub(super) fn store_digests(
    writer: &mut HitWriter,
    store: DigestStore<'_>,
    rows: &[SourceDigest],
) -> anyhow::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    // Digests read while the source evidence changed are not the evidence's.
    store.image.validate_source_file_stable()?;
    let hashes: Vec<(String, String, String)> = rows
        .iter()
        .map(|row| (row.node_id.clone(), row.md5.clone(), row.sha256.clone()))
        .collect();
    writer.set_source_hashes(&hashes)?;
    let files: HashMap<String, StoredDigest> = rows
        .iter()
        .filter(|row| row.file)
        .map(|row| {
            let digest = StoredDigest {
                md5: Some(row.md5.clone()),
                sha256: (!row.sha256.is_empty()).then(|| row.sha256.clone()),
                ..StoredDigest::default()
            };
            (row.node_id.clone(), digest)
        })
        .collect();
    if !files.is_empty() {
        facts_store::digests_merge(store.case_dir, store.image_id, files)
            .context("保存文件哈希失败")?;
    }
    Ok(())
}

/// In CalcHash, workers stream the sources with hits again to compute MD5 and SHA-256, and the
/// caller's thread stores them in batches. A source that fails to read is logged and left without
/// digests. Failed write batches are retried with the next one; reaching the backlog limit or a
/// failing final write is an error, so missing digests are visible.
pub(super) fn fill_source_hashes(
    params: &GlobalSearchParams<'_>,
    sources: &[&ScanSource],
    workers: usize,
    writer: &mut HitWriter,
) -> anyhow::Result<()> {
    let sources: Vec<HashSource> = sources
        .iter()
        .map(|source| HashSource {
            node_id: source.node_id.clone(),
            read_id: source.read_id.clone(),
            file: source.source_kind == "file",
        })
        .collect();
    let store = DigestStore {
        image: params.image,
        case_dir: params.case_dir,
        image_id: params.image_id,
    };
    let mut batch: Vec<SourceDigest> = Vec::with_capacity(HASH_WRITEBACK_BATCH);
    hash_sources(
        params.image,
        &sources,
        &[HashAlgo::Md5, HashAlgo::Sha256],
        workers,
        params.cancel_flag,
        |index, outcome| {
            if let HashOutcome::Digest(digest) = outcome {
                batch.extend(SourceDigest::of(&sources[index], digest));
            }
            if batch.len() >= HASH_WRITEBACK_BATCH {
                write_hashes(writer, store, &mut batch)?;
            }
            Ok(())
        },
    )?;
    write_batch(&mut batch, |rows| store_digests(writer, store, rows))
        .with_context(|| format!("保存命中源哈希失败（{} 个源未保存）", batch.len()))
}

/// Persist CalcHash updates in bulk, like [`flush_hits`], bounded by [`HASH_RETRY_BACKLOG`].
pub(super) fn write_hashes(
    writer: &mut HitWriter,
    store: DigestStore<'_>,
    batch: &mut Vec<SourceDigest>,
) -> anyhow::Result<()> {
    write_batch_or_defer(batch, HASH_RETRY_BACKLOG, |rows| {
        store_digests(writer, store, rows)
    })
    .with_context(|| format!("保存命中源哈希失败（{} 个源未保存）", batch.len()))
}
