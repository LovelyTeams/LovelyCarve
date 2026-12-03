//! Segment files: writing one through `staging/` into the timeline
//! directory, deleting retired ones, and collecting files no manifest row
//! names.

use std::path::Path;

use anyhow::Context;
use case_columns::timeline::{Segment, SegmentBuilder};

use crate::core::casework::case_paths;
use crate::core::catalog::snapshot::volume_snapshot::PartialOutput;
use crate::core::common::error::Failure;

/// Lays out `builder`'s events, writes them to a new file in `staging/`,
/// checks the file in full and moves it into the evidence's timeline
/// directory. Returns the file's name there, or `None` when there are no
/// events (a run without timeline points has no file). Nothing is left
/// behind when this fails.
pub(crate) fn write_segment(
    case_dir: &Path,
    image_id: &str,
    builder: SegmentBuilder,
    cancelled: &dyn Fn() -> bool,
) -> anyhow::Result<Option<String>> {
    if builder.is_empty() {
        return Ok(None);
    }
    let built = builder.finish(cancelled).map_err(|error| match error {
        case_columns::ColumnError::Cancelled => {
            anyhow::anyhow!(Failure::cancelled("timeline build cancelled"))
        }
        other => anyhow::Error::new(other).context("lay out timeline segment"),
    })?;
    let token = case_paths::new_token();
    let staging = case_paths::staging_dir(case_dir);
    std::fs::create_dir_all(&staging)
        .with_context(|| format!("create staging directory {}", staging.display()))?;
    let staged = staging.join(format!(
        "timeline-{token}.{}",
        case_columns::timeline::FILE_EXTENSION
    ));
    let written = PartialOutput::new(&staged);
    if let Err(error) = built.write_to(&staged) {
        // `create_new`: "already exists" is the one failure that leaves
        // somebody else's file there.
        if matches!(&error, case_columns::ColumnError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists)
        {
            written.keep();
        }
        return Err(anyhow::Error::new(error)
            .context(format!("write timeline segment {}", staged.display())));
    }
    // The mapping is closed before the file moves.
    Segment::open(&staged)
        .and_then(|segment| segment.verify())
        .with_context(|| format!("check timeline segment {}", staged.display()))?;
    let directory = case_paths::timeline_dir(case_dir, image_id);
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create timeline directory {}", directory.display()))?;
    let name = case_paths::timeline_file_name(&token);
    std::fs::rename(&staged, directory.join(&name))
        .with_context(|| format!("move timeline segment into {}", directory.display()))?;
    written.keep();
    Ok(Some(name))
}

/// Deletes the named segment files of an evidence. A file still mapped by
/// a reader cannot be deleted on Windows; it is collected when the case
/// next opens.
pub(crate) fn remove_segment_files(case_dir: &Path, image_id: &str, files: &[String]) {
    let directory = case_paths::timeline_dir(case_dir, image_id);
    for file in files {
        let path = directory.join(file);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::debug!("timeline: remove {} deferred: {error}", path.display());
            }
        }
    }
}

/// Deletes every file in `directory` that `named` does not list.
pub(super) fn sweep(directory: &Path, named: &[String]) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if named.contains(&name) {
            continue;
        }
        if let Err(error) = std::fs::remove_file(entry.path()) {
            tracing::warn!("timeline: remove {}: {error}", entry.path().display());
        }
    }
}
