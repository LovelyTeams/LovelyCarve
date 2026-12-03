//! Locates the content of deleted files.
//!
//! Deleting a file frees its clusters and clears the links between them; what
//! stays is the directory record with the size and the start cluster. The file
//! is put together again from that start through the clusters that are free
//! now, around the ones live files own.
//!
//! Windows also clears the high half of the start cluster when it deletes a
//! FAT32 record, so on a volume of more than 65536 clusters the file can start
//! at every cluster with the recorded low half. The bytes found there decide.

use std::ops::Range;

use anyhow::Result;

use super::{FatGeom, FatTable, RecoveredEntry};
use crate::core::filesystem::deleted::MAX_RUNS;
use crate::core::filesystem::tree::fs_tree::FsDataRun;

/// Possible starts read per directory listing. Files after that are placed by
/// distance alone.
const MAX_PROBES: usize = 1024;
const PROBE_LENGTH: usize = 512;

/// A place the content of a deleted file can be in.
struct Candidate {
    start: u32,
    runs: Vec<FsDataRun>,
}

/// Sets the start cluster and the runs of the deleted files that can be
/// located and leaves the other entries alone. `directory_cluster` is the start
/// of the directory they are from; `read` fills a buffer from a logical offset
/// of the file in some runs.
pub fn reassemble(
    entries: &mut [RecoveredEntry],
    geom: &FatGeom,
    fat: &FatTable,
    directory_cluster: u32,
    mut read: impl FnMut(&[FsDataRun], u64, &mut [u8]) -> Result<usize>,
) {
    let mut probes = MAX_PROBES;
    // Files written one after another lie one behind the other, so the start
    // nearest to the end of the file before is the likeliest.
    let mut neighbour = directory_cluster;
    for entry in entries {
        if let Some(cluster) = entry.preceding_end {
            neighbour = cluster;
        }
        let (recorded, size) = (entry.first_cluster, entry.size);
        if entry.is_directory || size == 0 || recorded < 2 {
            continue;
        }
        let free = free_ranges(fat);
        let high_half_lost = geom.is_fat32 && recorded >> 16 == 0;
        let step = if high_half_lost { 1 << 16 } else { usize::MAX };
        let mut candidates: Vec<Candidate> = (recorded..fat.entries.len() as u32)
            .step_by(step)
            .filter_map(|start| {
                let runs = free_runs(free, geom, start, size)?;
                Some(Candidate { start, runs })
            })
            .collect();
        candidates.extend(live_runs(fat, geom, recorded, size).map(|runs| Candidate {
            start: recorded,
            runs,
        }));
        candidates.sort_by_key(|candidate| candidate.start.abs_diff(neighbour));
        let chosen = choose(&entry.name, &candidates, &mut probes, &mut read);
        if let Some(Candidate { start, runs }) = candidates.into_iter().nth(chosen) {
            neighbour = geom.cluster_behind(start, size);
            entry.first_cluster = start;
            entry.runs = runs;
        }
    }
}

/// The free clusters of the volume, ascending.
fn free_ranges(fat: &FatTable) -> &[Range<u32>] {
    fat.free.get_or_init(|| {
        let mut ranges: Vec<Range<u32>> = Vec::new();
        for cluster in (2..fat.entries.len() as u32).filter(|cluster| fat.is_free(*cluster)) {
            match ranges.last_mut() {
                Some(range) if range.end == cluster => range.end += 1,
                _ => ranges.push(cluster..cluster + 1),
            }
        }
        ranges
    })
}

/// The first free clusters from `start` on that hold `size` bytes. `None` when
/// `start` itself is taken, too little is free behind it, or the file would be
/// in more than [`MAX_RUNS`] pieces.
fn free_runs(free: &[Range<u32>], geom: &FatGeom, start: u32, size: u64) -> Option<Vec<FsDataRun>> {
    let ranges = free.get(free.partition_point(|range| range.end <= start)..)?;
    if !ranges.first()?.contains(&start) {
        return None;
    }
    let mut runs = Vec::new();
    let mut logical_offset = 0;
    for range in ranges.iter().take(MAX_RUNS) {
        let cluster = range.start.max(start);
        let free_bytes = u64::from(range.end - cluster) * geom.cluster_size();
        let length = free_bytes.min(size - logical_offset);
        runs.push(FsDataRun {
            logical_offset,
            physical_offset: geom.cluster_offset(cluster),
            length,
        });
        logical_offset += length;
        if logical_offset == size {
            return Some(runs);
        }
    }
    None
}

/// The clusters still linked from `start` when a file of `size` bytes takes
/// exactly as many. Renaming or moving a file leaves such a record behind: it is
/// marked deleted, but the content lives on under the new name.
fn live_runs(fat: &FatTable, geom: &FatGeom, start: u32, size: u64) -> Option<Vec<FsDataRun>> {
    if fat.next_cluster(start - 1) == start {
        return None; // in the middle of another file
    }
    let mut runs: Vec<FsDataRun> = Vec::new();
    let mut logical_offset = 0;
    let mut cluster = start;
    while cluster >= 2 && (cluster as usize) < fat.entries.len() {
        let physical_offset = geom.cluster_offset(cluster);
        let length = geom.cluster_size().min(size - logical_offset);
        let pieces = runs.len();
        match runs.last_mut() {
            Some(run) if run.physical_offset + run.length == physical_offset => {
                run.length += length;
            }
            _ if pieces == MAX_RUNS => return None,
            _ => runs.push(FsDataRun {
                logical_offset,
                physical_offset,
                length,
            }),
        }
        logical_offset += length;
        let ends = fat.is_end_of_chain(cluster);
        if ends || logical_offset == size {
            return (ends && logical_offset == size).then_some(runs);
        }
        cluster = fat.next_cluster(cluster);
    }
    None
}

/// The index of the candidate that is the file called `name`: the first one
/// that starts like a file of its type, else the first one that holds data at
/// all. Nothing is read when there is no choice.
fn choose(
    name: &str,
    candidates: &[Candidate],
    probes: &mut usize,
    read: &mut impl FnMut(&[FsDataRun], u64, &mut [u8]) -> Result<usize>,
) -> usize {
    if candidates.len() < 2 {
        return 0;
    }
    let extension = name
        .rsplit_once('.')
        .map_or(String::new(), |(_, extension)| extension.to_lowercase());
    let (offset, signatures) = signatures(&extension);
    let mut with_data = None;
    for (index, candidate) in candidates.iter().enumerate().take(*probes) {
        *probes -= 1;
        let mut buffer = [0; PROBE_LENGTH];
        let bytes = match read(&candidate.runs, offset, &mut buffer) {
            Ok(length) => &buffer[..length],
            Err(error) => {
                tracing::debug!("cannot read cluster {}: {error:#}", candidate.start);
                continue;
            }
        };
        // Space that was never written, or flash that was erased.
        if [0x00, 0xff]
            .iter()
            .any(|fill| bytes.iter().all(|byte| byte == fill))
        {
            continue;
        }
        let fits = match extension.as_str() {
            "txt" | "csv" | "log" | "ini" | "json" | "xml" | "html" | "htm" | "md" | "sql" => {
                is_text(bytes)
            }
            _ => {
                signatures.is_empty()
                    || signatures
                        .iter()
                        .any(|signature| bytes.starts_with(signature))
            }
        };
        if fits {
            return index;
        }
        with_data.get_or_insert(index);
    }
    with_data.unwrap_or(0)
}

/// The bytes files with this extension start with and their offset in the
/// file. Empty for types without a fixed start.
fn signatures(extension: &str) -> (u64, &'static [&'static [u8]]) {
    match extension {
        "jpg" | "jpeg" => (0, &[b"\xff\xd8\xff"]),
        "png" => (0, &[b"\x89PNG\r\n\x1a\n"]),
        "gif" => (0, &[b"GIF8"]),
        "bmp" => (0, &[b"BM"]),
        "tif" | "tiff" | "dng" | "nef" | "cr2" | "arw" => (0, &[b"II*\0", b"MM\0*"]),
        "psd" => (0, &[b"8BPS"]),
        "mp4" | "m4v" | "mov" | "m4a" | "3gp" | "heic" | "avif" => {
            (4, &[b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip"])
        }
        "avi" | "wav" | "webp" => (0, &[b"RIFF"]),
        "mkv" | "webm" => (0, &[b"\x1a\x45\xdf\xa3"]),
        "wmv" | "wma" => (0, &[b"\x30\x26\xb2\x75"]),
        "flv" => (0, &[b"FLV"]),
        "mpg" | "mpeg" | "vob" => (0, &[b"\0\0\x01"]),
        "mp3" => (
            0,
            &[b"ID3", b"\xff\xfb", b"\xff\xfa", b"\xff\xf3", b"\xff\xf2"],
        ),
        "flac" => (0, &[b"fLaC"]),
        "ogg" => (0, &[b"OggS"]),
        "amr" => (0, &[b"#!AMR"]),
        "pdf" => (0, &[b"%PDF"]),
        "doc" | "xls" | "ppt" => (0, &[b"\xd0\xcf\x11\xe0"]),
        // With a password an Office document is a compound file instead of a ZIP.
        "docx" | "xlsx" | "pptx" => (0, &[b"PK\x03\x04", b"\xd0\xcf\x11\xe0"]),
        "zip" | "odt" | "ods" | "odp" | "apk" | "jar" => (0, &[b"PK"]),
        "rar" => (0, &[b"Rar!"]),
        "7z" => (0, &[b"7z\xbc\xaf"]),
        "gz" | "tgz" => (0, &[b"\x1f\x8b"]),
        "exe" | "dll" => (0, &[b"MZ"]),
        "iso" => (0x8001, &[b"CD001"]),
        _ => (0, &[]),
    }
}

/// Text in UTF-16 starts with a byte order mark; any other has no control
/// characters besides white space.
fn is_text(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\xff\xfe")
        || bytes.starts_with(b"\xfe\xff")
        || bytes
            .iter()
            .all(|byte| *byte >= b' ' || matches!(byte, b'\t' | b'\n' | b'\r'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::filesystem::image_runs::total_length;
    use crate::core::filesystem::tree::fs_tree::Mactb;

    /// A FAT32 volume of 200000 clusters of 512 bytes. Each of `files` is the
    /// cluster chain of a live file.
    fn volume(files: &[Vec<u32>]) -> (FatGeom, FatTable) {
        let clusters = 200_000;
        let sectors_per_fat = 1563;
        let geom = FatGeom {
            base_offset: 0,
            bytes_per_sector: 512,
            sectors_per_cluster: 1,
            reserved_sectors: 32,
            num_fats: 1,
            sectors_per_fat,
            root_entries: 0,
            total_sectors: 32 + sectors_per_fat + clusters,
            root_cluster: 2,
            is_fat32: true,
            active_fat: 0,
        };
        let mut entries = vec![0; clusters as usize + 2];
        for chain in files {
            for (index, cluster) in chain.iter().enumerate() {
                let next = chain.get(index + 1).copied();
                entries[*cluster as usize] = next.unwrap_or(0x0fff_ffff);
            }
        }
        let fat = FatTable {
            entries,
            is_fat32: true,
            is_fat12: false,
            free: Default::default(),
        };
        (geom, fat)
    }

    fn deleted(name: &str, first_cluster: u32, size: u64) -> RecoveredEntry {
        RecoveredEntry {
            slot_offset: 0,
            name: name.to_string(),
            is_directory: false,
            size,
            first_cluster,
            preceding_end: None,
            timestamps: Mactb::default(),
            runs: Vec::new(),
        }
    }

    /// The pieces each of `entries` is found in: first cluster and length.
    /// `data` is what some clusters hold; the others are blank.
    fn locate(
        (geom, fat): &(FatGeom, FatTable),
        directory_cluster: u32,
        data: &[(u32, &[u8])],
        entries: &mut [RecoveredEntry],
    ) -> Vec<Vec<(u32, u64)>> {
        let cluster_at = |run: &FsDataRun| (run.physical_offset - geom.cluster_offset(2)) / 512 + 2;
        reassemble(
            entries,
            geom,
            fat,
            directory_cluster,
            |runs, offset, buffer| {
                let start = cluster_at(&runs[0]);
                if let Some((_, bytes)) = data.iter().find(|item| u64::from(item.0) == start) {
                    let bytes = &bytes[offset as usize..];
                    buffer[..bytes.len()].copy_from_slice(bytes);
                }
                Ok(buffer.len().min((total_length(runs) - offset) as usize))
            },
        );
        entries
            .iter()
            .map(|entry| {
                let pieces = entry.runs.iter();
                pieces
                    .map(|run| (cluster_at(run) as u32, run.length))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn files_continue_behind_the_clusters_of_live_ones() {
        let volume = volume(&[(2..43).collect(), (3900..10_291).collect()]);
        let mut entries = [deleted("clip.mp4", 43, 1_994_882)];
        // Clusters 65579 and 131115 head enough free space in one piece, but
        // nothing was ever written there.
        assert_eq!(
            locate(&volume, 0, &[(43, b"\0\0\0\x20ftypisom")], &mut entries),
            [[(43, 3857 * 512), (10_291, 20_098)]]
        );
    }

    #[test]
    fn the_content_tells_which_high_half_was_cleared() {
        let volume = volume(&[]);
        let start = |name: &str, data: &[(u32, &[u8])]| {
            locate(&volume, 0, data, &mut [deleted(name, 100, 10)])[0][0].0
        };
        let jpeg = b"\xff\xd8\xff\xe0";
        assert_eq!(start("A.JPG", &[(100, b"PK"), (65_636, jpeg)]), 65_636);
        assert_eq!(start("A.JPG", &[(131_172, b"PK")]), 131_172);
        assert_eq!(start("A.JPG", &[]), 100);
        let text = b"plain text";
        assert_eq!(start("a.txt", &[(100, jpeg), (65_636, text)]), 65_636);
        let erased = [0xff; 10];
        assert_eq!(start("a", &[(100, &erased), (65_636, text)]), 65_636);
        assert_eq!(start("a", &[(100, jpeg), (65_636, text)]), 100);
    }

    #[test]
    fn files_start_next_to_the_end_of_the_one_before() {
        let volume = volume(&[]);
        let mut entries = [
            deleted("a", 1000, 39_000 * 512),
            deleted("b", 40_000, 512),
            deleted("c", 40_100, 512),
        ];
        entries[2].preceding_end = Some(170_000);
        assert_eq!(
            locate(&volume, 66_000, &[], &mut entries),
            [[(66_536, 39_000 * 512)], [(105_536, 512)], [(171_172, 512)]]
        );
    }

    #[test]
    fn renamed_files_are_the_live_ones() {
        let volume = volume(&[vec![5, 8, 6], vec![20, 21]]);
        let pieces = |first_cluster: u32, size: u64| {
            let mut entries = [deleted("old name", first_cluster, size)];
            locate(&volume, 0, &[], &mut entries).remove(0)
        };
        assert_eq!(pieces(5, 1100), [(5, 512), (8, 512), (6, 76)]);
        assert_eq!(pieces(20, 1024), [(20, 1024)]);
        // Another length, or the middle of a file: the clusters were reused.
        assert_eq!(pieces(5, 1024), [(65_541, 1024)]);
        assert_eq!(pieces(21, 512), [(65_557, 512)]);
    }

    #[test]
    fn files_without_a_place_are_left_alone() {
        let mut volume = volume(&(3..2000).step_by(2).map(|c| vec![c]).collect::<Vec<_>>());
        // FAT16 has no high half, so cluster 3 is not cluster 65539.
        volume.0.is_fat32 = false;
        let limit = MAX_RUNS as u64 * 512;
        let mut entries = [
            deleted("taken", 3, 1024),
            deleted("outside", 250_000, 512),
            deleted("too many pieces", 4, limit + 1),
            deleted("empty", 0, 0),
            deleted("folder", 4, 512),
            deleted("pieces", 4, limit),
        ];
        entries[4].is_directory = true;
        let found = locate(&volume, 0, &[], &mut entries);
        assert_eq!(
            found.iter().map(Vec::len).collect::<Vec<_>>(),
            [0, 0, 0, 0, 0, MAX_RUNS]
        );
        assert_eq!(entries[0].first_cluster, 3);
    }

    #[test]
    fn a_listing_reads_a_bounded_number_of_places() {
        let (geom, fat) = volume(&[]);
        let mut entries = vec![deleted("a", 100, 10); 1000];
        let mut reads = 0;
        reassemble(&mut entries, &geom, &fat, 0, |_, _, _| {
            reads += 1;
            Ok(10)
        });
        assert_eq!(reads, MAX_PROBES);
        assert!(entries.iter().all(|entry| entry.first_cluster == 100));
    }
}
