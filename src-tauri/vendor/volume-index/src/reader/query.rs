//! Selecting rows: scopes, column predicates, and the paths some of them
//! test. Ordering and paging the selected rows is in [`order`].
//!
//! A filter is evaluated on the columns: no row is rebuilt to test it. Rows
//! come back in row order, which for a volume or a subtree is pre-order.

mod order;
mod pattern;

use std::borrow::Cow;
use std::ops::Range;

use memchr::memmem::Finder;
pub use order::{Sort, SortKey};
use pattern::Pattern;
use rayon::prelude::*;

use super::sections::typed;
use super::VolumeIndex;
use crate::entry::{EntryKind, TimeField};
use crate::error::IndexError;
use crate::format::{flag, PATH_ABSOLUTE, TIME_NONE};
use crate::strings::StrSection;
use crate::timestamp;

/// A set of entry kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KindSet(u8);

impl KindSet {
    pub const ALL: Self = Self(0b1111);
    pub const NONE: Self = Self(0);

    pub fn of(kinds: &[EntryKind]) -> Self {
        kinds.iter().fold(Self::NONE, |set, &kind| set.with(kind))
    }

    #[must_use]
    pub fn with(self, kind: EntryKind) -> Self {
        Self(self.0 | (1 << kind as u8))
    }

    #[must_use]
    pub fn without(self, kind: EntryKind) -> Self {
        Self(self.0 & !(1 << kind as u8))
    }

    pub fn contains(self, kind: EntryKind) -> bool {
        self.0 & (1 << kind as u8) != 0
    }
}

/// Which rows a query looks at, and what a row's path is while it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Every row of the index. Paths are the rows' paths within the volume.
    Volume,
    /// Every row below this directory row. Paths are relative to it: they
    /// start with `/` and the name of one of its children.
    Subtree(u32),
    /// The rows listed directly under this directory row; `None` is the top
    /// level. A row's path is `/` and its name.
    Children(Option<u32>),
}

/// A test on a row's lowercase name. The texts are lowercase already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameRule {
    Contains(String),
    StartsWith(String),
    /// The whole name matches: `*` is any run of characters, `?` one.
    Wildcard(String),
    /// The whole name matches a glob: `*`, `?`, and `[a-z]` / `[^a-z]` sets.
    Glob(String),
}

/// A test on a row's lowercase path. The texts are lowercase already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathRule {
    Contains(String),
    StartsWith(String),
    /// The path with a `/` appended starts with the text: `/docs/` keeps the
    /// directory `/docs` and everything in it.
    Under(String),
}

/// The timestamp a test or a sort key reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeSource {
    Field(TimeField),
    /// The creation time; the birth time for a row that has none.
    CreatedOrBirth,
}

/// Keeps rows whose timestamp, cut to the second, lies between two bounds,
/// both included. The bounds are display timestamps, `YYYY-MM-DD HH:MM:SS`;
/// a row compares by the same form of its own text, so no zone is applied.
/// A row without that timestamp, or with text that has no such form, is left
/// out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeWindow {
    pub source: TimeSource,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// Keeps rows by lowercase extension: one of `include`, or (when
/// `other_than` is not empty) none of `other_than`, which also holds for a
/// row without an extension. Rows of a kind outside `applies_to` pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionRule {
    pub include: Vec<String>,
    pub other_than: Vec<String>,
    pub applies_to: KindSet,
}

/// Keeps rows by kind, with one answer for the rows whose node id starts
/// with one of `id_prefixes` whatever their kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindRule {
    /// Indexed by [`EntryKind`].
    pub keep: [bool; 4],
    pub id_prefixes: Vec<String>,
    pub keep_prefixed: bool,
}

/// What a row must satisfy. The default keeps every row; every field that is
/// set narrows it further.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub kinds: Option<KindSet>,
    pub deleted: Option<bool>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
    /// `(divisor, remainder)`: the size leaves this remainder. A divisor of
    /// zero keeps nothing.
    pub size_modulo: Option<(u64, u64)>,
    pub times: Vec<TimeWindow>,
    pub extensions: Option<ExtensionRule>,
    /// The lowercase extension contains this text.
    pub extension_contains: Option<String>,
    pub kind_rule: Option<KindRule>,
    pub names: Vec<NameRule>,
    /// The lowercase name or the lowercase path contains this text.
    pub keyword: Option<String>,
    pub paths: Vec<PathRule>,
    /// The lowercase link target contains this text.
    pub link_contains: Option<String>,
    /// The inode number, in decimal, contains this text.
    pub inode_contains: Option<String>,
    /// Rows to leave out, ascending.
    pub excluded: Vec<u32>,
}

/// One bound of a time window: its text, and its second when the text is a
/// display timestamp of a real date.
struct Bound<'a> {
    text: &'a str,
    seconds: Option<i64>,
}

impl<'a> Bound<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            seconds: timestamp::seconds_of_display(text),
        }
    }
}

struct Window<'a> {
    first: (&'a [i64], TimeField),
    second: Option<(&'a [i64], TimeField)>,
    from: Option<Bound<'a>>,
    to: Option<Bound<'a>>,
}

enum NameTest<'a> {
    Contains(Box<Finder<'a>>),
    StartsWith(&'a str),
    Pattern(Pattern),
}

enum PathTest<'a> {
    Contains(Box<Finder<'a>>),
    StartsWith(&'a str),
    Under(&'a str),
}

/// Whether `text` holds what `finder` looks for. The searches run on every
/// row of a volume, so the needle is prepared once.
fn holds(finder: &Finder<'_>, text: &str) -> bool {
    finder.find(text.as_bytes()).is_some()
}

/// A filter resolved against one index.
struct Plan<'a> {
    index: &'a VolumeIndex,
    filter: &'a Filter,
    flags: &'a [u16],
    sizes: &'a [u64],
    inodes: &'a [u64],
    ext_ids: &'a [u32],
    names_low: StrSection<'a>,
    nids: StrSection<'a>,
    /// By extension id: whether the extension tests keep it, for the kinds
    /// the extension rule applies to and for the others.
    extensions: Option<Vec<(bool, bool)>>,
    windows: Vec<Window<'a>>,
    names: Vec<NameTest<'a>>,
    keyword: Option<Finder<'a>>,
    paths: Vec<PathTest<'a>>,
    reads_paths: bool,
}

impl<'a> Plan<'a> {
    fn new(index: &'a VolumeIndex, filter: &'a Filter) -> Result<Self, IndexError> {
        let bytes = index.bytes();
        let spans = &index.spans;
        let extensions = if filter.extensions.is_some() || filter.extension_contains.is_some() {
            let dictionary = index.strings(spans.extensions)?;
            let mut table = Vec::with_capacity(dictionary.len() + 1);
            for id in 0..=dictionary.len() {
                let extension = match id.checked_sub(1) {
                    None => "",
                    Some(at) => dictionary.str_of(at)?,
                };
                let contained = filter
                    .extension_contains
                    .as_deref()
                    .is_none_or(|needle| extension.contains(needle));
                let listed = filter.extensions.as_ref().is_none_or(|rule| {
                    rule.include.iter().any(|known| known == extension)
                        || (!rule.other_than.is_empty()
                            && !rule.other_than.iter().any(|known| known == extension))
                });
                table.push((contained && listed, contained));
            }
            Some(table)
        } else {
            None
        };
        let column = |field: TimeField| -> (&'a [i64], TimeField) {
            (typed(bytes, spans.times[field.index()]), field)
        };
        let windows = filter
            .times
            .iter()
            .map(|window| {
                let (first, second) = match window.source {
                    TimeSource::Field(field) => (column(field), None),
                    TimeSource::CreatedOrBirth => {
                        (column(TimeField::Created), Some(column(TimeField::Birth)))
                    }
                };
                Window {
                    first,
                    second,
                    from: window.from.as_deref().map(Bound::new),
                    to: window.to.as_deref().map(Bound::new),
                }
            })
            .collect();
        let names = filter
            .names
            .iter()
            .map(|rule| match rule {
                NameRule::Contains(text) => {
                    NameTest::Contains(Box::new(Finder::new(text.as_bytes())))
                }
                NameRule::StartsWith(text) => NameTest::StartsWith(text),
                NameRule::Wildcard(pattern) => NameTest::Pattern(Pattern::wildcard(pattern)),
                NameRule::Glob(pattern) => NameTest::Pattern(Pattern::glob(pattern)),
            })
            .collect();
        let paths = filter
            .paths
            .iter()
            .map(|rule| match rule {
                PathRule::Contains(text) => {
                    PathTest::Contains(Box::new(Finder::new(text.as_bytes())))
                }
                PathRule::StartsWith(text) => PathTest::StartsWith(text),
                PathRule::Under(text) => PathTest::Under(text),
            })
            .collect();
        Ok(Self {
            index,
            filter,
            flags: typed(bytes, spans.flags),
            sizes: typed(bytes, spans.size),
            inodes: typed(bytes, spans.inode),
            ext_ids: index.u32s(spans.ext_id),
            names_low: index.strings(spans.names_low)?,
            nids: index.strings(spans.nids)?,
            extensions,
            windows,
            names,
            keyword: filter
                .keyword
                .as_deref()
                .map(|keyword| Finder::new(keyword.as_bytes())),
            paths,
            reads_paths: filter.keyword.is_some() || !filter.paths.is_empty(),
        })
    }

    fn is_excluded(&self, row: u32) -> bool {
        self.filter.excluded.binary_search(&row).is_ok()
    }

    /// Every test that reads columns only.
    fn keeps_columns(&self, row: u32) -> Result<bool, IndexError> {
        let filter = self.filter;
        let at = row as usize;
        let row_flags = self.flags.get(at).copied().unwrap_or_default();
        let kind = EntryKind::from_bits(row_flags);
        if filter.kinds.is_some_and(|kinds| !kinds.contains(kind)) {
            return Ok(false);
        }
        if filter
            .deleted
            .is_some_and(|deleted| (row_flags & flag::DELETED != 0) != deleted)
        {
            return Ok(false);
        }
        if filter.size_min.is_some() || filter.size_max.is_some() || filter.size_modulo.is_some() {
            let size = self.sizes.get(at).copied().unwrap_or_default();
            if filter.size_min.is_some_and(|bound| size < bound)
                || filter.size_max.is_some_and(|bound| size > bound)
                || filter.size_modulo.is_some_and(|(divisor, remainder)| {
                    size.checked_rem(divisor) != Some(remainder)
                })
            {
                return Ok(false);
            }
        }
        if let Some(table) = &self.extensions {
            let id = self.ext_ids.get(at).copied().unwrap_or_default() as usize;
            let (listed, others) = table.get(id).copied().unwrap_or((false, false));
            let applies = filter
                .extensions
                .as_ref()
                .is_none_or(|rule| rule.applies_to.contains(kind));
            if !(if applies { listed } else { others }) {
                return Ok(false);
            }
        }
        for window in &self.windows {
            if !self.window_keeps(window, row, row_flags)? {
                return Ok(false);
            }
        }
        if let Some(rule) = &filter.kind_rule {
            let nid = self.nids.str_of(at)?;
            let keep = if rule
                .id_prefixes
                .iter()
                .any(|prefix| nid.starts_with(prefix.as_str()))
            {
                rule.keep_prefixed
            } else {
                rule.keep[kind as usize]
            };
            if !keep {
                return Ok(false);
            }
        }
        if !self.names.is_empty() {
            let name = self.names_low.str_of(at)?;
            let all = self.names.iter().all(|test| match test {
                NameTest::Contains(finder) => holds(finder, name),
                NameTest::StartsWith(prefix) => name.starts_with(prefix),
                NameTest::Pattern(pattern) => pattern.matches(name),
            });
            if !all {
                return Ok(false);
            }
        }
        if let Some(needle) = &filter.link_contains {
            let target = if row_flags & flag::HAS_LINK == 0 {
                ""
            } else {
                self.index.link_target(row)?
            };
            if !target.to_lowercase().contains(needle.as_str()) {
                return Ok(false);
            }
        }
        if let Some(needle) = &filter.inode_contains {
            let text = if row_flags & flag::HAS_INODE == 0 {
                String::new()
            } else {
                self.inodes.get(at).copied().unwrap_or_default().to_string()
            };
            if !text.contains(needle.as_str()) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn window_keeps(
        &self,
        window: &Window<'_>,
        row: u32,
        row_flags: u16,
    ) -> Result<bool, IndexError> {
        let value_of = |(column, field): (&[i64], TimeField)| {
            let value = column.get(row as usize).copied().unwrap_or(TIME_NONE);
            (value != TIME_NONE).then_some((value, field))
        };
        let Some((value, field)) =
            value_of(window.first).or_else(|| window.second.and_then(value_of))
        else {
            return Ok(false);
        };
        let exception = if row_flags & flag::HAS_TIME_EXCEPTION == 0 {
            None
        } else {
            self.index.time_exception(row, field)?
        };
        let display = match exception {
            // Text the column does not spell: its own display form decides.
            Some(text) => match timestamp::display_of_text(text) {
                Some(display) => Some(display),
                None => return Ok(false),
            },
            None => None,
        };
        let seconds = timestamp::seconds_of_nanos(value);
        let after_from = |bound: &Bound<'_>| match (display, bound.seconds) {
            (None, Some(bound_seconds)) => seconds >= bound_seconds,
            (None, None) => timestamp::display_of_nanos(value).as_slice() >= bound.text.as_bytes(),
            (Some(display), _) => display.as_slice() >= bound.text.as_bytes(),
        };
        let before_to = |bound: &Bound<'_>| match (display, bound.seconds) {
            (None, Some(bound_seconds)) => seconds <= bound_seconds,
            (None, None) => timestamp::display_of_nanos(value).as_slice() <= bound.text.as_bytes(),
            (Some(display), _) => display.as_slice() <= bound.text.as_bytes(),
        };
        Ok(window.from.as_ref().is_none_or(after_from) && window.to.as_ref().is_none_or(before_to))
    }

    /// The tests that read the row's path.
    fn keeps_path(&self, name_low: &str, path_low: &str) -> bool {
        // A path nearly always ends in the name, so it is searched first.
        if self
            .keyword
            .as_ref()
            .is_some_and(|keyword| !holds(keyword, path_low) && !holds(keyword, name_low))
        {
            return false;
        }
        self.paths.iter().all(|test| match test {
            PathTest::Contains(finder) => holds(finder, path_low),
            PathTest::StartsWith(prefix) => path_low.starts_with(prefix),
            PathTest::Under(prefix) => match prefix.strip_prefix(path_low) {
                // The text reaches past the path: only the appended `/` may follow.
                Some(rest) => rest.is_empty() || rest == "/",
                None => path_low.starts_with(prefix),
            },
        })
    }
}

/// How the paths of a scope are spelled.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    AsStored,
    Lower,
}

impl Case {
    fn of(self, text: &str) -> Cow<'_, str> {
        match self {
            Self::AsStored => Cow::Borrowed(text),
            Self::Lower => Cow::Owned(text.to_lowercase()),
        }
    }
}

/// A directory whose rows are being visited.
struct Open {
    /// First row after its subtree.
    end: u32,
    /// Length of its path in the walker's buffer.
    len: usize,
    /// Its path, when the buffer does not hold it: the directory, or one
    /// above it, stores a whole path instead of a name under its parent.
    whole: Option<String>,
}

/// Builds the path of every row of a volume or a subtree, in row order,
/// extending the path of the directory above instead of climbing to the
/// root for each row.
struct PathWalker<'a> {
    index: &'a VolumeIndex,
    case: Case,
    names: StrSection<'a>,
    flags: &'a [u16],
    ends: &'a [u32],
    root: Option<u32>,
    /// The path of `root`, in `case`, once a row needed it.
    root_path: Option<String>,
    buffer: String,
    scratch: String,
    open: Vec<Open>,
}

impl<'a> PathWalker<'a> {
    fn new(index: &'a VolumeIndex, root: Option<u32>, case: Case) -> Result<Self, IndexError> {
        let spans = &index.spans;
        Ok(Self {
            index,
            case,
            names: index.strings(match case {
                Case::AsStored => spans.names,
                Case::Lower => spans.names_low,
            })?,
            flags: typed(index.bytes(), spans.flags),
            ends: index.u32s(spans.subtree_end),
            root,
            root_path: None,
            buffer: String::new(),
            scratch: String::new(),
            open: Vec::new(),
        })
    }

    /// Moves on to `row`; rows must come in ascending order. Returns the
    /// row's path when `wanted`. The path is also worked out, unasked, for a
    /// row that has rows below it: they extend it.
    fn visit(&mut self, row: u32, wanted: bool) -> Result<Option<&str>, IndexError> {
        while self.open.last().is_some_and(|open| open.end <= row) {
            self.open.pop();
        }
        let end = self.ends.get(row as usize).copied().unwrap_or(row + 1);
        let has_rows_below = end > row + 1;
        if !wanted && !has_rows_below {
            return Ok(None);
        }
        let row_flags = self.flags.get(row as usize).copied().unwrap_or_default();
        let exception = if row_flags & flag::HAS_PATH_EXCEPTION == 0 {
            None
        } else {
            Some(self.index.path_exception(row)?)
        };
        let base_len = self.open.last().map_or(0, |open| open.len);
        let whole = if let Some((PATH_ABSOLUTE, text)) = exception {
            let text = self.case.of(text);
            if self.root_path.is_none() {
                self.root_path = Some(match self.root {
                    Some(root) => self.case.of(&self.index.path(root)?).into_owned(),
                    None => String::new(),
                });
            }
            let root_path = self.root_path.as_deref().unwrap_or_default();
            self.scratch.clear();
            self.scratch.push_str(relative_to(&text, root_path));
            true
        } else {
            let tail = match exception {
                Some((_, text)) => self.case.of(text),
                None => Cow::Borrowed(self.names.str_of(row as usize)?),
            };
            if let Some(prefix) = self.open.last().and_then(|open| open.whole.as_deref()) {
                self.scratch.clear();
                self.scratch.push_str(prefix);
                self.scratch.push('/');
                self.scratch.push_str(&tail);
                true
            } else {
                self.buffer.truncate(base_len);
                self.buffer.push('/');
                self.buffer.push_str(&tail);
                false
            }
        };
        if has_rows_below {
            self.open.push(Open {
                end,
                len: if whole { base_len } else { self.buffer.len() },
                whole: whole.then(|| self.scratch.clone()),
            });
        }
        Ok(wanted.then_some(if whole {
            self.scratch.as_str()
        } else {
            self.buffer.as_str()
        }))
    }
}

/// Rows one task tests when a range is split among threads.
const TASK_ROWS: u32 = 1 << 15;

/// Appends to `kept` the rows of `rows` that pass the column tests,
/// ascending. A range of more than a few times `task_rows` is split into
/// tasks of that many rows, tested on several threads.
fn select_columns(
    rows: Range<u32>,
    plan: &Plan<'_>,
    kept: &mut Vec<u32>,
    task_rows: u32,
) -> Result<(), IndexError> {
    let test = |rows: Range<u32>, kept: &mut Vec<u32>| -> Result<(), IndexError> {
        for row in rows {
            if !plan.is_excluded(row) && plan.keeps_columns(row)? {
                kept.push(row);
            }
        }
        Ok(())
    };
    let task_rows = task_rows.max(1);
    if rows.len() / 4 < task_rows as usize {
        return test(rows, kept);
    }
    let starts: Vec<u32> = rows.clone().step_by(task_rows as usize).collect();
    let parts = starts
        .par_iter()
        .map(|&start| {
            let mut part = Vec::new();
            test(
                start..start.saturating_add(task_rows).min(rows.end),
                &mut part,
            )?;
            Ok(part)
        })
        .collect::<Result<Vec<_>, IndexError>>()?;
    kept.reserve(parts.iter().map(Vec::len).sum());
    for part in parts {
        kept.extend(part);
    }
    Ok(())
}

/// `path` without the leading `root_path`, when what follows starts a new
/// component; otherwise `path` itself.
fn relative_to<'p>(path: &'p str, root_path: &str) -> &'p str {
    path.strip_prefix(root_path)
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(path)
}

impl VolumeIndex {
    /// The rows of `scope` that `filter` keeps, ascending.
    pub fn select(&self, scope: Scope, filter: &Filter) -> Result<Vec<u32>, IndexError> {
        self.select_in_tasks(scope, filter, TASK_ROWS)
    }

    /// [`Self::select`], with the number of rows one task tests when a
    /// range is split among threads.
    pub(crate) fn select_in_tasks(
        &self,
        scope: Scope,
        filter: &Filter,
        task_rows: u32,
    ) -> Result<Vec<u32>, IndexError> {
        let plan = Plan::new(self, filter)?;
        let mut kept = Vec::new();
        match scope {
            Scope::Children(parent) => {
                let mut path = String::new();
                for row in self.children(parent) {
                    if plan.is_excluded(row) || !plan.keeps_columns(row)? {
                        continue;
                    }
                    if plan.reads_paths {
                        let name = plan.names_low.str_of(row as usize)?;
                        path.clear();
                        path.push('/');
                        path.push_str(name);
                        if !plan.keeps_path(name, &path) {
                            continue;
                        }
                    }
                    kept.push(row);
                }
            }
            Scope::Volume => {
                self.select_range(0..self.rows, None, &plan, &mut kept, task_rows)?;
            }
            Scope::Subtree(root) => {
                self.index_of(root)?;
                self.select_range(self.subtree(root), Some(root), &plan, &mut kept, task_rows)?;
            }
        }
        Ok(kept)
    }

    fn select_range(
        &self,
        rows: Range<u32>,
        root: Option<u32>,
        plan: &Plan<'_>,
        kept: &mut Vec<u32>,
        task_rows: u32,
    ) -> Result<(), IndexError> {
        if !plan.reads_paths {
            return select_columns(rows, plan, kept, task_rows);
        }
        let mut walker = PathWalker::new(self, root, Case::Lower)?;
        for row in rows {
            let wanted = !plan.is_excluded(row) && plan.keeps_columns(row)?;
            if let Some(path) = walker.visit(row, wanted)? {
                if plan.keeps_path(plan.names_low.str_of(row as usize)?, path) {
                    kept.push(row);
                }
            }
        }
        Ok(())
    }

    /// Calls `visit` with every row of `scope`, in row order, and the row's
    /// path as the scope defines it.
    pub fn walk_paths<E: From<IndexError>>(
        &self,
        scope: Scope,
        mut visit: impl FnMut(u32, &str) -> Result<(), E>,
    ) -> Result<(), E> {
        let (rows, root) = match scope {
            Scope::Children(parent) => {
                let names = self.strings(self.spans.names)?;
                let mut path = String::new();
                for row in self.children(parent) {
                    path.clear();
                    path.push('/');
                    path.push_str(names.str_of(row as usize)?);
                    visit(row, &path)?;
                }
                return Ok(());
            }
            Scope::Volume => (0..self.rows, None),
            Scope::Subtree(root) => {
                self.index_of(root)?;
                (self.subtree(root), Some(root))
            }
        };
        let mut walker = PathWalker::new(self, root, Case::AsStored)?;
        for row in rows {
            if let Some(path) = walker.visit(row, true)? {
                visit(row, path)?;
            }
        }
        Ok(())
    }

    /// Calls `visit` with every row below the directory row `root`, in row
    /// order, and the row's path within the volume: the subtree's part of
    /// what [`Self::walk_paths`] reports for the whole volume.
    pub fn walk_paths_below<E: From<IndexError>>(
        &self,
        root: u32,
        mut visit: impl FnMut(u32, &str) -> Result<(), E>,
    ) -> Result<(), E> {
        self.index_of(root)?;
        let rows = self.subtree(root);
        // The walk starts as if it had just reached `root` from the top.
        let mut walker = PathWalker::new(self, None, Case::AsStored)?;
        walker.buffer = self.path(root)?;
        walker.open.push(Open {
            end: rows.end,
            len: walker.buffer.len(),
            whole: None,
        });
        for row in rows {
            if let Some(path) = walker.visit(row, true)? {
                visit(row, path)?;
            }
        }
        Ok(())
    }

    /// The path of `row` relative to the directory row `root`: what
    /// [`Self::walk_paths`] reports for it in the subtree of `root`. With
    /// `None` it is the row's path within the volume.
    pub fn relative_path(&self, row: u32, root: Option<u32>) -> Result<String, IndexError> {
        let path = self.path(row)?;
        let Some(root) = root else {
            return Ok(path);
        };
        let root_path = self.path(root)?;
        Ok(relative_to(&path, &root_path).to_string())
    }
}
