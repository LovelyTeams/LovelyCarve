//! Time the ext2/3/4 read paths of one volume.
//!
//! Sections that read something print its digest next to the time, so two
//! builds can be compared for speed and for equal results.
//!
//! * `open`: opening the volume again, as every preview does
//! * `list`: the first listing of the root, which scans the journal, and the next
//! * `walk`: every directory, one after another
//! * `deleted`: what the removed directories the walk found hold, as far down as
//!   it goes, and every file in them read
//! * `files`: whole files by size, streamed and read in place
//! * `stat`: many files, each in a session of its own
//! * `ranges`: random 4 KiB reads in the largest files, those in most pieces
//!
//! Usage: just run-example-fast bench_ext <evidence> [--volume KEY] [--rounds N]
//! [--only a,b] [--dump FILE]

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use lovelycarve_lib::core::evidence::image::PartitionKind;
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::tree::fs_tree::{FsNode, FsSession, NodeKind};
use lovelycarve_lib::core::filesystem::volumes::ext4::{open_ext4_in_session, Ext4Source};
use lovelycarve_lib::core::filesystem::volumes::lvm::LvmVolume;
use sha2::{Digest, Sha256};

const IMAGE_ID: &str = "bench-ext";
const OPENS: u32 = 1000;
const STATS: usize = 2000;
const RANGE_READS: u64 = 1000;
/// Most bytes read of the files of one size.
const READ_BYTES: u64 = 2 << 30;

struct Options {
    evidence: String,
    volume: Option<String>,
    rounds: usize,
    only: Vec<String>,
    /// Write what the walk found as text, for `diff`.
    dump: Option<String>,
}

impl Options {
    fn parse() -> Result<Self> {
        const USAGE: &str =
            "usage: bench_ext <evidence> [--volume KEY] [--rounds N] [--only a,b] [--dump FILE]";
        let mut options = Self {
            evidence: String::new(),
            volume: None,
            rounds: 3,
            only: Vec::new(),
            dump: None,
        };
        let mut arguments = std::env::args().skip(1);
        while let Some(argument) = arguments.next() {
            let mut value = || arguments.next().context(USAGE);
            match argument.as_str() {
                "--volume" => options.volume = Some(value()?),
                "--rounds" => options.rounds = value()?.parse()?,
                "--only" => options.only = value()?.split(',').map(str::to_string).collect(),
                "--dump" => options.dump = Some(value()?),
                _ if options.evidence.is_empty() => options.evidence = argument,
                _ => bail!(USAGE),
            }
        }
        if options.evidence.is_empty() {
            bail!(USAGE);
        }
        Ok(options)
    }

    fn runs(&self, section: &str) -> bool {
        self.only.is_empty() || self.only.iter().any(|only| only == section)
    }
}

/// The ext volumes of `image` with their keys.
fn ext_volumes(image: &Arc<EvidenceSession>) -> Vec<(String, Ext4Source)> {
    let mut volumes = Vec::new();
    for partition in &image.partitions {
        let part_id = partition.id;
        if partition.kind == PartitionKind::Ext4 {
            volumes.push((format!("part:{part_id}"), Ext4Source::Partition(part_id)));
        }
        if partition.kind != PartitionKind::Lvm {
            continue;
        }
        let Ok(lvm) = LvmVolume::open(image, partition) else {
            continue;
        };
        for volume in &lvm.logical_volumes {
            if volume.kind == PartitionKind::Ext4 {
                let lv_index = volume.index;
                volumes.push((
                    format!("lvm:{part_id}:{lv_index}"),
                    Ext4Source::Lvm { part_id, lv_index },
                ));
            }
        }
    }
    volumes
}

fn millis(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.0
}

fn micros_each(elapsed: Duration, count: usize) -> f64 {
    elapsed.as_secs_f64() * 1e6 / count.max(1) as f64
}

fn main() -> Result<()> {
    let options = Options::parse()?;
    let open = || EvidenceSession::open_with_id(IMAGE_ID, &options.evidence).map(Arc::new);
    let image = open()?;
    let volumes = ext_volumes(&image);
    let keys: Vec<&str> = volumes.iter().map(|(key, _)| key.as_str()).collect();
    let (key, source) = match &options.volume {
        Some(wanted) => volumes.iter().find(|(key, _)| key == wanted),
        None => volumes.first(),
    }
    .with_context(|| format!("no such ext volume among {keys:?}"))?;
    println!("volume {key} of {keys:?}");

    let mut nodes: Vec<FsNode> = Vec::new();
    for round in 0..options.rounds {
        if options.runs("open") {
            let started = Instant::now();
            for _ in 0..OPENS {
                open_ext4_in_session(&image, *source)?;
            }
            let each = micros_each(started.elapsed(), OPENS as usize);
            println!("open    {each:>9.2} us each");
        }
        // Listings and walks start from an image nothing was read from yet.
        let fresh = open()?;
        let started = Instant::now();
        let root = FsSession::new(&fresh).children(key)?;
        let first = started.elapsed();
        if options.runs("list") {
            let started = Instant::now();
            FsSession::new(&fresh).children(key)?;
            println!(
                "list    {:>9.1} ms for the root with {} entries, then {:.2} ms",
                millis(first),
                root.len(),
                millis(started.elapsed())
            );
        }
        if options.runs("walk") {
            nodes = Vec::new();
        }
        let started = Instant::now();
        if nodes.is_empty() {
            nodes = walk(&fresh, key)?;
        }
        if options.runs("walk") {
            let elapsed = millis(started.elapsed());
            let text: Vec<String> = nodes.iter().map(|node| format!("{node:?}\n")).collect();
            let digest = digest(text.iter().map(String::as_bytes));
            println!(
                "walk    {elapsed:>9.1} ms, {} entries, {digest}",
                nodes.len()
            );
            if let Some(path) = options.dump.as_ref().filter(|_| round == 0) {
                std::fs::write(path, text.concat()).with_context(|| format!("write {path}"))?;
            }
        }
        if options.runs("deleted") {
            time_removed(&fresh, &nodes)?;
        }
        let mut files: Vec<&FsNode> = nodes
            .iter()
            .filter(|node| node.kind == NodeKind::File && !node.deleted && node.size > 0)
            .filter(|node| node.id.starts_with("ext4:"))
            .collect();
        if options.runs("files") {
            time_files(&image, &files)?;
        }
        if options.runs("stat") {
            let sample = files.iter().step_by((files.len() / STATS).max(1));
            let count = sample.len();
            let started = Instant::now();
            for node in sample {
                FsSession::new(&image).file_stat(&node.id)?;
            }
            let each = micros_each(started.elapsed(), count);
            println!("stat    {each:>9.1} us each, {count} files");
        }
        if options.runs("ranges") {
            files.sort_by_key(|node| std::cmp::Reverse(node.size));
            time_ranges(&image, &files)?;
        }
    }
    Ok(())
}

/// Everything below `key`, a directory that cannot be read left out.
fn walk(image: &Arc<EvidenceSession>, key: &str) -> Result<Vec<FsNode>> {
    let mut session = FsSession::new(image);
    let mut found = session.children(key)?;
    let mut next = 0;
    while let Some(node) = found.get(next) {
        next += 1;
        if node.kind == NodeKind::Dir && !node.deleted {
            let id = node.id.clone();
            match session.children(&id) {
                Ok(children) => found.extend(children),
                Err(error) => println!("{id}: {error:#}"),
            }
        }
    }
    Ok(found)
}

/// Lists the removed directories among `nodes` and the ones they hold, then
/// reads every file found in them.
fn time_removed(image: &Arc<EvidenceSession>, nodes: &[FsNode]) -> Result<()> {
    let started = Instant::now();
    let mut session = FsSession::new(image);
    let mut pending: Vec<&FsNode> = nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Dir && node.deleted)
        .collect();
    pending.reverse();
    let mut listed = HashSet::new();
    let mut found: Vec<FsNode> = Vec::new();
    let mut next = 0;
    loop {
        let directory = match pending.pop() {
            Some(directory) => directory.id.clone(),
            // What the removed directories found so far hold.
            None => match found[next..]
                .iter()
                .position(|node| node.kind == NodeKind::Dir)
            {
                Some(at) => {
                    next += at + 1;
                    found[next - 1].id.clone()
                }
                None => break,
            },
        };
        if !listed.insert(directory.clone()) {
            continue;
        }
        match session.children(&directory) {
            Ok(children) => found.extend(children),
            Err(error) => println!("{directory}: {error:#}"),
        }
    }
    let listing = started.elapsed();
    let text: Vec<String> = found.iter().map(|node| format!("{node:?}\n")).collect();
    let digest_of_entries = digest(text.iter().map(String::as_bytes));

    let started = Instant::now();
    let mut hasher = Sha256::new();
    let (mut files, mut bytes, mut unreadable) = (0usize, 0u64, 0usize);
    for node in found.iter().filter(|node| node.kind == NodeKind::File) {
        files += 1;
        let read = session.stream_file(&node.id, 1 << 20, |chunk| {
            hasher.update(chunk);
            bytes += chunk.len() as u64;
            Ok(())
        });
        if let Err(error) = read {
            unreadable += 1;
            println!("{}: {error:#}", node.id);
        }
    }
    println!(
        "deleted {:>9.1} ms for {} removed directories, {} entries, {digest_of_entries}; \
         {files} files read in {:.1} ms, {bytes} bytes, {unreadable} unreadable, {}",
        millis(listing),
        listed.len(),
        found.len(),
        millis(started.elapsed()),
        hex::encode(&hasher.finalize()[..8])
    );
    Ok(())
}

fn digest<'a>(parts: impl Iterator<Item = &'a [u8]>) -> String {
    let mut hasher = Sha256::new();
    parts.for_each(|part| hasher.update(part));
    hex::encode(&hasher.finalize()[..8])
}

fn time_files(image: &Arc<EvidenceSession>, files: &[&FsNode]) -> Result<()> {
    for (label, sizes) in [
        ("4 KiB", 1..=4096),
        ("64 KiB", 4097..=65536),
        ("1 MiB", 65537..=1 << 20),
        ("any size", (1 << 20) + 1..=u64::MAX),
    ] {
        let mut bytes = 0u64;
        let chosen: Vec<&&FsNode> = files
            .iter()
            .filter(|node| sizes.contains(&node.size))
            .take_while(|node| {
                let more = bytes < READ_BYTES;
                bytes += node.size;
                more
            })
            .collect();
        let mut session = FsSession::new(image);
        let mut hasher = Sha256::new();
        let started = Instant::now();
        for node in &chosen {
            session.stream_file(&node.id, 1 << 20, |chunk| {
                hasher.update(&chunk[..chunk.len().min(64)]);
                Ok(())
            })?;
        }
        let streamed = micros_each(started.elapsed(), chosen.len());
        let mut buffer = vec![0u8; 1 << 20];
        let started = Instant::now();
        for node in &chosen {
            let read = session.with_range_reader(&node.id, |read_at| {
                let mut offset = 0u64;
                while offset < node.size {
                    offset += read_at(offset, &mut buffer)? as u64;
                }
                anyhow::Ok(())
            })?;
            read.context("no random access")??;
        }
        println!(
            "files   {streamed:>9.1} us each streamed, {:.1} us in place, {} files up to {label}, {}",
            micros_each(started.elapsed(), chosen.len()),
            chosen.len(),
            hex::encode(&hasher.finalize()[..8])
        );
    }
    Ok(())
}

/// `files` are the largest ones first.
fn time_ranges(image: &Arc<EvidenceSession>, files: &[&FsNode]) -> Result<()> {
    let mut session = FsSession::new(image);
    let mut chosen = Vec::new();
    for node in files.iter().take(400) {
        chosen.push((session.file_stat(&node.id)?.data_runs.len(), *node));
    }
    chosen.sort_by_key(|(pieces, _)| std::cmp::Reverse(*pieces));
    for (pieces, node) in chosen.into_iter().take(3) {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut read = Vec::new();
        let started = Instant::now();
        for _ in 0..RANGE_READS {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let bytes = session.read_range_direct(&node.id, state % node.size, 4096)?;
            read.push(bytes.context("no random access")?);
        }
        println!(
            "ranges  {:>9.1} us each, {} MiB in {pieces} pieces, {}",
            micros_each(started.elapsed(), RANGE_READS as usize),
            node.size >> 20,
            digest(read.iter().map(Vec::as_slice))
        );
    }
    Ok(())
}
