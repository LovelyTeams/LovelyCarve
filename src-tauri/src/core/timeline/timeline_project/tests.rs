use super::*;
use crate::core::analysis::results::legacy_store::test_support::{persist, LegacyRun};
use crate::core::analysis::results::record_store::{
    self, NewRun, RecordWriter, RunCompletion, RunTarget,
};
use crate::core::casework::case::test_support::{case_with_evidence, publish_volume, publish_walk};
use crate::core::casework::case::CaseState;
use crate::core::casework::case_paths;
use crate::core::catalog::volume_index::test_support::entry;
use crate::core::evidence::image::ReadFaultReport;
use crate::core::filesystem::tree::fs_tree::NodeKind;
use crate::core::filesystem::volumes::exfat::test_support::{damaged_volume, evidence};
use crate::core::timeline::timeline_store::{
    TimelinePageQuery, TimelineQuery, DATA_TYPE_PLUGIN_EVENT,
};
use lovelycarve_plugin::{protocol::WireRecord, FieldKind, FieldSchema, RecordSchema, Value};

const EID: &str = "img-1";

#[test]
fn classic_hfs_local_wall_time_is_not_a_timeline_instant() {
    assert_eq!(rfc3339_to_epoch(Some("2024-05-31T11:07:28")), None);
    assert!(rfc3339_to_epoch(Some("2024-05-31T11:07:28+08:00")).is_some());
}

/// A case with one evidence whose `part:0` volume has a published index
/// of three file rows (one without mtime, one deleted).
fn seeded_case() -> (tempfile::TempDir, CaseState) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut case = case_with_evidence(dir.path(), EID);
    publish(&mut case, "2026-01-01T00:00:00.000Z");
    (dir, case)
}

fn publish(case: &mut CaseState, built_at: &str) {
    let mut entries = vec![
        entry("part:0", "n-1", "a.txt", NodeKind::File, "/a.txt"),
        entry("part:0", "n-2", "b.txt", NodeKind::File, "/dir/b.txt"),
        entry("part:0", "n-3", "c.txt", NodeKind::File, "/c.txt"),
    ];
    entries[0].node.timestamps.modified = Some("2024-01-01T00:00:00Z".into());
    entries[1].node.timestamps.modified = Some("2024-06-15T12:30:00Z".into());
    entries[1].node.deleted = true;
    publish_volume(case, EID, "part:0", built_at, &entries);
}

/// A legacy run with one valid and one unparseable event.
fn seed_plugin_events(case_dir: &Path) -> String {
    persist(
        case_dir,
        EID,
        &LegacyRun {
            plugin_id: "org.demo",
            analyzer: "demo.analyzer",
            display_name: "演示功能",
            type_name: "baseinfo",
            node_id: "n-1",
            file_name: "a.txt",
            completed_at: "2026-01-02T00:00:01Z",
            nodes: Vec::new(),
            artifacts: Vec::new(),
            events: vec![
                (
                    "2024-03-01T08:00:00Z",
                    "browser.visit",
                    "访问 https://example.test",
                ),
                ("无法解析的时间", "bad.event", "坏时间戳应被跳过"),
            ],
        },
    )
}

/// Publishes a records.db run of the job `job` with two logins: one with
/// a time zone (projected) and one local time (not projected).
fn publish_record_run(case_dir: &Path, job: &str) -> (String, record_store::Published) {
    let schema = RecordSchema::new("test.login", "登录")
        .title("{user}")
        .field(FieldSchema::new("user", "用户", FieldKind::Text).key())
        .field(FieldSchema::new("time", "时间", FieldKind::Timestamp).timeline("login"));
    let run_id = format!("run_{}", uuid::Uuid::new_v4().simple());
    record_store::begin_run(
        case_dir,
        EID,
        &NewRun {
            run_id: &run_id,
            job_key: job,
            plugin_id: "org.demo",
            plugin_version: "1",
            analyzer: "logins",
            analyzer_name: "登录",
            category: "baseinfo",
            target: &RunTarget::default(),
            options: &serde_json::json!({}),
            profile: &serde_json::json!({}),
            inputs: &[],
            schema_hash: "fnv1a64:0",
            library_sha256: None,
            started_at: "2026-01-03T00:00:00Z",
        },
    )
    .expect("begin run");
    let mut writer =
        RecordWriter::open(case_dir, EID, &run_id, std::slice::from_ref(&schema)).expect("writer");
    let login = |user: &str, time: &str| WireRecord {
        record_type: "test.login".to_owned(),
        values: vec![Value::from(user), Value::from(time)],
        title: None,
        severity: None,
        sources: Vec::new(),
    };
    writer
        .insert_batch(&[
            login("root", "2024-04-01T10:00:00+08:00"),
            login("kali", "2024-04-02 09:00:00"),
        ])
        .expect("records");
    drop(writer);
    let published = record_store::publish(
        case_dir,
        EID,
        &run_id,
        &RunCompletion {
            summary: None,
            finished_at: "2026-01-03T00:00:01Z",
            read_faults: &ReadFaultReport::default(),
            inputs: None,
            upstream: &[],
        },
    )
    .expect("publish")
    .expect("published");
    (run_id, published)
}

fn rebuild(case_dir: &Path) -> TimelineBuildSummary {
    let cancel = CancellationToken::new();
    run_rebuild(case_dir, EID, &cancel, &|_, _, _| {}).expect("rebuild")
}

fn page(case_dir: &Path, query: &TimelineQuery, limit: u64) -> timeline_store::TimelineDataPage {
    let Some(view) = TimelineView::open(case_dir, EID).expect("view") else {
        return timeline_store::TimelineDataPage {
            items: Vec::new(),
            total: 0,
        };
    };
    view.page(
        EID,
        &TimelinePageQuery {
            query: query.clone(),
            skip: 0,
            limit,
            ascending: true,
        },
    )
    .expect("page")
}

/// Count all rows, including deleted sources.
fn count_all(case_dir: &Path) -> u64 {
    page(
        case_dir,
        &TimelineQuery {
            show_delete: true,
            ..Default::default()
        },
        u64::MAX,
    )
    .total
}

/// The segment files on disk, sorted.
fn segment_files(case_dir: &Path) -> Vec<String> {
    let mut files: Vec<String> = std::fs::read_dir(case_paths::timeline_dir(case_dir, EID))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

fn manifest_files(case_dir: &Path) -> Vec<String> {
    let view = TimelineView::open(case_dir, EID)
        .expect("view")
        .expect("built");
    let mut files = view.manifest().files();
    files.sort();
    files
}

#[test]
fn rebuild_projects_files_and_events() {
    let (dir, _case) = seeded_case();
    let run_id = seed_plugin_events(dir.path());

    let summary = rebuild(dir.path());
    assert_eq!(summary.status, "success");
    assert_eq!(summary.files_total, 3);
    assert_eq!(summary.file_rows, 2, "无 mtime 的文件被跳过");
    assert_eq!(summary.events_total, 2);
    assert_eq!(summary.event_rows, 1, "坏时间戳事件被跳过");
    assert_eq!(summary.skipped_invalid_time, 2);

    let page = page(
        dir.path(),
        &TimelineQuery {
            show_delete: true,
            ..Default::default()
        },
        10,
    );
    assert_eq!(page.total, 3);
    let file_row = page
        .items
        .iter()
        .find(|row| row.data_type == DATA_TYPE_FILE && row.oid == "n-2")
        .expect("deleted file row");
    assert!(file_row.deleted, "a deleted index row stays deleted");
    assert_eq!(file_row.from_app, "part:0");
    assert_eq!(file_row.tl_flag, "修改");
    assert_eq!(file_row.tl_time, 1718454600);
    assert_eq!(file_row.content, "/dir/b.txt");
    assert_eq!(file_row.eid, EID);
    let event_row = page
        .items
        .iter()
        .find(|row| row.data_type == DATA_TYPE_PLUGIN_EVENT)
        .expect("event row");
    assert_eq!(event_row.tid, run_id);
    assert_eq!(event_row.from_app, "org.demo");
    assert_eq!(event_row.tl_flag, "browser.visit");
    assert_eq!(event_row.content, "访问 https://example.test");
    // Rows of different segments have different ids.
    let ids: BTreeSet<i64> = page.items.iter().map(|row| row.id).collect();
    assert_eq!(ids.len(), 3);
}

#[test]
fn rebuild_is_idempotent_and_retires_the_files_it_replaces() {
    let (dir, _case) = seeded_case();
    seed_plugin_events(dir.path());
    let first = rebuild(dir.path());
    let first_files = segment_files(dir.path());
    let second = rebuild(dir.path());
    assert_eq!(first, second);
    assert_eq!(count_all(dir.path()), 3);
    let second_files = segment_files(dir.path());
    assert_eq!(second_files, manifest_files(dir.path()));
    assert!(
        first_files.iter().all(|file| !second_files.contains(file)),
        "the files of the first build are gone"
    );
}

#[test]
fn a_cancelled_rebuild_publishes_nothing_and_keeps_the_previous_timeline() {
    let (dir, _case) = seeded_case();
    seed_plugin_events(dir.path());
    // The first build is cancelled: nothing is served and the state is stale.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let summary = run_rebuild(dir.path(), EID, &cancel, &|_, _, _| {}).expect("rebuild");
    assert_eq!(summary.status, "cancelled");
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(
        (status.status, status.record_count),
        (TimelineStatus::Stale, 0)
    );
    assert_eq!(segment_files(dir.path()), Vec::<String>::new());

    rebuild(dir.path());
    let served = manifest_files(dir.path());
    let summary = run_rebuild(dir.path(), EID, &cancel, &|_, _, _| {}).expect("rebuild");
    assert_eq!(summary.status, "cancelled");
    assert_eq!(
        count_all(dir.path()),
        3,
        "the previous timeline keeps serving"
    );
    assert_eq!(manifest_files(dir.path()), served);
    assert_eq!(segment_files(dir.path()), served);
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(status.status, TimelineStatus::Stale);
    assert_eq!(status.meta.expect("meta").status, "cancelled");
}

#[test]
fn status_lifecycle_build_required_running_ready_stale() {
    let (dir, mut case) = seeded_case();
    seed_plugin_events(dir.path());

    // The unbuilt state does not create a manifest.
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(status.status, TimelineStatus::BuildRequired);
    assert_eq!(status.record_count, 0);
    assert!(timeline_store::open_reader(dir.path(), EID)
        .expect("reader")
        .is_none());
    assert_eq!(
        compute_status(dir.path(), EID, true)
            .expect("status")
            .status,
        TimelineStatus::Running
    );

    // Ready state and time range.
    rebuild(dir.path());
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(status.status, TimelineStatus::Ready);
    assert_eq!(status.start_time, Some(1704067200)); // Earliest file timestamp: 2024-01-01.
    assert_eq!(status.end_time, Some(1718454600)); // Latest file timestamp: 2024-06-15.
    assert_eq!(status.record_count, 3);
    let meta = status.meta.expect("meta");
    assert_eq!((meta.file_rows, meta.event_rows), (2, 1));
    assert_eq!(meta.source_event_watermark, "2026-01-02T00:00:01Z");

    // An in-process build reports running.
    let status = compute_status(dir.path(), EID, true).expect("status");
    assert_eq!(status.status, TimelineStatus::Running);

    // Publishing a rebuilt volume index makes the timeline stale.
    publish(&mut case, "2026-02-01T00:00:00.000Z");
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(status.status, TimelineStatus::Stale);
}

#[test]
fn a_timeline_names_what_the_volume_indexes_lack() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut case = case_with_evidence(dir.path(), EID);
    let (_image_dir, image) = evidence(&damaged_volume());
    let image = Arc::new(EvidenceSession::open_with_id(EID, &image.path).expect("open image"));
    let build = || {
        let cancel = CancellationToken::new();
        run_rebuild_with_image(dir.path(), &image, &cancel, &|_, _, _| {}).expect("rebuild")
    };
    // What a query misses: volumes and directories. Only one that selects the
    // files of the volume misses any.
    let gaps = || {
        [
            ("part:0", DATA_TYPE_FILE),
            ("part:0", DATA_TYPE_PLUGIN_EVENT),
            ("part:1", DATA_TYPE_FILE),
        ]
        .map(|(from_app, data_type)| {
            let query = TimelineQuery {
                from_apps: vec![from_app.into()],
                data_types: vec![data_type],
                ..TimelineQuery::default()
            };
            let gaps = gaps_for_query(dir.path(), &image, &query).expect("query");
            (gaps.unindexed.len(), gaps.unreadable.count)
        })
    };

    assert_eq!(build().unindexed, ["part:0"]);
    assert_eq!(gaps(), [(1, 0), (0, 0), (0, 0)]);

    publish_walk(&mut case, EID, &image, "part:0");
    let summary = build();
    assert_eq!(summary.status, "success");
    assert!(summary.unindexed.is_empty());
    assert_eq!(summary.unreadable.count, 1);
    assert_eq!(summary.unreadable.directories[0].path, "/broken");
    assert_eq!(gaps(), [(0, 1), (0, 0), (0, 0)]);
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(status.status, TimelineStatus::Ready);
    assert_eq!(status.unreadable, summary.unreadable);

    // An index that lacks nothing takes its place.
    publish(&mut case, "2026-02-01T00:00:00.000Z");
    rebuild(dir.path());
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(status.unreadable, UnreadableDirectories::default());
}

#[test]
fn published_runs_project_incrementally_and_replace_their_predecessor() {
    let (dir, _case) = seeded_case();
    rebuild(dir.path());
    assert_eq!(count_all(dir.path()), 2);

    // Project a newly published plugin run on the write path. Include only timestamps with time
    // zones.
    let (first, published) = publish_record_run(dir.path(), "org.demo/logins#");
    assert!(published.superseded.is_empty());
    let inserted =
        project_published_run(dir.path(), EID, &first, &published.superseded).expect("hook");
    assert_eq!(inserted, 1);
    assert_eq!(count_all(dir.path()), 3);
    // The run is projected, so the timeline stays ready.
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(status.status, TimelineStatus::Ready);

    let page = page(dir.path(), &TimelineQuery::default(), 10);
    let login = page
        .items
        .iter()
        .find(|row| row.data_type == DATA_TYPE_PLUGIN_EVENT)
        .expect("login point");
    assert_eq!(
        (
            login.tl_flag.as_str(),
            login.content.as_str(),
            login.tid.as_str()
        ),
        ("login", "root", first.as_str())
    );
    assert_eq!(login.tl_time, 1_711_936_800, "2024-04-01T02:00:00Z");
    assert!(login.extra.contains("\"recordType\":\"test.login\""));

    // Republishing a job replaces the previous run's projection without increasing the row
    // count, and its segment file goes.
    let files_before = segment_files(dir.path());
    let (second, published) = publish_record_run(dir.path(), "org.demo/logins#");
    assert_eq!(published.superseded, vec![first.clone()]);
    assert_eq!(
        project_published_run(dir.path(), EID, &second, &published.superseded).expect("again"),
        1
    );
    assert_eq!(count_all(dir.path()), 3);
    assert_eq!(segment_files(dir.path()).len(), files_before.len());
    assert_eq!(segment_files(dir.path()), manifest_files(dir.path()));

    // Removing the task removes its run, then drops its projection.
    assert!(record_store::remove_run(dir.path(), EID, &second).expect("remove run"));
    remove_run_projection(dir.path(), EID, &second).expect("remove");
    assert_eq!(count_all(dir.path()), 2);
    assert_eq!(segment_files(dir.path()), manifest_files(dir.path()));

    // A full rebuild reads the same projected data.
    rebuild(dir.path());
    assert_eq!(count_all(dir.path()), 2, "the removed run stays removed");
}

#[test]
fn a_run_published_without_a_projection_makes_the_timeline_stale() {
    let (dir, _case) = seeded_case();
    rebuild(dir.path());
    // Published, but its hook never ran (it failed, or ran before the build).
    publish_record_run(dir.path(), "org.demo/logins#");
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(status.status, TimelineStatus::Stale);
    rebuild(dir.path());
    let status = compute_status(dir.path(), EID, false).expect("status");
    assert_eq!(
        (status.status, status.record_count),
        (TimelineStatus::Ready, 3)
    );
}

#[test]
fn publication_skips_uninitialized_timeline() {
    let (dir, _case) = seeded_case();
    let (run_id, published) = publish_record_run(dir.path(), "org.demo/logins#");
    // Leave the unbuilt timeline uninitialized and let the full rebuild create it.
    assert_eq!(
        project_published_run(dir.path(), EID, &run_id, &published.superseded).expect("hook"),
        0
    );
    assert!(timeline_store::open_reader(dir.path(), EID)
        .expect("reader")
        .is_none());
    assert_eq!(segment_files(dir.path()), Vec::<String>::new());
}
