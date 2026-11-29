//! Time the Docker read paths of one evidence file.
//!
//! * A disk image holding a Docker Engine data root (`/var/lib/docker`,
//!   overlay2): container discovery, layer composition, a walk of every
//!   container, the persisted index build and its cold reload, and file reads.
//! * A `docker save` / OCI image archive: open (layer decoding and merge), a
//!   full walk and file reads.
//!
//! Usage: just run-example-fast bench_docker <evidence> [--reads N] [--container TEXT] [--no-index]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use lovelycarve_lib::core::catalog::host_docker_index::{self, CaseTarget, PrepareMode};
use lovelycarve_lib::core::evidence::image::PartitionKind;
use lovelycarve_lib::core::filesystem::docker::host_docker::{self, HostDockerNodeId};
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::tree::fs_tree::{self, FsNode, FsSession, NodeKind};
use lovelycarve_lib::core::filesystem::volumes::docker as docker_volume;
use lovelycarve_lib::core::filesystem::volumes::ext4::{open_ext4_source, Ext4Source};

const IMAGE_ID: &str = "bench-docker";
const READ_BYTES: usize = 64 * 1024;
const BUILT_AT: &str = "2026-11-29T00:00:00.000Z";

struct Options {
    evidence: String,
    reads: usize,
    container: Option<String>,
    index: bool,
    /// Write every walked node as `path<TAB>kind<TAB>size<TAB>inode`.
    dump: Option<String>,
}

fn parse_options() -> Result<Options> {
    let mut arguments = std::env::args().skip(1);
    let mut options = Options {
        evidence: String::new(),
        reads: 500,
        container: None,
        index: true,
        dump: None,
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--dump" => options.dump = Some(arguments.next().context("--dump needs a file")?),
            "--reads" => {
                options.reads = arguments
                    .next()
                    .context("--reads needs a count")?
                    .parse()
                    .context("--reads needs a number")?;
            }
            "--container" => {
                options.container = Some(arguments.next().context("--container needs a name")?);
            }
            "--no-index" => options.index = false,
            _ if options.evidence.is_empty() => options.evidence = argument,
            other => bail!("unexpected argument: {other}"),
        }
    }
    if options.evidence.is_empty() {
        bail!(
            "usage: bench_docker <evidence> [--reads N] [--container TEXT] [--no-index] [--dump FILE]"
        );
    }
    Ok(options)
}

/// The in-image path of a walked node, for `--dump`.
fn node_path(node: &FsNode) -> String {
    match host_docker::parse_host_docker_id(&node.id) {
        Some(HostDockerNodeId::Container { path, .. }) => path,
        _ => docker_volume::parse_docker_id(&node.id).unwrap_or_else(|| node.id.clone()),
    }
}

fn write_dump(path: &str, nodes: &[FsNode]) -> Result<()> {
    let mut lines = nodes
        .iter()
        .map(|node| {
            format!(
                "{}\t{:?}\t{}\t{}",
                node_path(node),
                node.kind,
                node.size,
                node.inode
                    .map_or_else(String::new, |inode| inode.to_string())
            )
        })
        .collect::<Vec<_>>();
    lines.sort();
    std::fs::write(path, lines.join("\n") + "\n").with_context(|| format!("write {path}"))
}

fn main() -> Result<()> {
    let options = parse_options()?;
    let started = Instant::now();
    let image = Arc::new(EvidenceSession::open_with_id(IMAGE_ID, &options.evidence)?);
    report("open evidence", started.elapsed());
    if let Some(docker) = image.docker.as_ref() {
        println!(
            "docker archive: {} layers, {}",
            docker.layers().len(),
            docker.repo_tags().join(", ")
        );
        for layer in docker.layers() {
            println!(
                "  {} compressed {} B, uncompressed {} B",
                layer.media_type, layer.compressed_size, layer.uncompressed_size
            );
        }
        let nodes = timed_walk(&image, "docker:")?;
        println!("  merged entries: {}", nodes.len());
        if let Some(dump) = &options.dump {
            write_dump(dump, &nodes)?;
        }
        time_reads(&image, &regular_files(&nodes), options.reads)?;
        return Ok(());
    }
    bench_host_docker(&image, &options)
}

fn regular_files(nodes: &[FsNode]) -> Vec<FsNode> {
    nodes
        .iter()
        .filter(|node| node.kind == NodeKind::File && node.size > 0)
        .cloned()
        .collect()
}

fn bench_host_docker(image: &Arc<EvidenceSession>, options: &Options) -> Result<()> {
    time_ext4_opens(image)?;
    let started = Instant::now();
    let group = host_docker::root_node(image).context("no Docker containers found")?;
    report("discover containers", started.elapsed());
    let containers = host_docker::children(image, &HostDockerNodeId::Group)?;
    println!("  containers: {}", containers.len());
    for container in &containers {
        println!("    {}", container.name);
    }
    let selected = containers
        .iter()
        .filter(|container| {
            options
                .container
                .as_deref()
                .is_none_or(|text| container.name.contains(text) || container.id.contains(text))
        })
        .collect::<Vec<_>>();
    let mut all_nodes = Vec::new();
    for container in &selected {
        println!("container {}", container.name);
        let id = host_docker::parse_host_docker_id(&container.id).context("container id")?;
        let started = Instant::now();
        let root_entries = host_docker::children(image, &id)?;
        report("  compose layers", started.elapsed());
        println!("    root entries: {}", root_entries.len());
        let nodes = timed_walk(image, &container.id)?;
        println!(
            "    merged entries: {}, files: {}",
            nodes.len(),
            regular_files(&nodes).len()
        );
        all_nodes.extend(nodes);
    }
    debug_assert!(!group.id.is_empty());
    if let Some(dump) = &options.dump {
        write_dump(dump, &all_nodes)?;
    }
    if options.index {
        time_index(image, options, &selected)?;
    }
    time_reads(image, &regular_files(&all_nodes), options.reads)
}

/// Builds the persisted index of each selected container like the desktop
/// does, then reopens the evidence and restores the mapping from the cache.
fn time_index(
    image: &Arc<EvidenceSession>,
    options: &Options,
    containers: &[&FsNode],
) -> Result<()> {
    let work = tempfile::tempdir().context("create work directory")?;
    let target = CaseTarget {
        cache_dir: work.path().join("cache"),
        staging_dir: work.path().join("staging"),
        published: None,
    };
    for container in containers {
        let started = Instant::now();
        let prepared = host_docker_index::prepare(
            image,
            &container.id,
            Some(&target),
            PrepareMode::Build,
            BUILT_AT.into(),
        )?;
        report(
            &format!(
                "index build {} ({} entries)",
                container.name, prepared.entry_count
            ),
            started.elapsed(),
        );
        println!("    cache: {}", directory_size(&target.cache_dir)?);
    }
    let started = Instant::now();
    let reopened = Arc::new(EvidenceSession::open_with_id(IMAGE_ID, &options.evidence)?);
    host_docker::root_node(&reopened).context("no Docker containers after reopen")?;
    report("reopen + discover", started.elapsed());
    for container in containers {
        let started = Instant::now();
        host_docker_index::prepare(
            &reopened,
            &container.id,
            Some(&target),
            PrepareMode::Status,
            BUILT_AT.into(),
        )?;
        report(
            &format!("cold mapping load {}", container.name),
            started.elapsed(),
        );
        let id = host_docker::parse_host_docker_id(&container.id).context("container id")?;
        let started = Instant::now();
        host_docker::children(&reopened, &id)?;
        report("  first listing after load", started.elapsed());
    }
    Ok(())
}

fn time_ext4_opens(image: &Arc<EvidenceSession>) -> Result<()> {
    for partition in &image.partitions {
        if partition.kind != PartitionKind::Ext4 {
            continue;
        }
        const OPENS: u32 = 10;
        let started = Instant::now();
        for _ in 0..OPENS {
            open_ext4_source(image.disk_image(), Ext4Source::Partition(partition.id))?;
        }
        report(
            &format!("ext4 part:{} open (mean of {OPENS})", partition.id),
            started.elapsed() / OPENS,
        );
    }
    Ok(())
}

fn timed_walk(image: &Arc<EvidenceSession>, root: &str) -> Result<Vec<FsNode>> {
    let started = Instant::now();
    let mut pending = vec![root.to_string()];
    let mut nodes = Vec::new();
    while let Some(id) = pending.pop() {
        for node in fs_tree::children_for_image(image, &id)? {
            if node.kind == NodeKind::Dir {
                pending.push(node.id.clone());
            }
            nodes.push(node);
        }
    }
    report("  walk", started.elapsed());
    Ok(nodes)
}

fn time_reads(image: &Arc<EvidenceSession>, files: &[FsNode], count: usize) -> Result<()> {
    if files.is_empty() || count == 0 {
        return Ok(());
    }
    let step = (files.len() / count).max(1);
    let sample = files.iter().step_by(step).take(count).collect::<Vec<_>>();
    let mut bytes = 0usize;
    let started = Instant::now();
    for file in &sample {
        bytes += fs_tree::read_file_limited(image, &file.id, READ_BYTES)?.len();
    }
    report(
        &format!(
            "read {} files, fresh session each ({bytes} B)",
            sample.len()
        ),
        started.elapsed(),
    );
    let started = Instant::now();
    for file in &sample {
        fs_tree::file_stat(image, &file.id)?;
    }
    report("stat, fresh session each", started.elapsed());
    let started = Instant::now();
    for file in &sample {
        fs_tree::read_file_range(image, &file.id, file.size / 2, 4096)?;
    }
    report(
        "ranged read at mid-file, fresh session each",
        started.elapsed(),
    );
    let started = Instant::now();
    let mut session = FsSession::new(image);
    for file in &sample {
        session.read_file_limited(&file.id, READ_BYTES)?;
        session.file_stat(&file.id)?;
    }
    report("read + stat, one session", started.elapsed());
    Ok(())
}

fn directory_size(path: &Path) -> Result<String> {
    let mut total = 0u64;
    for entry in std::fs::read_dir(path)? {
        total += entry?.metadata()?.len();
    }
    Ok(format!("{:.1} MiB", total as f64 / (1024.0 * 1024.0)))
}

fn report(label: &str, elapsed: Duration) {
    println!("{label:<52} {:>10.1} ms", elapsed.as_secs_f64() * 1000.0);
}
