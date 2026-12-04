//! Export helpers for filesystem tree nodes.
//!
//! The command layer already owns IPC and progress events; this module keeps
//! the directory / ZIP export logic out of the broad `fs_tree` dispatcher while
//! preserving the public `fs_tree::...` re-exports used by existing callers.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use tokio_util::sync::CancellationToken;

use crate::core::common::error::Failure;
use crate::core::common::export::write_new;
use crate::core::evidence::image::ReadFaultReport;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::fs_dispatch::MissingDataStream;
use crate::core::filesystem::tree::fs_tree::{stream_file_chunks, FsSession, NodeKind};
use crate::core::filesystem::unalloc::is_virtual_unalloc_id;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct FsExportResult {
    pub bytes_written: u64,
    #[serde(flatten)]
    pub read_faults: ReadFaultReport,
}

/// A file or directory an export lacks: it could not be read, or not be
/// written.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FsExportFailure {
    pub node_id: String,
    /// Its path below the exported directory.
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct FsExportSummary {
    pub file_count: u64,
    pub dir_count: u64,
    pub bytes_written: u64,
    /// Entries with nothing to export: links, unallocated space and files
    /// without a data stream.
    pub skipped_count: u64,
    pub skipped_deleted: u64,
    /// Files and directories missing because of an error.
    pub failed_count: u64,
    /// The first of them.
    pub failures: Vec<FsExportFailure>,
    pub truncated: bool,
    pub cancelled: bool,
    #[serde(flatten)]
    pub read_faults: ReadFaultReport,
}

impl FsExportSummary {
    fn fail(&mut self, node_id: &str, path: &str, error: &anyhow::Error) {
        tracing::warn!("export: {path} ({node_id}) is missing: {error:#}");
        self.failed_count += 1;
        if self.failures.len() < EXPORT_MAX_NAMED_FAILURES {
            self.failures.push(FsExportFailure {
                node_id: node_id.to_string(),
                path: path.to_string(),
                error: format!("{error:#}"),
            });
        }
    }
}

const EXPORT_DIR_MAX_ENTRIES: u64 = 200_000;
const EXPORT_DIR_MAX_DEPTH: usize = 64;
/// The most failures a summary names. It counts all of them.
const EXPORT_MAX_NAMED_FAILURES: usize = 20;

/// Writes one file to `destination`, publishing it only once complete. A
/// cancellation stops the stream at its next chunk or after the final flush,
/// and nothing is published.
pub fn export_file(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    destination: &Path,
    cancel: &CancellationToken,
) -> anyhow::Result<u64> {
    image.require_source()?;
    write_new(destination, |file| {
        let written = stream_file_chunks(image, node_id, 1024 * 1024, |chunk| {
            anyhow::ensure!(
                !cancel.is_cancelled(),
                Failure::cancelled("export cancelled")
            );
            file.write_all(chunk)?;
            Ok(())
        })?;
        // Flushing a large file can take as long as writing it; a
        // cancellation meanwhile still keeps it from being published.
        file.sync_all()?;
        anyhow::ensure!(
            !cancel.is_cancelled(),
            Failure::cancelled("export cancelled")
        );
        Ok(written)
    })
}

pub fn export_file_with_fault_report(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    destination: &Path,
    cancel: &CancellationToken,
) -> anyhow::Result<FsExportResult> {
    let (result, read_faults) =
        image.collect_read_faults(|| export_file(image, node_id, destination, cancel));
    Ok(FsExportResult {
        bytes_written: result?,
        read_faults,
    })
}

/// Recursively writes every regular file under `node_id` into `destination`.
pub fn export_dir(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    destination: &Path,
    cancel: &CancellationToken,
    on_progress: &dyn Fn(&FsExportSummary, Option<&str>),
) -> anyhow::Result<FsExportSummary> {
    image.require_source()?;
    if node_id.trim().is_empty() {
        anyhow::bail!(Failure::invalid_input(
            "export_dir requires a directory node id"
        ));
    }
    if let Some(parent) = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(destination)?;
    let mut summary = FsExportSummary::default();
    on_progress(&summary, None);
    let mut visited = HashSet::new();
    let mut session = FsSession::new(image);
    export_dir_walk(
        &mut session,
        node_id,
        destination,
        "",
        "",
        &mut summary,
        0,
        cancel,
        on_progress,
        &mut visited,
    )?;
    on_progress(&summary, None);
    Ok(summary)
}

pub fn export_dir_with_fault_report(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    destination: &Path,
    cancel: &CancellationToken,
    on_progress: &dyn Fn(&FsExportSummary, Option<&str>),
) -> anyhow::Result<FsExportSummary> {
    let (result, read_faults) =
        image.collect_read_faults(|| export_dir(image, node_id, destination, cancel, on_progress));
    let mut summary = result?;
    summary.read_faults = read_faults;
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn export_dir_walk(
    session: &mut FsSession<'_>,
    node_id: &str,
    target: &Path,
    rel_path: &str,
    source_path: &str,
    summary: &mut FsExportSummary,
    depth: usize,
    cancel: &CancellationToken,
    on_progress: &dyn Fn(&FsExportSummary, Option<&str>),
    visited: &mut HashSet<String>,
) -> anyhow::Result<()> {
    if summary.cancelled || cancel.is_cancelled() {
        summary.cancelled = true;
        return Ok(());
    }
    if summary.file_count + summary.dir_count >= EXPORT_DIR_MAX_ENTRIES {
        summary.truncated = true;
        return Ok(());
    }
    if depth > EXPORT_DIR_MAX_DEPTH {
        summary.truncated = true;
        return Ok(());
    }
    if !visited.insert(node_id.to_string()) {
        return Ok(());
    }
    let children = session.children(node_id)?;
    tracing::trace!(
        "export_dir_walk node={node_id} depth={depth} children={} target={:?}",
        children.len(),
        target,
    );
    for child in children {
        if cancel.is_cancelled() {
            summary.cancelled = true;
            break;
        }
        if summary.file_count + summary.dir_count >= EXPORT_DIR_MAX_ENTRIES {
            summary.truncated = true;
            break;
        }
        if child.deleted {
            tracing::trace!(
                "export_dir: skip deleted id={} name={:?} kind={:?}",
                child.id,
                child.name,
                child.kind,
            );
            summary.skipped_deleted += 1;
            continue;
        }
        if is_virtual_unalloc_id(&child.id) {
            summary.skipped_count += 1;
            continue;
        }
        let safe = sanitize_export_component(&child.name);
        let child_path = unique_export_path(target, &safe);
        let child_source = format!("{source_path}/{}", child.name);
        let child_rel = if rel_path.is_empty() {
            safe.clone()
        } else {
            format!("{rel_path}/{safe}")
        };
        on_progress(summary, Some(&child_rel));
        match child.kind {
            NodeKind::Dir => {
                if let Err(err) = fs::create_dir(&child_path) {
                    let error = anyhow::Error::new(err)
                        .context(format!("create directory {}", child_path.display()));
                    summary.fail(&child.id, &child_source, &error);
                    continue;
                }
                tracing::trace!(
                    "export_dir: mkdir id={} name={:?} path={:?}",
                    child.id,
                    child.name,
                    child_path,
                );
                summary.dir_count += 1;
                if let Err(err) = export_dir_walk(
                    session,
                    &child.id,
                    &child_path,
                    &child_rel,
                    &child_source,
                    summary,
                    depth + 1,
                    cancel,
                    on_progress,
                    visited,
                ) {
                    summary.fail(&child.id, &child_source, &err);
                }
                if summary.cancelled {
                    break;
                }
            }
            NodeKind::File => {
                let mut bytes_written = 0u64;
                let res = write_new(&child_path, |file| {
                    session.stream_file(&child.id, 1024 * 1024, |chunk| {
                        if cancel.is_cancelled() {
                            anyhow::bail!(Failure::cancelled("export cancelled"));
                        }
                        file.write_all(chunk)?;
                        bytes_written += chunk.len() as u64;
                        Ok(())
                    })
                });
                match res {
                    Ok(_) => {
                        tracing::trace!(
                            "export_dir: file id={} name={:?} bytes={bytes_written} path={:?}",
                            child.id,
                            child.name,
                            child_path,
                        );
                        summary.file_count += 1;
                        summary.bytes_written += bytes_written;
                    }
                    Err(err) => {
                        if cancel.is_cancelled() {
                            tracing::debug!(
                                "export_dir: cancelled during stream id={} name={:?} bytes={bytes_written}",
                                child.id,
                                child.name,
                            );
                            summary.cancelled = true;
                            break;
                        }
                        if err.is::<MissingDataStream>() {
                            summary.skipped_count += 1;
                        } else {
                            summary.fail(&child.id, &child_source, &err);
                        }
                    }
                }
            }
            NodeKind::Symlink | NodeKind::Unallocated => {
                tracing::trace!(
                    "export_dir: skip kind={:?} id={} name={:?}",
                    child.kind,
                    child.id,
                    child.name,
                );
                summary.skipped_count += 1;
            }
        }
    }
    Ok(())
}

/// Recursively packages every regular file under `node_id` into a single ZIP
/// archive.
pub fn export_dir_zip(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    archive_path: &Path,
    cancel: &CancellationToken,
    on_progress: &dyn Fn(&FsExportSummary, Option<&str>),
) -> anyhow::Result<FsExportSummary> {
    image.require_source()?;
    if node_id.trim().is_empty() {
        anyhow::bail!(Failure::invalid_input(
            "export_dir_zip requires a directory node id"
        ));
    }
    if let Some(parent) = archive_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    write_new(archive_path, |file| {
        let mut writer = zip::ZipWriter::new(file);
        let file_opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        let dir_opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o755);

        let mut summary = FsExportSummary::default();
        let mut taken: HashSet<String> = HashSet::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut session = FsSession::new(image);
        on_progress(&summary, None);

        zip_walk(
            &mut session,
            node_id,
            "",
            "",
            &mut writer,
            &file_opts,
            &dir_opts,
            &mut summary,
            &mut taken,
            0,
            cancel,
            on_progress,
            &mut visited,
        )?;
        on_progress(&summary, None);

        let inner = writer.finish()?;
        inner.flush()?;
        Ok(summary)
    })
}

pub fn export_dir_zip_with_fault_report(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    archive_path: &Path,
    cancel: &CancellationToken,
    on_progress: &dyn Fn(&FsExportSummary, Option<&str>),
) -> anyhow::Result<FsExportSummary> {
    let (result, read_faults) = image
        .collect_read_faults(|| export_dir_zip(image, node_id, archive_path, cancel, on_progress));
    let mut summary = result?;
    summary.read_faults = read_faults;
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn zip_walk(
    session: &mut FsSession<'_>,
    node_id: &str,
    rel_path: &str,
    source_path: &str,
    writer: &mut zip::ZipWriter<&mut File>,
    file_opts: &zip::write::SimpleFileOptions,
    dir_opts: &zip::write::SimpleFileOptions,
    summary: &mut FsExportSummary,
    taken: &mut HashSet<String>,
    depth: usize,
    cancel: &CancellationToken,
    on_progress: &dyn Fn(&FsExportSummary, Option<&str>),
    visited: &mut HashSet<String>,
) -> anyhow::Result<()> {
    if summary.cancelled || cancel.is_cancelled() {
        summary.cancelled = true;
        return Ok(());
    }
    if summary.file_count + summary.dir_count >= EXPORT_DIR_MAX_ENTRIES {
        summary.truncated = true;
        return Ok(());
    }
    if depth > EXPORT_DIR_MAX_DEPTH {
        summary.truncated = true;
        return Ok(());
    }
    if !visited.insert(node_id.to_string()) {
        return Ok(());
    }
    let children = session.children(node_id)?;
    tracing::trace!(
        "zip_walk node={node_id} depth={depth} children={} rel={rel_path:?}",
        children.len(),
    );
    for child in children {
        if cancel.is_cancelled() {
            summary.cancelled = true;
            break;
        }
        if summary.file_count + summary.dir_count >= EXPORT_DIR_MAX_ENTRIES {
            summary.truncated = true;
            break;
        }
        if child.deleted {
            tracing::trace!(
                "export_dir_zip: skip deleted id={} name={:?} kind={:?}",
                child.id,
                child.name,
                child.kind,
            );
            summary.skipped_deleted += 1;
            continue;
        }
        if is_virtual_unalloc_id(&child.id) {
            summary.skipped_count += 1;
            continue;
        }
        let safe = sanitize_export_component(&child.name);
        let child_source = format!("{source_path}/{}", child.name);
        let raw_rel = if rel_path.is_empty() {
            safe.clone()
        } else {
            format!("{rel_path}/{safe}")
        };
        let child_rel = unique_zip_path(taken, &raw_rel);
        taken.insert(child_rel.clone());
        on_progress(summary, Some(&child_rel));

        match child.kind {
            NodeKind::Dir => {
                let dir_entry = format!("{child_rel}/");
                if let Err(err) = writer.add_directory(dir_entry.as_str(), *dir_opts) {
                    let error = anyhow::Error::new(err).context("add ZIP directory");
                    summary.fail(&child.id, &child_source, &error);
                    continue;
                }
                tracing::trace!("export_dir_zip: dir id={} entry={dir_entry:?}", child.id);
                summary.dir_count += 1;
                if let Err(err) = zip_walk(
                    session,
                    &child.id,
                    &child_rel,
                    &child_source,
                    writer,
                    file_opts,
                    dir_opts,
                    summary,
                    taken,
                    depth + 1,
                    cancel,
                    on_progress,
                    visited,
                ) {
                    summary.fail(&child.id, &child_source, &err);
                }
                if summary.cancelled {
                    break;
                }
            }
            NodeKind::File => {
                if let Err(err) = writer.start_file(child_rel.as_str(), *file_opts) {
                    let error = anyhow::Error::new(err).context("add ZIP member");
                    summary.fail(&child.id, &child_source, &error);
                    continue;
                }
                let mut bytes_written = 0u64;
                let res = session.stream_file(&child.id, 1024 * 1024, |chunk| {
                    if cancel.is_cancelled() {
                        anyhow::bail!(Failure::cancelled("export cancelled"));
                    }
                    writer.write_all(chunk)?;
                    bytes_written += chunk.len() as u64;
                    Ok(())
                });
                match res {
                    Ok(_) => {
                        tracing::trace!(
                            "export_dir_zip: file id={} entry={child_rel:?} bytes={bytes_written}",
                            child.id,
                        );
                        summary.file_count += 1;
                        summary.bytes_written += bytes_written;
                    }
                    // Nothing was read: the member stays, empty.
                    Err(err) if err.is::<MissingDataStream>() => summary.skipped_count += 1,
                    Err(err) => {
                        // The part written so far must not pass for the file.
                        writer.abort_file()?;
                        if cancel.is_cancelled() {
                            tracing::debug!(
                                "export_dir_zip: cancelled during stream id={} entry={child_rel:?} bytes={bytes_written}",
                                child.id,
                            );
                            summary.cancelled = true;
                            break;
                        }
                        summary.fail(&child.id, &child_source, &err);
                    }
                }
            }
            NodeKind::Symlink | NodeKind::Unallocated => {
                tracing::trace!(
                    "export_dir_zip: skip kind={:?} id={} name={:?}",
                    child.kind,
                    child.id,
                    child.name,
                );
                summary.skipped_count += 1;
            }
        }
    }
    Ok(())
}

fn unique_zip_path(taken: &HashSet<String>, raw: &str) -> String {
    if !taken.contains(raw) {
        return raw.to_string();
    }
    let (stem, ext) = match raw.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (raw.to_string(), String::new()),
    };
    for n in 1..=1024 {
        let candidate = format!("{stem}-{n}{ext}");
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    raw.to_string()
}

pub(crate) fn sanitize_export_component(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (ch as u32) < 0x20
        {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim_end_matches([' ', '.']);
    if trimmed.is_empty() {
        return "_".to_string();
    }
    // Win32 device names (`CON`, `aux.c`, `nul.txt`, `COM1`…) cannot be
    // created as regular files regardless of extension — Linux evidence hits
    // this routinely (e.g. `aux.c` in kernel trees). Prefix to keep the name
    // recognisable while making it a legal file name on every host.
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    if is_windows_device_name(stem) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn is_windows_device_name(stem: &str) -> bool {
    let upper = stem.trim_end_matches(' ').to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|port| {
                matches!(
                    port,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            }),
    }
}

fn unique_export_path(target: &Path, name: &str) -> PathBuf {
    let candidate = target.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    for n in 1..=1024 {
        let next = target.join(format!("{stem}-{n}{ext}"));
        if !next.exists() {
            return next;
        }
    }
    // Never fall back to the colliding path — that would overwrite an earlier
    // exported file. A random suffix is ugly but always distinct.
    target.join(format!("{stem}-{}{ext}", uuid::Uuid::new_v4().simple()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_exports_refuse_existing_destinations_without_cli_prechecks() {
        let directory = tempfile::tempdir().unwrap();
        let evidence = directory.path().join("evidence");
        fs::create_dir(&evidence).unwrap();
        fs::write(evidence.join("hello.txt"), b"authentic").unwrap();
        let image = Arc::new(EvidenceSession::open(&evidence).unwrap());
        let destination = directory.path().join("existing");
        fs::write(&destination, b"preserve").unwrap();
        let cancel = CancellationToken::new();
        let root = "folder:";
        assert!(export_dir_zip(&image, root, &destination, &cancel, &|_, _| {}).is_err());
        assert!(export_file(&image, "folder:68656c6c6f2e747874", &destination, &cancel).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"preserve");
        let tree = directory.path().join("tree");
        fs::create_dir(&tree).unwrap();
        assert!(export_dir(&image, root, &tree, &cancel, &|_, _| {}).is_err());
        assert_eq!(fs::read_dir(tree).unwrap().count(), 0);
    }

    #[test]
    fn invalid_single_file_export_leaves_no_partial_and_allows_retry() {
        let directory = tempfile::tempdir().unwrap();
        let evidence = directory.path().join("evidence");
        fs::create_dir(&evidence).unwrap();
        fs::write(evidence.join("hello.txt"), b"authentic").unwrap();
        let image = Arc::new(EvidenceSession::open(&evidence).unwrap());
        let destination = directory.path().join("retry");
        let cancel = CancellationToken::new();
        assert!(export_file(&image, "folder:", &destination, &cancel).is_err());
        assert!(!destination.exists());
        export_file(&image, "folder:68656c6c6f2e747874", &destination, &cancel).unwrap();
        assert_eq!(fs::read(destination).unwrap(), b"authentic");
    }

    #[test]
    fn cancelled_single_file_export_publishes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let evidence = directory.path().join("evidence");
        fs::create_dir(&evidence).unwrap();
        fs::write(evidence.join("hello.txt"), b"authentic").unwrap();
        let image = Arc::new(EvidenceSession::open(&evidence).unwrap());
        let output = directory.path().join("output");
        fs::create_dir(&output).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();

        let error = export_file_with_fault_report(
            &image,
            "folder:68656c6c6f2e747874",
            &output.join("hello.txt"),
            &cancel,
        )
        .unwrap_err();

        assert_eq!(
            crate::core::common::error::code_of(&error),
            Some(crate::core::common::error::ErrorCode::Cancelled)
        );
        // Neither the file nor its staging copy is left behind.
        assert_eq!(fs::read_dir(&output).unwrap().count(), 0);
    }

    #[test]
    fn a_directory_export_names_what_could_not_be_read() {
        use crate::core::filesystem::volumes::exfat::test_support::{damaged_volume, evidence};
        let (directory, image) = evidence(&damaged_volume());
        let cancel = CancellationToken::new();
        let tree = directory.path().join("tree");
        let archive = directory.path().join("tree.zip");
        let exports = [
            export_dir(&image, "part:0", &tree, &cancel, &|_, _| {}).unwrap(),
            export_dir_zip(&image, "part:0", &archive, &cancel, &|_, _| {}).unwrap(),
        ];
        for summary in exports {
            assert_eq!((summary.file_count, summary.dir_count), (2, 2));
            assert_eq!(summary.failed_count, 1);
            let [failure] = summary.failures.as_slice() else {
                panic!("{summary:?}");
            };
            assert_eq!(failure.path, "/broken");
            assert_eq!(
                failure.node_id,
                format!("exfat:part:0:{}", hex::encode("/broken"))
            );
            assert!(failure.error.contains("broken"), "{failure:?}");
            // The unallocated space has no place in an export, and is no failure.
            assert_eq!(summary.skipped_count, 1);
        }
        assert_eq!(fs::read(tree.join("fine/inner.txt")).unwrap().len(), 4);
    }

    #[test]
    fn files_without_a_data_stream_are_no_failure() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/vhd/tests/data/ntfs_fixed.vhd");
        let image = Arc::new(EvidenceSession::open(path).unwrap());
        let volume = format!("part:{}", image.partitions[0].id);
        let directory = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let tree = directory.path().join("tree");
        let archive = directory.path().join("tree.zip");
        for summary in [
            export_dir(&image, &volume, &tree, &cancel, &|_, _| {}).unwrap(),
            export_dir_zip(&image, &volume, &archive, &cancel, &|_, _| {}).unwrap(),
        ] {
            // $Secure has only a named stream.
            assert_eq!(summary.failed_count, 0, "{summary:?}");
            assert!(summary.file_count > 0 && summary.skipped_count > 0);
        }
    }

    #[test]
    fn a_file_that_breaks_off_leaves_nothing_in_the_archive() {
        use crate::core::filesystem::volumes::exfat::test_support::{damaged_volume, evidence};
        let (directory, image) = evidence(&damaged_volume());
        let archive = directory.path().join("tree.zip");
        let cancel = CancellationToken::new();
        // Cancelled while the last file is being read.
        let summary = export_dir_zip(&image, "part:0", &archive, &cancel, &|_, path| {
            if path == Some("kept.txt") {
                cancel.cancel();
            }
        })
        .unwrap();
        assert!(summary.cancelled);
        assert_eq!((summary.file_count, summary.bytes_written), (1, 4));
        let mut zip = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        let names: Vec<String> = zip
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        assert_eq!(names, ["broken/", "fine/", "fine/inner.txt"]);
        let mut inner = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name("fine/inner.txt").unwrap(), &mut inner)
            .unwrap();
        assert_eq!(inner.len(), 4);
    }

    #[test]
    fn preserves_leading_dot_for_hidden_files() {
        assert_eq!(sanitize_export_component(".local"), ".local");
        assert_eq!(sanitize_export_component(".bashrc"), ".bashrc");
        assert_eq!(sanitize_export_component(".ssh"), ".ssh");
        assert_eq!(sanitize_export_component(".config"), ".config");
    }

    #[test]
    fn strips_trailing_dots_and_spaces() {
        assert_eq!(sanitize_export_component("foo."), "foo");
        assert_eq!(sanitize_export_component("foo.. "), "foo");
        assert_eq!(sanitize_export_component("name   "), "name");
    }

    #[test]
    fn replaces_windows_reserved_chars() {
        assert_eq!(sanitize_export_component(r"a<b>c"), "a_b_c");
        assert_eq!(
            sanitize_export_component("a:b\"c|d?e*f/g\\h"),
            "a_b_c_d_e_f_g_h"
        );
    }

    #[test]
    fn prefixes_windows_device_names() {
        assert_eq!(sanitize_export_component("aux.c"), "_aux.c");
        assert_eq!(sanitize_export_component("CON"), "_CON");
        assert_eq!(sanitize_export_component("nul.tar.gz"), "_nul.tar.gz");
        assert_eq!(sanitize_export_component("com1"), "_com1");
        assert_eq!(sanitize_export_component("com10"), "com10");
        assert_eq!(sanitize_export_component("console.log"), "console.log");
        assert_eq!(sanitize_export_component("auxiliary"), "auxiliary");
    }

    #[test]
    fn collapses_empty_or_dots_only() {
        assert_eq!(sanitize_export_component(""), "_");
        assert_eq!(sanitize_export_component("."), "_");
        assert_eq!(sanitize_export_component(".."), "_");
        assert_eq!(sanitize_export_component("   "), "_");
    }
}
