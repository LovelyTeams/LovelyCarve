//! Healing a case when it opens (idempotent; a clean case is a no-op):
//!
//! - `staging/` is emptied (what a crash left half built);
//! - evidence directories that belong to no evidence are removed;
//! - volume rows of the earlier two-file layout are deleted: this build
//!   serves none of them, so those volumes are walked again;
//! - volume records whose index file is gone, or is not an index this build
//!   reads, are deleted;
//! - files in a volume directory that no record names are reclaimed, and
//!   volume directories without a record are removed;
//! - derived evidence stores this build cannot read (the timeline, search
//!   results, file facts of an earlier format) are dropped, to be built
//!   again, and segment and hit files their manifest does not name are
//!   deleted.
//!
//! A step that fails only logs: healing must never keep a case from opening,
//! and what is left over is cleaned up the next time.

use std::collections::{HashMap, HashSet};

use super::{remove_file_quietly, CaseState};
use crate::core::casework::case_ledger;
use crate::core::casework::case_ledger_volumes::{self as ledger_volumes, VolumeRecord};
use crate::core::casework::case_paths;
use crate::core::catalog::volume_index;

pub(super) fn heal_case(case: &mut CaseState) {
    let staging = case_paths::staging_dir(&case.dir);
    if let Err(error) = case_paths::remove_dir_if_exists(&staging) {
        tracing::warn!("case: heal: clear staging {}: {error}", staging.display());
    }
    if let Err(error) = std::fs::create_dir_all(&staging) {
        tracing::warn!("case: heal: create staging {}: {error}", staging.display());
    }
    remove_orphan_evidence_dirs(case);
    repair_volume_records(case);
    collect_retired_volume_files(case);
    for record in &case.evidence {
        crate::core::timeline::timeline_store::heal(&case.dir, &record.uid);
        crate::core::search::global_search_store::heal(&case.dir, &record.uid);
        crate::core::casework::facts_store::heal(&case.dir, &record.uid);
    }
}

fn remove_orphan_evidence_dirs(case: &CaseState) {
    let live: HashSet<String> = case
        .evidence
        .iter()
        .map(|record| case_paths::path_segment(&record.uid, "evidence"))
        .collect();
    let Ok(entries) = std::fs::read_dir(case_paths::evidence_root(&case.dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !live.contains(&name) {
            tracing::info!("case: heal: removing orphan evidence directory {name}");
            if let Err(error) = case_paths::remove_dir_if_exists(&entry.path()) {
                tracing::warn!("case: heal: remove {}: {error}", entry.path().display());
            }
        }
    }
}

/// Why a record's index file cannot serve its volume, when it cannot. Only
/// the header and the section table are read.
fn unusable_index(case: &CaseState, record: &VolumeRecord) -> Option<String> {
    let path = case.index_path(record);
    if !path.is_file() {
        return Some("index file missing".to_string());
    }
    volume_index::open(&path)
        .err()
        .map(|error| format!("{error:#}"))
}

fn repair_volume_records(case: &mut CaseState) {
    let unusable: Vec<(String, String, String)> = case
        .volumes
        .iter()
        .filter_map(|record| {
            let reason = unusable_index(case, record)?;
            Some((record.image_id.clone(), record.volume_key.clone(), reason))
        })
        .collect();
    let repaired = case_ledger::write_transaction(&case.ledger).and_then(|tx| {
        match ledger_volumes::delete_unserved(&tx) {
            Ok(0) => {}
            Ok(count) => tracing::info!(
                "case: heal: dropped {count} volume records of the earlier snapshot layout"
            ),
            Err(error) => tracing::warn!("case: heal: drop earlier volume records: {error:#}"),
        }
        for (image_id, volume_key, reason) in &unusable {
            tracing::warn!("case: heal: dropping volume {image_id}/{volume_key}: {reason}");
            if let Err(error) = ledger_volumes::delete(&tx, image_id, volume_key) {
                tracing::warn!("case: heal: drop volume {image_id}/{volume_key}: {error:#}");
            }
        }
        tx.commit()
    });
    if let Err(error) = repaired {
        tracing::warn!("case: heal: repair volume records: {error}");
    }
    match ledger_volumes::list(&case.ledger) {
        Ok(volumes) => case.volumes = volumes,
        Err(error) => tracing::warn!("case: heal: reload volume records: {error:#}"),
    }
}

fn collect_retired_volume_files(case: &CaseState) {
    for record in &case.evidence {
        let volumes_dir = case_paths::volumes_dir(&case.dir, &record.uid);
        let Ok(entries) = std::fs::read_dir(&volumes_dir) else {
            continue;
        };
        let owned: HashMap<String, &VolumeRecord> = case
            .volumes
            .iter()
            .filter(|volume| volume.image_id == record.uid)
            .map(|volume| (case_paths::volume_segment(&volume.volume_key), volume))
            .collect();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(volume) = owned.get(&name) else {
                if let Err(error) = case_paths::remove_dir_if_exists(&entry.path()) {
                    tracing::warn!("case: heal: remove {}: {error}", entry.path().display());
                }
                continue;
            };
            let Ok(files) = std::fs::read_dir(entry.path()) else {
                continue;
            };
            for file in files.flatten() {
                if file.file_name().to_string_lossy() != volume.index_file.as_str() {
                    remove_file_quietly(&file.path(), "retired volume file");
                }
            }
        }
    }
}
