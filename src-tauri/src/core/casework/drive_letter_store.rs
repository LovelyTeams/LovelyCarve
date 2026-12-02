//! Persist recovered drive-letter mappings in the ledger's `drive_letter` table.
//!
//! Recovering drive letters requires reading the SYSTEM hive and parsing `MountedDevices` through
//! [`crate::core::analysis::identify::win_drive_letters`]. Evidence is immutable, so cache nonempty
//! reports in the case ledger to avoid repeating the work. Empty results remain eligible for
//! detection, including locked BitLocker volumes that may be unlocked later. Without a case, parse
//! on demand within the session.

use std::path::Path;

use crate::core::analysis::identify::win_drive_letters::DriveLetterReport;
use crate::core::casework::case_ledger;
use crate::core::casework::case_ledger_evidence;
use crate::core::casework::case_paths;

/// Cached report, or `None` when there is no cache or the evidence item is absent.
pub fn load(case_dir: &Path, image_id: &str) -> anyhow::Result<Option<DriveLetterReport>> {
    let conn = case_ledger::open(&case_paths::ledger_path(case_dir))?;
    case_ledger_evidence::drive_letters(&conn, image_id)
}

/// Replace the cached report. An empty report clears the cache. Return `false` when the evidence
/// item is absent.
pub fn save(case_dir: &Path, image_id: &str, report: &DriveLetterReport) -> anyhow::Result<bool> {
    let conn = case_ledger::open(&case_paths::ledger_path(case_dir))?;
    let tx = case_ledger::write_transaction(&conn)?;
    let saved = case_ledger_evidence::replace_drive_letters(&tx, image_id, report)?;
    tx.commit()?;
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::analysis::identify::win_drive_letters::DriveLetterAssignment;
    use crate::core::casework::case_ledger::test_support;
    use crate::core::casework::case_ledger_evidence::test_support::add;

    fn report(letter: &str, ambiguous: bool) -> DriveLetterReport {
        DriveLetterReport {
            assignments: vec![DriveLetterAssignment {
                partition_id: 1,
                drive_letter: letter.to_string(),
            }],
            ambiguous,
        }
    }

    #[test]
    fn save_replaces_and_empty_clears() {
        let dir = tempfile::tempdir().expect("tempdir");
        add(&test_support::ledger(dir.path()), "img");
        assert!(load(dir.path(), "img").expect("load").is_none());
        assert!(save(dir.path(), "img", &report("C:", false)).expect("save"));
        assert!(save(dir.path(), "img", &report("D:", true)).expect("replace"));
        let loaded = load(dir.path(), "img").expect("load").expect("cached");
        assert_eq!(loaded.assignments.len(), 1);
        assert_eq!(loaded.assignments[0].drive_letter, "D:");
        assert!(loaded.ambiguous);
        let empty = DriveLetterReport {
            assignments: Vec::new(),
            ambiguous: false,
        };
        assert!(save(dir.path(), "img", &empty).expect("clear"));
        assert!(load(dir.path(), "img").expect("load").is_none());
        assert!(!save(dir.path(), "other", &report("C:", false)).expect("unknown"));
    }
}
