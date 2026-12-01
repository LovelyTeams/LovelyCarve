//! Times a walk of one volume, the pass that produces the rows of its index,
//! to compare the generic per-directory walker against a fast path.
//!
//! Usage:
//!
//! ```text
//! just run-example probe_snapshot <image> [volume_key]
//! ```
//!
//! The volume defaults to `part:2`. `PROBE_STEP` sets how many rows lie
//! between two progress lines.

use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use lovelycarve_lib::core::catalog::snapshot::volume_snapshot::{
    walk_volume, RowSink, SnapshotEntry, DEFAULT_MAX_SNAPSHOT_ENTRIES,
};
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::tree::fs_tree::{children_for_image, NodeKind};
use tokio_util::sync::CancellationToken;

/// What a walk produced, counted instead of kept.
#[derive(Debug, Default)]
struct Counted {
    directories: u64,
    files: u64,
    other: u64,
    deleted: u64,
    path_bytes: u64,
}

impl RowSink for Counted {
    fn push(&mut self, entry: &SnapshotEntry) -> anyhow::Result<()> {
        match entry.node.kind {
            NodeKind::Dir => self.directories += 1,
            NodeKind::File => self.files += 1,
            NodeKind::Symlink | NodeKind::Unallocated => self.other += 1,
        }
        self.deleted += u64::from(entry.node.deleted);
        self.path_bytes += entry.path.len() as u64;
        Ok(())
    }

    fn restart(&mut self) -> anyhow::Result<()> {
        *self = Self::default();
        Ok(())
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .context("usage: probe_snapshot <image> [volume_key]")?;
    let volume_key = args.next().unwrap_or_else(|| "part:2".to_string());

    let image = Arc::new(EvidenceSession::open(&path)?);
    println!("image: {} ({:?})", path, image.info().source_format);
    println!("volume_key: {volume_key}");

    let top = children_for_image(&image, &volume_key)?;
    println!("top-level children: {}", top.len());
    for node in top.iter().take(8) {
        println!("  {:<28} {:?}", node.id, node.kind);
    }

    let cancel = CancellationToken::new();
    let mut last = 0u64;
    let step: u64 = std::env::var("PROBE_STEP")
        .ok()
        .and_then(|step| step.parse().ok())
        .unwrap_or(50_000);
    let mut on_progress = |count: u64| {
        if count >= last + step {
            last = count;
            println!("  .. {count} entries");
        }
    };

    let mut counted = Counted::default();
    let started = Instant::now();
    let outcome = walk_volume(
        &image,
        &volume_key,
        &mut counted,
        DEFAULT_MAX_SNAPSHOT_ENTRIES,
        &cancel,
        &mut on_progress,
    )?;
    let elapsed = started.elapsed();

    println!(
        "\nWALK DONE: {} entries, truncated={}, in {:.2}s ({:.0} entries/s)",
        outcome.entry_count,
        outcome.truncated,
        elapsed.as_secs_f64(),
        outcome.entry_count as f64 / elapsed.as_secs_f64().max(0.001),
    );
    println!(
        "directories: {}, files: {}, other: {}, deleted: {}, average path: {:.1} bytes",
        counted.directories,
        counted.files,
        counted.other,
        counted.deleted,
        counted.path_bytes as f64 / outcome.entry_count.max(1) as f64,
    );
    Ok(())
}
