//! Read-only Docker / OCI image archive composer.
//!
//! Accepts both the OCI image-layout tar (`index.json` + `oci-layout` +
//! `blobs/sha256/...`) and the legacy `docker save` tar (`manifest.json`).
//! Layers may be uncompressed (`vnd.oci.image.layer.v1.tar`), gzipped
//! (`...tar+gzip`) or zstd-compressed (`...tar+zstd`); the loader picks the
//! right decoder by media-type with a magic-byte fallback.
//!
//! The outer tar is mmap'd. Raw layers are served as slices of that mmap with
//! no copy. Compressed layers are decoded once when the image opens, one
//! layer per worker thread; small ones stay on the heap and large ones move to
//! a mapped delete-on-close file ([`layer_data`]). Each layer's tar headers
//! are indexed on the same worker, then the indexes merge bottom to top.
//!
//! Whiteout semantics follow the OCI image spec §"Layer / Whiteouts":
//!   * `dir/.wh.<name>` removes `dir/<name>` (and its descendants if it's a
//!     directory) from the accumulated tree before the current layer's own
//!     entries are merged in.
//!   * `dir/.wh..wh..opq` purges every entry inherited from a lower layer
//!     under `dir/`, but does not touch entries the current layer adds in
//!     the same step.
//!
//! Hardlinks resolve at merge-time to the link target's data location;
//! symlinks keep their target string and are resolved on `read()`. Parent
//! directories a layer tar leaves out are added as implicit directories.
//!
//! Hostile inputs are bounded: per-layer tar walks reject entries whose
//! path escapes the archive (`..`), absolute paths are stripped to
//! relative form, and decoded layer size is capped at 8 GiB.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Cursor;
use std::ops::Bound;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use memmap2::Mmap;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::core::common::error::Failure;
use crate::core::evidence::readers::docker_manifest::{
    load_manifest, OuterMemberIndex, ResolvedLayer,
};
use crate::core::evidence::readers::tar_image::TarImage;

mod layer_data;
mod merge;

use layer_data::{Compression, LayerBytes};

const MAX_DECODED_LAYER: u64 = 8 * 1024 * 1024 * 1024;

#[cfg(test)]
#[path = "docker_image/gzip_tests.rs"]
mod gzip_tests;

#[cfg(test)]
#[path = "docker_image/archive_tests.rs"]
mod archive_tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Hardlink,
    CharDevice,
    BlockDevice,
    Fifo,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mode: u32,
    pub mtime: i64,
    pub uid: u64,
    pub gid: u64,
    pub link_target: Option<String>,
    pub layer_index: usize,
    #[serde(skip)]
    location: Option<DataLoc>,
}

#[derive(Debug, Clone)]
struct DataLoc {
    layer_index: usize,
    offset_in_layer: u64,
    size: u64,
}

pub struct Layer {
    pub digest: String,
    pub media_type: String,
    pub uncompressed_size: u64,
    pub compressed_size: u64,
    bytes: LayerBytes,
}

impl std::fmt::Debug for Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Layer")
            .field("digest", &self.digest)
            .field("media_type", &self.media_type)
            .field("uncompressed_size", &self.uncompressed_size)
            .field("compressed_size", &self.compressed_size)
            .finish()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ImageConfig {
    #[serde(default)]
    pub architecture: Option<String>,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub config: Option<RuntimeConfig>,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RuntimeConfig {
    #[serde(rename = "User", default)]
    pub user: Option<String>,
    #[serde(rename = "Env", default)]
    pub env: Vec<String>,
    #[serde(rename = "Cmd", default)]
    pub cmd: Option<Vec<String>>,
    #[serde(rename = "Entrypoint", default)]
    pub entrypoint: Option<Vec<String>>,
    #[serde(rename = "WorkingDir", default)]
    pub working_dir: Option<String>,
    #[serde(rename = "Labels", default)]
    pub labels: serde_json::Map<String, serde_json::Value>,
    #[serde(rename = "ExposedPorts", default)]
    pub exposed_ports: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct HistoryEntry {
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub empty_layer: bool,
}

pub struct DockerImage {
    path: PathBuf,
    outer: Mmap,
    /// Delete-on-close file of a decoded outer tar (see `TarImage`).
    _tempfile: Option<File>,
    layers: Vec<Layer>,
    entries: BTreeMap<String, FileEntry>,
    config: ImageConfig,
    repo_tags: Vec<String>,
}

struct ComposedImage {
    layers: Vec<Layer>,
    entries: BTreeMap<String, FileEntry>,
    config: ImageConfig,
    repo_tags: Vec<String>,
}

impl std::fmt::Debug for DockerImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DockerImage")
            .field("path", &self.path)
            .field("outer_len", &self.outer.len())
            .field("layers", &self.layers.len())
            .field("entries", &self.entries.len())
            .field("repo_tags", &self.repo_tags)
            .finish()
    }
}

impl DockerImage {
    /// Opens an OCI / docker-save tar archive and merges its layers into a
    /// single read-only filesystem view.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path).with_context(|| format!("open {}", path.display()))?;
        let outer =
            unsafe { Mmap::map(&file) }.with_context(|| format!("mmap {}", path.display()))?;
        let outer_index = scan_outer(&outer)?;
        let composed = compose_image(&outer, &outer_index)?;
        Ok(Self::from_parts(path, outer, None, composed))
    }

    /// Compose a Docker/OCI image from the `TarImage` already built by the
    /// `.tar` dispatcher. On failure the original tar view is returned intact
    /// so callers can preserve the plain-tar fallback without another scan.
    pub(crate) fn from_tar(tar: TarImage) -> Result<Self, Box<(TarImage, anyhow::Error)>> {
        match compose_image(tar.outer_bytes(), &tar) {
            Ok(composed) => {
                let (path, outer, tempfile) = tar.into_backing();
                Ok(Self::from_parts(path, outer, tempfile, composed))
            }
            Err(err) => Err(Box::new((tar, err))),
        }
    }

    fn from_parts(
        path: PathBuf,
        outer: Mmap,
        tempfile: Option<File>,
        composed: ComposedImage,
    ) -> Self {
        Self {
            path,
            outer,
            _tempfile: tempfile,
            layers: composed.layers,
            entries: composed.entries,
            config: composed.config,
            repo_tags: composed.repo_tags,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn config(&self) -> &ImageConfig {
        &self.config
    }

    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    pub fn repo_tags(&self) -> &[String] {
        &self.repo_tags
    }

    /// Raw bytes of the outer archive (mmap-backed). Lets `core::evidence::image`
    /// expose the same slice to the hex view / sector-source layer so the
    /// rest of the app can still reason about the on-disk file as a
    /// regular byte stream even though we treat its content as a merged
    /// container filesystem.
    pub fn outer_bytes(&self) -> &[u8] {
        &self.outer[..]
    }

    /// Total outer-archive size in bytes.
    pub fn outer_len(&self) -> u64 {
        self.outer.len() as u64
    }

    pub fn lookup(&self, path: &str) -> Option<&FileEntry> {
        self.entries.get(&normalize_key(path))
    }

    /// Direct children of `path` ("" / "/" enumerates the image root). Each
    /// child directory's subtree is skipped with one seek, so a listing costs
    /// O(children · log n) rather than a pass over every descendant.
    pub fn children(&self, path: &str) -> Vec<&FileEntry> {
        let prefix = normalize_key(path);
        let scan_prefix = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}/")
        };
        let mut out = Vec::new();
        let mut range = self
            .entries
            .range::<str, _>((Bound::Included(scan_prefix.as_str()), Bound::Unbounded));
        while let Some((key, entry)) = range.next() {
            let Some(suffix) = key.strip_prefix(scan_prefix.as_str()) else {
                break;
            };
            match suffix.split_once('/') {
                // Inside a child's subtree: resume after it ('0' follows '/').
                Some((child, _)) => {
                    let after_subtree = format!("{scan_prefix}{child}0");
                    range = self.entries.range::<str, _>((
                        Bound::Included(after_subtree.as_str()),
                        Bound::Unbounded,
                    ));
                }
                None if !suffix.is_empty() => out.push(entry),
                None => {}
            }
        }
        out
    }

    /// Iterates every merged entry in lexicographic order.
    pub fn walk(&self) -> impl Iterator<Item = &FileEntry> {
        self.entries.values()
    }

    /// Reads up to `max_bytes` from a regular file. Symlinks are resolved
    /// once (no chains). Returns an error for directories, devices, or
    /// dangling links.
    pub fn read(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let data = self.file_data(path)?;
        Ok(data[..data.len().min(max_bytes)].to_vec())
    }

    /// Reads `[offset, offset + length)` of a regular file, truncated at its
    /// end. The data is a slice of the archive or of the decoded layer, so a
    /// range costs O(length) wherever it starts.
    pub fn read_range(&self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        let data = self.file_data(path)?;
        let start = usize::try_from(offset).map_or(data.len(), |start| start.min(data.len()));
        let end = start.saturating_add(length).min(data.len());
        Ok(data[start..end].to_vec())
    }

    /// Stream the file at `path` to `visitor` in `chunk_size` windows
    /// without materialising the whole file. Each chunk is a borrowed slice
    /// of the archive or of the decoded layer, so a multi-GiB layer file
    /// streams in O(1) heap instead of one giant `Vec`.
    pub fn stream<F>(&self, path: &str, chunk_size: usize, mut visitor: F) -> Result<u64>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        let data = self.file_data(path)?;
        if chunk_size == 0 {
            visitor(data)?;
        } else {
            for window in data.chunks(chunk_size) {
                visitor(window)?;
            }
        }
        Ok(data.len() as u64)
    }

    /// The bytes of the regular file `path` names, following one symlink hop.
    fn file_data(&self, path: &str) -> Result<&[u8]> {
        let loc = self.resolve_data_loc(path)?;
        let layer = self
            .layers
            .get(loc.layer_index)
            .ok_or_else(|| anyhow!(Failure::invalid_input("invalid layer index")))?;
        let bytes = layer.bytes.slice(&self.outer)?;
        let start = usize::try_from(loc.offset_in_layer)
            .map_err(|_| anyhow!(Failure::corrupt("entry offset overflow")))?;
        let end = usize::try_from(loc.size)
            .ok()
            .and_then(|size| start.checked_add(size))
            .ok_or_else(|| anyhow!(Failure::corrupt("entry size overflow")))?;
        bytes
            .get(start..end)
            .ok_or_else(|| anyhow!(Failure::corrupt("entry data out of range")))
    }

    /// Resolve `path` (following one symlink hop) to the data location of
    /// the regular file it ultimately names.
    fn resolve_data_loc(&self, path: &str) -> Result<&DataLoc> {
        let entry = self
            .lookup(path)
            .ok_or_else(|| anyhow!(Failure::not_found(format!("not found: {path}"))))?;

        let resolved = match entry.kind {
            EntryKind::File | EntryKind::Hardlink => entry,
            EntryKind::Symlink => {
                let target = entry
                    .link_target
                    .as_deref()
                    .ok_or_else(|| anyhow!("symlink without target: {path}"))?;
                let resolved_path = resolve_symlink(path, target);
                self.lookup(&resolved_path)
                    .ok_or_else(|| anyhow!("dangling symlink: {path} -> {target}"))?
            }
            EntryKind::Dir => bail!("not a regular file: {path} (directory)"),
            EntryKind::CharDevice | EntryKind::BlockDevice | EntryKind::Fifo => {
                bail!("not a regular file: {path} (device/fifo)")
            }
        };

        resolved
            .location
            .as_ref()
            .ok_or_else(|| anyhow!("entry has no data: {path}"))
    }
}

fn scan_outer(outer: &Mmap) -> Result<BTreeMap<String, (u64, u64)>> {
    let mut map = BTreeMap::new();
    let mut archive = tar::Archive::new(Cursor::new(&outer[..]));
    // `entries_with_seek` skips past each member's body with a `seek` instead of
    // reading through it (which plain `entries()` does) — a header-only
    // O(members) scan instead of an O(archive bytes) full read (the latter is
    // ~19 s on a 12.5 GiB tar, far worse off a network drive). `core::evidence::image`
    // builds `TarImage` first and only calls `DockerImage::open` when its index
    // shows docker markers (`index.json` / `manifest.json`), so this scan runs
    // on actual docker archives (small) rather than on every multi-GiB evidence
    // tarball. Safe here: the reader is a `Cursor<&[u8]>` (Read + Seek) and we
    // iterate strictly in archive order, never reading a body out of sequence.
    // Mirrors `tar_image::scan_tar`.
    for entry in archive.entries_with_seek().context("read outer tar")? {
        let entry = entry.context("read outer tar entry")?;
        let header = entry.header();
        if header.entry_type() != tar::EntryType::Regular
            && header.entry_type() != tar::EntryType::Continuous
        {
            continue;
        }
        let raw_path = entry
            .path()
            .context("decode outer tar path")?
            .to_string_lossy()
            .replace('\\', "/");
        let key = raw_path.trim_start_matches("./").to_string();
        let offset = entry.raw_file_position();
        let size = header.size().unwrap_or(0);
        map.insert(key, (offset, size));
    }
    Ok(map)
}

fn compose_image<I: OuterMemberIndex + Sync + ?Sized>(
    outer: &[u8],
    index: &I,
) -> Result<ComposedImage> {
    let (manifest, config, repo_tags) = load_manifest(outer, index)?;
    // Decoding and indexing one layer does not depend on the others and is
    // what opening a compressed image costs, so the layers go to separate
    // workers; only the merge has to run in layer order.
    let prepared = manifest
        .layers
        .par_iter()
        .enumerate()
        .map(|(layer_index, resolved)| {
            let layer = build_layer(outer, index, resolved)?;
            let entries = merge::walk_layer(layer.bytes.slice(outer)?, layer_index, &layer.digest)?;
            Ok((layer, entries))
        })
        .collect::<Result<Vec<_>>>()?;
    let (layers, indexes): (Vec<_>, Vec<_>) = prepared.into_iter().unzip();
    Ok(ComposedImage {
        layers,
        entries: merge::merge_layers(indexes),
        config,
        repo_tags,
    })
}

fn build_layer<I: OuterMemberIndex + ?Sized>(
    outer: &[u8],
    index: &I,
    layer: &ResolvedLayer,
) -> Result<Layer> {
    let (offset, size) = index
        .member_location(&layer.member)
        .ok_or_else(|| anyhow!("missing layer blob: {}", layer.member))?;
    let start = usize::try_from(offset).context("layer offset out of range")?;
    let size_usize = usize::try_from(size).context("layer size out of range")?;
    let end = start.checked_add(size_usize).ok_or_else(|| {
        anyhow!(Failure::corrupt(format!(
            "layer blob size overflow: {}",
            layer.member
        )))
    })?;
    let raw = outer
        .get(start..end)
        .ok_or_else(|| anyhow!("layer blob out of range: {}", layer.member))?;
    let compression = layer_data::detect_compression(&layer.media_type, raw);
    let bytes = match compression {
        Compression::None => LayerBytes::Raw {
            offset,
            len: size_usize,
        },
        Compression::Gzip | Compression::Zstd => layer_data::decode(
            raw,
            compression,
            MAX_DECODED_LAYER,
            layer_data::IN_MEMORY_LIMIT,
        )
        .with_context(|| format!("layer {}", layer.digest))?,
    };
    Ok(Layer {
        digest: layer.digest.clone(),
        media_type: layer.media_type.clone(),
        compressed_size: size,
        uncompressed_size: if layer.declared_size != 0 && compression == Compression::None {
            layer.declared_size
        } else {
            bytes.len()
        },
        bytes,
    })
}

fn normalize_key(path: &str) -> String {
    let mut p = path.replace('\\', "/");
    while p.starts_with('/') {
        p.remove(0);
    }
    while p.ends_with('/') {
        p.pop();
    }
    p
}

fn resolve_symlink(from: &str, target: &str) -> String {
    if target.starts_with('/') {
        return normalize_key(target);
    }
    let parent = match from.rsplit_once('/') {
        Some((p, _)) => p.to_string(),
        None => String::new(),
    };
    let mut stack: Vec<&str> = if parent.is_empty() {
        Vec::new()
    } else {
        parent.split('/').collect()
    };
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symlink_resolves_relative_to_parent() {
        assert_eq!(resolve_symlink("usr/bin/ls", "../sbin/ls"), "usr/sbin/ls");
        assert_eq!(resolve_symlink("a/b/c", "/x/y"), "x/y");
        assert_eq!(resolve_symlink("a/b", "./c"), "a/c");
    }

    #[test]
    fn opens_real_archive_when_env_path_is_set() {
        let Some(path) = std::env::var_os("LOVELYCARVE_DOCKER_TEST") else {
            return;
        };
        let image = DockerImage::open(path).expect("docker archive should open");
        assert!(!image.layers().is_empty());
        assert!(!image.entries.is_empty());
    }
}
