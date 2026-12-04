//! Analyzers on evidence they cannot read in full: a run says which
//! directories it went on without and which source bytes it read as zeroes,
//! also when only the search for its inputs met them.

use lovelycarve_plugin::{
    abi::{HostApiV1, PluginApiV1},
    runtime, Analyzer, Plugin, Record, Run,
};

use super::test_support::{write, Bench, TestPlugin, PACKAGE};
use crate::core::{
    analysis::results::record_query::{self, RunAudit, RunWarning},
    extensions::task_scheduler::{SchedTaskRecord, SchedTaskStatus, TaskParams},
    filesystem::volumes::exfat::test_support::{damaged_volume, repaired_volume},
};

const PLUGIN: &str = "org.test.unreadable";

#[derive(Record)]
#[record(id = "gap.file", label = "文件")]
struct Found {
    #[field(label = "路径", key)]
    path: String,
}

fn inputs(run: &Run) -> lovelycarve_plugin::Result<()> {
    for input in run.inputs() {
        let path = input.view_path().unwrap_or_default().to_owned();
        run.record(&Found { path }).from(input).emit()?;
    }
    Ok(())
}

fn finder(run: &Run) -> lovelycarve_plugin::Result<()> {
    let view = run.require_view()?;
    for path in view.find(&["**/*.txt"])? {
        run.emit(&Found { path })?;
    }
    // Asked for again, and not its own failure.
    assert!(view.open("part:0/broken/a.txt").is_err());
    Ok(())
}

fn lister(run: &Run) -> lovelycarve_plugin::Result<()> {
    run.require_view()?.list("part:0/broken").map(drop)
}

fn plugin() -> Plugin {
    let icon = lovelycarve_plugin::icon::EXAMPLE_ICON;
    let analyzer = |id: &str, code: fn(&Run) -> lovelycarve_plugin::Result<()>| {
        Analyzer::new(id, code)
            .label(id)
            .target("evidence")
            .emits_type(Found::TYPE)
    };
    Plugin::new(PLUGIN)
        .name("缺口")
        .icon(icon)
        .schema(Found::schema().icon(icon))
        .analyzer(analyzer("inputs", inputs).inputs(["**/*.txt"]))
        .analyzer(analyzer("finder", finder))
        .analyzer(analyzer("lister", lister))
}

unsafe extern "C" fn entry(host: *const HostApiV1, plugin_api: *mut PluginApiV1) -> i32 {
    unsafe { runtime::entry(host, plugin_api, plugin, PACKAGE) }
}

const GAPS: TestPlugin = TestPlugin {
    id: PLUGIN,
    plugin,
    entry,
};

async fn run(bench: &Bench, analyzer: &str) -> SchedTaskRecord {
    let task = bench
        .create(&format!("{PLUGIN}/{analyzer}"), TaskParams::default())
        .await;
    bench.finish(&task).await
}

fn audit(bench: &Bench, task: &SchedTaskRecord) -> RunAudit {
    assert_eq!(task.status, SchedTaskStatus::Success, "{task:?}");
    record_query::run_audit(&bench.connection(), &Bench::run_id(task))
        .expect("audit")
        .expect("run")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_names_the_directories_it_went_on_without() {
    let directory = tempfile::tempdir().expect("fixture");
    let evidence = directory.path().join("volume.img");
    write(&evidence, damaged_volume());
    let bench = Bench::new(directory, &evidence, &[GAPS]).await;
    let broken = format!("exfat:part:0:{}", hex::encode("/broken"));
    for analyzer in ["inputs", "finder"] {
        let task = run(&bench, analyzer).await;
        let audit = audit(&bench, &task);
        assert_eq!(audit.record_count, 2, "{analyzer}");
        assert_eq!(
            task.result.expect("result").warning_count,
            1,
            "{analyzer} met it more than once"
        );
        let [RunWarning {
            code,
            message,
            path,
            node_id,
        }] = audit.warnings.as_slice()
        else {
            panic!("{analyzer}: {:?}", audit.warnings);
        };
        assert_eq!(code, "DIRECTORY_UNREADABLE");
        assert!(message.contains("broken"), "{message}");
        assert_eq!(
            (path.as_deref(), node_id.as_deref()),
            (Some("part:0/broken"), Some(broken.as_str()))
        );
    }
    // An analyzer that needs the directory fails and says which one it was.
    let failed = run(&bench, "lister").await;
    assert_eq!(failed.status, SchedTaskStatus::Failed);
    let error = failed.info.error.expect("error");
    assert!(error.contains("part:0/broken: "), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn zeroes_met_while_looking_for_inputs_count_in_the_audit() {
    let volume = repaired_volume();
    let directory = tempfile::tempdir().expect("fixture");
    let evidence = directory.path().join("evidence");
    // The flat extent ends before the subdirectories, which read as empty.
    write(&evidence.join("probe.bin"), &volume[..40 * 512]);
    write(
        &evidence.join("probe.vmdk"),
        format!(
            "# Disk DescriptorFile\ncreateType=\"monolithicFlat\"\nRW {} FLAT \"probe.bin\" 0\n",
            volume.len() / 512
        ),
    );
    let bench = Bench::new(directory, &evidence.join("probe.vmdk"), &[GAPS]).await;
    let task = run(&bench, "inputs").await;
    let audit = audit(&bench, &task);
    assert_eq!((audit.record_count, audit.warning_count), (1, 0));
    assert!(audit.synthetic_bytes > 0, "{audit:?}");
}
