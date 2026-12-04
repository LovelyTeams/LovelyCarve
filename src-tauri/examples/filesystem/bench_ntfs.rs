//! Time the NTFS read paths of one volume.
//!
//! Every section prints what it read as a count and a digest next to its time,
//! so two builds can be compared for speed and for equal results.
//!
//! * `open`: opening the volume (boot sector, `$UpCase`, `$MFT` map)
//! * `scan`: the whole-`$MFT` scan behind a volume index
//! * `deleted`: the scan behind the deleted entries of a live listing
//! * `dirs`: live listings, the largest directories apart from the others
//! * `files`: whole files, one after another or on `--threads` threads
//! * `heads`: the first 4 KiB of many files, opened in place
//! * `ranges`: random 64 KiB reads in the files with the most extents
//! * `streams`: alternate data streams, read through one session
//! * `usn`: the change journal
//!
//! Usage: just run-example-fast bench_ntfs <evidence> [--volume KEY]
//! [--rounds N] [--only a,b] [--dirs N] [--files N] [--threads N]
//! [--dump DIRECTORY]

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use lovelycarve_lib::core::evidence::image::PartitionKind;
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::fs_all::FsAll;
use lovelycarve_lib::core::filesystem::tree::fs_tree::{
    open_ntfs_volume_for_key, FsNode, FsSession, NodeKind,
};
use lovelycarve_lib::core::filesystem::volumes::ntfs::{NtfsAdsStream, NtfsTreeEdge, NtfsVolume};
use tokio_util::sync::CancellationToken;

const MAX_EDGES: usize = 20_000_000;
const OPENS: u32 = 50;
const LARGEST_DIRECTORIES: usize = 5;
const FRAGMENTED_FILES: usize = 8;
const RANGE_READS: usize = 400;
const RANGE_BYTES: usize = 64 * 1024;

struct Options {
    evidence: String,
    volume: Option<String>,
    rounds: usize,
    only: Vec<String>,
    dirs: usize,
    files: usize,
    threads: usize,
    /// Write what the sections read as sorted text, for `diff`.
    dump: Option<PathBuf>,
}

impl Options {
    fn parse() -> Result<Self> {
        const USAGE: &str = "usage: bench_ntfs <evidence> [--volume KEY] [--rounds N] \
                             [--only a,b] [--dirs N] [--files N] [--threads N] \
                             [--dump DIRECTORY]";
        let mut options = Self {
            evidence: String::new(),
            volume: None,
            rounds: 3,
            only: Vec::new(),
            dirs: 2_000,
            files: 20_000,
            threads: 1,
            dump: None,
        };
        let mut arguments = std::env::args().skip(1);
        while let Some(argument) = arguments.next() {
            let mut value = || arguments.next().context(USAGE);
            match argument.as_str() {
                "--volume" => options.volume = Some(value()?),
                "--rounds" => options.rounds = value()?.parse::<usize>()?.max(1),
                "--only" => options.only = value()?.split(',').map(str::to_string).collect(),
                "--dirs" => options.dirs = value()?.parse::<usize>()?.max(1),
                "--files" => options.files = value()?.parse::<usize>()?.max(1),
                "--threads" => options.threads = value()?.parse::<usize>()?.max(1),
                "--dump" => options.dump = Some(PathBuf::from(value()?)),
                _ if options.evidence.is_empty() => options.evidence = argument,
                other => bail!("unexpected argument {other}; {USAGE}"),
            }
        }
        if options.evidence.is_empty() {
            bail!(USAGE);
        }
        Ok(options)
    }

    fn runs(&self, section: &str) -> bool {
        self.only.is_empty() || self.only.iter().any(|name| name == section)
    }

    fn dump(&self, section: &str, mut lines: Vec<String>) -> Result<()> {
        let Some(directory) = &self.dump else {
            return Ok(());
        };
        lines.sort();
        std::fs::create_dir_all(directory)?;
        let path = directory.join(format!("{section}.txt"));
        std::fs::write(&path, lines.join("\n") + "\n")
            .with_context(|| format!("write {}", path.display()))
    }
}

fn main() -> Result<()> {
    let options = Options::parse()?;
    let image = Arc::new(EvidenceSession::open(&options.evidence)?);
    let volumes = FsAll::for_image(&image);
    let entry = volumes
        .entries()
        .iter()
        .filter(|entry| entry.kind == PartitionKind::Ntfs)
        .filter(|entry| {
            options
                .volume
                .as_deref()
                .is_none_or(|key| entry.volume_key == key)
        })
        .max_by_key(|entry| entry.size)
        .context("no NTFS volume")?;
    let volume_key = entry.volume_key.clone();
    let open = || {
        open_ntfs_volume_for_key(&image, &volume_key)
            .context("not an NTFS volume")?
            .context("open NTFS volume")
    };
    println!("{volume_key}: {} bytes", entry.size);

    if options.runs("open") {
        let started = Instant::now();
        for _ in 0..OPENS {
            open()?;
        }
        report("open", started.elapsed() / OPENS, 1, String::new());
    }

    let volume = open()?;
    let (edges, streams) = scan(&volume, &options)?;
    if options.runs("deleted") {
        deleted(&volume, &options)?;
    }
    if options.runs("dirs") {
        directories(&volume, &edges, &options)?;
    }
    let files = regular_files(&edges);
    if options.runs("files") {
        whole_files(&volume, &files, &options)?;
    }
    if options.runs("heads") {
        heads(&volume, &files, &options)?;
    }
    if options.runs("ranges") {
        ranges(&volume, &files)?;
    }
    if options.runs("streams") {
        named_streams(&image, &volume_key, &streams, &options)?;
    }
    if options.runs("usn") {
        journal(&volume, &options)?;
    }
    Ok(())
}

fn report(section: &str, elapsed: Duration, items: usize, detail: String) {
    let per_item = elapsed.as_secs_f64() * 1e6 / items.max(1) as f64;
    println!(
        "{section:<16} {:>10.1} ms  {per_item:>9.2} us each  {detail}",
        elapsed.as_secs_f64() * 1000.0
    );
}

/// The digest of `lines` whatever their order.
fn digest(lines: &[String]) -> u64 {
    lines
        .iter()
        .map(|line| {
            let mut hasher = DefaultHasher::new();
            line.hash(&mut hasher);
            hasher.finish()
        })
        .fold(0u64, u64::wrapping_add)
}

fn node_line(node: &FsNode) -> String {
    format!(
        "{}\t{}\t{:?}\t{:?}\t{}\t{}\t{:?}\t{:?}\t{:?}",
        node.id,
        node.name,
        node.parent_id,
        node.kind,
        node.size,
        node.deleted,
        node.inode,
        node.timestamps,
        node.link_target
    )
}

fn scan(
    volume: &NtfsVolume<'_>,
    options: &Options,
) -> Result<(Vec<NtfsTreeEdge>, Vec<NtfsAdsStream>)> {
    let cancel = CancellationToken::new();
    let rounds = if options.runs("scan") {
        options.rounds
    } else {
        1
    };
    let mut last = None;
    for _ in 0..rounds {
        drop(last.take());
        let started = Instant::now();
        let (edges, streams, truncated) =
            volume.scan_tree_edges(MAX_EDGES, &cancel, &mut |_| {})?;
        let elapsed = started.elapsed();
        anyhow::ensure!(!truncated, "the scan stopped at {MAX_EDGES} entries");
        if options.runs("scan") {
            report(
                "scan",
                elapsed,
                edges.len(),
                format!("{} entries, {} streams", edges.len(), streams.len()),
            );
        }
        last = Some((edges, streams));
    }
    let (edges, streams) = last.context("no scan round")?;
    if options.runs("scan") {
        let lines: Vec<String> = edges
            .iter()
            .map(|edge| {
                format!(
                    "{}\t{}\t{}",
                    edge.record_number,
                    edge.parent_record_number,
                    node_line(&edge.node(volume.source()))
                )
            })
            .chain(streams.iter().map(|stream| format!("ads {stream:?}")))
            .collect();
        println!("  digest {:016x}", digest(&lines));
        options.dump("scan", lines)?;
    }
    Ok((edges, streams))
}

fn deleted(volume: &NtfsVolume<'_>, options: &Options) -> Result<()> {
    let mut last = None;
    for _ in 0..options.rounds {
        let started = Instant::now();
        let snapshot = volume.build_deleted_snapshot()?;
        report(
            "deleted",
            started.elapsed(),
            snapshot.entries.len(),
            format!("{} entries", snapshot.entries.len()),
        );
        last = Some(snapshot);
    }
    let snapshot = last.context("no deleted round")?;
    let lines: Vec<String> = snapshot
        .entries
        .iter()
        .map(|entry| format!("{entry:?}"))
        .collect();
    println!("  digest {:016x}", digest(&lines));
    options.dump("deleted", lines)
}

fn directories(volume: &NtfsVolume<'_>, edges: &[NtfsTreeEdge], options: &Options) -> Result<()> {
    let mut children: HashMap<u64, usize> = HashMap::new();
    for edge in edges.iter().filter(|edge| !edge.deleted) {
        *children.entry(edge.parent_record_number).or_default() += 1;
    }
    let mut listed: Vec<(usize, u64)> = edges
        .iter()
        .filter(|edge| edge.kind == NodeKind::Dir && !edge.deleted)
        .map(|edge| {
            let count = children.get(&edge.record_number).copied().unwrap_or(0);
            (count, edge.record_number)
        })
        .collect();
    listed.sort_unstable_by(|left, right| right.cmp(left));
    let rest = listed.split_off(LARGEST_DIRECTORIES.min(listed.len()));
    let mut lines = Vec::new();
    for (count, record) in listed {
        let mut best = Duration::MAX;
        for round in 0..options.rounds {
            let started = Instant::now();
            let nodes = volume.children(record)?;
            best = best.min(started.elapsed());
            if round == 0 {
                lines.extend(nodes.iter().map(node_line));
            }
        }
        report(
            "dirs largest",
            best,
            count,
            format!("{count} entries in record {record}"),
        );
    }
    let sample: Vec<u64> = rest
        .iter()
        .step_by((rest.len() / options.dirs).max(1))
        .map(|&(_, record)| record)
        .collect();
    for round in 0..options.rounds {
        let mut entries = 0;
        let started = Instant::now();
        let mut read = Vec::with_capacity(sample.len());
        for &record in &sample {
            let nodes = volume.children(record)?;
            entries += nodes.len();
            read.push(nodes);
        }
        report(
            "dirs others",
            started.elapsed(),
            sample.len(),
            format!("{entries} entries in {} directories", sample.len()),
        );
        if round == 0 {
            lines.extend(read.iter().flatten().map(node_line));
        }
    }
    println!("  digest {:016x}", digest(&lines));
    options.dump("dirs", lines)
}

/// One `(size, record)` per live file with content, by record number.
fn regular_files(edges: &[NtfsTreeEdge]) -> Vec<(u64, u64)> {
    let mut files: Vec<(u64, u64)> = edges
        .iter()
        .filter(|edge| edge.kind == NodeKind::File && !edge.deleted)
        // The metadata files describe the volume, $BadClus all of it.
        .filter(|edge| edge.size > 0 && edge.record_number >= 24)
        .map(|edge| (edge.size, edge.record_number))
        .collect();
    files.sort_unstable_by_key(|&(_, record)| record);
    files.dedup_by_key(|&mut (_, record)| record);
    files
}

/// `count` files spread over the volume.
fn sample(files: &[(u64, u64)], count: usize) -> impl Iterator<Item = (u64, u64)> + '_ {
    files.iter().copied().step_by((files.len() / count).max(1))
}

fn whole_files(volume: &NtfsVolume<'_>, files: &[(u64, u64)], options: &Options) -> Result<()> {
    const LARGEST: u64 = 64 * 1024 * 1024;
    let records: Vec<u64> = sample(files, options.files)
        .filter(|&(size, _)| size <= LARGEST)
        .map(|(_, record)| record)
        .collect();
    let mut lines = Vec::new();
    for round in 0..options.rounds {
        let next = AtomicUsize::new(0);
        let started = Instant::now();
        // What was read of every file, and how the first round digested it.
        let read: Vec<(u64, Result<u64>, u64)> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..options.threads)
                .map(|_| {
                    scope.spawn(|| {
                        let mut read = Vec::new();
                        while let Some(&record) = records.get(next.fetch_add(1, Ordering::Relaxed))
                        {
                            let mut hasher = DefaultHasher::new();
                            let streamed = volume.stream_file(record, 1024 * 1024, |chunk| {
                                if round == 0 {
                                    hasher.write(chunk);
                                }
                                Ok(())
                            });
                            read.push((record, streamed, hasher.finish()));
                        }
                        read
                    })
                })
                .collect();
            threads
                .into_iter()
                .flat_map(|thread| thread.join().unwrap_or_default())
                .collect()
        });
        let elapsed = started.elapsed();
        anyhow::ensure!(read.len() == records.len(), "a reading thread failed");
        // The first round also hashes what it reads.
        if round > 0 || options.rounds == 1 {
            let bytes: u64 = read.iter().flat_map(|(_, streamed, _)| streamed).sum();
            let failed = read.iter().filter(|(_, read, _)| read.is_err()).count();
            report(
                "files",
                elapsed,
                read.len(),
                format!(
                    "{} files, {} MiB, {failed} unreadable",
                    read.len(),
                    bytes / 1024 / 1024
                ),
            );
        }
        if round == 0 {
            lines = read
                .into_iter()
                .map(|(record, streamed, digest)| {
                    let streamed =
                        streamed.map_or_else(|error| format!("{error:#}"), |read| read.to_string());
                    format!("{record}\t{streamed}\t{digest:016x}")
                })
                .collect();
        }
    }
    println!("  digest {:016x}", digest(&lines));
    options.dump("files", lines)
}
fn heads(volume: &NtfsVolume<'_>, files: &[(u64, u64)], options: &Options) -> Result<()> {
    let mut lines = Vec::new();
    let mut buffer = vec![0u8; 4096];
    for round in 0..options.rounds {
        let mut count = 0;
        let started = Instant::now();
        for (_, record) in sample(files, options.files) {
            let mut filled = 0;
            let opened = volume.with_range_reader(record, &mut |read_at| {
                filled = read_at(0, &mut buffer)?;
                Ok(())
            });
            count += 1;
            if round == 0 {
                let mut hasher = DefaultHasher::new();
                hasher.write(&buffer[..filled]);
                lines.push(format!(
                    "{record}\t{filled}\t{:016x}\t{:?}",
                    hasher.finish(),
                    opened.err().map(|error| format!("{error:#}"))
                ));
            }
        }
        if round > 0 || options.rounds == 1 {
            report("heads", started.elapsed(), count, format!("{count} files"));
        }
    }
    println!("  digest {:016x}", digest(&lines));
    options.dump("heads", lines)
}

fn ranges(volume: &NtfsVolume<'_>, files: &[(u64, u64)]) -> Result<()> {
    let mut largest = files.to_vec();
    largest.sort_unstable_by(|left, right| right.cmp(left));
    let mut fragmented: Vec<(usize, u64, u64)> = Vec::new();
    for &(size, record) in largest.iter().take(2_000) {
        let Ok(metadata) = volume.record_metadata(record) else {
            continue;
        };
        let extents = metadata
            .attributes
            .iter()
            .filter(|attribute| attribute.attribute_type == 0x80 && attribute.name.is_empty())
            .map(|attribute| attribute.extents.len())
            .sum();
        fragmented.push((extents, size, record));
    }
    fragmented.sort_unstable_by(|left, right| right.cmp(left));
    let mut lines = Vec::new();
    for &(extents, size, record) in fragmented.iter().take(FRAGMENTED_FILES) {
        // A fixed multiplier spreads the offsets over the file.
        let offsets: Vec<u64> = (0..RANGE_READS as u64)
            .map(|index| index.wrapping_mul(0x9E37_79B9_7F4A_7C15) % size.max(1))
            .collect();
        let mut buffer = vec![0u8; RANGE_BYTES];
        let mut elapsed = Duration::ZERO;
        volume.with_range_reader(record, &mut |read_at| {
            for &offset in &offsets {
                let started = Instant::now();
                let filled = read_at(offset, &mut buffer)?;
                elapsed += started.elapsed();
                let mut hasher = DefaultHasher::new();
                hasher.write(&buffer[..filled]);
                lines.push(format!("{record}\t{offset}\t{:016x}", hasher.finish()));
            }
            Ok(())
        })?;
        report(
            "ranges in place",
            elapsed,
            offsets.len(),
            format!("{extents} extents, {} MiB", size / 1024 / 1024),
        );
        let started = Instant::now();
        for &offset in offsets.iter().take(RANGE_READS / 4) {
            volume.read_range(record, offset, RANGE_BYTES)?;
        }
        report(
            "ranges reopened",
            started.elapsed(),
            RANGE_READS / 4,
            String::new(),
        );
    }
    println!("  digest {:016x}", digest(&lines));
    Ok(())
}

fn named_streams(
    image: &Arc<EvidenceSession>,
    volume_key: &str,
    streams: &[NtfsAdsStream],
    options: &Options,
) -> Result<()> {
    let sample: Vec<&NtfsAdsStream> = streams
        .iter()
        .filter(|stream| stream.size > 0 && stream.size <= 1024 * 1024)
        .step_by((streams.len() / 2_000).max(1))
        .collect();
    if sample.is_empty() {
        return Ok(());
    }
    let mut session = FsSession::new(image);
    let mut lines = Vec::new();
    let started = Instant::now();
    for stream in &sample {
        let id = format!(
            "ntfs-ads:{volume_key}:{}:{}",
            stream.record_number,
            hex::encode(stream.name.as_bytes())
        );
        let content = session.read_file_limited(&id, 1024 * 1024);
        let mut hasher = DefaultHasher::new();
        let length = content.as_ref().map_or(0, Vec::len);
        hasher.write(content.as_deref().unwrap_or_default());
        lines.push(format!("{id}\t{length}\t{:016x}", hasher.finish()));
    }
    report(
        "streams",
        started.elapsed(),
        sample.len(),
        format!("{} streams", sample.len()),
    );
    println!("  digest {:016x}", digest(&lines));
    options.dump("streams", lines)
}

fn journal(volume: &NtfsVolume<'_>, options: &Options) -> Result<()> {
    let cancel = CancellationToken::new();
    for round in 0..options.rounds {
        let mut sum = 0u64;
        let started = Instant::now();
        let records = volume.visit_usn_journal(&cancel, |record| {
            if round == 0 {
                let mut hasher = DefaultHasher::new();
                format!("{record:?}").hash(&mut hasher);
                sum = sum.wrapping_add(hasher.finish());
            }
            Ok(())
        })?;
        // The first round also hashes every record.
        if round > 0 || options.rounds == 1 {
            report(
                "usn",
                started.elapsed(),
                records as usize,
                format!("{records} records"),
            );
        }
        if round == 0 {
            println!("  digest {sum:016x}");
        }
    }
    Ok(())
}
