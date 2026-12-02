use std::sync::Arc;

use crate::core::common::error::Failure;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::volumes::ext4::{
    canonical_ext4_id, open_ext4_in_session, parse_ext4_id, Ext4Source,
};
use crate::core::filesystem::volumes::ext4_journal::Ext4Journal;

/// Mines the ext4 jbd2 journal for the volume named by `node_id` (an `ext4:`
/// node id, or a `part:N` / `lvm:N:M` volume key on an ext4 volume). Returns
/// the block revisions of every committed transaction still in the log and
/// the revoked blocks, or an error if the volume has no internal journal.
/// The scan is the one the session keeps for deleted-entry recovery.
pub fn ext4_journal(image: &Arc<EvidenceSession>, node_id: &str) -> anyhow::Result<Ext4Journal> {
    let image = image.filesystem_session(node_id);
    let source = if let Some((source, _inode)) = parse_ext4_id(&canonical_ext4_id(node_id)) {
        source
    } else if let Some(rest) = node_id.strip_prefix("lvm:") {
        let mut parts = rest.split(':');
        let part_id: u8 = parts.next().and_then(|p| p.parse().ok()).ok_or_else(|| {
            anyhow::anyhow!(Failure::invalid_input(format!(
                "invalid lvm volume key: {node_id}"
            )))
        })?;
        let lv_index: usize = parts.next().and_then(|p| p.parse().ok()).ok_or_else(|| {
            anyhow::anyhow!(Failure::invalid_input(format!(
                "invalid lvm volume key: {node_id}"
            )))
        })?;
        Ext4Source::Lvm { part_id, lv_index }
    } else {
        let part_id: u8 = node_id
            .trim_prefix("part:")
            .parse()
            .map_err(|_| anyhow::anyhow!("not an ext4 volume key: {node_id}"))?;
        Ext4Source::Partition(part_id)
    };
    let volume = open_ext4_in_session(image, source)?;
    if volume.journal_inode()?.is_none() {
        anyhow::bail!("ext4 volume has no internal journal");
    }
    let history = volume.journal_history();
    if !history.is_empty() {
        return Ok(history.journal());
    }
    // An empty history also stands for a journal that could not be read:
    // read it again so that error reaches the caller.
    Ok(volume.read_journal_history()?.journal())
}
