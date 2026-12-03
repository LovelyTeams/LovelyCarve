//! The MD5 pass of hash deduplication: on a finished search, the MD5 of every file it hit that has
//! none yet. An MD5 the evidence's digest store already holds (the file list computed it) is
//! reused; the other files are read once. Every digest is stored on the file's hits, and the new
//! ones in the digest store too, where the file list shows them.
use super::*;
use crate::core::casework::facts_store;
use crate::core::common::hash::HashAlgo;
use crate::core::search::global_search_store;

/// Node ids per digest-store lookup, well under SQLite's bound-parameter limit.
const STORED_LOOKUP_CHUNK: usize = 500;

/// Engine input.
pub struct HitHashParams<'a> {
    pub image: &'a Arc<EvidenceSession>,
    pub case_dir: &'a Path,
    pub image_id: &'a str,
    pub search_id: &'a str,
    pub cancel: &'a CancellationToken,
    /// Files done (reused, hashed or given up on) and files in all: at the start, at most every
    /// [`FLUSH_THROTTLE`] meanwhile, and at the end.
    pub on_progress: &'a dyn Fn(u64, u64),
}

/// What the pass did, in wire format.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct HitHashSummary {
    pub search_id: String,
    /// `success` | `cancelled`.
    pub status: String,
    /// Hit files without an MD5 when the pass began.
    pub files: u64,
    /// Files whose MD5 the evidence's digest store already held.
    pub reused: u64,
    /// Files read and hashed now.
    pub hashed: u64,
    /// Files that could not be read.
    pub failed: u64,
    /// Files whose read met unreadable sectors filled with zeroes: no digest is stored for them.
    pub read_faults: u64,
}

impl HitHashSummary {
    fn done(&self) -> u64 {
        self.reused + self.hashed + self.failed + self.read_faults
    }
}

/// Run the MD5 pass. A cancelled pass keeps what it stored and reports `status=cancelled`.
pub fn hash_hit_files(params: &HitHashParams<'_>) -> anyhow::Result<HitHashSummary> {
    let sources = global_search_store::unhashed_file_sources(
        params.case_dir,
        params.image_id,
        params.search_id,
    )?;
    let mut summary = HitHashSummary {
        search_id: params.search_id.to_string(),
        status: "success".to_string(),
        files: sources.len() as u64,
        ..HitHashSummary::default()
    };
    (params.on_progress)(0, summary.files);
    if sources.is_empty() {
        return Ok(summary);
    }
    // A missing or changed source evidence fails here, before anything is read.
    params.image.validate_source_file_stable()?;
    let mut writer = HitWriter::open(params.case_dir, params.image_id, params.search_id)?;
    let pending = reuse_stored_digests(params, &sources, &mut writer, &mut summary)?;
    (params.on_progress)(summary.done(), summary.files);

    let to_hash: Vec<HashSource> = pending
        .into_iter()
        .map(|node_id| HashSource {
            read_id: host_docker_read_id(params.image, &node_id),
            node_id,
            file: true,
        })
        .collect();
    let store = DigestStore {
        image: params.image,
        case_dir: params.case_dir,
        image_id: params.image_id,
    };
    let workers = thread::available_parallelism()
        .map_or(1, |count| count.get())
        .min(MAX_HASH_WORKERS);
    let mut batch: Vec<SourceDigest> = Vec::with_capacity(HASH_WRITEBACK_BATCH);
    let mut last_progress = Instant::now();
    hash_sources(
        params.image,
        &to_hash,
        &[HashAlgo::Md5],
        workers,
        params.cancel,
        |index, outcome| {
            match outcome {
                HashOutcome::Digest(digest) => match SourceDigest::of(&to_hash[index], digest) {
                    Some(row) => {
                        batch.push(row);
                        summary.hashed += 1;
                    }
                    None => summary.failed += 1,
                },
                HashOutcome::ReadFaults => summary.read_faults += 1,
                HashOutcome::Failed => summary.failed += 1,
            }
            if batch.len() >= HASH_WRITEBACK_BATCH {
                store_digests(&mut writer, store, &batch)?;
                batch.clear();
            }
            if last_progress.elapsed() >= FLUSH_THROTTLE {
                (params.on_progress)(summary.done(), summary.files);
                last_progress = Instant::now();
            }
            Ok(())
        },
    )?;
    store_digests(&mut writer, store, &batch)?;
    global_search_store::fold_digests(params.case_dir, params.image_id, params.search_id);
    (params.on_progress)(summary.done(), summary.files);
    if params.cancel.is_cancelled() {
        summary.status = "cancelled".to_string();
    }
    Ok(summary)
}

/// Store on the hits the MD5 the digest store already holds and return the files still to hash.
/// A cancelled lookup returns nothing more to hash.
fn reuse_stored_digests(
    params: &HitHashParams<'_>,
    sources: &[String],
    writer: &mut HitWriter,
    summary: &mut HitHashSummary,
) -> anyhow::Result<Vec<String>> {
    let mut pending = Vec::new();
    for chunk in sources.chunks(STORED_LOOKUP_CHUNK) {
        if params.cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let stored = facts_store::digests_load_nodes(params.case_dir, params.image_id, chunk)?;
        let mut known = Vec::new();
        for node_id in chunk {
            let digest = stored.get(node_id);
            match digest
                .and_then(|digest| digest.md5.as_ref())
                .filter(|md5| !md5.is_empty())
            {
                Some(md5) => {
                    let sha256 = digest
                        .and_then(|digest| digest.sha256.clone())
                        .unwrap_or_default();
                    known.push((node_id.clone(), md5.clone(), sha256));
                }
                None => pending.push(node_id.clone()),
            }
        }
        writer.set_source_hashes(&known)?;
        summary.reused += known.len() as u64;
    }
    Ok(pending)
}
