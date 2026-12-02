//! Persist source read-fault audits in the case ledger's `read_fault` table.
//!
//! Tolerant reads synthesize zeroes for unreadable sectors. The image records those ranges in
//! memory and this module merges them into the ledger across case sessions. Normalize and merge
//! ranges by offset.

use std::path::Path;

use crate::core::casework::case_ledger;
use crate::core::casework::case_ledger_evidence;
use crate::core::casework::case_paths;
use crate::core::evidence::image::{BadRegion, ReadFaultReport};

/// Persisted read-fault report for an evidence item.
pub fn load(case_dir: &Path, image_id: &str) -> anyhow::Result<ReadFaultReport> {
    let conn = case_ledger::open(&case_paths::ledger_path(case_dir))?;
    Ok(ReadFaultReport::from_regions(
        case_ledger_evidence::read_faults(&conn, image_id)?,
    ))
}

/// Merge newly observed ranges into the persisted report and return the combined result. For
/// evidence outside the case, return the merge without writing to the ledger.
pub fn merge_save(
    case_dir: &Path,
    image_id: &str,
    new_regions: Vec<BadRegion>,
) -> anyhow::Result<ReadFaultReport> {
    let conn = case_ledger::open(&case_paths::ledger_path(case_dir))?;
    let tx = case_ledger::write_transaction(&conn)?;
    let mut regions = case_ledger_evidence::read_faults(&tx, image_id)?;
    regions.extend(new_regions);
    let report = ReadFaultReport::from_regions(regions);
    case_ledger_evidence::replace_read_faults(&tx, image_id, &report.bad_regions)?;
    tx.commit()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::casework::case_ledger::test_support;
    use crate::core::casework::case_ledger_evidence::test_support::add;

    #[test]
    fn merge_save_round_trips_and_coalesces() {
        let dir = tempfile::tempdir().expect("tempdir");
        add(&test_support::ledger(dir.path()), "img");
        merge_save(
            dir.path(),
            "img",
            vec![BadRegion {
                offset: 0,
                len: 512,
            }],
        )
        .expect("first save");
        let report = merge_save(
            dir.path(),
            "img",
            vec![BadRegion {
                offset: 512,
                len: 512,
            }],
        )
        .expect("second save");
        assert_eq!(report.synthetic_bytes, 1024);
        assert_eq!(report.bad_regions.len(), 1);
        assert_eq!(load(dir.path(), "img").expect("load"), report);
    }
}
