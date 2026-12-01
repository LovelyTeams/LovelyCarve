//! Build benchmark on a synthetic volume shaped like a Windows system volume:
//! about one directory in nine rows, one directory with a sixth of all files,
//! long names sharing long prefixes, NTFS-style ids and timestamps, and a few
//! named streams of system files.
//!
//! ```text
//! cargo run --release --example synthetic -- [rows] [output file]
//! ```
//!
//! Rows are pushed in the order a walk emits them. The times printed are for
//! pushing (which parses every timestamp and checks every path), for each
//! phase of `finish`, and for writing the file.

use std::time::Instant;

use volume_index::{EntryFields, EntryKind, IndexBuilder, IndexIdentity, VolumeIndex};

const ROOT: &str = "part:2";
/// Named streams listed at the top level. Their display names are not their
/// path tails and they belong to a file, so each takes a path exception and
/// a parent id exception.
const STREAMS: usize = 15;

/// splitmix64: a deterministic pseudo-random stream without a dependency.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

struct Row {
    parent: String,
    /// The node's own parent reference, where it is not `parent`.
    owner: Option<String>,
    id: String,
    name: String,
    path: String,
    directory: bool,
    deleted: bool,
    size: u64,
    record: u64,
    times: [String; 4],
}

/// A timestamp as an NTFS adapter spells it: 100 ns resolution, `+00:00`.
fn stamp(sequence: &mut Sequence) -> String {
    let seconds = 1_600_000_000 + sequence.below(100_000_000) as u64;
    let ticks = sequence.below(10_000_000);
    let (days, second_of_day) = (seconds / 86_400, seconds % 86_400);
    // Days since 1970-01-01 to a civil date.
    let shifted = days + 719_468;
    let (era, day_of_era) = (shifted / 146_097, shifted % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:09}+00:00",
        second_of_day / 3_600,
        second_of_day % 3_600 / 60,
        second_of_day % 60,
        ticks * 100
    )
}

fn name(sequence: &mut Sequence, words: &[String], style: usize, number: usize) -> String {
    const EXTENSIONS: &[&str] = &[
        "dll", "exe", "txt", "log", "xml", "json", "png", "jpg", "mui", "manifest", "cat", "sys",
        "dat", "ini", "py", "js", "html", "css", "pdf", "docx", "db", "tmp", "inf", "ttf",
    ];
    let word = |sequence: &mut Sequence| words[sequence.below(words.len())].as_str();
    match style {
        // One huge directory of numbered files.
        1 => format!("{}_{number}.nasl", words[sequence.below(40)]),
        // Component-store manifests.
        2 => format!(
            "amd64_microsoft-windows-{}-{}_31bf3856ad364e35_10.0.26100.{}_none_{:016x}.manifest",
            word(sequence),
            word(sequence),
            sequence.below(5_000),
            sequence.next()
        ),
        _ => {
            let stem = match sequence.below(100) {
                0..35 => format!("{}{}", word(sequence), sequence.below(2_000)),
                35..55 => format!("{}-{}", word(sequence), word(sequence)),
                55..70 => word(sequence).to_string(),
                70..82 => format!(
                    "amd64_microsoft-windows-{}_31bf3856ad364e35_10.0.26100.{}_none_{:016x}",
                    word(sequence),
                    sequence.below(5_000),
                    sequence.next()
                ),
                82..92 => format!(
                    "{}{} ({})",
                    word(sequence).to_uppercase(),
                    word(sequence),
                    sequence.below(30)
                ),
                _ => format!("文档资料{}", sequence.below(5_000)),
            };
            if style == 3 {
                stem
            } else {
                format!("{stem}.{}", EXTENSIONS[sequence.below(EXTENSIONS.len())])
            }
        }
    }
}

/// The rows of the volume in walk order: one directory's listing at a time,
/// the directory listed last expanded first.
fn generate(rows: usize) -> Vec<Row> {
    let directory_count = rows / 9;
    let streams = STREAMS.min(rows - directory_count);
    let file_count = rows - directory_count - streams;
    let mut sequence = Sequence(42);
    const SYLLABLES: &[&str] = &[
        "ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo", "xe", "zu", "an", "be", "cor", "dex", "el",
        "fin", "gra", "hy", "in", "jo", "sys", "win", "net", "app", "data", "user", "micro",
        "soft", "core", "lib", "svc", "host", "shell", "update", "driver", "config", "cache",
        "temp", "log", "doc",
    ];
    let words: Vec<String> = (0..400)
        .map(|_| {
            (0..=sequence.below(3))
                .map(|_| SYLLABLES[sequence.below(SYLLABLES.len())])
                .collect()
        })
        .collect();

    // Directory 0 is the volume root.
    let mut parents = vec![0usize; directory_count + 1];
    let mut depths = vec![0u8; directory_count + 1];
    for directory in 1..=directory_count {
        let mut parent = 0;
        for _ in 0..4 {
            let candidate = if sequence.below(4) == 0 {
                sequence.below(directory)
            } else {
                directory - 1 - sequence.below(directory.min(64))
            };
            if depths[candidate] < 9 {
                parent = candidate;
                break;
            }
        }
        parents[directory] = parent;
        depths[directory] = depths[parent] + 1;
    }
    let mut child_directories: Vec<Vec<u32>> = vec![Vec::new(); directory_count + 1];
    for directory in 1..=directory_count {
        child_directories[parents[directory]].push(directory as u32);
    }
    let (huge, manifests) = (directory_count / 3 + 1, directory_count / 2 + 1);
    let mut files: Vec<Vec<u32>> = vec![Vec::new(); directory_count + 1];
    for file in 0..file_count {
        let directory = if file < file_count / 6 {
            huge
        } else if file < file_count / 6 + file_count / 44 {
            manifests
        } else {
            sequence.below(directory_count + 1)
        };
        files[directory].push(file as u32);
    }

    let mut out = Vec::with_capacity(rows);
    for stream in 0..streams {
        let record = 2 + stream as u64;
        out.push(Row {
            parent: ROOT.to_string(),
            owner: Some(format!("ntfs:{ROOT}:{record}")),
            id: format!("ntfs-ads:{ROOT}:{record}:{:x}", 0x2444_6174 + stream),
            name: format!("$System{stream}:$Data (数据流)"),
            path: format!("/$System{stream}:$Data"),
            directory: false,
            deleted: false,
            size: 4_096,
            record,
            times: std::array::from_fn(|_| stamp(&mut sequence)),
        });
    }
    let mut stack = vec![(0usize, String::new())];
    while let Some((directory, path)) = stack.pop() {
        let parent = if directory == 0 {
            ROOT.to_string()
        } else {
            format!("ntfs:{ROOT}:{}", 1_000 + directory)
        };
        for &child in &child_directories[directory] {
            let child = child as usize;
            let name = name(&mut sequence, &words, 3, child);
            let child_path = format!("{path}/{name}");
            let record = (1_000 + child) as u64;
            out.push(Row {
                parent: parent.clone(),
                owner: None,
                id: format!("ntfs:{ROOT}:{record}"),
                name,
                path: child_path.clone(),
                directory: true,
                deleted: false,
                size: 0,
                record,
                times: std::array::from_fn(|_| stamp(&mut sequence)),
            });
            stack.push((child, child_path));
        }
        let style = if directory == huge {
            1
        } else if directory == manifests {
            2
        } else {
            0
        };
        for &file in &files[directory] {
            let name = name(&mut sequence, &words, style, file as usize);
            let record = (1_000 + directory_count + 1 + file as usize) as u64;
            out.push(Row {
                parent: parent.clone(),
                owner: None,
                id: format!("ntfs:{ROOT}:{record}"),
                path: format!("{path}/{name}"),
                name,
                directory: false,
                deleted: sequence.below(1_000) == 0,
                size: sequence.below(1 << 24) as u64,
                record,
                times: std::array::from_fn(|_| stamp(&mut sequence)),
            });
        }
    }
    out
}

fn millis(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let rows: usize = match args.next() {
        Some(text) => text.parse()?,
        None => 1_301_396,
    };
    let output = args.next().map_or_else(
        || std::env::temp_dir().join("volume-index-synthetic.lcx"),
        Into::into,
    );

    let started = Instant::now();
    let volume = generate(rows);
    println!(
        "generated {} rows in {:.0} ms (not part of the build)",
        volume.len(),
        millis(started)
    );

    for round in 1..=3 {
        match std::fs::remove_file(&output) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let total = Instant::now();
        let started = Instant::now();
        let mut builder = IndexBuilder::new(IndexIdentity {
            image_id: "synthetic".into(),
            volume_key: ROOT.into(),
            ..IndexIdentity::default()
        });
        builder.reserve(volume.len());
        for row in &volume {
            let [modified, accessed, changed, created] = &row.times;
            builder.push(
                &row.parent,
                &EntryFields {
                    id: &row.id,
                    name: &row.name,
                    parent_id: Some(row.owner.as_deref().unwrap_or(&row.parent)),
                    kind: if row.directory {
                        EntryKind::Dir
                    } else {
                        EntryKind::File
                    },
                    size: row.size,
                    deleted: row.deleted,
                    inode: Some(row.record),
                    timestamps: [
                        Some(modified),
                        Some(accessed),
                        Some(changed),
                        Some(created),
                        Some(created),
                    ],
                    link_target: None,
                    has_snapshot: false,
                    meta_addr: row.record,
                    meta_addr_high: 0,
                },
                &row.path,
            )?;
        }
        let push_ms = millis(started);
        let built = builder.finish(false, &|| false)?;
        let started = Instant::now();
        let bytes = built.write_to(&output)?;
        let write_ms = millis(started);
        let total_ms = millis(total);
        println!("round {round}:");
        println!("  {:<52} {push_ms:>8.1} ms", "push rows");
        for (label, elapsed) in &built.stats().phases {
            println!("  {label:<52} {:>8.1} ms", elapsed.as_secs_f64() * 1000.0);
        }
        println!("  {:<52} {write_ms:>8.1} ms", "write file and flush");
        println!(
            "  {:<52} {total_ms:>8.1} ms   {:.1} MiB, {:.0} B/row",
            "total",
            bytes as f64 / 1_048_576.0,
            bytes as f64 / volume.len() as f64
        );
        println!("  parts:");
        for (label, elapsed) in &built.stats().tasks {
            println!("    {label:<50} {:>8.1} ms", elapsed.as_secs_f64() * 1000.0);
        }
        drop(built);

        let started = Instant::now();
        let index = VolumeIndex::open(&output)?;
        let open_ms = millis(started);
        let started = Instant::now();
        index.verify()?;
        println!(
            "  {:<52} {open_ms:>8.3} ms, verify {:.1} ms",
            "open",
            millis(started)
        );
    }
    std::fs::remove_file(&output)?;
    Ok(())
}
