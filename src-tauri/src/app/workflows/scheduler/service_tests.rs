//! The host services end to end: analyzers read a SQLite database with its
//! WAL, a GBK text, a binary property list and a registry hive through
//! `sqlite@1`, `text@1`, `plist@1` and `registry@1`; on a damaged image,
//! the bytes the SQLite service had to read from missing sectors count in
//! the run's audit.

use lovelycarve_plugin::{
    abi::{HostApiV1, PluginApiV1},
    runtime, Analyzer, FileRef, Plugin, Record, Run, Value,
};

use super::test_support::{write, Bench, TestPlugin, PACKAGE};
use crate::core::{
    analysis::results::record_query,
    extensions::task_scheduler::{SchedTaskStatus, TaskParams},
};

const PLUGIN: &str = "org.test.services";

#[derive(Record)]
#[record(id = "svc.row", label = "行")]
struct Row {
    #[field(label = "来源", key)]
    source: String,
    #[field(label = "值")]
    value: String,
}

fn emit(
    run: &Run,
    input: &FileRef,
    source: String,
    value: String,
) -> lovelycarve_plugin::Result<()> {
    run.record(&Row { source, value }).from(input).emit()
}

fn databases(run: &Run) -> lovelycarve_plugin::Result<()> {
    for input in run.inputs() {
        let database = input.sqlite()?;
        let wal = database.with_wal();
        for row in database.query("SELECT body FROM message WHERE rowid > ?", (0_i64,))? {
            emit(run, input, format!("sqlite wal={wal}"), row?.get(0)?)?;
        }
    }
    Ok(())
}

fn texts(run: &Run) -> lovelycarve_plugin::Result<()> {
    for input in run.inputs() {
        let mut text = input.text(None)?;
        let encoding = text.encoding().to_owned();
        for line in text.lines() {
            let line = line?;
            emit(
                run,
                input,
                format!("{encoding} {}@{}", line.number, line.offset),
                line.text,
            )?;
        }
    }
    Ok(())
}

fn plists(run: &Run) -> lovelycarve_plugin::Result<()> {
    for input in run.inputs() {
        let plist = input.plist()?;
        let name = plist.text(&["Name"]).unwrap_or_default().to_owned();
        emit(run, input, format!("plist {}", plist.format()), name)?;
    }
    Ok(())
}

fn hives(run: &Run) -> lovelycarve_plugin::Result<()> {
    for input in run.inputs() {
        let hive = input.registry()?;
        let key = hive
            .key("software")?
            .ok_or_else(|| lovelycarve_plugin::Error::not_found("Software"))?;
        for value in key.values {
            let data = match value.data {
                Value::String(text) => text.into_str().unwrap_or_default(),
                Value::Array(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("|"),
                Value::Binary(bytes) => format!("{} bytes", bytes.len()),
                other => other.to_string(),
            };
            emit(
                run,
                input,
                format!("registry {}", value.kind),
                format!("{}={data}", value.name),
            )?;
        }
    }
    Ok(())
}

fn damaged(run: &Run) -> lovelycarve_plugin::Result<()> {
    for input in run.inputs() {
        let database = input.sqlite()?;
        for row in database.query("SELECT body FROM small", ())? {
            emit(run, input, "small".to_owned(), row?.get(0)?)?;
        }
        let big = database
            .query("SELECT count(*), sum(length(body)) FROM big", ())
            .and_then(|rows| rows.collect::<lovelycarve_plugin::Result<Vec<_>>>());
        if let Err(error) = big {
            run.warn("damaged", error.message)?;
        }
    }
    Ok(())
}

fn services_plugin() -> Plugin {
    let icon = lovelycarve_plugin::icon::EXAMPLE_ICON;
    let analyzer = |id: &str, code: fn(&Run) -> lovelycarve_plugin::Result<()>, input: &str| {
        Analyzer::new(id, code)
            .label(id)
            .target("evidence")
            .inputs([input])
            .emits_type(Row::TYPE)
    };
    Plugin::new(PLUGIN)
        .name("服务")
        .icon(icon)
        .uses("sqlite@1")
        .uses("text@1")
        .uses("plist@1")
        .uses("registry@1")
        .schema(Row::schema().icon(icon))
        .analyzer(analyzer("databases", databases, "**/chat.db"))
        .analyzer(analyzer("texts", texts, "**/notes.txt"))
        .analyzer(analyzer("plists", plists, "**/info.plist"))
        .analyzer(analyzer("hives", hives, "**/NTUSER.DAT"))
        .analyzer(analyzer("damaged", damaged, "**/broken.db"))
}

unsafe extern "C" fn services_entry(host: *const HostApiV1, plugin: *mut PluginApiV1) -> i32 {
    unsafe { runtime::entry(host, plugin, services_plugin, PACKAGE) }
}

const SERVICES: TestPlugin = TestPlugin {
    id: PLUGIN,
    plugin: services_plugin,
    entry: services_entry,
};

/// A WAL-mode database whose second row exists only in its `-wal`.
fn chat_database(directory: &std::path::Path) {
    let connection = rusqlite::Connection::open(directory.join("chat.db")).expect("database");
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE message(body TEXT);
             INSERT INTO message VALUES ('checkpointed');
             PRAGMA wal_checkpoint(TRUNCATE);
             INSERT INTO message VALUES ('in the wal');",
        )
        .expect("rows");
    let main = std::fs::read(directory.join("chat.db")).expect("main");
    let wal = std::fs::read(directory.join("chat.db-wal")).expect("wal");
    drop(connection);
    // Closing checkpointed and removed the WAL: put both back as they were.
    std::fs::write(directory.join("chat.db"), main).expect("main back");
    std::fs::write(directory.join("chat.db-wal"), wal).expect("wal back");
}

/// The first rows a finished task published, as `(source, value)`.
fn rows(
    bench: &Bench,
    task: &crate::core::extensions::task_scheduler::SchedTaskRecord,
) -> Vec<(String, String)> {
    rows_from(bench, task, 0)
}

fn rows_from(
    bench: &Bench,
    task: &crate::core::extensions::task_scheduler::SchedTaskRecord,
    skip: i64,
) -> Vec<(String, String)> {
    let page = record_query::records_page(
        &bench.connection(),
        &record_query::RecordsQuery {
            run_id: &Bench::run_id(task),
            record_type: "svc.row",
            keyword: None,
            filters: &[],
            bcp_scope: None,
            group: None,
            sort: None,
            descending: false,
            skip,
            limit: 100,
        },
    )
    .expect("page");
    page.items
        .iter()
        .map(|item| {
            (
                item.values["source"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                item.values["value"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn analyzers_read_through_the_host_services() {
    let directory = tempfile::tempdir().expect("fixture");
    let evidence = directory.path().join("evidence");
    let data = evidence.join("data");
    std::fs::create_dir_all(&data).expect("data");
    chat_database(&data);
    let (gbk, _, _) = encoding_rs::GBK.encode("第一行\r\n第二行\n");
    write(&data.join("notes.txt"), gbk.as_ref());
    let mut plist = Vec::new();
    plist::Value::Dictionary(plist::Dictionary::from_iter([(
        "Name".to_owned(),
        plist::Value::String("取证".to_owned()),
    )]))
    .to_writer_binary(&mut plist)
    .expect("plist");
    write(&data.join("info.plist"), plist);
    write(
        &data.join("NTUSER.DAT"),
        crate::core::preview::registry::tests::fixture(),
    );
    let bench = Bench::new(directory, &evidence, &[SERVICES]).await;

    let mut published = Vec::new();
    for analyzer in ["databases", "texts", "plists", "hives"] {
        let task = bench
            .create(&format!("{PLUGIN}/{analyzer}"), TaskParams::default())
            .await;
        let task = bench.finish(&task).await;
        assert_eq!(
            task.status,
            SchedTaskStatus::Success,
            "{analyzer}: {task:?}"
        );
        published.extend(rows(&bench, &task));
    }
    let row = |source: &str, value: &str| (source.to_owned(), value.to_owned());
    assert_eq!(
        published,
        vec![
            row("sqlite wal=true", "checkpointed"),
            row("sqlite wal=true", "in the wal"),
            row("GBK 1@0", "第一行"),
            row("GBK 2@8", "第二行"),
            row("plist binary", "取证"),
            row("registry REG_SZ", "Path=C:\\Tools\\nc.exe"),
            row("registry REG_DWORD", "Count=42"),
            row("registry REG_BINARY", "Blob=24 bytes"),
            row("registry REG_MULTI_SZ", "List=alpha|beta"),
            row("registry REG_SZ", "=default"),
        ]
    );
    // The database and its WAL are inputs of the run.
    let databases = bench.tasks_of(&format!("{PLUGIN}/databases"));
    let audit = record_query::run_audit(&bench.connection(), &Bench::run_id(&databases[0]))
        .expect("audit")
        .expect("run");
    let mut inputs: Vec<&str> = audit
        .inputs
        .iter()
        .map(|input| input.root_path.as_deref().unwrap_or_default())
        .collect();
    inputs.sort_unstable();
    assert_eq!(inputs, vec!["data/chat.db", "data/chat.db-wal"]);
}

/// A compressed archive holds a database of several pages of rows and a text of
/// several pages of lines, one of them longer than a read.
#[tokio::test(flavor = "multi_thread")]
async fn long_results_arrive_complete_from_a_compressed_archive() {
    let directory = tempfile::tempdir().expect("fixture");
    let database = directory.path().join("chat.db");
    let connection = rusqlite::Connection::open(&database).expect("database");
    connection
        .execute_batch(
            "CREATE TABLE message(body TEXT);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3210)
             INSERT INTO message SELECT i FROM n;",
        )
        .expect("rows");
    drop(connection);
    let mut text = String::new();
    for index in 1..=2345 {
        text.push_str(&format!("line {index}\n"));
        if index == 2000 {
            text.push_str(&"x".repeat(1_500_000));
            text.push('\n');
        }
    }
    let evidence = directory.path().join("evidence.zip");
    let mut archive = zip::ZipWriter::new(std::fs::File::create(&evidence).expect("archive"));
    for (name, content) in [
        ("data/chat.db", std::fs::read(&database).expect("database")),
        ("data/notes.txt", text.clone().into_bytes()),
    ] {
        archive
            .start_file(name, zip::write::SimpleFileOptions::default())
            .expect("member");
        std::io::Write::write_all(&mut archive, &content).expect("content");
    }
    archive.finish().expect("finish");
    let bench = Bench::new(directory, &evidence, &[SERVICES]).await;

    let run = async |analyzer: &str| {
        let task = bench
            .create(&format!("{PLUGIN}/{analyzer}"), TaskParams::default())
            .await;
        bench.finish(&task).await
    };
    let messages = run("databases").await;
    assert_eq!(
        messages.result.as_ref().map(|result| result.record_count),
        Some(3210)
    );
    assert_eq!(
        rows_from(&bench, &messages, 3209),
        vec![("sqlite wal=false".to_owned(), "3210".to_owned())]
    );
    // The long line is cut where a read ends, and counts as two.
    let lines = run("texts").await;
    assert_eq!(
        lines.result.as_ref().map(|result| result.record_count),
        Some(2347)
    );
    let last = text.len() - "line 2345\n".len();
    assert_eq!(
        rows_from(&bench, &lines, 2346),
        vec![(format!("UTF-8 2347@{last}"), "line 2345".to_owned())]
    );
}

/// A whole-disk FAT volume holding `case/broken.db`; its bytes.
fn damaged_volume() -> Vec<u8> {
    use fatfs::Write as _;

    let scratch = tempfile::tempdir().expect("scratch");
    let database = scratch.path().join("broken.db");
    let connection = rusqlite::Connection::open(&database).expect("database");
    connection
        .execute_batch(
            "CREATE TABLE small(body TEXT); INSERT INTO small VALUES ('first page');
             CREATE TABLE big(body TEXT);",
        )
        .expect("schema");
    let filler = "x".repeat(1000);
    for _ in 0..400 {
        connection
            .execute("INSERT INTO big VALUES (?1)", [&filler])
            .expect("big row");
    }
    drop(connection);
    let bytes = std::fs::read(&database).expect("database bytes");

    let volume = scratch.path().join("volume.raw");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&volume)
        .expect("create volume");
    file.set_len(8 << 20).expect("size volume");
    let mut storage = fatfs::StdIoWrapper::new(file);
    fatfs::format_volume(&mut storage, fatfs::FormatVolumeOptions::new()).expect("format FAT");
    let filesystem = fatfs::FileSystem::new(storage, fatfs::FsOptions::new()).expect("mount FAT");
    {
        let directory = filesystem.root_dir().create_dir("case").expect("case");
        let mut output = directory.create_file("broken.db").expect("create file");
        output.write_all(&bytes).expect("write database");
    }
    filesystem.unmount().expect("unmount FAT");
    std::fs::read(&volume).expect("volume bytes")
}

#[tokio::test(flavor = "multi_thread")]
async fn bytes_a_service_read_from_bad_sectors_count_in_the_audit() {
    let volume = damaged_volume();
    let start = volume
        .windows(16)
        .position(|window| window == b"SQLite format 3\0")
        .expect("database on the volume");
    // The flat extent ends a few pages into the database: the rest of it
    // reads as zero-filled bad sectors.
    let extent = (start + 16 * 1024) / 512 * 512;
    let directory = tempfile::tempdir().expect("fixture");
    let evidence = directory.path().join("evidence");
    write(&evidence.join("probe.bin"), &volume[..extent]);
    write(
        &evidence.join("probe.vmdk"),
        format!(
            "# Disk DescriptorFile\ncreateType=\"monolithicFlat\"\nRW {} FLAT \"probe.bin\" 0\n",
            volume.len() / 512
        ),
    );
    let bench = Bench::new(directory, &evidence.join("probe.vmdk"), &[SERVICES]).await;
    let task = bench
        .create(&format!("{PLUGIN}/damaged"), TaskParams::default())
        .await;
    let task = bench.finish(&task).await;
    assert_eq!(task.status, SchedTaskStatus::Success, "{task:?}");
    assert_eq!(
        rows(&bench, &task),
        vec![("small".to_owned(), "first page".to_owned())]
    );
    let audit = record_query::run_audit(&bench.connection(), &Bench::run_id(&task))
        .expect("audit")
        .expect("run");
    assert!(audit.synthetic_bytes > 0, "{audit:?}");
    assert!(!audit.bad_regions.is_empty());
    assert_eq!(
        audit
            .warnings
            .iter()
            .map(|warning| warning.code.as_str())
            .collect::<Vec<_>>(),
        vec!["damaged"]
    );
}
