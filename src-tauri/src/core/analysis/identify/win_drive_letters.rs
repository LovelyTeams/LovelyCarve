//! Recover the original drive letters that the source Windows installation assigned to its volumes,
//! such as C: or D:.
//!
//! Windows stores drive letters in `HKLM\SYSTEM\MountedDevices`. Each `\DosDevices\X:` REG_BINARY
//! value maps a drive letter to a volume identifier.
//!
//! - **MBR/basic disk.** Exactly 12 bytes: four bytes for the MBR disk signature at disk offset
//!   0x1B8, followed by the eight-byte partition start in little-endian byte order.
//! - **GPT.** An eight-byte ASCII `DMIO:ID:` prefix precedes the partition's 16-byte unique GUID in
//!   on-disk mixed byte order.
//! - Skip entries without a drive letter, such as `\??\Volume{…}`.
//!
//! Read the SYSTEM hive and match its decoded values to image partitions by MBR signature and
//! offset or by unique GPT GUID. Return a mapping from partition IDs to drive letters. Use the same
//! `fs_tree` path resolution and bounded reads as [`crate::core::analysis::identify::os_detect`],
//! covering NTFS and unlocked BitLocker volumes that can hold a Windows SYSTEM hive.
//!
//! Any partition in the image can be the target, including a data partition whose filesystem cannot
//! be read. Association uses only the signature, offset, or GUID. Discard mappings to another
//! physical disk when the signature or GUID does not match this image.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use anyhow::Context;
use notatin::cell_value::CellValue;
use notatin::filter::FilterBuilder;
use notatin::parser::ParserIterator;
use notatin::parser_builder::ParserBuilder;
use serde::{Deserialize, Serialize};

use crate::core::evidence::partitions::gpt::uuid_from_disk_bytes;
use crate::core::evidence::partitions::{PartitionKind, TableScheme};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree;

/// Real SYSTEM hives are typically 10–40 MiB. Use a limit on the same scale as `os_detect` so
/// notatin can follow cell offsets.
const SYSTEM_READ_CAP: usize = 64 * 1024 * 1024;
const SYSTEM_HIVE_PATH: &str = "/Windows/System32/config/SYSTEM";
const MOUNTED_DEVICES_KEY: &str = "MountedDevices";
/// Four-byte MBR disk signature at disk offset 0x1B8 (440).
const MBR_SIGNATURE_OFFSET: u64 = 0x1B8;
/// GPT MountedDevices prefix `DMIO:ID:`, eight ASCII bytes followed by a 16-byte unique partition
/// GUID in on-disk mixed byte order. Verified with a real GPT image.
const DMIO_MARKER: &[u8] = b"DMIO:ID:";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DriveLetterAssignment {
    pub partition_id: u8,
    /// An uppercase drive letter with a trailing colon, for example `"C:"`.
    pub drive_letter: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DriveLetterReport {
    pub assignments: Vec<DriveLetterAssignment>,
    /// True if Windows installations assign different letters to one partition or the same letter
    /// to different partitions, as with dual boot or reinstalls. The UI adds `?` to indicate
    /// ambiguity.
    pub ambiguous: bool,
}

/// Volume reference decoded from one `\DosDevices\X:` value.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DecodedBlob {
    /// MBR/basic volume identified by disk signature and partition start in bytes.
    Mbr { signature: [u8; 4], start_byte: u64 },
    /// GPT partition's raw 16-byte unique GUID. Try both byte-order interpretations when matching.
    Gpt { raw_guid: [u8; 16] },
}

/// Parse the SYSTEM hives from every Windows volume in the image and map partition IDs to original
/// drive letters. If there is no readable Windows volume or no MountedDevices, return empty
/// assignments so browsing continues without badges.
pub fn read_image_drive_letters(image: &Arc<EvidenceSession>) -> DriveLetterReport {
    // ── Association keys for all image partitions, including unreadable volumes ──
    let mbr_signature = read_mbr_signature(image);
    let sector = image.sector_size as u64;
    let offset_map: Vec<(u64, u8)> = image
        .partitions
        .iter()
        .map(|p| (p.start_lba.saturating_mul(sector), p.id))
        .collect();
    let mut guid_map: HashMap<[u8; 16], u8> = HashMap::new();
    for p in &image.partitions {
        if let Some(guid) = p.unique_guid {
            guid_map.entry(guid).or_insert(p.id);
        }
    }

    // ── Read candidate SYSTEM hives and merge MountedDevices mappings ──
    let mut by_partition: HashMap<u8, String> = HashMap::new();
    let mut by_letter: HashMap<String, u8> = HashMap::new();
    let mut ambiguous = false;

    for partition in &image.partitions {
        if !is_candidate_partition(partition.kind, image, partition.id) {
            continue;
        }
        let root_id = format!("part:{}", partition.id);
        let hive = match read_file(image, &root_id, SYSTEM_HIVE_PATH) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(err) => {
                tracing::debug!(
                    "win_drive_letters: SYSTEM read failed on partition {}: {err}",
                    partition.id
                );
                continue;
            }
        };
        let entries = match parse_mounted_devices(&hive) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::debug!(
                    "win_drive_letters: MountedDevices parse failed on partition {}: {err}",
                    partition.id
                );
                continue;
            }
        };
        for (letter, blob) in entries {
            let Some(part_id) = correlate(&blob, mbr_signature, &offset_map, &guid_map) else {
                continue; // This value points to a different physical disk or a volume missing from the image.
            };
            // The first assignment wins. If another hive maps the same partition to a different
            // letter or the same letter to a different partition, mark it ambiguous and retain the
            // original assignment.
            let part_conflict = by_partition.get(&part_id).is_some_and(|l| *l != letter);
            let letter_conflict = by_letter.get(&letter).is_some_and(|p| *p != part_id);
            if part_conflict || letter_conflict {
                ambiguous = true;
                continue;
            }
            by_partition
                .entry(part_id)
                .or_insert_with(|| letter.clone());
            by_letter.entry(letter).or_insert(part_id);
        }
    }

    let mut assignments: Vec<DriveLetterAssignment> = by_partition
        .into_iter()
        .map(|(partition_id, drive_letter)| DriveLetterAssignment {
            partition_id,
            drive_letter,
        })
        .collect();
    assignments.sort_by_key(|a| a.partition_id);
    DriveLetterReport {
        assignments,
        ambiguous,
    }
}

/// Use the MBR signature only for an MBR partition table. A protective GPT MBR usually has a zero
/// signature and cannot distinguish disks.
fn read_mbr_signature(image: &Arc<EvidenceSession>) -> Option<[u8; 4]> {
    if image.table_scheme != Some(TableScheme::Mbr) {
        return None;
    }
    let bytes = image.read_range(MBR_SIGNATURE_OFFSET, 4).ok()?;
    let arr: [u8; 4] = bytes.as_slice().try_into().ok()?;
    (arr != [0, 0, 0, 0]).then_some(arr)
}

fn is_candidate_partition(
    kind: PartitionKind,
    image: &Arc<EvidenceSession>,
    partition_id: u8,
) -> bool {
    // An unlocked encrypted partition reads as its plaintext filesystem.
    image.readable_partition_kind(partition_id, kind) == PartitionKind::Ntfs
}

/// Resolve each component of the POSIX path case-insensitively and read the file with the
/// [`SYSTEM_READ_CAP`] registry limit.
fn read_file(
    image: &Arc<EvidenceSession>,
    root_id: &str,
    path: &str,
) -> anyhow::Result<Option<Vec<u8>>> {
    let components = path.split('/').filter(|s| !s.is_empty());
    let mut current_id = root_id.to_string();
    let mut current_kind = None;
    for component in components {
        let children = match fs_tree::children_for_image(image, &current_id) {
            Ok(c) => c,
            Err(err) => {
                tracing::debug!("win_drive_letters.children({current_id}) failed: {err}");
                return Ok(None);
            }
        };
        let Some(found) = children
            .into_iter()
            .find(|node| node.name.eq_ignore_ascii_case(component))
        else {
            return Ok(None);
        };
        current_id = found.id;
        current_kind = Some(found.kind);
    }
    if !matches!(current_kind, Some(fs_tree::NodeKind::File)) {
        return Ok(None);
    }
    let bytes = fs_tree::read_file_limited(image, &current_id, SYSTEM_READ_CAP)
        .with_context(|| format!("read {path}"))?;
    Ok(Some(bytes))
}

/// Parse `MountedDevices` into drive letters and decoded volume references.
fn parse_mounted_devices(hive: &[u8]) -> anyhow::Result<Vec<(String, DecodedBlob)>> {
    let filter = FilterBuilder::new()
        .add_key_path(MOUNTED_DEVICES_KEY)
        .return_child_keys(false)
        .build()
        .map_err(|err| anyhow::anyhow!("notatin filter: {err}"))?;
    let mut builder = ParserBuilder::from_file(Cursor::new(hive.to_vec()));
    builder.with_filter(filter);
    let parser = builder
        .build()
        .map_err(|err| anyhow::anyhow!("notatin parse: {err}"))?;

    let needle = MOUNTED_DEVICES_KEY.to_ascii_lowercase();
    let mut out = Vec::new();
    for key in ParserIterator::new(&parser).iter() {
        if !key.path.to_ascii_lowercase().ends_with(&needle) {
            continue;
        }
        for value in key.value_iter() {
            let Some(letter) = dos_device_letter(&value.get_pretty_name()) else {
                continue; // Skip entries such as `\??\Volume{…}` that have no drive letter.
            };
            if let (CellValue::Binary(bytes), _) = value.get_content() {
                if let Some(blob) = decode_blob(&bytes) {
                    out.push((letter, blob));
                }
            }
        }
    }
    Ok(out)
}

/// Extract an uppercase drive letter from a value name. `\DosDevices\C:` yields `Some("C:")`.
/// Entries such as `\??\Volume{…}` yield `None`.
fn dos_device_letter(name: &str) -> Option<String> {
    const PREFIX: &str = "\\DosDevices\\";
    let head = name.get(..PREFIX.len())?;
    if !head.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let tail = name.get(PREFIX.len()..)?.as_bytes();
    if tail.len() == 2 && tail[0].is_ascii_alphabetic() && tail[1] == b':' {
        Some(format!("{}:", tail[0].to_ascii_uppercase() as char))
    } else {
        None
    }
}

/// Decode a MountedDevices REG_BINARY value.
fn decode_blob(bytes: &[u8]) -> Option<DecodedBlob> {
    // MBR/basic disk: exactly 12 bytes, comprising a four-byte disk signature and an eight-byte
    // little-endian partition start in bytes.
    if bytes.len() == 12 {
        let signature: [u8; 4] = bytes[0..4].try_into().ok()?;
        let start_byte = u64::from_le_bytes(bytes[4..12].try_into().ok()?);
        return Some(DecodedBlob::Mbr {
            signature,
            start_byte,
        });
    }
    // For GPT, locate `DMIO:ID:` and take the next 16 bytes as the unique partition GUID. Logs from
    // a real image verified the offset. Searching for the prefix permits leading padding.
    if let Some(pos) = find_subslice(bytes, DMIO_MARKER) {
        let start = pos + DMIO_MARKER.len();
        let raw_guid: [u8; 16] = bytes.get(start..start + 16)?.try_into().ok()?;
        return Some(DecodedBlob::Gpt { raw_guid });
    }
    None
}

/// Match the decoded reference to a partition ID in this image. Return None if it points elsewhere
/// or has no matching partition.
fn correlate(
    blob: &DecodedBlob,
    mbr_signature: Option<[u8; 4]>,
    offset_map: &[(u64, u8)],
    guid_map: &HashMap<[u8; 16], u8>,
) -> Option<u8> {
    match blob {
        DecodedBlob::Mbr {
            signature,
            start_byte,
        } => {
            // A different signature identifies another physical disk and cannot match this image.
            if mbr_signature != Some(*signature) {
                return None;
            }
            offset_map
                .iter()
                .find(|&&(off, _)| off == *start_byte)
                .map(|&(_, id)| id)
        }
        DecodedBlob::Gpt { raw_guid } => {
            // Partition tables store the GUID in canonical byte order, while MountedDevices usually
            // uses on-disk mixed order. Try both conventions to avoid missing a match. A collision
            // between unrelated 128-bit GUIDs is negligible.
            if let Some(id) = guid_map.get(raw_guid) {
                return Some(*id);
            }
            let canonical = uuid_from_disk_bytes(raw_guid)?;
            guid_map.get(canonical.as_bytes()).copied()
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dos_device_letter_parses_and_uppercases() {
        assert_eq!(dos_device_letter("\\DosDevices\\C:").as_deref(), Some("C:"));
        assert_eq!(dos_device_letter("\\dosdevices\\d:").as_deref(), Some("D:"));
    }

    #[test]
    fn dos_device_letter_skips_volume_guids() {
        assert_eq!(
            dos_device_letter("\\??\\Volume{12345678-0000-0000-0000-000000000000}"),
            None
        );
        assert_eq!(dos_device_letter("\\DosDevices\\CD:"), None); // Value does not have the letter-and-colon shape.
        assert_eq!(dos_device_letter(""), None);
    }

    #[test]
    fn decode_mbr_blob() {
        let mut blob = Vec::new();
        blob.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // Disk signature.
        blob.extend_from_slice(&1_048_576u64.to_le_bytes()); // Offset of 1 MiB.
        assert_eq!(
            decode_blob(&blob),
            Some(DecodedBlob::Mbr {
                signature: [0xDE, 0xAD, 0xBE, 0xEF],
                start_byte: 1_048_576,
            })
        );
    }

    #[test]
    fn decode_gpt_blob_finds_guid_after_marker() {
        let guid = [
            0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
            0xFF, 0x00,
        ];
        let mut blob = b"DMIO:ID:".to_vec(); // ASCII prefix verified on a real GPT image.
        blob.extend_from_slice(&guid);
        assert_eq!(blob.len(), 24);
        assert_eq!(
            decode_blob(&blob),
            Some(DecodedBlob::Gpt { raw_guid: guid })
        );
    }

    #[test]
    fn decode_blob_rejects_unknown_shape() {
        assert_eq!(decode_blob(&[0u8; 8]), None);
        assert_eq!(decode_blob(b"random bytes here"), None);
    }

    #[test]
    fn correlate_mbr_requires_matching_signature() {
        let offset_map = vec![(1_048_576u64, 3u8)];
        let guid_map = HashMap::new();
        let blob = DecodedBlob::Mbr {
            signature: [0xDE, 0xAD, 0xBE, 0xEF],
            start_byte: 1_048_576,
        };
        // The matching disk signature gives a match.
        assert_eq!(
            correlate(
                &blob,
                Some([0xDE, 0xAD, 0xBE, 0xEF]),
                &offset_map,
                &guid_map
            ),
            Some(3)
        );
        // A different physical disk signature is rejected.
        assert_eq!(
            correlate(&blob, Some([0, 0, 0, 1]), &offset_map, &guid_map),
            None
        );
        // An offset outside this disk is rejected.
        let other = DecodedBlob::Mbr {
            signature: [0xDE, 0xAD, 0xBE, 0xEF],
            start_byte: 999,
        };
        assert_eq!(
            correlate(
                &other,
                Some([0xDE, 0xAD, 0xBE, 0xEF]),
                &offset_map,
                &guid_map
            ),
            None
        );
    }

    #[test]
    fn correlate_gpt_matches_canonical_or_raw() {
        let canonical = [
            0xAA, 0xBB, 0xCC, 0xDD, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0x00,
            0x12, 0x34,
        ];
        let mut guid_map = HashMap::new();
        guid_map.insert(canonical, 2u8);
        // Match the raw bytes directly.
        assert_eq!(
            correlate(
                &DecodedBlob::Gpt {
                    raw_guid: canonical
                },
                None,
                &[],
                &guid_map
            ),
            Some(2)
        );
        // Mixed-endian GUID bytes match after decoding to canonical order.
        let on_disk = [
            0xDD, 0xCC, 0xBB, 0xAA, 0x22, 0x11, 0x44, 0x33, 0x55, 0x66, 0x77, 0x88, 0x99, 0x00,
            0x12, 0x34,
        ];
        assert_eq!(
            correlate(
                &DecodedBlob::Gpt { raw_guid: on_disk },
                None,
                &[],
                &guid_map
            ),
            Some(2)
        );
        // Reject an unknown GUID.
        assert_eq!(
            correlate(
                &DecodedBlob::Gpt {
                    raw_guid: [0u8; 16]
                },
                None,
                &[],
                &guid_map
            ),
            None
        );
    }

    /// Set `LOVELYCARVE_DRIVE_LETTERS_TEST` to a real Windows raw, dd, E01, or VMDK image to run
    /// this test. Require at least one drive letter, including `C:`. Run with `-- --nocapture` to
    /// print all partition-to-letter mappings for comparison with the MBR or GPT layout.
    #[test]
    fn recovers_drive_letters_on_real_image_when_env_path_is_set() {
        let Some(path) = std::env::var_os("LOVELYCARVE_DRIVE_LETTERS_TEST") else {
            return;
        };
        let image = Arc::new(
            crate::core::filesystem::evidence_session::EvidenceSession::open(path)
                .expect("Windows test image should open"),
        );
        let report = read_image_drive_letters(&image);
        println!("drive letters: {report:#?}");
        assert!(
            report.assignments.iter().any(|a| a.drive_letter == "C:"),
            "expected a C: assignment; got: {report:#?}"
        );
    }
}
