//! LVM2 physical-volume label detection.
//!
//! Scans four candidate sectors in the first 2048 bytes (offsets 0,
//! 512, 1024, 1536). At each candidate sector start, requires both the
//! `LABELONE` marker at byte 0 and the `LVM2 001` type tag at byte 24 —
//! the strict pair-anchored check rules out random data that happens to
//! contain only one of the two strings.
//! Matching labels also require valid CRC, sector number and descriptor
//! ranges, and must belong to the container (see [`has_physical_volume`]).

pub mod header;
pub mod layout;
pub mod metadata;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
pub mod text;

use crate::core::evidence::partitions::{
    DetectCtx, PartParser, Partition, PartitionKind, TableScheme,
};

const LVM2_SCAN_OFFSETS: [usize; 4] = [0, 512, 1024, 1536];

pub struct Lvm2Parser;

impl PartParser for Lvm2Parser {
    fn name(&self) -> &'static str {
        "lvm2"
    }

    fn scheme(&self) -> TableScheme {
        TableScheme::Lvm2
    }

    fn try_parse(&self, ctx: &DetectCtx<'_>) -> anyhow::Result<Option<Vec<Partition>>> {
        if !has_physical_volume(ctx) {
            return Ok(None);
        }
        Ok(Some(vec![Partition {
            id: 0,
            kind: PartitionKind::Lvm,
            start_lba: 0,
            length_lba: ctx.size / ctx.sector_size as u64,
            label: Some("LVM2 PV".into()),
            unique_guid: None,
            amiga_geometry: None,
            member_of: None,
        }]))
    }
}

/// Whether a label sector holds a valid PV label that belongs to the container.
///
/// `pvresize` leaves the device size a label records stale, so a label that
/// records a larger device than the container still marks this container's
/// PV when the committed metadata places every extent inside it. Otherwise
/// the label belongs to a bigger device: a truncated image, or an array the
/// container is only one member of, which RAID reconstruction must still see
/// as a candidate member.
pub(crate) fn has_physical_volume(ctx: &DetectCtx<'_>) -> bool {
    LVM2_SCAN_OFFSETS.iter().any(|&offset| {
        ctx.head
            .get(offset..offset + 512)
            .and_then(|label| header::parse_label(label, offset as u64).ok())
            .is_some_and(|label| {
                label.size_bytes <= ctx.size
                    || header::read_metadata(ctx.source, 0, ctx.size).is_ok()
            })
    })
}

#[cfg(test)]
mod detection_tests {
    use super::*;
    use crate::core::evidence::partitions::{detect_partitions, test_support::BufSource};

    fn put_label(buf: &mut [u8], off: usize) {
        super::test_support::put_label(buf, off / 512, &[]);
    }

    #[test]
    fn detects_lvm2_label_at_sector_0() {
        let mut buf = vec![0u8; 128 * 1024];
        put_label(&mut buf, 0);
        let src = BufSource(buf);
        let parts = detect_partitions(&src, 512).expect("detect");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].kind, PartitionKind::Lvm);
        assert_eq!(parts[0].label.as_deref(), Some("LVM2 PV"));
    }

    #[test]
    fn detects_lvm2_label_at_sector_1() {
        let mut buf = vec![0u8; 128 * 1024];
        put_label(&mut buf, 512);
        let src = BufSource(buf);
        let parts = detect_partitions(&src, 512).expect("detect");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].kind, PartitionKind::Lvm);
    }

    #[test]
    fn detects_lvm2_label_at_sector_3() {
        let mut buf = vec![0u8; 128 * 1024];
        put_label(&mut buf, 1536);
        let src = BufSource(buf);
        let parts = detect_partitions(&src, 512).expect("detect");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].kind, PartitionKind::Lvm);
    }

    #[test]
    fn detects_shrunk_pv_whose_label_records_a_larger_device() {
        use super::test_support::{image, set_label_size, text};
        // pvresize left the label size stale; the committed extents fit.
        let mut buf = image(&text(), 1, false);
        set_label_size(&mut buf, 1, 1 << 40);
        let parts = detect_partitions(&BufSource(buf), 512).expect("detect");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].kind, PartitionKind::Lvm);
    }

    #[test]
    fn leaves_label_of_a_larger_device_undetected() {
        use super::test_support::{image, set_label_size, text};
        // The first member of a striped array holds the array's PV label; its
        // extents run past the member, which stays a RAID candidate.
        let text = text()
            .replace("dev_size = 256", "dev_size = 384")
            .replace("pe_count = 16", "pe_count = 32");
        let mut buf = image(&text, 1, false);
        set_label_size(&mut buf, 1, 192 * 1024);
        let parts = detect_partitions(&BufSource(buf), 512).expect("detect");
        assert!(parts.is_empty());
    }

    #[test]
    fn rejects_labelone_without_lvm2_type() {
        let mut buf = vec![0u8; 128 * 1024];
        buf[0..8].copy_from_slice(b"LABELONE");
        let src = BufSource(buf);
        let parts = detect_partitions(&src, 512).expect("detect");
        assert!(parts.is_empty());
    }
}
