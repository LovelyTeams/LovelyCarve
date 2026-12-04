//! Whole-MFT tree edges and alternate stream discovery.
use std::ops::ControlFlow;

use super::*;

/// What some file records contribute to the tree of their volume.
#[derive(Default)]
struct TreeRecords {
    edges: Vec<NtfsTreeEdge>,
    streams: Vec<NtfsAdsStream>,
}

impl<'a> NtfsVolume<'a> {
    /// Scans every MFT slot once and returns one [`NtfsTreeEdge`] per
    /// `$FILE_NAME` of every readable record — in-use and deleted alike —
    /// plus every surfaced named ADS ([`NtfsAdsStream`]) of every in-use file,
    /// both in record order. This is the bulk primitive behind a fast
    /// whole-volume snapshot: the caller rebuilds the directory tree in memory
    /// from the parent references (see
    /// `core::catalog::snapshot::volume_snapshot`) instead of re-opening the
    /// volume and walking a B-tree directory index per directory, which on an
    /// E01 image means re-parsing the boot sector and re-reading the 128 KiB
    /// `$UpCase` table on every single directory.
    ///
    /// Scanning stops after the record that reaches `max_edges` edges; the
    /// returned flag is `true` when records were left out that way, so the
    /// caller can mark the snapshot truncated. `on_progress` receives the
    /// running record count. Cancellation ends the scan with an error.
    pub fn scan_tree_edges(
        &self,
        max_edges: usize,
        cancel: &CancellationToken,
        on_progress: &mut dyn FnMut(u64),
    ) -> Result<(Vec<NtfsTreeEdge>, Vec<NtfsAdsStream>, bool)> {
        let mut fs = self.reader();
        let mft = self
            .ntfs
            .file(&mut fs, 0)
            .map_err(|err| anyhow!("failed to read $MFT record 0: {err}"))?;
        let mft_data_item = mft
            .data(&mut fs, "")
            .ok_or_else(|| anyhow!("$MFT has no $DATA attribute"))?
            .map_err(|err| anyhow!("$MFT $DATA attribute: {err}"))?;
        let mft_data_attr = mft_data_item
            .to_attribute()
            .map_err(|err| anyhow!("$MFT $DATA to_attribute: {err}"))?;
        let total_bytes = mft_data_attr.value_length();
        let record_size = self.ntfs.file_record_size().max(1) as u64;
        let total_records = total_bytes / record_size;

        on_progress(0);
        let mut tree = TreeRecords::default();
        let mut truncated = max_edges == 0 && total_records > 0;
        let end = if truncated { 0 } else { total_records };
        self.scan_records(
            0..end,
            cancel,
            |fs, window| {
                let mut found = TreeRecords::default();
                window.for_each(fs, |fs, file| {
                    self.collect_record_edges(fs, file, &mut found.edges, &mut found.streams);
                });
                found
            },
            |scanned, mut found| {
                tree.edges.append(&mut found.edges);
                tree.streams.append(&mut found.streams);
                on_progress(scanned);
                let Some(last) = tree.edges.get(max_edges - 1) else {
                    return ControlFlow::Continue(());
                };
                // The record that reached the cap is the last one kept.
                let last = last.record_number;
                let edges = tree
                    .edges
                    .partition_point(|edge| edge.record_number <= last);
                tree.edges.truncate(edges);
                let streams = tree
                    .streams
                    .partition_point(|stream| stream.record_number <= last);
                tree.streams.truncate(streams);
                truncated = last + 1 < total_records;
                ControlFlow::Break(())
            },
        )?;
        on_progress(tree.edges.len() as u64);
        Ok((tree.edges, tree.streams, truncated))
    }

    /// Appends one [`NtfsTreeEdge`] per distinct parent/name edge that names
    /// `file` via its `$FILE_NAME` attributes, and one [`NtfsAdsStream`] per
    /// surfaced named ADS of an in-use file. Unreadable attributes and the `.`
    /// self-entry are skipped silently so one bad slot never aborts a
    /// whole-volume scan.
    pub(super) fn collect_record_edges(
        &self,
        fs: &mut PartitionReader<'_>,
        file: &ntfs::NtfsFile<'_>,
        out: &mut Vec<NtfsTreeEdge>,
        ads_out: &mut Vec<NtfsAdsStream>,
    ) {
        let record_number = file.file_record_number();
        let deleted = !file.flags().contains(NtfsFileFlags::IN_USE);
        let is_directory = file.is_directory();
        let link_target = match super::reparse::read_link(file, fs) {
            Ok(target) => target,
            Err(err) => {
                tracing::warn!("NTFS reparse record {record_number}: {err}");
                None
            }
        };
        // Resolve the canonical `$DATA` length once; per-edge we fall back to
        // the size cached in that edge's own `$FILE_NAME` if `$DATA` is absent.
        let data_size = if is_directory {
            None
        } else {
            data_value_length(file, fs)
        };
        for (parent_record_number, name) in self.best_filenames_by_parent(file, fs) {
            let display = name.name().to_string_lossy();
            if display.is_empty() || display == "." {
                continue;
            }
            let (kind, size) = if let Some(target) = &link_target {
                (NodeKind::Symlink, target.len() as u64)
            } else if is_directory {
                (NodeKind::Dir, 0)
            } else {
                (
                    NodeKind::File,
                    data_size.unwrap_or_else(|| name.data_size()),
                )
            };
            out.push(NtfsTreeEdge {
                record_number,
                parent_record_number,
                name: display,
                kind,
                size,
                deleted,
                times: NtfsNameTimes::of(&name),
                link_target: link_target.clone(),
            });
        }

        // Named ADS surface as independent rows for live files AND live
        // directories: the volume root and ordinary folders are a classic
        // hiding spot (`\:secret.txt`) and must be surfaced. A deleted record's streams are recovery
        // noise and stay out. Each surfaced stream (see `is_surfaced_ads_name`)
        // becomes one `NtfsAdsStream` keyed back to this record; the same name
        // is kept once even when a non-resident attribute is split across pieces
        // (matching `list_data_streams`' de-dup). The root directory (which has
        // no `$FILE_NAME` edge of its own) is reattached by the snapshot builder.
        if !deleted {
            let mut seen = HashSet::<String>::new();
            let mut iter = file.attributes();
            while let Some(item) = iter.next(fs) {
                let Ok(item) = item else { continue };
                let Ok(attribute) = item.to_attribute() else {
                    continue;
                };
                if !matches!(attribute.ty(), Ok(NtfsAttributeType::Data)) {
                    continue;
                }
                let Ok(name) = attribute.name() else { continue };
                let name = name.to_string_lossy();
                if !is_surfaced_ads_name(&name) {
                    continue;
                }
                if !seen.insert(name.clone()) {
                    continue;
                }
                ads_out.push(NtfsAdsStream {
                    record_number,
                    name,
                    size: attribute.value_length(),
                });
            }
        }
    }
}
