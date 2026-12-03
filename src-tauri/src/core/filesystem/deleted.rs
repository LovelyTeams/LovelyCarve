//! Node ids of deleted FAT and exFAT directory records.
//!
//! A record whose content was located carries its image ranges in the id, so
//! the file is read without its filesystem (see
//! [`crate::core::filesystem::image_runs`]).

use crate::core::filesystem::image_runs::total_length;
use crate::core::filesystem::tree::fs_tree::FsDataRun;

pub const DELETED_RUN_PREFIX: &str = "deleted:run:";

/// Most ranges an id carries. Ids go through IPC, indexes and links, so they
/// have to stay short.
pub const MAX_RUNS: usize = 128;

/// The id of the deleted record at byte `slot_offset` of directory `parent_id`;
/// the slot keeps records of the same name apart. `runs` hold the content of a
/// file of `size` bytes, and the id is readable when they hold all of it.
/// Directories have no runs.
pub fn record_id(
    filesystem: &str,
    partition_id: u8,
    parent_id: &str,
    slot_offset: u64,
    size: u64,
    runs: &[FsDataRun],
) -> String {
    let parent = hex::encode(parent_id);
    if size == 0 || total_length(runs) != size || runs.len() > MAX_RUNS {
        return format!("deleted:{filesystem}:part:{partition_id}:{parent}:{slot_offset}");
    }
    let ranges: String = runs
        .iter()
        .map(|run| format!(":{:#x}:{:#x}", run.physical_offset, run.length))
        .collect();
    format!("{DELETED_RUN_PREFIX}part:{partition_id}:{filesystem}:{parent}:{slot_offset}{ranges}")
}

/// The image ranges of a readable deleted record, in logical order.
pub fn parse_run_id(id: &str) -> Option<Vec<FsDataRun>> {
    let fields: Vec<&str> = id.strip_prefix(DELETED_RUN_PREFIX)?.split(':').collect();
    // The ranges close the id; no field before them starts with `0x`.
    let ranges = fields
        .iter()
        .rposition(|field| !field.starts_with("0x"))
        .map_or(0, |last| last + 1);
    let mut runs = Vec::new();
    let mut logical_offset = 0u64;
    for range in fields.get(ranges..)?.chunks(2) {
        let [physical_offset, length] = range else {
            return None;
        };
        let (physical_offset, length) = (parse_hex(physical_offset)?, parse_hex(length)?);
        runs.push(FsDataRun {
            logical_offset,
            physical_offset,
            length,
        });
        logical_offset = logical_offset.checked_add(length)?;
    }
    (!runs.is_empty()).then_some(runs)
}

fn parse_hex(value: &str) -> Option<u64> {
    u64::from_str_radix(value.strip_prefix("0x")?, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(logical_offset: u64, physical_offset: u64, length: u64) -> FsDataRun {
        FsDataRun {
            logical_offset,
            physical_offset,
            length,
        }
    }

    #[test]
    fn record_ids_carry_the_ranges_of_a_located_file() {
        let runs = vec![run(0, 0x5000, 0x400), run(0x400, 0x9000, 0x20)];
        let id = record_id("fat", 2, "part:2", 96, 0x420, &runs);
        assert_eq!(
            id,
            "deleted:run:part:2:fat:706172743a32:96:0x5000:0x400:0x9000:0x20"
        );
        assert_eq!(parse_run_id(&id), Some(runs));
        assert_eq!(
            parse_run_id("deleted:run:part:2:0x1000:0x2000"),
            Some(vec![run(0, 0x1000, 0x2000)])
        );
    }

    #[test]
    fn records_without_all_their_content_are_not_readable() {
        let unreadable = "deleted:exfat:part:2:706172743a32:96";
        let fragments: Vec<FsDataRun> = (0..=MAX_RUNS as u64)
            .map(|index| run(index * 512, index * 1024, 512))
            .collect();
        for (size, runs) in [
            (0x400, Vec::new()),
            (0x400, vec![run(0, 0x5000, 0x200)]),
            (0, Vec::new()),
            (fragments.len() as u64 * 512, fragments),
        ] {
            assert_eq!(record_id("exfat", 2, "part:2", 96, size, &runs), unreadable);
        }
        assert_eq!(parse_run_id(unreadable), None);
    }

    #[test]
    fn malformed_ranges_are_rejected() {
        for id in [
            "deleted:run:part:2:1000:2000",
            "deleted:run:part:2",
            "deleted:run:part:2:0x1000",
            "deleted:run:part:2:0x1000:0x200:0x3000",
            "deleted:run:part:2:0x1000:0xzz",
            "deleted:run:part:2:0x0:0xffffffffffffffff:0x0:0x1",
            "unalloc:part:2:0x1000:0x2000",
        ] {
            assert_eq!(parse_run_id(id), None, "{id}");
        }
    }
}
