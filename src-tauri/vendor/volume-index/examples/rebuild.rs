//! Builds an index again from the rows of an existing one and prints where
//! the time goes: the builder's profile on a real volume, without the
//! application or the evidence.
//!
//! ```text
//! cargo run --release --example rebuild -- <index.lcx> [rounds] [output file]
//! ```
//!
//! The rows are read back first, then pushed one directory listing at a time,
//! the way a walk emits them. An index holds everything it was given, so the
//! rebuilt bytes are compared with the file; they are the same unless the
//! volume has rows sharing a node id, whose first listing the file no longer
//! tells apart, or the file comes from another build of this crate. With an
//! output file, the last round's index is written there.

use std::time::Instant;

use volume_index::{Entry, EntryFields, EntryKind, IndexBuilder, VolumeIndex};

/// One row of the source index, owned.
struct Row {
    parent: String,
    path: String,
    id: String,
    name: String,
    parent_id: Option<String>,
    kind: EntryKind,
    size: u64,
    deleted: bool,
    inode: Option<u64>,
    timestamps: [Option<String>; 5],
    link_target: Option<String>,
    has_snapshot: bool,
    meta_addr: u64,
    meta_addr_high: u64,
}

impl Row {
    fn read(index: &VolumeIndex, row: u32) -> Result<Self, Box<dyn std::error::Error>> {
        let Entry {
            id,
            name,
            parent_id,
            kind,
            size,
            deleted,
            inode,
            timestamps,
            link_target,
            has_snapshot,
            meta_addr,
            meta_addr_high,
        } = index.entry(row)?;
        Ok(Self {
            parent: index.query_parent_id(row)?.to_string(),
            path: index.path(row)?,
            id: id.to_string(),
            name: name.to_string(),
            parent_id: parent_id.map(str::to_string),
            kind,
            size,
            deleted,
            inode,
            timestamps: timestamps.map(|text| text.map(std::borrow::Cow::into_owned)),
            link_target: link_target.map(str::to_string),
            has_snapshot,
            meta_addr,
            meta_addr_high,
        })
    }

    fn fields(&self) -> EntryFields<'_> {
        EntryFields {
            id: &self.id,
            name: &self.name,
            parent_id: self.parent_id.as_deref(),
            kind: self.kind,
            size: self.size,
            deleted: self.deleted,
            inode: self.inode,
            timestamps: self.timestamps.each_ref().map(Option::as_deref),
            link_target: self.link_target.as_deref(),
            has_snapshot: self.has_snapshot,
            meta_addr: self.meta_addr,
            meta_addr_high: self.meta_addr_high,
        }
    }
}

/// Every row of `index`, one listing after another: the top level, each
/// directory in row order, then the listings under unknown parents.
fn listings(index: &VolumeIndex) -> Result<Vec<Row>, Box<dyn std::error::Error>> {
    let mut rows = Vec::with_capacity(index.row_count() as usize);
    for row in index.children(None) {
        rows.push(Row::read(index, row)?);
    }
    for directory in 0..index.row_count() {
        if index.kind(directory)? != EntryKind::Dir {
            continue;
        }
        for row in index.children(Some(directory)) {
            rows.push(Row::read(index, row)?);
        }
    }
    for (_, group) in index.orphan_groups()? {
        for row in index.orphan_children(group) {
            rows.push(Row::read(index, row)?);
        }
    }
    if rows.len() != index.row_count() as usize {
        return Err(format!(
            "the listings hold {} rows, the index {}",
            rows.len(),
            index.row_count()
        )
        .into());
    }
    Ok(rows)
}

/// The live directories the walk behind `index` did not list.
struct Gaps {
    unlisted: Vec<String>,
    /// Node id, path and error.
    unreadable: Vec<[String; 3]>,
}

impl Gaps {
    fn read(index: &VolumeIndex) -> Result<Self, Box<dyn std::error::Error>> {
        let mut unlisted = Vec::new();
        if !index.summary().root_walked {
            unlisted.push(index.identity().volume_key.clone());
        }
        for row in 0..index.row_count() {
            if index.kind(row)? == EntryKind::Dir
                && !index.is_deleted(row)?
                && !index.is_walked(row)?
            {
                unlisted.push(index.nid(row)?.to_string());
            }
        }
        let unreadable = index
            .unreadable()?
            .into_iter()
            .map(|directory| [directory.id, directory.path, directory.error].map(str::to_string))
            .collect();
        Ok(Self {
            unlisted,
            unreadable,
        })
    }
}

fn millis(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let Some(source) = args.next() else {
        return Err("usage: rebuild <index.lcx> [rounds] [output file]".into());
    };
    let rounds: usize = match args.next() {
        Some(text) => text.parse()?,
        None => 3,
    };
    let output = args.next();

    let started = Instant::now();
    let index = VolumeIndex::open(std::path::Path::new(&source))?;
    let rows = listings(&index)?;
    let gaps = Gaps::read(&index)?;
    let identity = index.identity().clone();
    let truncated = index.summary().truncated;
    let sections = index.sections();
    drop(index);
    let original = std::fs::read(&source)?;
    println!(
        "read {} rows in {:.0} ms (not part of the build)",
        rows.len(),
        millis(started)
    );

    for round in 1..=rounds {
        let total = Instant::now();
        let started = Instant::now();
        let mut builder = IndexBuilder::new(identity.clone());
        builder.reserve(rows.len());
        for row in &rows {
            builder.push(&row.parent, &row.fields(), &row.path)?;
        }
        for id in &gaps.unlisted {
            builder.unlisted(id);
        }
        for [id, path, error] in &gaps.unreadable {
            builder.unreadable(id, path, error);
        }
        let push_ms = millis(started);
        let built = builder.finish(truncated, &|| false)?;
        let started = Instant::now();
        let bytes = built.to_bytes()?;
        let serialize_ms = millis(started);
        let total_ms = millis(total);

        println!("round {round}:");
        println!("  {:<52} {push_ms:>8.1} ms", "push rows");
        for (label, elapsed) in &built.stats().phases {
            println!("  {label:<52} {:>8.1} ms", elapsed.as_secs_f64() * 1000.0);
        }
        println!(
            "  {:<52} {serialize_ms:>8.1} ms",
            "serialize with checksums"
        );
        println!(
            "  {:<52} {total_ms:>8.1} ms   {:.1} MiB",
            "total",
            bytes.len() as f64 / 1_048_576.0
        );
        println!("  parts:");
        for (label, elapsed) in &built.stats().tasks {
            println!("    {label:<50} {:>8.1} ms", elapsed.as_secs_f64() * 1000.0);
        }
        if bytes == original {
            println!("  same bytes as the file");
        } else {
            let rebuilt = VolumeIndex::from_bytes(&bytes)?.sections();
            let differing: Vec<&str> = rebuilt
                .iter()
                .filter(|section| {
                    !sections.iter().any(|other| {
                        (other.id, other.bytes, other.checksum)
                            == (section.id, section.bytes, section.checksum)
                    })
                })
                .map(|section| section.name.as_str())
                .collect();
            println!("  differs from the file in: {}", differing.join(", "));
        }
        if let Some(output) = output.as_deref().filter(|_| round == rounds) {
            built.write_to(std::path::Path::new(output))?;
            println!("  written to {output}");
        }
    }
    Ok(())
}
