//! Reads that go over a whole index rather than one listing: every row for
//! the timeline, the files a content search reads, and single nodes with the
//! id they are listed under.

use std::ops::ControlFlow;

use volume_index::{EntryKind, IndexError, Scope, TimeField, VolumeIndex};

use super::lookup::directory_row;
use super::node_at;
use super::types::{FileScope, IndexedFile, IndexedNode, IndexedRow};
use crate::core::catalog::flat_query::UNALLOCATED_SPAN_ID_PREFIXES;
use crate::core::filesystem::tree::fs_tree::FsNode;

/// Why a walk over the rows ended before the last one.
enum Halt {
    /// The visitor asked to stop.
    Stopped,
    Failed(anyhow::Error),
}

impl From<IndexError> for Halt {
    fn from(error: IndexError) -> Self {
        Self::Failed(error.into())
    }
}

impl From<anyhow::Error> for Halt {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

/// What a visitor's answer means for the walk it runs in.
fn carry_on(flow: ControlFlow<()>) -> Result<(), Halt> {
    match flow {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(()) => Err(Halt::Stopped),
    }
}

/// `Break` when the visitor stopped the walk, `Continue` when it saw every
/// row.
fn settle(walked: Result<(), Halt>) -> anyhow::Result<ControlFlow<()>> {
    match walked {
        Ok(()) => Ok(ControlFlow::Continue(())),
        Err(Halt::Stopped) => Ok(ControlFlow::Break(())),
        Err(Halt::Failed(error)) => Err(error),
    }
}

/// How many rows the index holds.
pub fn row_count(index: &VolumeIndex) -> u64 {
    u64::from(index.row_count())
}

/// Hands every row to `visit`, in row order, until it breaks.
pub fn visit_rows(
    index: &VolumeIndex,
    visit: &mut dyn FnMut(IndexedRow<'_>) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<ControlFlow<()>> {
    settle(
        index.walk_paths(Scope::Volume, |row, path| -> Result<(), Halt> {
            let modified = index.timestamp(row, TimeField::Modified)?;
            carry_on(visit(IndexedRow {
                nid: index.nid(row)?,
                path,
                modified: modified.as_deref(),
                deleted: index.is_deleted(row)?,
            })?)
        }),
    )
}

/// Hands every row to `visit` in full, in row order, until it breaks: what
/// the walk recorded, for exporting an index.
pub fn visit_nodes(
    index: &VolumeIndex,
    visit: &mut dyn FnMut(IndexedNode<'_>) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<ControlFlow<()>> {
    settle(
        index.walk_paths(Scope::Volume, |row, path| -> Result<(), Halt> {
            carry_on(visit(IndexedNode {
                row,
                parent: index.query_parent_id(row)?,
                path,
                node: node_at(index, row)?,
            })?)
        }),
    )
}

/// One stretch of the rows a scoped search reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// Everything below this directory row.
    Below(u32),
    /// This row alone.
    Row(u32),
}

impl Part {
    fn first_row(self) -> u32 {
        match self {
            Self::Below(row) | Self::Row(row) => row,
        }
    }
}

/// The rows `scope` names, as stretches in ascending row order that share no
/// row: a directory inside another named directory, and a file inside one,
/// is read once.
fn parts_of(index: &VolumeIndex, scope: &FileScope) -> anyhow::Result<Vec<Part>> {
    let mut directories = Vec::new();
    for nid in &scope.directories {
        directories.extend(directory_row(index, nid)?);
    }
    directories.sort_unstable();
    directories.dedup();
    let mut subtrees: Vec<(u32, u32)> = Vec::new();
    for row in directories {
        if subtrees.last().is_none_or(|&(_, end)| row >= end) {
            subtrees.push((row, index.subtree(row).end));
        }
    }
    let mut parts: Vec<Part> = subtrees.iter().map(|&(row, _)| Part::Below(row)).collect();
    let mut files = Vec::new();
    for nid in &scope.files {
        files.extend_from_slice(index.rows_by_nid(nid)?);
    }
    files.sort_unstable();
    files.dedup();
    for row in files {
        let covered = subtrees
            .partition_point(|&(start, _)| start < row)
            .checked_sub(1)
            .and_then(|at| subtrees.get(at))
            .is_some_and(|&(_, end)| row < end);
        if !covered {
            parts.push(Part::Row(row));
        }
    }
    parts.sort_unstable_by_key(|part| part.first_row());
    Ok(parts)
}

/// Hands the files of the index to `visit`, in row order, until it breaks:
/// all of them, or with a `scope` the ones it names. Directories, links and
/// the rows that stand for unallocated space are left out; a search reads
/// that space through the partition.
pub fn visit_files(
    index: &VolumeIndex,
    scope: Option<&FileScope>,
    visit: &mut dyn FnMut(IndexedFile<'_>) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<ControlFlow<()>> {
    let mut offer = |row: u32, path: &str| -> Result<(), Halt> {
        if index.kind(row)? != EntryKind::File {
            return Ok(());
        }
        let nid = index.nid(row)?;
        if UNALLOCATED_SPAN_ID_PREFIXES
            .iter()
            .any(|prefix| nid.starts_with(prefix))
        {
            return Ok(());
        }
        carry_on(visit(IndexedFile {
            nid,
            name: index.name(row)?,
            size: index.size(row)?,
            path,
            deleted: index.is_deleted(row)?,
        })?)
    };
    let Some(scope) = scope else {
        return settle(index.walk_paths(Scope::Volume, offer));
    };
    let mut walked = Ok(());
    for part in parts_of(index, scope)? {
        walked = match part {
            Part::Below(directory) => index.walk_paths_below(directory, &mut offer),
            Part::Row(row) => index
                .path(row)
                .map_err(Halt::from)
                .and_then(|path| offer(row, &path)),
        };
        if walked.is_err() {
            break;
        }
    }
    settle(walked)
}

/// The node carrying `nid` and the id it is listed under: the first row the
/// walk produced when several carry it.
pub fn node_with_parent(
    index: &VolumeIndex,
    nid: &str,
) -> anyhow::Result<Option<(FsNode, String)>> {
    let Some(row) = index.row_by_nid(nid)? else {
        return Ok(None);
    };
    Ok(Some((
        node_at(index, row)?,
        index.query_parent_id(row)?.to_string(),
    )))
}
