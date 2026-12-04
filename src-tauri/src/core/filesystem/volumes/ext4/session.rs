//! Opening an ext volume again within an evidence session.
//!
//! A preview, a read through a mount and most other single requests open the
//! volume for themselves. Opening reads the descriptors of every block group
//! (half a megabyte for a terabyte) and replays the journal of a volume that was
//! not unmounted, so the session keeps what that found.

use std::sync::{Arc, OnceLock};

use ext4_view::Layout;

use super::{open_ext4_source, Ext4Source, Ext4Volume, JournalHistoryCell, Location};
use crate::core::evidence::image::Traced;
use crate::core::filesystem::evidence_session::EvidenceSession;

/// What a session keeps of an ext volume.
#[derive(Default)]
pub struct KeptExt4Volume {
    opened: OnceLock<Traced<Opened>>,
    journal_history: JournalHistoryCell,
}

/// What opening the volume found.
struct Opened {
    location: Arc<Location>,
    filesystem: Arc<Layout>,
}

impl std::fmt::Debug for KeptExt4Volume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeptExt4Volume").finish_non_exhaustive()
    }
}

/// Open the ext volume `source` of `session`, sharing what the session keeps of
/// it with every other open of that volume.
pub fn open_ext4_in_session(
    session: &Arc<EvidenceSession>,
    source: Ext4Source,
) -> anyhow::Result<Ext4Volume> {
    let kept = session.ext4_volume(source);
    let mut volume = if session.is_live() {
        open_ext4_source(session, source)?
    } else {
        let opened = match kept.opened.get() {
            Some(opened) => opened,
            None => {
                let opened = Traced::read(|| {
                    let volume = open_ext4_source(session, source)?;
                    Ok(Opened {
                        location: Arc::clone(&volume.location),
                        filesystem: Arc::clone(volume.fs.layout()),
                    })
                })?;
                // Another thread may have opened the volume meanwhile.
                kept.opened.get_or_init(|| opened)
            }
        };
        let opened = opened.get();
        Ext4Volume::with_layout(
            Arc::clone(session.disk_image()),
            source,
            Arc::clone(&opened.location),
            Arc::clone(&opened.filesystem),
        )
    };
    volume.journal_history = Arc::clone(&kept.journal_history);
    Ok(volume)
}
