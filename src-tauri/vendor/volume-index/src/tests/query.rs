//! Selection and ordering against a row-by-row reading of the same index.

use std::cmp::Ordering;

use super::fixture::{build, sample_tree, Sequence, TestRow, ROOT};
use crate::builder::extension_of;
use crate::entry::{EntryKind, TimeField};
use crate::natural::natural_cmp;
use crate::reader::{
    ExtensionRule, Filter, KindRule, KindSet, NameRule, PathRule, Scope, Sort, SortKey, TimeSource,
    TimeWindow, VolumeIndex,
};

/// The lowercase extension the index counts for a row.
fn extension(index: &VolumeIndex, row: u32) -> String {
    let entry = index.entry(row).expect("entry");
    if entry.kind == EntryKind::Dir {
        return String::new();
    }
    extension_of(entry.name).map_or_default(str::to_lowercase)
}

/// The text a time source reads for a row.
fn time_text(index: &VolumeIndex, row: u32, source: TimeSource) -> Option<String> {
    let text = |field: TimeField| {
        index
            .timestamp(row, field)
            .expect("timestamp")
            .map(std::borrow::Cow::into_owned)
    };
    match source {
        TimeSource::Field(field) => text(field),
        TimeSource::CreatedOrBirth => text(TimeField::Created).or_else(|| text(TimeField::Birth)),
    }
}

/// `YYYY-MM-DD HH:MM:SS` cut out of a timestamp text.
fn display(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let shaped = bytes.len() >= 19
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
            .iter()
            .all(|&at| bytes[at].is_ascii_digit())
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && (bytes[10] == b'T' || bytes[10] == b' ')
        && bytes[13] == b':'
        && bytes[16] == b':';
    shaped.then(|| format!("{} {}", &text[..10], &text[11..19]))
}

fn path_low(index: &VolumeIndex, row: u32, scope: Scope) -> String {
    match scope {
        Scope::Volume => index.path(row).expect("path").to_lowercase(),
        Scope::Subtree(root) => index
            .relative_path(row, Some(root))
            .expect("path")
            .to_lowercase(),
        Scope::Children(_) => format!("/{}", index.name(row).expect("name").to_lowercase()),
    }
}

/// What `filter` means, read off one row at a time.
fn keeps(index: &VolumeIndex, row: u32, scope: Scope, filter: &Filter) -> bool {
    let entry = index.entry(row).expect("entry");
    let name_low = entry.name.to_lowercase();
    let path_low = path_low(index, row, scope);
    let extension = extension(index, row);
    if filter.excluded.contains(&row)
        || filter
            .kinds
            .is_some_and(|kinds| !kinds.contains(entry.kind))
        || filter
            .deleted
            .is_some_and(|deleted| entry.deleted != deleted)
        || filter.size_min.is_some_and(|bound| entry.size < bound)
        || filter.size_max.is_some_and(|bound| entry.size > bound)
        || filter
            .size_modulo
            .is_some_and(|(divisor, remainder)| divisor == 0 || entry.size % divisor != remainder)
    {
        return false;
    }
    for window in &filter.times {
        let Some(shown) = time_text(index, row, window.source).and_then(|text| display(&text))
        else {
            return false;
        };
        if window
            .from
            .as_deref()
            .is_some_and(|from| shown.as_str() < from)
            || window.to.as_deref().is_some_and(|to| shown.as_str() > to)
        {
            return false;
        }
    }
    if let Some(rule) = &filter.extensions {
        let listed = rule.include.contains(&extension)
            || (!rule.other_than.is_empty() && !rule.other_than.contains(&extension));
        if rule.applies_to.contains(entry.kind) && !listed {
            return false;
        }
    }
    if filter
        .extension_contains
        .as_deref()
        .is_some_and(|needle| !extension.contains(needle))
    {
        return false;
    }
    if let Some(rule) = &filter.kind_rule {
        let prefixed = rule
            .id_prefixes
            .iter()
            .any(|prefix| entry.id.starts_with(prefix.as_str()));
        let keep = if prefixed {
            rule.keep_prefixed
        } else {
            rule.keep[entry.kind as usize]
        };
        if !keep {
            return false;
        }
    }
    for rule in &filter.names {
        let kept = match rule {
            NameRule::Contains(needle) => name_low.contains(needle.as_str()),
            NameRule::StartsWith(prefix) => name_low.starts_with(prefix.as_str()),
            // Patterns have their own tests; here only the trivial ones.
            NameRule::Wildcard(pattern) | NameRule::Glob(pattern) => {
                pattern == "*" || *pattern == name_low
            }
        };
        if !kept {
            return false;
        }
    }
    if filter
        .keyword
        .as_deref()
        .is_some_and(|keyword| !name_low.contains(keyword) && !path_low.contains(keyword))
    {
        return false;
    }
    for rule in &filter.paths {
        let kept = match rule {
            PathRule::Contains(needle) => path_low.contains(needle.as_str()),
            PathRule::StartsWith(prefix) => path_low.starts_with(prefix.as_str()),
            PathRule::Under(prefix) => format!("{path_low}/").starts_with(prefix.as_str()),
        };
        if !kept {
            return false;
        }
    }
    if filter.link_contains.as_deref().is_some_and(|needle| {
        !entry
            .link_target
            .unwrap_or_default()
            .to_lowercase()
            .contains(needle)
    }) {
        return false;
    }
    if filter.inode_contains.as_deref().is_some_and(|needle| {
        !entry
            .inode
            .map_or_default(|inode| inode.to_string())
            .contains(needle)
    }) {
        return false;
    }
    true
}

fn rows_of(index: &VolumeIndex, scope: Scope) -> Vec<u32> {
    match scope {
        Scope::Volume => (0..index.row_count()).collect(),
        Scope::Subtree(root) => index.subtree(root).collect(),
        Scope::Children(parent) => index.children(parent).collect(),
    }
}

/// Directory rows with rows below them, the biggest subtrees first.
fn directories(index: &VolumeIndex) -> Vec<u32> {
    let mut rows: Vec<u32> = (0..index.row_count())
        .filter(|&row| !index.subtree(row).is_empty())
        .collect();
    rows.sort_by_key(|&row| std::cmp::Reverse(index.subtree(row).len()));
    rows
}

/// Rows whose paths do not follow their names: a directory two levels below
/// where it is listed, a stream, a directory (with a file in it) whose path
/// lies outside the directory listing it, and a file under a parent the
/// index does not hold.
fn odd_rows() -> Vec<TestRow> {
    vec![
        TestRow::dir(ROOT, "odd", "Odd", "/Elsewhere/Odd"),
        TestRow::dir("odd", "odd-in", "In", "/Elsewhere/Odd/In"),
        TestRow::file("odd-in", "odd-f", "F.txt", "/Elsewhere/Odd/In/F.txt"),
        TestRow::file(
            "odd-in",
            "odd-s",
            "F.txt:s (stream)",
            "/Elsewhere/Odd/In/F.txt:S",
        ),
        TestRow::dir("odd-in", "odd-d", "D", "/Somewhere/Else/D"),
        TestRow::file("odd-d", "odd-e", "E.txt", "/Somewhere/Else/D/E.txt"),
        TestRow::file("ghost", "odd-o", "O.txt", "/Lost/O.txt"),
    ]
}

#[test]
fn walked_paths_are_the_rebuilt_ones() {
    let mut rows = sample_tree(0xFACE, 120, 1_500);
    rows.extend(odd_rows());
    let index = build(&rows);

    let mut walked = Vec::new();
    index
        .walk_paths(Scope::Volume, |row, path| {
            walked.push((row, path.to_string()));
            Ok::<(), crate::IndexError>(())
        })
        .expect("walk");
    let rebuilt: Vec<(u32, String)> = (0..index.row_count())
        .map(|row| (row, index.path(row).expect("path")))
        .collect();
    assert_eq!(walked, rebuilt);

    let odd = index.row_by_nid("odd").expect("lookup").expect("present");
    for root in directories(&index).into_iter().take(12).chain([odd]) {
        let mut walked = Vec::new();
        index
            .walk_paths(Scope::Subtree(root), |row, path| {
                walked.push((row, path.to_string()));
                Ok::<(), crate::IndexError>(())
            })
            .expect("walk");
        let rebuilt: Vec<(u32, String)> = index
            .subtree(root)
            .map(|row| (row, index.relative_path(row, Some(root)).expect("path")))
            .collect();
        assert_eq!(walked, rebuilt, "below row {root}");

        // The same rows with their paths within the volume.
        let mut walked = Vec::new();
        index
            .walk_paths_below(root, |row, path| {
                walked.push((row, path.to_string()));
                Ok::<(), crate::IndexError>(())
            })
            .expect("walk");
        let rebuilt: Vec<(u32, String)> = index
            .subtree(root)
            .map(|row| (row, index.path(row).expect("path")))
            .collect();
        assert_eq!(walked, rebuilt, "within the volume, below row {root}");
    }
    let relative = |id: &str| {
        index
            .relative_path(
                index.row_by_nid(id).expect("lookup").expect("present"),
                Some(odd),
            )
            .expect("path")
    };
    assert_eq!(relative("odd-s"), "/In/F.txt:S");
    // A path outside the directory it is asked relative to stays whole.
    assert_eq!(relative("odd-e"), "/Somewhere/Else/D/E.txt");
    let orphan = index.row_by_nid("odd-o").expect("lookup").expect("present");
    assert_eq!(index.path(orphan).expect("path"), "/Lost/O.txt");
}

/// A filter put together from a random draw, so the tests cover the fields
/// one at a time and combined.
fn random_filter(sequence: &mut Sequence, index: &VolumeIndex) -> Filter {
    let mut filter = Filter::default();
    let pick = |sequence: &mut Sequence| sequence.below(index.row_count() as usize) as u32;
    for _ in 0..=sequence.below(2) {
        match sequence.below(16) {
            0 => filter.kinds = Some(KindSet::of(&[EntryKind::File, EntryKind::Symlink])),
            1 => filter.deleted = Some(sequence.below(2) == 0),
            2 => filter.size_min = Some(sequence.below(600_000) as u64),
            3 => filter.size_max = Some(sequence.below(600_000) as u64),
            4 => {
                filter.size_modulo = Some((1 + sequence.below(7) as u64, sequence.below(3) as u64));
            }
            5 => filter.times.push(TimeWindow {
                source: [
                    TimeSource::Field(TimeField::Modified),
                    TimeSource::Field(TimeField::Accessed),
                    TimeSource::CreatedOrBirth,
                ][sequence.below(3)],
                from: (sequence.below(3) != 0).then(|| "2019-06-01 00:00:00".to_string()),
                to: (sequence.below(3) != 0).then(|| "2022-01-01 12:00:00".to_string()),
            }),
            6 => {
                filter.extensions = Some(ExtensionRule {
                    include: vec!["txt".into(), "数据".into()],
                    other_than: if sequence.below(2) == 0 {
                        vec!["pdf".into(), "jpg".into()]
                    } else {
                        Vec::new()
                    },
                    applies_to: if sequence.below(2) == 0 {
                        KindSet::ALL
                    } else {
                        KindSet::of(&[EntryKind::File])
                    },
                });
            }
            7 => filter.extension_contains = Some(["t", "gz", "x"][sequence.below(3)].to_string()),
            8 => {
                filter.kind_rule = Some(KindRule {
                    keep: [sequence.below(2) == 0, true, false, sequence.below(2) == 0],
                    id_prefixes: vec!["ntfs-ads:".into()],
                    keep_prefixed: sequence.below(2) == 0,
                });
            }
            9 => filter.names.push(NameRule::Contains(
                ["report", "数据", "_", "1"][sequence.below(4)].to_string(),
            )),
            10 => filter.names.push(NameRule::StartsWith(
                ["img", "a", "证"][sequence.below(3)].to_string(),
            )),
            11 => {
                filter.keyword =
                    Some(["report", "/a", "b/", "证据", "0"][sequence.below(5)].to_string());
            }
            12 => filter.paths.push(match sequence.below(3) {
                0 => PathRule::Contains(["/img", "a/b", "数"][sequence.below(3)].to_string()),
                1 => PathRule::StartsWith(["/a", "/report", "/"][sequence.below(3)].to_string()),
                _ => {
                    // The path of some row, sometimes with the slash a
                    // caller appends to mean "inside".
                    let mut prefix = index.path(pick(sequence)).expect("path").to_lowercase();
                    if sequence.below(2) == 0 {
                        prefix.push('/');
                    }
                    PathRule::Under(prefix)
                }
            }),
            13 => {
                filter.link_contains = Some(["目标", "report", ""][sequence.below(3)].to_string());
            }
            14 => filter.inode_contains = Some(["1", "42", ""][sequence.below(3)].to_string()),
            _ => {
                filter.excluded = (0..5).map(|_| pick(sequence)).collect();
                filter.excluded.sort_unstable();
                filter.excluded.dedup();
            }
        }
    }
    filter
}

#[test]
fn selection_agrees_with_a_row_by_row_reading() {
    let index = build(&sample_tree(0x005E_1EC7, 160, 2_600));
    let mut scopes = vec![Scope::Volume, Scope::Children(None)];
    for root in directories(&index).into_iter().take(6) {
        scopes.push(Scope::Subtree(root));
        scopes.push(Scope::Children(Some(root)));
    }
    let mut sequence = Sequence(0x00F1_17E5);
    let mut kept_some = 0;
    for round in 0..400 {
        let filter = random_filter(&mut sequence, &index);
        let scope = scopes[round % scopes.len()];
        let expected: Vec<u32> = rows_of(&index, scope)
            .into_iter()
            .filter(|&row| keeps(&index, row, scope, &filter))
            .collect();
        kept_some += usize::from(!expected.is_empty());
        assert_eq!(
            index.select(scope, &filter).expect("select"),
            expected,
            "{scope:?} {filter:?}"
        );
        // The same rows, in the same order, when the range is split among
        // threads.
        assert_eq!(
            index.select_in_tasks(scope, &filter, 37).expect("select"),
            expected,
            "in tasks: {scope:?} {filter:?}"
        );
    }
    assert!(
        kept_some > 150,
        "the filters are not all empty: {kept_some}"
    );
    assert_eq!(
        index
            .select(Scope::Volume, &Filter::default())
            .expect("all"),
        (0..index.row_count()).collect::<Vec<_>>()
    );
}

/// What `sort` means, read off two rows.
fn compare(index: &VolumeIndex, sort: Sort, left: u32, right: u32) -> Ordering {
    let entry = |row: u32| index.entry(row).expect("entry");
    let (a, b) = (entry(left), entry(right));
    let by_key = match sort.key {
        SortKey::KindThenName => (a.kind as u8)
            .cmp(&(b.kind as u8))
            .then_with(|| natural_cmp(a.name, b.name)),
        SortKey::Kind => (a.kind as u8).cmp(&(b.kind as u8)),
        SortKey::Name => natural_cmp(a.name, b.name),
        SortKey::NameBytes => a.name.cmp(b.name),
        SortKey::Extension => extension(index, left).cmp(&extension(index, right)),
        SortKey::Size => a.size.cmp(&b.size),
        SortKey::Time(source) => {
            let text = |row: u32| time_text(index, row, source).filter(|text| !text.is_empty());
            text(left).cmp(&text(right))
        }
        SortKey::LinkTarget => a
            .link_target
            .unwrap_or_default()
            .cmp(b.link_target.unwrap_or_default()),
        SortKey::Inode => a.inode.cmp(&b.inode),
        SortKey::Path => index
            .path(left)
            .expect("path")
            .cmp(&index.path(right).expect("path")),
        SortKey::Deleted => a.deleted.cmp(&b.deleted),
    };
    let by_key = if sort.descending && sort.key != SortKey::KindThenName {
        by_key.reverse()
    } else {
        by_key
    };
    let group = |kind: EntryKind| !(sort.directories_first && kind == EntryKind::Dir);
    group(a.kind)
        .cmp(&group(b.kind))
        .then(by_key)
        .then_with(|| a.id.cmp(b.id))
        .then(left.cmp(&right))
}

const KEYS: [SortKey; 15] = [
    SortKey::KindThenName,
    SortKey::Kind,
    SortKey::Name,
    SortKey::NameBytes,
    SortKey::Extension,
    SortKey::Size,
    SortKey::Time(TimeSource::Field(TimeField::Modified)),
    SortKey::Time(TimeSource::Field(TimeField::Accessed)),
    SortKey::Time(TimeSource::Field(TimeField::Changed)),
    SortKey::Time(TimeSource::Field(TimeField::Birth)),
    SortKey::Time(TimeSource::CreatedOrBirth),
    SortKey::LinkTarget,
    SortKey::Inode,
    SortKey::Path,
    SortKey::Deleted,
];

/// Checks `sorted`, `page` and `position_after` for every key and direction.
fn assert_orders(index: &VolumeIndex, rows: &[u32]) {
    for key in KEYS {
        for (descending, directories_first) in [(false, false), (true, false), (true, true)] {
            let sort = Sort {
                key,
                descending,
                directories_first,
            };
            let mut expected = rows.to_vec();
            expected.sort_by(|&left, &right| compare(index, sort, left, right));
            let sorted = index.sorted(rows, sort).expect("sorted");
            assert_eq!(sorted, expected, "{sort:?}");
            for (skip, limit) in [
                (0, 7),
                (5, 40),
                (rows.len() / 2, 3),
                (rows.len(), 4),
                (3, 0),
            ] {
                let page = index.page(rows, sort, skip, limit).expect("page");
                let end = (skip + limit).min(expected.len());
                assert_eq!(
                    page,
                    expected[skip.min(end)..end],
                    "{sort:?} skip {skip} limit {limit}"
                );
            }
            for &row in rows.iter().step_by(rows.len() / 9 + 1) {
                let at = expected
                    .iter()
                    .position(|&other| other == row)
                    .expect("row is listed");
                assert_eq!(
                    index.position_after(&sorted, sort, row).expect("position"),
                    at + 1,
                    "{sort:?} row {row}"
                );
            }
        }
    }
}

#[test]
fn orders_and_pages_agree_with_a_plain_sort() {
    // The sample's timestamps hold every spelling, including text that is
    // no timestamp: the orders compare texts.
    let index = build(&sample_tree(0x0D0E, 40, 360));
    let all: Vec<u32> = (0..index.row_count()).collect();
    assert_orders(&index, &all);
    let files = index
        .select(
            Scope::Volume,
            &Filter {
                kinds: Some(KindSet::of(&[EntryKind::File])),
                ..Filter::default()
            },
        )
        .expect("files");
    assert_orders(&index, &files);
}

/// Files whose five timestamps are drawn from `stamps`.
fn stamped(stamps: &[Option<&str>]) -> Vec<TestRow> {
    let mut sequence = Sequence(77);
    (0..400)
        .map(|number| {
            let mut row = TestRow::file(
                ROOT,
                &format!("f{:03}", sequence.below(1_000)),
                &format!("n{number}"),
                &format!("/n{number}"),
            );
            row.timestamps =
                std::array::from_fn(|_| stamps[sequence.below(stamps.len())].map(str::to_string));
            row
        })
        .collect()
}

#[test]
fn timestamps_order_as_their_texts_in_every_spelling() {
    let spellings: [&[Option<&str>]; 4] = [
        // One spelling per column, the `+00:00` adapters use: numbers decide.
        &[
            None,
            Some("2024-05-06T07:08:09+00:00"),
            Some("2024-05-06T07:08:09.500+00:00"),
            Some("2024-05-06T07:08:09.500001+00:00"),
            Some("2024-05-06T07:08:10+00:00"),
            Some("1999-12-31T23:59:59.999999999+00:00"),
        ],
        // `Z` sorts after a digit, so within one second a shorter text
        // comes after its extensions.
        &[
            None,
            Some("2024-05-06T07:08:09Z"),
            Some("2024-05-06T07:08:09.500Z"),
            Some("2024-05-06T07:08:09.500001Z"),
            Some("2024-05-06T07:08:08.900Z"),
            Some("2024-05-06T07:08:10Z"),
        ],
        // A column whose texts differ in spelling.
        &[
            None,
            Some("2024-05-06T07:08:09+00:00"),
            Some("2024-05-06T07:08:09.5+00:00"),
            Some("2024-05-06T07:08:09.50+00:00"),
            Some("2024-05-06T07:08:09Z"),
            Some("2024-05-06T07:08:09"),
        ],
        // Text that is no timestamp, and empty text, which sorts with the
        // rows that have none.
        &[
            None,
            Some(""),
            Some("not a time"),
            Some("2024-05-06T07:08:09+08:00"),
            Some("2024-05-06T07:08:09+00:00"),
            Some("0001-01-01T00:00:00Z"),
        ],
    ];
    for stamps in spellings {
        let index = build(&stamped(stamps));
        let all: Vec<u32> = (0..index.row_count()).collect();
        for source in [
            TimeSource::Field(TimeField::Modified),
            TimeSource::Field(TimeField::Created),
            TimeSource::CreatedOrBirth,
        ] {
            for descending in [false, true] {
                let sort = Sort {
                    key: SortKey::Time(source),
                    descending,
                    directories_first: false,
                };
                let mut expected = all.clone();
                expected.sort_by(|&left, &right| compare(&index, sort, left, right));
                assert_eq!(
                    index.sorted(&all, sort).expect("sorted"),
                    expected,
                    "{stamps:?} {sort:?}"
                );
                assert_eq!(
                    index.page(&all, sort, 37, 50).expect("page"),
                    expected[37..87],
                    "{stamps:?} {sort:?}"
                );
            }
        }
        // Windows read the same texts.
        for (from, to) in [
            (Some("2024-05-06 07:08:09"), Some("2024-05-06 07:08:09")),
            (Some("2024-05-06 07:08:10"), None),
            (None, Some("2024-05-06 07:08:08")),
            (Some("2024-05-06"), Some("2024-05-06 99")),
            (Some("0000"), None),
        ] {
            let filter = Filter {
                times: vec![TimeWindow {
                    source: TimeSource::CreatedOrBirth,
                    from: from.map(str::to_string),
                    to: to.map(str::to_string),
                }],
                ..Filter::default()
            };
            let expected: Vec<u32> = all
                .iter()
                .copied()
                .filter(|&row| keeps(&index, row, Scope::Volume, &filter))
                .collect();
            assert_eq!(
                index.select(Scope::Volume, &filter).expect("select"),
                expected,
                "{stamps:?} {from:?} {to:?}"
            );
        }
    }
}

#[test]
fn rows_are_found_by_their_lowercase_path() {
    let mut rows = sample_tree(0xA7, 70, 800);
    rows.extend(odd_rows());
    let index = build(&rows);
    let paths: Vec<String> = (0..index.row_count())
        .map(|row| index.path(row).expect("path").to_lowercase())
        .collect();
    for path in &paths {
        let expected: Vec<u32> = (0..index.row_count())
            .filter(|&row| paths[row as usize] == *path)
            .collect();
        assert_eq!(
            index.rows_by_path(path).expect("lookup"),
            expected,
            "{path}"
        );
    }
    for (id, path) in [
        ("odd-s", "/elsewhere/odd/in/f.txt:s"),
        ("odd-e", "/somewhere/else/d/e.txt"),
        ("odd-o", "/lost/o.txt"),
    ] {
        let row = index.row_by_nid(id).expect("lookup").expect("present");
        assert_eq!(index.rows_by_path(path).expect("lookup"), vec![row], "{id}");
    }
    for missing in ["", "/", "/no/such/path", "elsewhere/odd", "/elsewhere/odd/"] {
        assert_eq!(
            index.rows_by_path(missing).expect("lookup"),
            Vec::<u32>::new(),
            "{missing:?}"
        );
    }

    for range in [0..index.row_count(), 5..60, 9..9] {
        let expected: Vec<u32> = range
            .clone()
            .filter(|&row| index.kind(row).expect("kind") == EntryKind::Dir)
            .collect();
        assert_eq!(index.directories_in(range), expected);
    }
}

#[test]
fn ids_extensions_and_names_are_found_in_runs() {
    let index = build(&sample_tree(0x1D5, 60, 900));
    // Every row is in the run of its node id, and the first of the run is
    // what the id resolves to.
    for row in 0..index.row_count() {
        let nid = index.nid(row).expect("nid");
        let run = index.rows_by_nid(nid).expect("run");
        assert!(run.contains(&row), "{nid}");
        assert_eq!(index.row_by_nid(nid).expect("lookup"), run.first().copied());
        assert!(run
            .iter()
            .all(|&other| index.nid(other).expect("nid") == nid));
    }
    assert_eq!(index.rows_by_nid("no such id").expect("run"), &[] as &[u32]);

    // The histogram of a range counts its files by extension.
    for range in [0..index.row_count(), 10..200, 0..0] {
        let mut expected = std::collections::BTreeMap::new();
        for row in range.clone() {
            if index.kind(row).expect("kind") == EntryKind::File {
                *expected.entry(extension(&index, row)).or_insert(0u64) += 1;
            }
        }
        let counted: Vec<(String, u64)> = index
            .extension_counts_in(range)
            .expect("histogram")
            .into_iter()
            .map(|(name, count)| (name.to_string(), count))
            .collect();
        assert_eq!(counted, expected.into_iter().collect::<Vec<_>>());
    }
}
