//! Collects the rows of one volume walk and lays them out as an index.
//!
//! [`IndexBuilder::push`] takes rows in whatever order the walk produces them
//! and keeps them in compact columns. A directory the walk did not list is
//! named with [`IndexBuilder::unlisted`], one it could not read with
//! [`IndexBuilder::unreadable`]. [`IndexBuilder::finish`] sorts once by
//! node id and once by name, puts the rows in pre-order with every
//! directory's children in name order, and derives the lookup sections. The
//! result is a [`BuiltIndex`], ready to be written to a file.

mod derive;
mod layout;
mod lookup;
mod path_rank;
mod write;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub use lookup::extension_of;

use crate::entry::{EntryFields, EntryKind, IndexIdentity, IndexSummary, TimeField};
use crate::error::IndexError;
use crate::format::{flag, MAX_ROWS, TIME_NONE, TIME_UNPARSED};
use crate::strings::StringColumn;
use crate::timestamp::{self, ColumnRule};

/// Wall-clock time of each build phase, in the order they ran.
#[derive(Clone, Debug, Default)]
pub struct BuildStats {
    pub phases: Vec<(&'static str, Duration)>,
    /// The parts of the phases, each timed on its own. Parts of one phase may
    /// run side by side, so they need not add up to it.
    pub tasks: Vec<(&'static str, Duration)>,
}

impl BuildStats {
    pub fn total(&self) -> Duration {
        self.phases.iter().map(|(_, elapsed)| *elapsed).sum()
    }

    /// Records how long a task took and hands back its result.
    pub(crate) fn settle<T>(&mut self, task: Timed<T>) -> T {
        self.tasks.push((task.label, task.elapsed));
        task.value
    }
}

/// The result of one task of a phase and the time it took.
pub(crate) struct Timed<T> {
    label: &'static str,
    elapsed: Duration,
    value: T,
}

/// Runs `task` and keeps its wall-clock time with its result.
pub(crate) fn timed<T>(label: &'static str, task: impl FnOnce() -> T) -> Timed<T> {
    let started = Instant::now();
    let value = task();
    Timed {
        label,
        elapsed: started.elapsed(),
        value,
    }
}

/// Times consecutive phases into a [`BuildStats`].
pub(crate) struct PhaseClock {
    started: Instant,
}

impl PhaseClock {
    pub(crate) fn start() -> Self {
        Self {
            started: Instant::now(),
        }
    }

    pub(crate) fn lap(&mut self, label: &'static str, stats: &mut BuildStats) {
        let now = Instant::now();
        stats.phases.push((label, now - self.started));
        self.started = now;
    }
}

/// The fixed-width and string columns of the rows, in the order they were
/// pushed.
#[derive(Default)]
pub(crate) struct Rows {
    pub flags: Vec<u16>,
    pub size: Vec<u64>,
    pub inode: Vec<u64>,
    pub meta_addr: Vec<u64>,
    pub meta_addr_high: Vec<u64>,
    /// Indexed by `TimeField`.
    pub times: [Vec<i64>; 5],
    /// `Shape::code` of each parsed timestamp, 0 where there is none.
    pub time_shapes: [Vec<u8>; 5],
    pub names: StringColumn,
    pub nids: StringColumn,
    /// Index into the builder's parent groups.
    pub group: Vec<u32>,
}

impl Rows {
    pub(crate) fn len(&self) -> usize {
        self.flags.len()
    }
}

/// The rows listed under one query parent id.
pub(crate) struct ParentGroup {
    pub id: Box<str>,
    /// The path of the parent, taken from the group's first row.
    pub prefix: Box<str>,
}

/// Text kept beside the columns for one input row.
pub(crate) struct TextException {
    pub row: u32,
    pub text: Box<str>,
}

/// A row whose path is not `parent path + "/" + name`.
pub(crate) struct PathException {
    pub row: u32,
    /// The text is the whole path, not just its last component.
    pub absolute: bool,
    pub text: Box<str>,
}

/// A timestamp whose text the column cannot reproduce.
pub(crate) struct TimeException {
    pub row: u32,
    pub field: u8,
    pub text: Box<str>,
}

/// A live directory the walk could not read.
pub(crate) struct UnreadableDirectory {
    pub id: Box<str>,
    pub path: Box<str>,
    pub error: Box<str>,
}

/// Takes the rows of one volume walk.
pub struct IndexBuilder {
    identity: IndexIdentity,
    rows: Rows,
    groups: Vec<ParentGroup>,
    group_lookup: HashMap<Box<str>, u32>,
    last_group: Option<u32>,
    /// Node id of every directory row to the first input row that carries it.
    /// Walks expand a directory where they first list it, so that row is the
    /// one its children hang under.
    directories: HashMap<Box<str>, u32>,
    /// Node ids of the live directories the walk did not list.
    unlisted: HashSet<Box<str>>,
    unreadable: Vec<UnreadableDirectory>,
    links: Vec<TextException>,
    parent_ids: Vec<TextException>,
    paths: Vec<PathException>,
    times: Vec<TimeException>,
}

impl IndexBuilder {
    /// A builder for the volume `identity` names. Rows pushed with
    /// `identity.volume_key` as their parent become the top level.
    pub fn new(identity: IndexIdentity) -> Self {
        Self {
            identity,
            rows: Rows::default(),
            groups: Vec::new(),
            group_lookup: HashMap::new(),
            last_group: None,
            directories: HashMap::new(),
            unlisted: HashSet::new(),
            unreadable: Vec::new(),
            links: Vec::new(),
            parent_ids: Vec::new(),
            paths: Vec::new(),
            times: Vec::new(),
        }
    }

    /// Makes room for `rows` more rows. A walk that knows its row count calls
    /// this once, so the columns do not grow by repeated copying.
    pub fn reserve(&mut self, rows: usize) {
        let columns = &mut self.rows;
        columns.flags.reserve(rows);
        columns.size.reserve(rows);
        columns.inode.reserve(rows);
        columns.meta_addr.reserve(rows);
        columns.meta_addr_high.reserve(rows);
        for column in &mut columns.times {
            column.reserve(rows);
        }
        for column in &mut columns.time_shapes {
            column.reserve(rows);
        }
        columns.group.reserve(rows);
        // Typical lengths of a file name and of a node id.
        columns.names.reserve(rows, rows.saturating_mul(24));
        columns.nids.reserve(rows, rows.saturating_mul(20));
    }

    /// Rows pushed so far.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.len() == 0
    }

    /// Adds one row: `entry` was listed under the node `parent_id` and sits at
    /// `path` within the volume. Rows may arrive in any order; a directory may
    /// follow its children.
    pub fn push(
        &mut self,
        parent_id: &str,
        entry: &EntryFields<'_>,
        path: &str,
    ) -> Result<(), IndexError> {
        let row_index = self.rows.len();
        if row_index >= MAX_ROWS {
            return Err(IndexError::TooLarge("more rows than one index holds"));
        }
        let row = row_index as u32;
        let group = self.group_of(parent_id, entry.name, path);

        let mut flags = entry.kind as u16;
        if entry.deleted {
            flags |= flag::DELETED;
        }
        if entry.kind == EntryKind::Dir && !entry.deleted {
            flags |= flag::WALKED;
        }
        if entry.has_snapshot {
            flags |= flag::HAS_SNAPSHOT;
        }
        if entry.inode.is_some() {
            flags |= flag::HAS_INODE;
        }
        flags |= match entry.parent_id {
            None => flag::PARENT_ID_NONE,
            Some(own) if own == parent_id => flag::PARENT_ID_SAME,
            Some(own) => {
                self.parent_ids.push(TextException {
                    row,
                    text: own.into(),
                });
                flag::PARENT_ID_OTHER
            }
        };
        if let Some(target) = entry.link_target {
            flags |= flag::HAS_LINK;
            self.links.push(TextException {
                row,
                text: target.into(),
            });
        }

        let prefix = self
            .groups
            .get(group as usize)
            .map_or("", |group| &*group.prefix);
        match path
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            Some(tail) if tail == entry.name => {}
            Some(tail) => {
                flags |= flag::HAS_PATH_EXCEPTION;
                self.paths.push(PathException {
                    row,
                    absolute: false,
                    text: tail.into(),
                });
            }
            None => {
                flags |= flag::HAS_PATH_EXCEPTION;
                self.paths.push(PathException {
                    row,
                    absolute: true,
                    text: path.into(),
                });
            }
        }

        for field in TimeField::ALL {
            let index = field.index();
            let (value, shape) = match entry.timestamps[index] {
                None => (TIME_NONE, 0),
                Some(text) => {
                    if let Some((nanos, shape)) = timestamp::parse(text) {
                        (nanos, shape.code())
                    } else {
                        flags |= flag::HAS_TIME_EXCEPTION;
                        self.times.push(TimeException {
                            row,
                            field: index as u8,
                            text: text.into(),
                        });
                        (TIME_UNPARSED, 0)
                    }
                }
            };
            self.rows.times[index].push(value);
            self.rows.time_shapes[index].push(shape);
        }

        if entry.kind == EntryKind::Dir && !self.directories.contains_key(entry.id) {
            self.directories.insert(entry.id.into(), row);
        }
        self.rows.flags.push(flags);
        self.rows.size.push(entry.size);
        self.rows.inode.push(entry.inode.unwrap_or(0));
        self.rows.meta_addr.push(entry.meta_addr);
        self.rows.meta_addr_high.push(entry.meta_addr_high);
        self.rows.names.push(entry.name.as_bytes());
        self.rows.nids.push(entry.id.as_bytes());
        self.rows.group.push(group);
        Ok(())
    }

    /// Says that the walk did not list the live directory `id` in full (the
    /// volume key is the top level), so its rows do not answer for it: the
    /// directory reads back as not walked. Every other live directory counts
    /// as listed.
    pub fn unlisted(&mut self, id: &str) {
        self.unlisted.insert(id.into());
    }

    /// Says that the live directory `id` at `path` could not be read, and what
    /// the reader reported. It is [`Self::unlisted`], and the index names it.
    pub fn unreadable(&mut self, id: &str, path: &str, error: &str) {
        self.unlisted(id);
        self.unreadable.push(UnreadableDirectory {
            id: id.into(),
            path: path.into(),
            error: error.into(),
        });
    }

    /// Sorts the rows, lays them out in pre-order and derives every lookup
    /// section. `truncated` records that the walk stopped at its entry cap.
    /// `cancelled` is polled between phases.
    pub fn finish(
        self,
        truncated: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<BuiltIndex, IndexError> {
        let mut stats = BuildStats::default();
        let mut clock = PhaseClock::start();
        if cancelled() {
            return Err(IndexError::Cancelled);
        }
        let layout = layout::lay_out(
            &self.rows,
            &self.groups,
            &self.directories,
            &self.identity.volume_key,
            &mut stats,
        );
        clock.lap("sort rows and lay them out in pre-order", &mut stats);
        if cancelled() {
            return Err(IndexError::Cancelled);
        }
        derive::derive(self, layout, truncated, cancelled, stats)
    }

    /// The group of rows listed under `parent_id`, created on first sight with
    /// the parent path its first row implies.
    fn group_of(&mut self, parent_id: &str, name: &str, path: &str) -> u32 {
        if let Some(last) = self.last_group {
            if self
                .groups
                .get(last as usize)
                .is_some_and(|group| &*group.id == parent_id)
            {
                return last;
            }
        }
        let group = if let Some(&group) = self.group_lookup.get(parent_id) {
            group
        } else {
            let group = self.groups.len() as u32;
            self.groups.push(ParentGroup {
                id: parent_id.into(),
                prefix: parent_path(path, name).into(),
            });
            self.group_lookup.insert(parent_id.into(), group);
            group
        };
        self.last_group = Some(group);
        group
    }
}

/// The parent path a row's own path implies: everything before `"/" + name`,
/// or before the last `/` when the path does not end in the name.
fn parent_path<'a>(path: &'a str, name: &str) -> &'a str {
    if let Some(prefix) = path
        .strip_suffix(name)
        .and_then(|rest| rest.strip_suffix('/'))
    {
        return prefix;
    }
    path.rfind('/').map_or("", |at| &path[..at])
}

/// A finished index held in memory, one field per section of the file.
pub struct BuiltIndex {
    pub(crate) identity: IndexIdentity,
    pub(crate) summary: IndexSummary,
    pub(crate) root_end: u32,
    pub(crate) time_rules: [Option<ColumnRule>; 5],
    pub(crate) parent: Vec<u32>,
    pub(crate) subtree_end: Vec<u32>,
    pub(crate) flags: Vec<u16>,
    pub(crate) size: Vec<u64>,
    /// `None` for a column in which no row has a value.
    pub(crate) times: [Option<Vec<i64>>; 5],
    pub(crate) inode: Vec<u64>,
    pub(crate) meta_addr: Vec<u64>,
    pub(crate) meta_addr_high: Vec<u64>,
    pub(crate) ext_id: Vec<u32>,
    pub(crate) name_rank: Vec<u32>,
    pub(crate) path_rank: Vec<u32>,
    pub(crate) nid_rank: Vec<u32>,
    pub(crate) names: StringColumn,
    pub(crate) names_low: StringColumn,
    pub(crate) nids: StringColumn,
    pub(crate) by_name: Vec<u32>,
    pub(crate) by_meta: Vec<u32>,
    pub(crate) by_nid: Vec<u32>,
    pub(crate) by_child: Vec<u32>,
    pub(crate) extensions: StringColumn,
    pub(crate) extension_counts: Vec<u32>,
    pub(crate) dir_rows: Vec<u32>,
    pub(crate) dir_children: Vec<u32>,
    pub(crate) dir_deleted_children: Vec<u32>,
    pub(crate) dir_live_files: Vec<u32>,
    pub(crate) dir_flags: Vec<u8>,
    pub(crate) link_rows: Vec<u32>,
    pub(crate) links: StringColumn,
    pub(crate) parent_id_rows: Vec<u32>,
    pub(crate) parent_ids: StringColumn,
    pub(crate) path_rows: Vec<u32>,
    pub(crate) path_kinds: Vec<u8>,
    pub(crate) paths: StringColumn,
    pub(crate) time_keys: Vec<u64>,
    pub(crate) time_texts: StringColumn,
    pub(crate) orphan_starts: Vec<u32>,
    pub(crate) orphan_ids: StringColumn,
    /// Three strings per directory: id, path, error.
    pub(crate) unreadable: StringColumn,
    pub(crate) stats: BuildStats,
}

impl BuiltIndex {
    pub fn row_count(&self) -> u64 {
        self.parent.len() as u64
    }

    pub fn summary(&self) -> &IndexSummary {
        &self.summary
    }

    /// How long each phase of [`IndexBuilder::finish`] took.
    pub fn stats(&self) -> &BuildStats {
        &self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_paths_come_from_the_row_path() {
        assert_eq!(parent_path("/a/b.txt", "b.txt"), "/a");
        assert_eq!(parent_path("/b.txt", "b.txt"), "");
        // A named stream's path ends in `file:stream`, not in its display name.
        assert_eq!(parent_path("/a/f.txt:s", "f.txt:s (数据流)"), "/a");
        assert_eq!(parent_path("no-slash", "x"), "");
        assert_eq!(parent_path("/a/", ""), "/a");
    }
}
