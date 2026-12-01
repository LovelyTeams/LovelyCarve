//! Rows for the whole-index tests and the helpers that push them through a
//! builder and read them back.

use crate::builder::IndexBuilder;
use crate::entry::{EntryFields, EntryKind, IndexIdentity};
use crate::reader::VolumeIndex;
use crate::timestamp::{format_into, ColumnRule, Fraction, Suffix};

/// The volume key of every test index.
pub(super) const ROOT: &str = "part:0";

/// One row as a walk would hand it over, owned so tests can compare it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TestRow {
    pub path: String,
    /// The id the row is listed under.
    pub parent: String,
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub kind: EntryKind,
    pub size: u64,
    pub deleted: bool,
    pub inode: Option<u64>,
    pub timestamps: [Option<String>; 5],
    pub link_target: Option<String>,
    pub has_snapshot: bool,
    pub meta_addr: u64,
    pub meta_addr_high: u64,
}

impl TestRow {
    pub(super) fn file(parent: &str, id: &str, name: &str, path: &str) -> Self {
        Self {
            path: path.into(),
            parent: parent.into(),
            id: id.into(),
            name: name.into(),
            parent_id: Some(parent.into()),
            kind: EntryKind::File,
            size: 1,
            deleted: false,
            inode: None,
            timestamps: Default::default(),
            link_target: None,
            has_snapshot: false,
            meta_addr: 0,
            meta_addr_high: 0,
        }
    }

    pub(super) fn dir(parent: &str, id: &str, name: &str, path: &str) -> Self {
        Self {
            kind: EntryKind::Dir,
            size: 0,
            ..Self::file(parent, id, name, path)
        }
    }

    pub(super) fn fields(&self) -> EntryFields<'_> {
        let stamp = |field: usize| self.timestamps[field].as_deref();
        EntryFields {
            id: &self.id,
            name: &self.name,
            parent_id: self.parent_id.as_deref(),
            kind: self.kind,
            size: self.size,
            deleted: self.deleted,
            inode: self.inode,
            timestamps: [stamp(0), stamp(1), stamp(2), stamp(3), stamp(4)],
            link_target: self.link_target.as_deref(),
            has_snapshot: self.has_snapshot,
            meta_addr: self.meta_addr,
            meta_addr_high: self.meta_addr_high,
        }
    }
}

pub(super) fn identity() -> IndexIdentity {
    IndexIdentity {
        image_id: "img".into(),
        volume_key: ROOT.into(),
        vol_id: 2,
        built_at: "2026-12-01T00:00:00.000Z".into(),
        fingerprint: "sha256:test".into(),
        indexed_at: "2026-12-01T00:00:01.000Z".into(),
        source_volume_size: 1 << 30,
    }
}

/// Builds `rows` into an index held in memory and runs the full check on it.
pub(super) fn build(rows: &[TestRow]) -> VolumeIndex {
    let mut builder = IndexBuilder::new(identity());
    for row in rows {
        builder
            .push(&row.parent, &row.fields(), &row.path)
            .expect("push");
    }
    let index = builder
        .finish(false, &|| false)
        .expect("finish")
        .into_index()
        .expect("open");
    index.verify().expect("verify");
    index
}

/// Every row of `index`, as the walk would have handed it over.
pub(super) fn read_back(index: &VolumeIndex) -> Vec<TestRow> {
    (0..index.row_count())
        .map(|row| {
            let entry = index.entry(row).expect("entry");
            TestRow {
                path: index.path(row).expect("path"),
                parent: index.query_parent_id(row).expect("parent").to_string(),
                id: entry.id.to_string(),
                name: entry.name.to_string(),
                parent_id: entry.parent_id.map(str::to_string),
                kind: entry.kind,
                size: entry.size,
                deleted: entry.deleted,
                inode: entry.inode,
                timestamps: entry
                    .timestamps
                    .map(|text| text.map(std::borrow::Cow::into_owned)),
                link_target: entry.link_target.map(str::to_string),
                has_snapshot: entry.has_snapshot,
                meta_addr: entry.meta_addr,
                meta_addr_high: entry.meta_addr_high,
            }
        })
        .collect()
}

/// `rows` in one fixed order, so two sets of rows compare as sets.
pub(super) fn sorted(mut rows: Vec<TestRow>) -> Vec<TestRow> {
    rows.sort_by(|left, right| {
        (&left.path, &left.id, &left.name, &left.parent, left.size).cmp(&(
            &right.path,
            &right.id,
            &right.name,
            &right.parent,
            right.size,
        ))
    });
    rows
}

/// splitmix64: a deterministic pseudo-random stream without a dependency.
pub(super) struct Sequence(pub u64);

impl Sequence {
    pub(super) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    pub(super) fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

/// `rows` in a pseudo-random order: directories may now follow their
/// children.
pub(super) fn shuffled(rows: &[TestRow], seed: u64) -> Vec<TestRow> {
    let mut sequence = Sequence(seed);
    let mut rows = rows.to_vec();
    for last in (1..rows.len()).rev() {
        rows.swap(last, sequence.below(last + 1));
    }
    rows
}

/// A name from a few pieces, so names collide, share prefixes, carry digit
/// runs, differ in case only and leave ASCII.
fn name_of(sequence: &mut Sequence) -> String {
    const PIECES: &[&str] = &[
        "report", "Report", "IMG_", "img", "数据", "证据", "a", "b", "-", "_", " ", ".", "2", "10",
        "007", "9", "é", "ß", "Σ", "x",
    ];
    (0..=sequence.below(4))
        .map(|_| PIECES[sequence.below(PIECES.len())])
        .collect()
}

/// A timestamp in one of the spellings adapters produce, or one of the odd
/// ones an index must still give back unchanged.
fn stamp(sequence: &mut Sequence) -> Option<String> {
    match sequence.below(40) {
        0 => None,
        1 => Some(String::new()),
        2 => Some("not a time".into()),
        3 => Some("2024-05-06T07:08:09Z".into()),
        4 => Some("2024-05-06T07:08:09.120".into()),
        5 => Some("1601-01-01T00:00:00.000000100+00:00".into()),
        // Six digits where the usual spelling writes three.
        6 => Some("2024-05-06T07:08:09.500000+00:00".into()),
        _ => {
            let seconds = 1_500_000_000 + sequence.below(200_000_000) as i64;
            let fraction = match sequence.below(4) {
                0 => 0,
                1 => sequence.below(1_000) as i64 * 1_000_000,
                2 => sequence.below(1_000_000) as i64 * 1_000,
                _ => sequence.below(1_000_000_000) as i64,
            };
            let nanos = seconds * 1_000_000_000 + fraction;
            let rule = ColumnRule {
                fraction: Fraction::Auto,
                suffix: Suffix::PlusZero,
            };
            let mut text = String::new();
            format_into(nanos, rule.shape_for(nanos), &mut text);
            Some(text)
        }
    }
}

fn stamps(sequence: &mut Sequence) -> [Option<String>; 5] {
    [
        stamp(sequence),
        stamp(sequence),
        stamp(sequence),
        stamp(sequence),
        stamp(sequence),
    ]
}

/// A random volume in the order a walk emits it: one directory's listing at a
/// time, the directory listed last expanded first.
///
/// It holds what real volumes hold: deleted files, deleted directories (never
/// expanded), symlinks, unallocated rows, named streams beside their file,
/// second names of one file under another directory, and sibling directories
/// with the same name.
pub(super) fn sample_tree(seed: u64, directory_count: usize, file_count: usize) -> Vec<TestRow> {
    struct Directory {
        id: String,
        path: String,
        live: bool,
        listing: Vec<TestRow>,
        below: Vec<usize>,
    }
    fn live_directory(sequence: &mut Sequence, directories: &[Directory]) -> usize {
        loop {
            let pick = sequence.below(directories.len());
            if directories[pick].live {
                return pick;
            }
        }
    }
    const EXTENSIONS: &[Option<&str>] = &[
        Some("txt"),
        Some("TXT"),
        Some("pdf"),
        Some("Jpg"),
        Some("tar.gz"),
        Some("数据"),
        None,
        None,
    ];

    let mut sequence = Sequence(seed);
    let mut directories = vec![Directory {
        id: ROOT.into(),
        path: String::new(),
        live: true,
        listing: Vec::new(),
        below: Vec::new(),
    }];
    let mut record = 100u64;
    for _ in 0..directory_count {
        let parent = live_directory(&mut sequence, &directories);
        record += 1;
        let name = name_of(&mut sequence);
        let live = sequence.below(15) != 0;
        let row = TestRow {
            deleted: !live,
            inode: Some(record),
            meta_addr: record,
            timestamps: stamps(&mut sequence),
            ..TestRow::dir(
                &directories[parent].id,
                &format!("ntfs:{ROOT}:{record}"),
                &name,
                &format!("{}/{name}", directories[parent].path),
            )
        };
        let created = Directory {
            id: row.id.clone(),
            path: row.path.clone(),
            live,
            listing: Vec::new(),
            below: Vec::new(),
        };
        let index = directories.len();
        directories[parent].listing.push(row);
        directories[parent].below.push(index);
        directories.push(created);
    }
    for _ in 0..file_count {
        let parent = live_directory(&mut sequence, &directories);
        record += 1;
        let mut name = name_of(&mut sequence);
        if let Some(extension) = EXTENSIONS[sequence.below(EXTENSIONS.len())] {
            name.push('.');
            name.push_str(extension);
        }
        let id = format!("ntfs:{ROOT}:{record}");
        let mut row = TestRow {
            size: sequence.next() % 1_000_000,
            deleted: sequence.below(15) == 0,
            inode: Some(record),
            meta_addr: record,
            timestamps: stamps(&mut sequence),
            ..TestRow::file(
                &directories[parent].id,
                &id,
                &name,
                &format!("{}/{name}", directories[parent].path),
            )
        };
        match sequence.below(30) {
            0 => {
                row.kind = EntryKind::Symlink;
                row.link_target = Some(format!("../目标/{name}"));
            }
            1 => {
                row.kind = EntryKind::Unallocated;
                row.inode = None;
            }
            _ => {}
        }
        let stream = (sequence.below(25) == 0).then(|| {
            row.has_snapshot = true;
            TestRow {
                parent_id: Some(id.clone()),
                inode: Some(record),
                meta_addr: record,
                meta_addr_high: 0xABCD,
                timestamps: row.timestamps.clone(),
                ..TestRow::file(
                    &directories[parent].id,
                    &format!("ntfs-ads:{ROOT}:{record}:736563726574"),
                    &format!("{name}:secret (数据流)"),
                    &format!("{}:secret", row.path),
                )
            }
        });
        let second_name = (sequence.below(40) == 0).then(|| {
            let other = live_directory(&mut sequence, &directories);
            let alias = name_of(&mut sequence);
            let link = TestRow {
                path: format!("{}/{alias}", directories[other].path),
                parent: directories[other].id.clone(),
                parent_id: Some(directories[other].id.clone()),
                name: alias,
                ..row.clone()
            };
            (other, link)
        });
        directories[parent].listing.push(row);
        directories[parent].listing.extend(stream);
        if let Some((other, link)) = second_name {
            directories[other].listing.push(link);
        }
    }

    let mut rows = Vec::new();
    let mut stack = vec![0usize];
    while let Some(index) = stack.pop() {
        let directory = &mut directories[index];
        rows.append(&mut directory.listing);
        stack.extend(directory.below.iter().copied());
    }
    rows
}
