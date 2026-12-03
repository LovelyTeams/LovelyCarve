//! The layout of a case directory: every file and directory name inside a
//! case is defined here and nowhere else.
//!
//! ```text
//! <case directory>/
//!   case.db                    the ledger (core::casework::case_ledger): identity, evidence,
//!                              volume publications, tasks, tags, audit
//!   case.lock                  the process lock (core::casework::case_lock)
//!   staging/                   indexes being built; emptied when the case opens
//!   evidence/<uid>/            one directory per evidence, uid = its image id; removed with it
//!     facts.db                 file hashes and type identification (core::casework::facts_store)
//!     records.db               plugin runs and typed records (core::analysis::results::record_store)
//!     analysis.db              plugin results of earlier versions, read-only
//!                              (core::analysis::results::legacy_store)
//!     timeline.db              which timeline segments are current, and the last build
//!                              (core::timeline::timeline_store)
//!     timeline/segment-<token>.lct
//!                              timeline segments: the file and journal events, and one per
//!                              plugin run, never modified once published
//!     search.db                global search runs, their hit chunks and source digests
//!                              (core::search::global_search_store)
//!     search/hits-<token>.lch  hit chunks of the searches, never modified once published
//!     cache/                   caches that may be deleted at any time (Docker container source
//!                              mappings, expanded ZIP backup listings, ...)
//!     volumes/<volume>/        one directory per volume
//!       index-<token>.lcx      the volume index: the rows of one walk, never modified
//!                              once published (core::catalog::volume_index)
//! ```
//!
//! Databases are split by writer, not by subject: under WAL, SQLite readers
//! and writers do not block each other, so contention only arises between two
//! writers of one file. The ledger takes millisecond transactions only. Data
//! that grows with the number of files lives under the evidence directory,
//! where every database has one kind of writer. Bulk derived lists are not
//! databases at all: a volume index, a timeline segment and a hit chunk are
//! laid out in memory, written to `staging/` as one columnar file and
//! published whole, read-only from then on; a small database names the files
//! that are current.

use std::path::{Path, PathBuf};

/// Case ledger file name.
pub const LEDGER_FILE: &str = "case.db";
/// Process lock file name.
pub const LOCK_FILE: &str = "case.lock";
/// Directory for intermediate build artifacts.
pub const STAGING_DIR: &str = "staging";
/// Parent directory for evidence item directories.
pub const EVIDENCE_DIR: &str = "evidence";
/// Volume directory inside an evidence item.
pub const VOLUMES_DIR: &str = "volumes";
/// Disposable cache directory inside an evidence item.
pub const CACHE_DIR: &str = "cache";

/// Prefix and extension of a volume index file (`index-<token>.lcx`).
pub const INDEX_PREFIX: &str = "index-";
pub const INDEX_EXTENSION: &str = volume_index::FILE_EXTENSION;
/// Timeline segment directory inside an evidence item.
pub const TIMELINE_DIR: &str = "timeline";
/// Search hit chunk directory inside an evidence item.
pub const SEARCH_DIR: &str = "search";

/// Maximum length of a volume directory name. Truncate long volume keys, such as Docker roots, and
/// append a hash to bound the full path length.
const VOLUME_SEGMENT_MAX: usize = 32;

/// Databases under the evidence directory, partitioned by writer. Each database has one type of
/// writer.
///
/// | Database | Writer | Write pattern |
/// |---|---|---|
/// | `facts.db` | Hash and type identification commands | Batch upserts in short transactions |
/// | `records.db` | Running plugin tasks | Batch inserts, followed by one conditional publication |
/// | `analysis.db` | Legacy results are read-only | Delete runs when their tasks are removed |
/// | `timeline.db` | Rebuild tasks and plugin completion hooks | One transaction per published segment |
/// | `search.db` | Running global searches | One transaction per published hit chunk |
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EvidenceDb {
    Facts,
    Records,
    Analysis,
    Timeline,
    Search,
}

impl EvidenceDb {
    pub const ALL: [Self; 5] = [
        Self::Facts,
        Self::Records,
        Self::Analysis,
        Self::Timeline,
        Self::Search,
    ];

    pub fn file_name(self) -> &'static str {
        match self {
            Self::Facts => "facts.db",
            Self::Records => "records.db",
            Self::Analysis => "analysis.db",
            Self::Timeline => "timeline.db",
            Self::Search => "search.db",
        }
    }
}

/// Make a safe directory name. Keep ASCII letters, digits, `-`, `_`, and `.`. Replace `:` with `-`
/// and other characters with `_`.
pub fn path_segment(raw: &str, empty_fallback: &str) -> String {
    let mut segment = String::with_capacity(raw.len());
    for character in raw.chars() {
        match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => segment.push(character),
            ':' => segment.push('-'),
            _ => segment.push('_'),
        }
    }
    let segment = segment.trim_matches(['.', '-']);
    if segment.is_empty() {
        empty_fallback.to_string()
    } else {
        segment.to_string()
    }
}

/// Map volume keys to directory names, for example `part:1` to `part-1` and `lvm:2:0` to `lvm-2-0`.
/// For long keys, truncate and append eight hex digits of a hash to distinguish directories.
pub fn volume_segment(volume_key: &str) -> String {
    let segment = path_segment(volume_key, "root");
    if segment.len() <= VOLUME_SEGMENT_MAX {
        return segment;
    }
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(volume_key.as_bytes()));
    let keep = VOLUME_SEGMENT_MAX - 9;
    format!("{}-{}", &segment[..keep], &digest[..8])
}

pub fn ledger_path(case_dir: &Path) -> PathBuf {
    case_dir.join(LEDGER_FILE)
}

pub fn lock_path(case_dir: &Path) -> PathBuf {
    case_dir.join(LOCK_FILE)
}

pub fn staging_dir(case_dir: &Path) -> PathBuf {
    case_dir.join(STAGING_DIR)
}

pub fn evidence_root(case_dir: &Path) -> PathBuf {
    case_dir.join(EVIDENCE_DIR)
}

/// Evidence directory `evidence/<uid>`.
pub fn evidence_dir(case_dir: &Path, image_id: &str) -> PathBuf {
    evidence_root(case_dir).join(path_segment(image_id, "evidence"))
}

pub fn evidence_db_path(case_dir: &Path, image_id: &str, db: EvidenceDb) -> PathBuf {
    evidence_dir(case_dir, image_id).join(db.file_name())
}

pub fn cache_dir(case_dir: &Path, image_id: &str) -> PathBuf {
    evidence_dir(case_dir, image_id).join(CACHE_DIR)
}

pub fn volumes_dir(case_dir: &Path, image_id: &str) -> PathBuf {
    evidence_dir(case_dir, image_id).join(VOLUMES_DIR)
}

/// Volume directory `evidence/<uid>/volumes/<volume-name>`.
pub fn volume_dir(case_dir: &Path, image_id: &str, volume_key: &str) -> PathBuf {
    volumes_dir(case_dir, image_id).join(volume_segment(volume_key))
}

/// Timeline segment directory `evidence/<uid>/timeline`.
pub fn timeline_dir(case_dir: &Path, image_id: &str) -> PathBuf {
    evidence_dir(case_dir, image_id).join(TIMELINE_DIR)
}

/// Search hit chunk directory `evidence/<uid>/search`.
pub fn search_dir(case_dir: &Path, image_id: &str) -> PathBuf {
    evidence_dir(case_dir, image_id).join(SEARCH_DIR)
}

/// `segment-<token>.lct`.
pub fn timeline_file_name(token: &str) -> String {
    format!("segment-{token}.{}", case_columns::timeline::FILE_EXTENSION)
}

/// `hits-<token>.lch`.
pub fn hit_file_name(token: &str) -> String {
    format!("hits-{token}.{}", case_columns::hits::FILE_EXTENSION)
}

/// Random eight-digit hex token for one build's file names.
pub fn new_token() -> String {
    let token = uuid::Uuid::new_v4().simple().to_string();
    token[..8].to_string()
}

pub fn index_file_name(token: &str) -> String {
    format!("{INDEX_PREFIX}{token}.{INDEX_EXTENSION}")
}

/// Remove a file and its SQLite `-wal`, `-shm`, and `-journal` sidecars. Ignore missing files and
/// return the first other error. Windows refuses to remove open files, so the caller decides
/// whether to defer cleanup.
pub fn remove_database_files(path: &Path) -> std::io::Result<()> {
    let mut first_error = None;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut candidate = path.as_os_str().to_owned();
        candidate.push(suffix);
        match std::fs::remove_file(PathBuf::from(candidate)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Delete a directory tree. A missing directory counts as success.
pub fn remove_dir_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_paths_are_stable() {
        let case_dir = Path::new("/case");
        assert_eq!(ledger_path(case_dir), PathBuf::from("/case/case.db"));
        assert_eq!(lock_path(case_dir), PathBuf::from("/case/case.lock"));
        assert_eq!(
            evidence_db_path(case_dir, "img-1", EvidenceDb::Search),
            PathBuf::from("/case/evidence/img-1/search.db")
        );
        assert_eq!(
            volume_dir(case_dir, "img-1", "lvm:2:0"),
            PathBuf::from("/case/evidence/img-1/volumes/lvm-2-0")
        );
        assert_eq!(
            cache_dir(case_dir, "img-1"),
            PathBuf::from("/case/evidence/img-1/cache")
        );
    }

    #[test]
    fn segments_never_escape_their_directory() {
        assert_eq!(path_segment("../../etc", "x"), "_.._etc");
        assert_eq!(path_segment("..", "fallback"), "fallback");
        assert_eq!(path_segment("a/b\\c", "x"), "a_b_c");
        assert_eq!(volume_segment("root"), "root");
        assert_eq!(volume_segment("part:12"), "part-12");
    }

    #[test]
    fn long_volume_keys_are_bounded_and_distinct() {
        let first = format!("host-docker:{}:", "a".repeat(64));
        let second = format!("host-docker:{}:", "b".repeat(64));
        let first_segment = volume_segment(&first);
        assert_eq!(first_segment.len(), VOLUME_SEGMENT_MAX);
        assert_ne!(first_segment, volume_segment(&second));
        assert_eq!(first_segment, volume_segment(&first));
    }

    #[test]
    fn generated_file_names_carry_the_token() {
        let token = new_token();
        assert_eq!(token.len(), 8);
        assert_eq!(index_file_name("ab12cd34"), "index-ab12cd34.lcx");
    }
}
