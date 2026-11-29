//! Analyzer dependencies end to end: two plugins form a chain (`keys`
//! emits the keys that `chat` reads). Asking for the reader alone runs the
//! producer first; a failed producer stops the reader; running the producer
//! again marks the reader's results as stale.

use lovelycarve_plugin::{
    abi::{HostApiV1, PluginApiV1},
    runtime, Analyzer, Error, Plugin, Reads, Record, Run,
};

use super::test_support::{write, Bench, TestPlugin, PACKAGE};
use crate::core::{
    analysis::results::{record_query, result_read},
    extensions::task_scheduler::{SchedTaskStatus, TaskParams},
};

const KEYS: &str = "org.test.keys";
const CHAT: &str = "org.test.chat";

#[derive(Record)]
#[record(id = "deps.key", label = "密钥")]
struct Key {
    #[field(label = "账号", key)]
    account: String,
    #[field(label = "密钥", kind = "hash")]
    key: String,
}

#[derive(Record)]
#[record(id = "deps.message", label = "消息")]
struct Message {
    #[field(label = "账号", key)]
    account: String,
    #[field(label = "密钥前缀")]
    prefix: String,
}

#[derive(lovelycarve_plugin::Reads)]
#[reads(type = "deps.key")]
struct KeyRead {
    account: String,
    #[read(kind = "hash")]
    key: String,
}

fn keys(run: &Run) -> lovelycarve_plugin::Result<()> {
    let view = run.require_view()?;
    let file = view
        .open("etc/keys")?
        .ok_or_else(|| Error::not_found("etc/keys"))?;
    for line in file.read_lines(1 << 16)? {
        if let Some((account, key)) = line.split_once('=') {
            run.record(&Key {
                account: account.to_owned(),
                key: key.to_owned(),
            })
            .from(&file)
            .emit()?;
        }
    }
    Ok(())
}

fn messages(run: &Run) -> lovelycarve_plugin::Result<()> {
    for key in run.read::<KeyRead>()? {
        let key = key?;
        run.record(&Message {
            account: key.account.clone(),
            prefix: key.key.chars().take(4).collect(),
        })
        .from_record(&key)
        .emit()?;
    }
    Ok(())
}

fn keys_plugin() -> Plugin {
    let icon = lovelycarve_plugin::icon::EXAMPLE_ICON;
    Plugin::new(KEYS)
        .name("密钥")
        .icon(icon)
        .schema(Key::schema().icon(icon))
        .analyzer(
            Analyzer::new("keys", keys)
                .label("密钥")
                .target("os.linux")
                .emits_type(Key::TYPE),
        )
}

fn chat_plugin() -> Plugin {
    let icon = lovelycarve_plugin::icon::EXAMPLE_ICON;
    Plugin::new(CHAT)
        .name("聊天")
        .icon(icon)
        .schema(Message::schema().icon(icon))
        .analyzer(
            Analyzer::new("messages", messages)
                .label("消息")
                .target("os.linux")
                .reads(Reads::of::<KeyRead>().provided_by(KEYS, ">=1.0"))
                .emits_type(Message::TYPE),
        )
}

unsafe extern "C" fn keys_entry(host: *const HostApiV1, plugin: *mut PluginApiV1) -> i32 {
    unsafe { runtime::entry(host, plugin, keys_plugin, PACKAGE) }
}

unsafe extern "C" fn chat_entry(host: *const HostApiV1, plugin: *mut PluginApiV1) -> i32 {
    unsafe { runtime::entry(host, plugin, chat_plugin, PACKAGE) }
}

/// A Linux system whose `etc/keys` holds `keys` (none: the file is
/// missing and the producer fails).
async fn chain(keys: Option<&str>) -> Bench {
    let directory = tempfile::tempdir().expect("fixture");
    let evidence = directory.path().join("evidence");
    let root = evidence.join("kali-root");
    write(
        &root.join("etc/os-release"),
        "NAME=\"Kali GNU/Linux\"\nVERSION=\"2024.1\"\nID=kali\n",
    );
    if let Some(keys) = keys {
        write(&root.join("etc/keys"), keys);
    }
    Bench::new(
        directory,
        &evidence,
        &[
            TestPlugin {
                id: KEYS,
                plugin: keys_plugin,
                entry: keys_entry,
            },
            TestPlugin {
                id: CHAT,
                plugin: chat_plugin,
                entry: chat_entry,
            },
        ],
    )
    .await
}

fn system() -> TaskParams {
    TaskParams {
        system_id: Some("linux@root/kali-root".to_owned()),
        ..TaskParams::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn asking_for_the_reader_runs_its_producer_first() {
    let chain = chain(Some("alice=0123456789abcdef\nbob=fedcba9876543210\n")).await;
    let messages = chain.create(&format!("{CHAT}/messages"), system()).await;
    let producers = chain.tasks_of(&format!("{KEYS}/keys"));
    assert_eq!(producers.len(), 1, "the producer gets a task of its own");
    assert_eq!(messages.dependence, producers[0].id.to_string());

    let messages = chain.finish(&messages).await;
    assert_eq!(messages.status, SchedTaskStatus::Success, "{messages:?}");
    let producer = chain.scheduler.get(producers[0].id).expect("producer");
    assert_eq!(producer.status, SchedTaskStatus::Success);

    let connection = chain.connection();
    let run_id = Bench::run_id(&messages);
    let audit = record_query::run_audit(&connection, &run_id)
        .expect("audit")
        .expect("run");
    let upstream_run = Bench::run_id(&producer);
    assert_eq!(
        audit
            .upstream
            .iter()
            .map(|upstream| (
                upstream.read.record_type.as_str(),
                upstream.read.run_id.as_str(),
                upstream.read.count,
                upstream.current
            ))
            .collect::<Vec<_>>(),
        vec![("deps.key", upstream_run.as_str(), 2, true)]
    );
    assert!(!audit.stale);
    let page = record_query::records_page(
        &connection,
        &record_query::RecordsQuery {
            run_id: &run_id,
            record_type: "deps.message",
            keyword: None,
            filters: &[],
            bcp_scope: None,
            group: None,
            sort: None,
            descending: false,
            skip: 0,
            limit: 10,
        },
    )
    .expect("page");
    let derived: Vec<(String, String, Option<String>)> = page
        .items
        .iter()
        .map(|item| {
            (
                item.values["account"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                item.values["prefix"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                item.sources.first().and_then(|source| source.path.clone()),
            )
        })
        .collect();
    assert_eq!(
        derived,
        vec![
            (
                "alice".to_owned(),
                "0123".to_owned(),
                Some("kali-root/etc/keys".to_owned())
            ),
            (
                "bob".to_owned(),
                "fedc".to_owned(),
                Some("kali-root/etc/keys".to_owned())
            ),
        ]
    );

    // Running the producer again marks the reader's results as stale.
    let again = chain
        .scheduler
        .restart(producer.id)
        .await
        .expect("restart producer");
    let again = chain.finish(&again).await;
    assert_eq!(again.status, SchedTaskStatus::Success);
    let connection = chain.connection();
    let stale: Vec<(String, bool)> = result_read::entries(&connection)
        .expect("entries")
        .into_iter()
        .map(|entry| (entry.record_type, entry.run.stale))
        .collect();
    assert_eq!(
        stale,
        vec![
            ("deps.key".to_owned(), false),
            ("deps.message".to_owned(), true)
        ]
    );
    assert!(
        record_query::run_audit(&connection, &run_id)
            .expect("audit")
            .expect("run")
            .stale
    );

    // A reader asked for again waits for nothing: its producer published.
    let rerun = chain.create(&format!("{CHAT}/messages"), system()).await;
    assert_eq!(rerun.dependence, "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_producer_stops_its_reader() {
    let chain = chain(None).await;
    let messages = chain.create(&format!("{CHAT}/messages"), system()).await;
    let messages = chain.finish(&messages).await;
    assert_eq!(messages.status, SchedTaskStatus::Failed);
    let error = messages.info.error.clone().unwrap_or_default();
    assert!(
        error.starts_with("依赖未满足：密钥（") && error.ends_with("）没有成功"),
        "{error}"
    );
    let producer = &chain.tasks_of(&format!("{KEYS}/keys"))[0];
    assert_eq!(producer.status, SchedTaskStatus::Failed);
    // Nothing of the reader ran: no run of it was published or staged.
    assert!(messages
        .result
        .as_ref()
        .and_then(|result| result.run_id.as_ref())
        .is_none());
}
