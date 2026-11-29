//! A declarative package end to end: a `plugin.json` without a library,
//! discovered like any package, run by the shared executor's entry point
//! through the real scheduler, its `lines` engine reading through the
//! host's text service, the records published like a library's.

use lovelycarve_plugin::Plugin;

use super::test_support::{write, Bench, TestPlugin};
use crate::core::{
    analysis::results::record_query,
    extensions::task_scheduler::{SchedTaskStatus, TaskParams},
};

const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" rx="4" fill="#2f6fd0"/></svg>"##;

const SOURCE: &str = r#"
id = "org.test.declared"
name = "声明式"
version = "1.0.0"
icon = "icons/plugin.svg"

[[record]]
id = "test.pair"
label = "键值"
icon = "icons/record.svg"
fields = [
  { id = "key", label = "键", kind = "text", key = true },
  { id = "value", label = "值", kind = "int" },
]

[[analyzer]]
id = "pairs"
label = "键值"
target = "evidence"
emits = "test.pair"

[analyzer.lines]
file = "data/pairs.txt"
pattern = '^(?P<key>\w+)=(?P<value>\d+)$'
"#;

fn declared() -> Plugin {
    lovelycarve_plugin::declarative::plugin()
}

const DECLARED: TestPlugin = TestPlugin {
    id: "org.test.declared",
    plugin: declared,
    entry: lovelycarve_plugin::declarative::entry,
};

#[tokio::test(flavor = "multi_thread")]
async fn a_declarative_package_runs_on_the_shared_executor() {
    let directory = tempfile::tempdir().expect("fixture");
    let source = directory.path().join("source");
    write(&source.join("icons/plugin.svg"), ICON);
    write(&source.join("icons/record.svg"), ICON);
    write(&source.join("package.toml"), SOURCE);
    let descriptor = lovelycarve_plugin::declarative::load(&source).expect("package");
    assert!(descriptor.library.is_empty());
    lovelycarve_plugin::declarative::install(descriptor);
    let evidence = directory.path().join("evidence");
    write(
        &evidence.join("data/pairs.txt"),
        "alpha=1\n# skipped\nbeta=22\n",
    );
    let bench = Bench::new(directory, &evidence, &[DECLARED]).await;

    let task = bench
        .create("org.test.declared/pairs", TaskParams::default())
        .await;
    let task = bench.finish(&task).await;
    assert_eq!(task.status, SchedTaskStatus::Success, "{task:?}");
    let page = record_query::records_page(
        &bench.connection(),
        &record_query::RecordsQuery {
            run_id: &Bench::run_id(&task),
            record_type: "test.pair",
            keyword: None,
            filters: &[],
            bcp_scope: None,
            group: None,
            sort: None,
            descending: false,
            skip: 0,
            limit: 100,
        },
    )
    .expect("page");
    let rows: Vec<(String, i64, String)> = page
        .items
        .iter()
        .map(|item| {
            (
                item.values["key"].as_str().unwrap_or_default().to_owned(),
                item.values["value"].as_i64().unwrap_or_default(),
                item.sources[0].note.clone().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("alpha".to_owned(), 1, "第 1 行".to_owned()),
            ("beta".to_owned(), 22, "第 3 行".to_owned()),
        ]
    );
    // The engine's file is the run's input.
    let audit = record_query::run_audit(&bench.connection(), &Bench::run_id(&task))
        .expect("audit")
        .expect("run");
    assert_eq!(audit.input_count, 1);
}
