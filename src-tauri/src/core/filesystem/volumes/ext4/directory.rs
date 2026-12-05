//! Listing a directory: its live entries, and the removed ones that the journal
//! or the unused space of its blocks still names. A removed directory that the
//! journal recovered lists what the journal names of it.

use std::collections::HashSet;

use ext4_view::FileType;

use super::journal_entries::InPlace;
use super::{canonical_ext4_id, inode_number_to_u32, Ext4Inode, Ext4Volume};
use crate::core::filesystem::tree::fs_tree::{FsNode, NodeKind};
use crate::core::filesystem::volumes::ext4_raw::{slack_entries, SlackEntry};

/// One live directory entry: its name, the child inode and the entry's file
/// type byte (1 file, 2 directory, 7 symlink; other values defer to the inode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ext4DirEntry {
    pub name: String,
    pub inode: u64,
    pub file_type: u8,
}

/// What one pass over the blocks of a directory finds.
#[derive(Default)]
struct DirectoryContent {
    /// The live entries in stored order, without `.` and `..`.
    entries: Vec<Ext4DirEntry>,
    /// Logical and filesystem block of each block. An inline directory has
    /// none.
    blocks: Vec<(u64, u64)>,
    /// Removed entries in the unused space of the blocks.
    slack: Vec<SlackEntry>,
}

/// Whether a listing looks for removed entries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slack {
    Search,
    Skip,
}

impl Ext4Volume {
    pub fn children(
        &self,
        inode_number: u64,
        recover_deleted: bool,
    ) -> anyhow::Result<Vec<FsNode>> {
        let directory = self.read_inode(inode_number)?;
        if directory.kind() != NodeKind::Dir {
            return Ok(Vec::new());
        }
        let slack = if recover_deleted {
            Slack::Search
        } else {
            Slack::Skip
        };
        let content = self.read_directory(inode_number, &directory, slack)?;
        let mut out = self.live_nodes(inode_number, content.entries);

        if recover_deleted {
            // The journal names entries the live blocks no longer hold, and
            // reads them from the inode as it was; an entry the slack still
            // holds as well is listed once, from the journal.
            let mut seen: HashSet<(u64, String)> = HashSet::new();
            match self.journal_entries(inode_number, &directory, &content.blocks, InPlace::Live) {
                Ok(recovered) => {
                    seen.extend(
                        recovered
                            .iter()
                            .filter_map(|node| Some((node.inode?, node.name.clone()))),
                    );
                    out.extend(recovered);
                }
                Err(error) => tracing::warn!(
                    "journal entries of ext inode {inode_number} unavailable: {error:#}"
                ),
            }
            for slack in content.slack {
                if seen.insert((slack.child_inode, slack.name.clone())) {
                    self.push_slack_entry(inode_number, slack, &mut out);
                }
            }
        }

        sort_listing(&mut out);
        Ok(out)
    }

    /// The entries of a removed directory that the journal recovered: what it
    /// held while it was there, each read from its own version as in
    /// [`Self::children`]. `id` is the directory's node id
    /// (`recover:ext4:…:j<block>`); the version it names maps the blocks the
    /// directory had. Entries name `id` as their parent.
    pub fn removed_directory_children(&self, id: &str) -> anyhow::Result<Vec<FsNode>> {
        let directory = self.node_inode(id)?;
        if directory.kind() != NodeKind::Dir {
            return Ok(Vec::new());
        }
        let number = directory.number;
        let blocks = self.version_blocks(&directory);
        let mut out = self.journal_entries(number, &directory, &blocks, InPlace::Removed)?;
        // A damaged journal can have a directory hold itself or the one it
        // was listed in; a walk would go round in circles.
        let parent = recovered_parent(id);
        out.retain(|node| {
            node.kind != NodeKind::Dir
                || node
                    .inode
                    .is_none_or(|inode| inode != number && Some(inode) != parent)
        });
        for node in &mut out {
            node.parent_id = Some(id.to_owned());
        }
        sort_listing(&mut out);
        Ok(out)
    }

    /// The live entries of directory `inode_number` without reading the child
    /// inodes, for lookups that need one name out of a large directory.
    /// `.` / `..` and repeated `(inode, name)` pairs are skipped exactly like in
    /// [`Self::children`]; a non-directory inode has no entries.
    pub fn dir_entries(&self, inode_number: u64) -> anyhow::Result<Vec<Ext4DirEntry>> {
        let directory = self.read_inode(inode_number)?;
        if directory.kind() != NodeKind::Dir {
            return Ok(Vec::new());
        }
        Ok(self
            .read_directory(inode_number, &directory, Slack::Skip)?
            .entries)
    }

    /// Reads every block of a directory once.
    fn read_directory(
        &self,
        inode_number: u64,
        directory: &Ext4Inode,
        slack: Slack,
    ) -> anyhow::Result<DirectoryContent> {
        let number = inode_number_to_u32(inode_number)?;
        let open_error =
            |err: ext4_view::Ext4Error| anyhow::anyhow!("read_dir inode {inode_number}: {err}");
        let entry_error =
            |err: ext4_view::Ext4Error| anyhow::anyhow!("dir entry inode {inode_number}: {err}");
        let mut content = DirectoryContent::default();
        let mut add = |inode: u32, name: &[u8], file_type: FileType| {
            if !matches!(name, b"." | b"..") {
                content.entries.push(Ext4DirEntry {
                    name: String::from_utf8_lossy(name).into_owned(),
                    inode: u64::from(inode),
                    file_type: file_type_byte(file_type),
                });
            }
        };
        if directory.is_inline_data() {
            for entry in self.fs.read_dir_inode(number).map_err(open_error)? {
                let entry = entry.map_err(entry_error)?;
                let file_type = entry.file_type().map_err(entry_error)?;
                add(entry.inode_index(), entry.file_name().as_ref(), file_type);
            }
        } else {
            let mut blocks = self.fs.dir_blocks_inode(number).map_err(open_error)?;
            while blocks.read_next().map_err(entry_error)? {
                for entry in blocks.entries() {
                    let entry = entry.map_err(entry_error)?;
                    let name = entry.file_name();
                    add(entry.inode_index(), name.as_ref(), entry.file_type());
                }
                let place = (content.blocks.len() as u64, blocks.block_index());
                content.blocks.push(place);
                if slack == Slack::Skip {
                    continue;
                }
                slack_entries(blocks.data(), &mut content.slack);
                if let Some(earlier) = self.superseded_block(blocks.block_index())? {
                    slack_entries(&earlier, &mut content.slack);
                }
            }
        }
        drop_repeated_entries(&mut content.entries);
        Ok(content)
    }

    /// The nodes of live `entries`, in their order. An entry whose inode cannot
    /// be read is left out.
    fn live_nodes(&self, parent: u64, mut entries: Vec<Ext4DirEntry>) -> Vec<FsNode> {
        // A directory lists its entries by the hash of their names. Reading
        // their inodes by number instead goes through the inode table once.
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_unstable_by_key(|&index| entries[index].inode);
        let parent_id = self.parent_id(parent);
        let mut nodes: Vec<Option<FsNode>> = Vec::new();
        nodes.resize_with(entries.len(), || None);
        for index in order {
            let entry = &mut entries[index];
            if let Ok(inode) = self.read_inode(entry.inode) {
                let name = std::mem::take(&mut entry.name);
                let node = self.node(&parent_id, entry.inode, name, entry.file_type, &inode);
                nodes[index] = Some(node);
            }
        }
        nodes.into_iter().flatten().collect()
    }

    fn push_slack_entry(&self, parent_inode: u64, slack: SlackEntry, out: &mut Vec<FsNode>) {
        let Ok(child_meta) = self.read_inode(slack.child_inode) else {
            return;
        };
        if !matches!(
            child_meta.kind(),
            NodeKind::File | NodeKind::Symlink | NodeKind::Dir
        ) {
            return;
        }
        let mut node = self.node_from_inode(
            parent_inode,
            slack.child_inode,
            &slack.name,
            slack.file_type,
            &child_meta,
        );
        node.id = format!(
            "recover:{}:{parent_inode}:{}",
            self.node_id(slack.child_inode),
            slack.slot_offset
        );
        node.deleted = true;
        out.push(node);
    }

    pub fn node_from_inode(
        &self,
        parent_inode: u64,
        inode_number: u64,
        name: &str,
        file_type: u8,
        inode: &Ext4Inode,
    ) -> FsNode {
        let parent_id = self.parent_id(parent_inode);
        self.node(&parent_id, inode_number, name.to_string(), file_type, inode)
    }

    /// The id of directory `inode_number` as the parent of its entries.
    fn parent_id(&self, inode_number: u64) -> String {
        if inode_number == 2 {
            self.location.root_parent_id.clone()
        } else {
            self.node_id(inode_number)
        }
    }

    fn node(
        &self,
        parent_id: &str,
        inode_number: u64,
        name: String,
        file_type: u8,
        inode: &Ext4Inode,
    ) -> FsNode {
        let kind = match file_type {
            1 => NodeKind::File,
            2 => NodeKind::Dir,
            7 => NodeKind::Symlink,
            _ => inode.kind(),
        };
        FsNode {
            id: self.node_id(inode_number),
            name,
            parent_id: Some(parent_id.to_string()),
            kind,
            size: inode.size,
            deleted: inode.dtime != 0,
            inode: Some(inode.number),
            timestamps: inode.timestamps(),
            // Check the displayed kind from the directory entry's file_type. A deleted entry's
            // inode can have been reused as a symlink, and its current content cannot be attributed
            // to the older file name.
            link_target: if kind == NodeKind::Symlink {
                self.symlink_target(inode)
            } else {
                None
            },
            has_snapshot: false,
        }
    }
}

/// Directories first, then case-insensitive names; one lowercase key per node
/// instead of two per comparison.
fn sort_listing(nodes: &mut [FsNode]) {
    nodes.sort_by_cached_key(|node| (node.kind != NodeKind::Dir, node.name.to_lowercase()));
}

/// The directory that a recovered entry was listed in: the inode number that
/// follows the one its id names (`recover:<inode id>:<parent>:…`).
fn recovered_parent(id: &str) -> Option<u64> {
    let inode = canonical_ext4_id(id);
    let rest = id.strip_prefix("recover:")?.strip_prefix(inode)?;
    rest.strip_prefix(':')?.split(':').next()?.parse().ok()
}

/// Drops the entries that repeat the inode and the name of an earlier one.
fn drop_repeated_entries(entries: &mut Vec<Ext4DirEntry>) {
    let mut inodes = HashSet::with_capacity(entries.len());
    if entries.iter().all(|entry| inodes.insert(entry.inode)) {
        return;
    }
    // Hard links to one file, or a damaged directory.
    let mut seen = HashSet::with_capacity(entries.len());
    entries.retain(|entry| seen.insert((entry.inode, entry.name.clone())));
}

fn file_type_byte(ft: FileType) -> u8 {
    match ft {
        FileType::Regular => 1,
        FileType::Directory => 2,
        FileType::CharacterDevice => 3,
        FileType::BlockDevice => 4,
        FileType::Fifo => 5,
        FileType::Socket => 6,
        FileType::Symlink => 7,
    }
}
