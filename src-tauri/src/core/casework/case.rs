//! The active case: the ledger connection, a read cache of ledger rows, and
//! the publication and reclamation of volume files.
//!
//! A case is one directory (laid out in [`crate::core::casework::case_paths`]);
//! its identity and every registration live in the ledger `case.db`.
//! [`CaseState`] caches the ledger's evidence and volume records, and holds
//! the volume indexes whose file could not be written. One case is active at
//! a time (`AppState::active_case`).
//!
//! Life cycle: [`create_case`] makes the directory, takes the process lock
//! and creates the ledger; [`open_case`] takes the lock, checks the ledger,
//! loads the cache and heals the case (`case_heal.rs`: empties `staging/`,
//! removes directories that belong to no evidence, drops volume records this
//! build cannot serve or whose file is gone, reclaims volume files no record
//! names); [`CaseState::close`] journals and then releases the connection and
//! the lock; [`remove_case`] deletes the case's own files only and leaves
//! everything else in the directory as it is.
//!
//! Every change to a case (creation, opening and closing, renaming, locking,
//! adding and removing evidence) commits in the same ledger transaction as
//! its audit record (`core::casework::case_journal`). The wire types are in
//! `case_types.rs`.

mod evidence;
mod volumes;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use rusqlite::Connection;

use crate::core::casework::case_journal::{self, Event};
use crate::core::casework::case_ledger::{self, CaseProfile};
use crate::core::casework::case_ledger_evidence::{
    self as ledger_evidence, EvidenceRecord, Registration,
};
use crate::core::casework::case_ledger_volumes::{
    self as ledger_volumes, PublishOutcome, VolumePublication, VolumeRecord,
};
use crate::core::casework::case_lock::CaseLock;
use crate::core::casework::case_paths;
use crate::core::catalog::volume_index::VolumeIndex;
use crate::core::common::error::Failure;
use crate::core::common::ids::VolumeRef;

#[path = "case_guard.rs"]
mod guard;
#[path = "case_types.rs"]
mod types;

pub use guard::{CaseLocked, LockedEdit};
use types::{evidence_ref_from_record, source_format_name};
pub use types::{
    memory_snapshot_ref, snapshot_ref, CaseInfo, CreateCaseOptions, EvidenceRef,
    EvidenceRegistration, EvidenceRemovalCleanup, SnapshotInfo, SnapshotRef, VolumePublish,
};

/// The active case.
pub struct CaseState {
    pub dir: PathBuf,
    ledger: Connection,
    profile: CaseProfile,
    evidence: Vec<EvidenceRecord>,
    volumes: Vec<VolumeRecord>,
    /// Indexes whose file could not be written, by evidence and volume
    /// (`case/volumes.rs`).
    memory_indexes: HashMap<VolumeRef, Arc<VolumeIndex>>,
    _lock: CaseLock,
}

impl std::fmt::Debug for CaseState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CaseState")
            .field("dir", &self.dir)
            .field("case_number", &self.profile.case_number)
            .field("name", &self.profile.name)
            .field("evidence", &self.evidence.len())
            .field("volumes", &self.volumes.len())
            .field("memory_indexes", &self.memory_indexes.len())
            .finish_non_exhaustive()
    }
}

/// Default case number, `LC-YYYYMMDD-xxxxxx`.
fn default_case_number() -> String {
    let date = chrono::Utc::now().format("%Y%m%d");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("LC-{date}-{}", &suffix[..6])
}

/// Detect a legacy `.carve` case to report clearly that it cannot be opened.
fn has_legacy_case(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "carve")
        })
    })
}

fn remove_file_quietly(path: &Path, label: &str) {
    match case_paths::remove_database_files(path) {
        Ok(()) => {}
        Err(error) => tracing::debug!("case: remove {label} {} deferred: {error}", path.display()),
    }
}

impl CaseState {
    pub fn ledger_path(&self) -> PathBuf {
        case_paths::ledger_path(&self.dir)
    }

    pub fn profile(&self) -> &CaseProfile {
        &self.profile
    }

    pub fn is_locked(&self) -> bool {
        self.profile.locked
    }

    /// Refuses `edit` while the case is locked. The case's own mutators call
    /// it; commands call it before work whose side effects precede the
    /// mutator.
    pub fn ensure_unlocked(&self, edit: LockedEdit) -> Result<(), CaseLocked> {
        if self.profile.locked {
            Err(CaseLocked { edit })
        } else {
            Ok(())
        }
    }

    pub fn info(&self) -> CaseInfo {
        CaseInfo {
            id: self.profile.case_uid.clone(),
            case_number: self.profile.case_number.clone(),
            name: self.profile.name.clone(),
            dir: self.dir.display().to_string(),
            examiner: self.profile.examiner.clone(),
            description: self.profile.description.clone(),
            locked: self.profile.locked,
            schema_version: case_ledger::SCHEMA_VERSION,
            created_at: self.profile.created_at.clone(),
            updated_at: self.profile.updated_at.clone(),
            evidence: self.evidence_refs(),
            snapshots: self.snapshot_refs(),
        }
    }

    /// Run `change` and append its audit event in one ledger write transaction. Refresh the cached
    /// case profile after commit.
    fn journaled<T>(
        &mut self,
        event: Event<'_>,
        change: impl FnOnce(&rusqlite::Transaction<'_>) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let tx = case_ledger::write_transaction(&self.ledger)?;
        let value = change(&tx)?;
        case_journal::append(&tx, &self.profile.case_uid, event)?;
        tx.commit()?;
        self.profile = case_ledger::load_profile(&self.ledger)?;
        Ok(value)
    }

    /// Appends one task event to the audit chain when `image_id` is evidence
    /// of this case. Returns whether it was recorded.
    pub fn journal_task_event(
        &self,
        action: &str,
        image_id: &str,
        detail: &str,
    ) -> anyhow::Result<bool> {
        if !self.has_evidence(image_id) {
            return Ok(false);
        }
        let tx = case_ledger::write_transaction(&self.ledger)?;
        case_journal::append(
            &tx,
            &self.profile.case_uid,
            Event {
                action,
                evidence: Some(image_id),
                detail,
            },
        )?;
        tx.commit()?;
        Ok(true)
    }

    // ----- profile & settings ----------------------------------------------

    /// A locked case rejects the edits listed in [`LockedEdit`].
    pub fn set_locked(&mut self, locked: bool) -> anyhow::Result<()> {
        if self.profile.locked == locked {
            return Ok(());
        }
        let action = if locked { "case.lock" } else { "case.unlock" };
        self.journaled(
            Event {
                action,
                evidence: None,
                detail: "",
            },
            |tx| case_ledger::set_locked(tx, locked),
        )
    }

    pub fn rename(&mut self, name: &str) -> anyhow::Result<()> {
        self.ensure_unlocked(LockedEdit::Rename)?;
        let name = name.trim();
        if name.is_empty() {
            anyhow::bail!("case name must not be empty");
        }
        let detail = serde_json::json!({ "from": self.profile.name, "to": name }).to_string();
        self.journaled(
            Event {
                action: "case.rename",
                evidence: None,
                detail: &detail,
            },
            |tx| case_ledger::set_name(tx, name),
        )
    }

    /// Close the case by writing an audit event, checkpointing the ledger WAL, and releasing the
    /// database connection and process lock.
    pub fn close(mut self) {
        let name = self.profile.name.clone();
        if let Err(error) = self.journaled(
            Event {
                action: "case.close",
                evidence: None,
                detail: &name,
            },
            |_| Ok(()),
        ) {
            tracing::warn!("case: journal close: {error:#}");
        }
        if let Err(error) = self
            .ledger
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        {
            tracing::warn!("case: checkpoint {} on close: {error}", self.dir.display());
        }
        tracing::info!("case: closed {}", self.dir.display());
    }
}

/// Create a case in `dir`. Reject a directory that already contains a case, including a legacy
/// `.carve` case.
pub fn create_case(dir: &Path, options: CreateCaseOptions) -> anyhow::Result<CaseState> {
    let name = options.name.trim();
    if name.is_empty() {
        anyhow::bail!("case name must not be empty");
    }
    std::fs::create_dir_all(dir)?;
    let ledger_path = case_paths::ledger_path(dir);
    if ledger_path.exists() {
        anyhow::bail!(Failure::invalid_input(format!(
            "directory already contains a case: {}",
            dir.display()
        )));
    }
    if has_legacy_case(dir) {
        anyhow::bail!(
            "directory holds a case from an older LovelyCarve layout, which this build no \
             longer supports; choose an empty directory"
        );
    }
    let lock = CaseLock::acquire(dir)?;
    for directory in [case_paths::staging_dir(dir), case_paths::evidence_root(dir)] {
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create {}", directory.display()))?;
    }
    let now = case_ledger::now();
    let profile = CaseProfile {
        case_uid: uuid::Uuid::new_v4().to_string(),
        case_number: options
            .case_number
            .map(|number| number.trim().to_string())
            .filter(|number| !number.is_empty())
            .unwrap_or_else(default_case_number),
        name: name.to_string(),
        examiner: options
            .examiner
            .map(|examiner| examiner.trim().to_string())
            .filter(|examiner| !examiner.is_empty())
            .unwrap_or_else(case_journal::current_actor),
        description: options.description.unwrap_or_default(),
        locked: false,
        created_at: now.clone(),
        updated_at: now,
    };
    let ledger = case_ledger::create(&ledger_path, &profile)?;
    let mut case = CaseState {
        dir: dir.to_path_buf(),
        ledger,
        profile,
        evidence: Vec::new(),
        volumes: Vec::new(),
        memory_indexes: HashMap::new(),
        _lock: lock,
    };
    let detail = serde_json::json!({
        "caseNumber": case.profile.case_number,
        "name": case.profile.name,
        "examiner": case.profile.examiner,
    })
    .to_string();
    case.journaled(
        Event {
            action: "case.create",
            evidence: None,
            detail: &detail,
        },
        |_| Ok(()),
    )?;
    tracing::info!("case: created {}", dir.display());
    Ok(case)
}

/// Opens the case in `dir`.
pub fn open_case(dir: &Path) -> anyhow::Result<CaseState> {
    let ledger_path = case_paths::ledger_path(dir);
    if !ledger_path.is_file() {
        if has_legacy_case(dir) {
            anyhow::bail!(
                "{} holds a case from an older LovelyCarve layout, which this build no longer \
                 supports; create a new case",
                dir.display()
            );
        }
        anyhow::bail!("no LovelyCarve case (case.db) in {}", dir.display());
    }
    let lock = CaseLock::acquire(dir)?;
    let ledger = case_ledger::open(&ledger_path)?;
    let profile = case_ledger::load_profile(&ledger)?;
    let evidence = ledger_evidence::list(&ledger)?;
    let volumes = ledger_volumes::list(&ledger)?;
    let mut case = CaseState {
        dir: dir.to_path_buf(),
        ledger,
        profile,
        evidence,
        volumes,
        memory_indexes: HashMap::new(),
        _lock: lock,
    };
    heal::heal_case(&mut case);
    let name = case.profile.name.clone();
    case.journaled(
        Event {
            action: "case.open",
            evidence: None,
            detail: &name,
        },
        |_| Ok(()),
    )?;
    tracing::info!("case: opened {}", dir.display());
    Ok(case)
}

/// Delete case-owned files only: the ledger, lock, evidence directory, and staging directory.
/// Remove the case directory itself if it is now empty. Fail if another process has the case open.
pub fn remove_case(dir: &Path) -> anyhow::Result<()> {
    let ledger_path = case_paths::ledger_path(dir);
    if !ledger_path.is_file() {
        anyhow::bail!("no LovelyCarve case (case.db) in {}", dir.display());
    }
    // Check that no process holds the lock. Close its handle before deleting the lock file on
    // Windows.
    drop(CaseLock::acquire(dir)?);
    for directory in [case_paths::evidence_root(dir), case_paths::staging_dir(dir)] {
        case_paths::remove_dir_if_exists(&directory)
            .with_context(|| format!("remove {}", directory.display()))?;
    }
    case_paths::remove_database_files(&ledger_path)
        .with_context(|| format!("remove {}", ledger_path.display()))?;
    case_paths::remove_database_files(&case_paths::lock_path(dir))
        .with_context(|| format!("remove case lock in {}", dir.display()))?;
    match std::fs::remove_dir(dir) {
        Ok(()) => {}
        Err(error) => tracing::info!(
            "case: kept directory {} after removing the case: {error}",
            dir.display()
        ),
    }
    tracing::info!("case: removed case in {}", dir.display());
    Ok(())
}

/// Read an unlocked copy of the case profile for the case list.
pub fn peek_case(dir: &Path) -> anyhow::Result<CaseProfile> {
    let ledger = case_ledger::open(&case_paths::ledger_path(dir))?;
    case_ledger::load_profile(&ledger)
}

/// Comparison key for evidence paths. Windows paths are case-insensitive and accept both
/// separators, so `D:\a.E01` and `d:/a.e01` identify one source. Use this key for the `image_load`
/// single-flight lock, runtime ID reuse, case evidence lookup, and ledger `path_key` so concurrent
/// loads cannot create duplicate IDs.
pub use crate::core::common::evidence_path::evidence_path_key;

#[path = "case_heal.rs"]
mod heal;

/// Cases for tests: a new case, registered evidence, volumes published with
/// a real index.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use tokio_util::sync::CancellationToken;

    use super::{create_case, CaseState, CreateCaseOptions, EvidenceRef, VolumePublish};
    use crate::core::casework::case_ledger_volumes::VolumePublication;
    use crate::core::catalog::snapshot::volume_snapshot::SnapshotEntry;
    use crate::core::catalog::volume_index::{self, IndexSource};
    use crate::core::evidence::image::ImageFormat;
    use crate::core::filesystem::evidence_session::EvidenceSession;

    /// A new case in `dir` with the evidence `image_id` registered.
    pub(crate) fn case_with_evidence(dir: &Path, image_id: &str) -> CaseState {
        let mut case = create_case(
            dir,
            CreateCaseOptions {
                name: "test".to_string(),
                ..CreateCaseOptions::default()
            },
        )
        .expect("create case");
        case.register_evidence(&EvidenceRef {
            image_id: image_id.to_string(),
            path: format!("/evidence/{image_id}.E01"),
            source_format: ImageFormat::Ewf,
            size_bytes: 1,
            added_at: "2026-01-01T00:00:00.000Z".to_string(),
            platform: None,
            manual_platform: None,
            evidence_type: None,
            parent_image_id: None,
        })
        .expect("register evidence");
        case
    }

    /// Publishes the index of `entries` as the walk of `volume_key` that
    /// started at `built_at`; returns the index path.
    pub(crate) fn publish_volume(
        case: &mut CaseState,
        image_id: &str,
        volume_key: &str,
        built_at: &str,
        entries: &[SnapshotEntry],
    ) -> PathBuf {
        let source = IndexSource {
            image_id,
            volume_key,
            vol_id: 0,
            built_at,
            fingerprint: "fp",
            truncated: false,
        };
        let built =
            volume_index::index_entries(entries.iter().cloned(), &source, 1).expect("lay out");
        publish(case, &source, &built, 1)
    }

    /// Walks `volume_key` of `image` and publishes its index, as evidence that
    /// joins a case does; returns the index path.
    pub(crate) fn publish_walk(
        case: &mut CaseState,
        image_id: &str,
        image: &Arc<EvidenceSession>,
        volume_key: &str,
    ) -> PathBuf {
        let source = IndexSource {
            image_id,
            volume_key,
            vol_id: 0,
            built_at: "2026-01-01T00:00:00.000Z",
            fingerprint: "fp",
            truncated: false,
        };
        let walked = volume_index::walk_volume_index(
            image,
            &source,
            10_000,
            &CancellationToken::new(),
            &mut |_| {},
            &mut |_| {},
        )
        .expect("walk volume");
        publish(case, &source, &walked.built, walked.source_volume_size)
    }

    fn publish(
        case: &mut CaseState,
        source: &IndexSource<'_>,
        built: &volume_index::BuiltIndex,
        source_size: u64,
    ) -> PathBuf {
        let staged = volume_index::staged_index_path(&case.staging_dir(), source.volume_key);
        volume_index::write_verified(built, &staged).expect("write index");
        let published = case
            .publish_volume(
                &staged,
                VolumePublication {
                    image_id: source.image_id.to_string(),
                    volume_key: source.volume_key.to_string(),
                    vol_id: source.vol_id,
                    source_size,
                    fingerprint: source.fingerprint.to_string(),
                    index_file: String::new(),
                    built_at: source.built_at.to_string(),
                    entry_count: built.row_count(),
                    truncated: source.truncated,
                },
            )
            .expect("publish volume");
        let VolumePublish::Published(record) = published else {
            panic!("the volume publishes");
        };
        case.index_path(&record)
    }
}

#[cfg(test)]
#[path = "case_tests.rs"]
mod tests;
