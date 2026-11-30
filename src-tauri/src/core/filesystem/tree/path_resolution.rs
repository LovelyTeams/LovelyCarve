//! Slash-path resolution over directory listings.
//!
//! CLI addresses and the Python reader resolve paths by the same rules. A
//! name matches exactly first; on a volume that ignores case, a unique
//! case-insensitive match is accepted. Symbolic links are followed the way
//! Linux follows them, within the volume that holds each link: an absolute
//! target starts at that volume's root and `..` in a target never climbs
//! above it.
//!
//! [`PathResolution`] holds the rules as a state machine that never lists a
//! directory itself. The caller lists each directory it asks for, from live
//! volumes or from index pages, offers the entries to a [`Lookup`] and hands
//! the lookup back.

use std::{collections::VecDeque, sync::Arc};

use crate::core::evidence::image::PartitionKind;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{FsNode, NodeKind};
use crate::core::filesystem::volumes::apfs::{open_apfs_source, parse_apfs_id};

/// Symbolic links one path may follow, as Linux bounds them (ELOOP).
pub const MAX_LINKS: usize = 40;

/// Whether the last component of a path, when it is a symbolic link, names
/// the link or what it points to. Links before the last component are always
/// followed: such a path has no other reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastLink {
    /// The link itself, as `stat` reports it with its link target.
    Keep,
    /// What the link points to, as reading, hashing, exporting or listing needs.
    Follow,
}

/// How the names of a directory compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseRule {
    /// Names match only exactly.
    Sensitive,
    /// A unique match once case is folded is accepted.
    Insensitive,
}

/// The entries from the evidence root down to a node, as `(name, id)` pairs.
pub type Location = Vec<(String, String)>;

/// A symbolic link being followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowedLink {
    /// The link's own location, ending with the link entry.
    pub location: Location,
    /// The target being resolved, with NTFS and ReFS separators as `/`.
    pub target: String,
}

/// Why a path does not resolve.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// The directory at `parent` holds no entry named `name`.
    #[error("{} 下找不到「{name}」", display_path(.parent))]
    NotFound {
        parent: Location,
        name: String,
        /// The link last followed before the lookup, if any.
        following: Option<FollowedLink>,
    },
    /// Several entries of `parent` answer to `name`; `folded` when they only
    /// do once case is ignored.
    #[error("{} 下有多个条目名为「{name}」", display_path(.parent))]
    Ambiguous {
        parent: Location,
        name: String,
        folded: bool,
        /// The link last followed before the lookup, if any.
        following: Option<FollowedLink>,
    },
    /// Following the path took more than [`MAX_LINKS`] symbolic links.
    #[error("解析 {path} 时跟随了超过 {MAX_LINKS} 个符号链接，链接可能成环")]
    TooManyLinks { path: String },
    /// The volume adapter provided no target for a link.
    #[error("无法跟随符号链接 {}：卷中没有读到链接目标", display_path(.link))]
    MissingTarget { link: Location },
    /// A link names a Windows drive, device or share; which volume that is
    /// is not known here.
    #[error("不跟随指向 Windows 路径的符号链接 {} → {target}", display_path(.link))]
    WindowsTarget { link: Location, target: String },
}

/// `/` followed by the names of `location`.
pub fn display_path(location: &[(String, String)]) -> String {
    format!(
        "/{}",
        location
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join("/")
    )
}

/// The root directory of a volume: a partition, a logical volume, an APFS
/// volume, a btrfs subvolume, a HAMMER snapshot, a HAMMER2 PFS or a
/// container's file system.
pub fn volume_root(id: &str) -> bool {
    let number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    match id.split(':').collect::<Vec<_>>().as_slice() {
        ["part", partition] => number(partition),
        ["lvm", partition, volume] => number(partition) && number(volume),
        ["apfs", "part", _, _, ""] => parse_apfs_id(id).is_some(),
        // The root directory of every btrfs subvolume is inode 256.
        ["btrfs", "part", _, _, "256"] | ["btrfs", "lvm", _, _, _, "256"] => true,
        ["hammer", "part", _, _] => crate::core::filesystem::volumes::rom_images::parse_hammer_id(
            id,
        )
        .is_some_and(|(_, path)| {
            path.strip_prefix("/@snapshots/").is_some_and(|tid| {
                tid.len() == 16 && tid.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        }),
        ["hammer2", "part", _, _] => {
            crate::core::filesystem::volumes::rom_images::parse_hammer2_id(id)
                .and_then(|(_, path)| {
                    path.strip_prefix('/')
                        .map(|name| !name.is_empty() && !name.contains('/'))
                })
                .unwrap_or(false)
        }
        ["host-docker", container, ""] => !container.is_empty(),
        ["docker", ""] => true,
        _ => false,
    }
}

/// How many leading entries of `location` an absolute link target keeps: the
/// way down to the volume that holds the link, or for folder and archive
/// evidence to the source's own root. `..` in a target stops there too.
fn volume_depth(location: &[(String, String)]) -> usize {
    location
        .iter()
        .rposition(|(_, id)| volume_root(id))
        .map_or(location.len().min(1), |index| index + 1)
}

/// NTFS and ReFS links may name a drive (`C:\…`), a device (`\??\…`) or a
/// share (`\\server\…`); which volume a drive letter meant is not known here.
fn windows_absolute(target: &str) -> bool {
    match target.as_bytes() {
        [b'\\', ..] => true,
        [drive, b':'] | [drive, b':', b'\\' | b'/', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Whether a root entry answers to `component`: its ID, and for a partition
/// whose contents are not readable yet (`unsupported:N`, such as a locked
/// encrypted volume) also `part:N`, the address it has once unlocked.
pub fn root_id_matches(node_id: &str, component: &str) -> bool {
    node_id == component
        || node_id
            .strip_prefix("unsupported:")
            .is_some_and(|number| component.strip_prefix("part:") == Some(number))
}

/// Whether `name` matches `wanted` once case is ignored, by the rule of the
/// file system that holds the entry: classic Mac OS ordering for MFS, ASCII
/// only for the Xbox file systems and Unicode for the rest. A directory takes
/// such a match only when its [`case_rule`] is [`CaseRule::Insensitive`].
pub fn folded_match(node_id: &str, name: &str, wanted: &str, folded_wanted: &str) -> bool {
    match node_id.split(':').next() {
        Some("mfs") => mfs_reader::names_equal(name, wanted),
        Some("xdvdfs" | "fatx") => name.eq_ignore_ascii_case(wanted),
        _ => name.to_lowercase() == folded_wanted,
    }
}

/// Whether names in the directory `parent` ignore case. Only known
/// insensitive filesystems opt in: NTFS, FAT, exFAT, HPFS, the Xbox file
/// systems, MFS, HFS+ and APFS volumes formatted that way. Synthetic roots
/// and unknown or offline Apple volumes retain exact matching; host OS rules
/// never apply. How each one compares names is [`folded_match`]. An APFS
/// directory reads its volume superblock.
pub fn case_rule(image: &Arc<EvidenceSession>, parent: &str) -> anyhow::Result<CaseRule> {
    let rule = |insensitive: bool| {
        if insensitive {
            CaseRule::Insensitive
        } else {
            CaseRule::Sensitive
        }
    };
    let session = image.filesystem_session(parent);
    if parent.starts_with("ntfs:")
        || parent.starts_with("fat:")
        || parent.starts_with("exfat:")
        || parent.starts_with("hpfs:part:")
        || parent.starts_with("xdvdfs:part:")
        || parent.starts_with("fatx:part:")
        || parent.starts_with("mfs:part:")
    {
        return Ok(CaseRule::Insensitive);
    }
    if let Some((source, _)) = parse_apfs_id(parent) {
        if session.is_index_only() {
            return Ok(CaseRule::Sensitive);
        }
        return open_apfs_source(session, source)?
            .names_case_insensitive()
            .map(rule);
    }
    let parts = parent.split(':').collect::<Vec<_>>();
    let partition_id = if parts.first() == Some(&"part") {
        parts.get(1).and_then(|id| id.parse::<u8>().ok())
    } else if parts.first() == Some(&"hfsplus") && parts.get(1) == Some(&"part") {
        parts.get(2).and_then(|id| id.parse::<u8>().ok())
    } else {
        None
    };
    Ok(rule(
        partition_id
            .and_then(|id| {
                session
                    .partitions
                    .iter()
                    .find(|partition| partition.id == id)
            })
            .is_some_and(|partition| {
                matches!(
                    partition.kind,
                    PartitionKind::Ntfs
                        | PartitionKind::Fat12
                        | PartitionKind::Fat16
                        | PartitionKind::Fat32
                        | PartitionKind::ExFat
                        | PartitionKind::HfsPlus
                        | PartitionKind::Hpfs
                        | PartitionKind::Xdvdfs
                        | PartitionKind::Fatx
                        | PartitionKind::Mfs
                )
            }),
    ))
}

/// One directory lookup a [`PathResolution`] waits for. Offer it every entry
/// of [`Self::parent`], then hand it back to [`PathResolution::enter`].
#[derive(Debug)]
pub struct Lookup {
    parent: String,
    at_root: bool,
    name: String,
    folded_name: String,
    exact: Option<FsNode>,
    exact_duplicate: bool,
    folded: Option<FsNode>,
    folded_duplicate: bool,
}

impl Lookup {
    fn new(parent: &str, at_root: bool, name: String) -> Self {
        Self {
            parent: parent.to_owned(),
            at_root,
            folded_name: name.to_lowercase(),
            name,
            exact: None,
            exact_duplicate: false,
            folded: None,
            folded_duplicate: false,
        }
    }

    /// The id of the directory to list; empty for the evidence root.
    pub fn parent(&self) -> &str {
        &self.parent
    }

    /// The name being looked up.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Consider one entry of the directory. At the evidence root an entry
    /// also answers to its ID; a name equal to another entry's ID counts as
    /// a duplicate instead of silently choosing either.
    pub fn offer(&mut self, node: FsNode) {
        if node.name == self.name || (self.at_root && root_id_matches(&node.id, &self.name)) {
            if self.exact.is_some() {
                self.exact_duplicate = true;
            } else {
                self.exact = Some(node);
            }
        } else if folded_match(&node.id, &node.name, &self.name, &self.folded_name) {
            self.folded_duplicate |= self.folded.is_some();
            self.folded = Some(node);
        }
    }

    /// Whether only a case-insensitive match was found, so the directory's
    /// [`case_rule`] decides the lookup.
    pub fn needs_case_rule(&self) -> bool {
        self.exact.is_none() && !self.exact_duplicate && self.folded.is_some()
    }
}

/// A resolved path: its location and, when its last step entered an entry,
/// that entry as its directory listed it.
#[derive(Debug)]
pub struct Resolved {
    pub location: Location,
    pub node: Option<FsNode>,
}

/// A path being resolved one directory lookup at a time.
#[derive(Debug)]
pub struct PathResolution {
    path: String,
    last_link: LastLink,
    location: Location,
    node: Option<FsNode>,
    /// Entries `..` never removes, for the path and its link targets alike.
    floor: usize,
    /// Each component still to resolve, with the depth its `..` stops at.
    pending: VecDeque<(String, Option<usize>)>,
    following: Option<FollowedLink>,
    links: usize,
}

impl PathResolution {
    /// Resolve `path` from `current`. A path that starts with `/` starts at
    /// the evidence root, and `..` stops there.
    pub fn new(current: &[(String, String)], path: &str, last_link: LastLink) -> Self {
        let location = if path.starts_with('/') {
            Vec::new()
        } else {
            current.to_vec()
        };
        Self::start(
            path.to_owned(),
            path.split('/').map(str::to_owned),
            last_link,
            location,
            0,
        )
    }

    /// Resolve `components` from `current` without leaving its first `floor`
    /// entries: `..` never climbs above them. Each component is one name, so
    /// a name may hold a `/`; empty and `.` components are skipped.
    pub fn below(
        current: &[(String, String)],
        components: &[String],
        last_link: LastLink,
        floor: usize,
    ) -> Self {
        Self::start(
            components.join("/"),
            components.iter().cloned(),
            last_link,
            current.to_vec(),
            floor,
        )
    }

    fn start(
        path: String,
        components: impl Iterator<Item = String>,
        last_link: LastLink,
        location: Location,
        floor: usize,
    ) -> Self {
        let component_floor = (floor > 0).then_some(floor);
        Self {
            path,
            last_link,
            location,
            node: None,
            floor,
            pending: components
                .map(|component| (component, component_floor))
                .collect(),
            following: None,
            links: 0,
        }
    }

    /// The next directory lookup, or `None` once the path is resolved.
    pub fn next_lookup(&mut self) -> Option<Lookup> {
        while let Some((component, floor)) = self.pending.pop_front() {
            match component.as_str() {
                "" | "." => {}
                ".." => {
                    if floor.is_none_or(|floor| self.location.len() > floor) {
                        self.location.pop();
                        self.node = None;
                    }
                }
                _ => {
                    let parent = self.location.last().map_or("", |(_, id)| id.as_str());
                    return Some(Lookup::new(parent, self.location.is_empty(), component));
                }
            }
        }
        None
    }

    /// Take the entry `lookup` found: enter it, or follow it when it is a
    /// symbolic link the path goes through.
    pub fn enter(&mut self, lookup: Lookup, case: CaseRule) -> Result<(), PathError> {
        let Lookup {
            name,
            exact,
            exact_duplicate,
            folded,
            folded_duplicate,
            ..
        } = lookup;
        let folded = folded.filter(|_| case == CaseRule::Insensitive);
        let child = match (exact, folded) {
            (Some(exact), _) if !exact_duplicate => exact,
            (None, Some(folded)) if !exact_duplicate && !folded_duplicate => folded,
            (exact, folded) => {
                let parent = self.location.clone();
                let following = self.following.clone();
                return Err(if exact_duplicate || exact.is_some() {
                    PathError::Ambiguous {
                        parent,
                        name,
                        folded: false,
                        following,
                    }
                } else if folded.is_some() {
                    PathError::Ambiguous {
                        parent,
                        name,
                        folded: true,
                        following,
                    }
                } else {
                    PathError::NotFound {
                        parent,
                        name,
                        following,
                    }
                });
            }
        };
        let last = self
            .pending
            .iter()
            .all(|(component, _)| matches!(component.as_str(), "" | "."));
        if child.kind != NodeKind::Symlink || (last && self.last_link == LastLink::Keep) {
            self.location.push((child.name.clone(), child.id.clone()));
            self.node = Some(child);
            return Ok(());
        }
        let mut link = self.location.clone();
        link.push((child.name.clone(), child.id.clone()));
        self.links += 1;
        if self.links > MAX_LINKS {
            return Err(PathError::TooManyLinks {
                path: self.path.clone(),
            });
        }
        let Some(target) = child.link_target.filter(|target| !target.is_empty()) else {
            return Err(PathError::MissingTarget { link });
        };
        if windows_absolute(&target) {
            return Err(PathError::WindowsTarget { link, target });
        }
        let target = if child.id.starts_with("ntfs:") || child.id.starts_with("refs:") {
            target.replace('\\', "/")
        } else {
            target
        };
        let depth = volume_depth(&self.location).max(self.floor);
        if target.starts_with('/') {
            self.location.truncate(depth);
        }
        for component in target.split('/').rev() {
            self.pending.push_front((component.to_owned(), Some(depth)));
        }
        self.node = None;
        self.following = Some(FollowedLink {
            location: link,
            target,
        });
        Ok(())
    }

    /// The link last followed, which explains why a later lookup failed.
    pub fn following(&self) -> Option<&FollowedLink> {
        self.following.as_ref()
    }

    /// The entry the resolution last entered, while its location still ends
    /// there. A caller checks it before listing: a lookup inside a file
    /// cannot succeed.
    pub fn entry(&self) -> Option<&FsNode> {
        self.node.as_ref()
    }

    /// The entries resolved so far.
    pub fn location(&self) -> &[(String, String)] {
        &self.location
    }

    /// The resolved path, once [`Self::next_lookup`] returned `None`.
    pub fn finish(self) -> Resolved {
        Resolved {
            location: self.location,
            node: self.node,
        }
    }
}

#[cfg(test)]
#[path = "path_resolution_tests.rs"]
mod tests;
