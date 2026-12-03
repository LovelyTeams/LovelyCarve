use super::*;
use case_columns::timeline::SegmentBuilder;

const EID: &str = "img-1";

/// A timeline published from `base` rows and one run segment per entry of
/// `runs`, with the directory it lives in. The view is dropped first: a
/// mapped segment cannot be deleted on Windows.
pub(super) struct Published {
    pub view: TimelineView,
    pub dir: tempfile::TempDir,
}

pub(super) fn publish_rows(
    base: &[TimelineInsertRow],
    runs: &[(&str, Vec<TimelineInsertRow>)],
) -> Published {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_writer(dir.path(), EID).expect("manifest");
    let segment = |rows: &[TimelineInsertRow]| {
        let mut builder = SegmentBuilder::new(Vec::new());
        for row in rows {
            builder.push(&row.fields()).expect("push");
        }
        write_segment(dir.path(), EID, builder, &|| false).expect("segment")
    };
    let base_segment = NewSegment {
        kind: SegmentKind::Base,
        run_id: String::new(),
        file: segment(base),
        rows: base.len() as u64,
        file_rows: base.len() as u64,
        source: "v2:".to_string(),
    };
    let run_segments: Vec<NewSegment> = runs
        .iter()
        .map(|(run_id, rows)| NewSegment {
            kind: SegmentKind::Run,
            run_id: (*run_id).to_string(),
            file: segment(rows),
            rows: rows.len() as u64,
            file_rows: 0,
            source: "2026-01-01T00:00:00Z".to_string(),
        })
        .collect();
    let build = BuildRecord {
        status: "success".to_string(),
        error: None,
        started_ms: 1,
        finished_ms: Some(2),
    };
    publish_rebuild(&conn, 0, &base_segment, &run_segments, &build).expect("publish");
    drop(conn);
    let view = TimelineView::open(dir.path(), EID)
        .expect("view")
        .expect("published");
    Published { view, dir }
}

fn file_row(oid: &str, tl_time: i64) -> TimelineInsertRow {
    TimelineInsertRow {
        oid: oid.to_string(),
        tid: String::new(),
        deleted: false,
        tl_time,
        from_app: "part:0".to_string(),
        data_type: DATA_TYPE_FILE,
        tl_flag: "修改".to_string(),
        content: format!("/data/{oid}"),
        extra: String::new(),
    }
}

fn event_row(oid: &str, tl_time: i64, tid: &str) -> TimelineInsertRow {
    TimelineInsertRow {
        oid: oid.to_string(),
        tid: tid.to_string(),
        deleted: false,
        tl_time,
        from_app: "org.demo".to_string(),
        data_type: DATA_TYPE_PLUGIN_EVENT,
        tl_flag: "browser.visit".to_string(),
        content: "访问 https://example.test".to_string(),
        extra: String::new(),
    }
}

fn page(
    view: &TimelineView,
    query: TimelineQuery,
    skip: u64,
    limit: u64,
    ascending: bool,
) -> TimelineDataPage {
    view.page(
        EID,
        &TimelinePageQuery {
            query,
            skip,
            limit,
            ascending,
        },
    )
    .expect("page")
}

fn all() -> TimelineQuery {
    TimelineQuery {
        show_delete: true,
        ..Default::default()
    }
}

#[test]
fn readers_see_nothing_until_a_writer_creates_the_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(open_reader(dir.path(), EID).expect("reader").is_none());
    assert!(TimelineView::open(dir.path(), EID).expect("view").is_none());
    drop(open_writer(dir.path(), EID).expect("first open"));
    drop(open_writer(dir.path(), EID).expect("second open"));
    assert!(dir
        .path()
        .join("evidence")
        .join(EID)
        .join("timeline.db")
        .is_file());
    let view = TimelineView::open(dir.path(), EID)
        .expect("view")
        .expect("manifest");
    assert_eq!(view.record_count(), 0);
    assert_eq!(view.time_range().expect("range"), None);
}

#[test]
fn count_buckets_groups_like_strftime_with_timezone() {
    // 2023-12-31 23:30 UTC and 2024-01-01 00:30 UTC share the 2024 bucket in UTC+8 but fall into
    // separate years in UTC.
    let published = publish_rows(
        &[
            file_row("a", 1704067200 - 1800),
            file_row("b", 1704067200 + 1800),
        ],
        &[],
    );
    let query = |tz: i32| TimelineQuery {
        time_zone_hours: tz,
        time_unit: TimelineUnit::Year,
        show_delete: true,
        ..Default::default()
    };
    let utc = published
        .view
        .count_buckets(&query(0), None, 0)
        .expect("utc buckets");
    assert_eq!(
        utc,
        vec![
            TimelineBucket {
                date_str: "2023".into(),
                count: 1
            },
            TimelineBucket {
                date_str: "2024".into(),
                count: 1
            },
        ]
    );
    let utc8 = published
        .view
        .count_buckets(&query(8), None, 0)
        .expect("utc8 buckets");
    assert_eq!(
        utc8,
        vec![TimelineBucket {
            date_str: "2024".into(),
            count: 2
        }]
    );
}

#[test]
fn count_buckets_limit_offset_pages() {
    let published = publish_rows(
        &[
            file_row("a", 1704067200),
            file_row("b", 1704153600),
            file_row("c", 1704240000),
        ],
        &[],
    );
    let query = TimelineQuery {
        time_unit: TimelineUnit::Day,
        show_delete: true,
        ..Default::default()
    };
    let first = published
        .view
        .count_buckets(&query, Some(2), 0)
        .expect("page 1");
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].date_str, "2024-01-01");
    let second = published
        .view
        .count_buckets(&query, Some(2), 2)
        .expect("page 2");
    assert_eq!(second.len(), 1);
}

#[test]
fn page_filters_sorts_and_pages_across_segments() {
    let mut deleted = file_row("del", 1704067200);
    deleted.deleted = true;
    let published = publish_rows(
        &[file_row("a", 1704067100), deleted],
        &[("run-9", vec![event_row("event-9", 1704153600, "run-9")])],
    );
    let view = &published.view;

    // Default sort is tl_time descending.
    let page_all = page(view, all(), 0, 10, false);
    assert_eq!(page_all.total, 3);
    assert_eq!(page_all.items[0].oid, "event-9");
    assert_eq!(page_all.items[0].eid, EID);

    // Exclude soft-deleted rows with show_delete=false and sort ascending.
    let live = page(view, TimelineQuery::default(), 0, 10, true);
    assert_eq!(live.total, 2);
    assert_eq!(live.items[0].oid, "a");

    // Combine application, text, and time filters.
    let filtered = TimelineQuery {
        from_apps: vec!["org.demo".into()],
        text: Some("EXAMPLE".into()),
        end: Some(1704153600),
        ..all()
    };
    let hit = page(view, filtered, 0, 10, false);
    assert_eq!(hit.total, 1);
    assert_eq!(hit.items[0].oid, "event-9");
    assert_eq!(hit.items[0].tid, "run-9");

    // Page with skip and limit.
    let paged = page(view, all(), 1, 1, true);
    assert_eq!(paged.items.len(), 1);
    assert_eq!(paged.items[0].oid, "del");
}

#[test]
fn types_groups_two_levels() {
    let published = publish_rows(
        &[file_row("a", 100)],
        &[("run-1", vec![event_row("event-1", 100, "run-1")])],
    );
    let groups = published.view.types().expect("types");
    assert_eq!(
        groups,
        vec![
            TimelineTypeGroup {
                from_app: "org.demo".into(),
                types: vec![TimelineTypeInfo {
                    data_type: DATA_TYPE_PLUGIN_EVENT,
                    data_type_name: "插件时间线".into(),
                    count: 1,
                }],
            },
            TimelineTypeGroup {
                from_app: "part:0".into(),
                types: vec![TimelineTypeInfo {
                    data_type: DATA_TYPE_FILE,
                    data_type_name: "文件".into(),
                    count: 1
                }],
            },
        ]
    );
}

#[test]
fn time_range_reports_min_max_over_segments() {
    let published = publish_rows(
        &[file_row("a", 100), file_row("b", 300)],
        &[
            ("run-1", vec![event_row("event-1", 50, "run-1")]),
            ("run-2", Vec::new()),
        ],
    );
    assert_eq!(published.view.time_range().expect("range"), Some((50, 300)));
    // A run without points has a manifest row and no file.
    assert_eq!(published.view.manifest().runs().count(), 2);
    assert_eq!(published.view.manifest().files().len(), 2);
}

#[test]
fn export_rows_streams_in_time_order() {
    let published = publish_rows(
        &[file_row("late", 300), file_row("early", 100)],
        &[("run-1", vec![event_row("middle", 200, "run-1")])],
    );
    let mut seen = Vec::new();
    let count = published
        .view
        .export_rows(EID, &TimelineQuery::default(), |row| {
            seen.push(row.oid.clone());
            Ok(())
        })
        .expect("export");
    assert_eq!(count, 3);
    assert_eq!(seen, ["early", "middle", "late"]);
}

#[test]
fn pairs_filter_matches_from_app_type_exactly() {
    let published = publish_rows(
        &[file_row("a", 100)],
        &[("run-1", vec![event_row("event-1", 200, "run-1")])],
    );
    let view = &published.view;
    // Selecting (part:0, file) matches the file and excludes org.demo events.
    let mut with_pair = all();
    with_pair.pairs = vec![TimelineTypePair {
        from_app: "part:0".into(),
        data_type: DATA_TYPE_FILE,
    }];
    let only_file = page(view, with_pair.clone(), 0, 10, true);
    assert_eq!(only_file.total, 1);
    assert_eq!(only_file.items[0].oid, "a");

    // Nonempty pairs take precedence over from_apps and data_types filters.
    with_pair.from_apps = vec!["org.demo".into()];
    with_pair.data_types = vec![DATA_TYPE_PLUGIN_EVENT];
    let still_pair = page(view, with_pair, 0, 10, true);
    assert_eq!(still_pair.total, 1);
    assert_eq!(still_pair.items[0].oid, "a");
}

#[test]
fn hooks_name_and_drop_run_segments() {
    let published = publish_rows(
        &[file_row("a", 100)],
        &[("run-1", vec![event_row("event-1", 200, "run-1")])],
    );
    let dir = published.dir.path();
    let conn = open_existing(dir, EID, Duration::from_secs(1))
        .expect("open")
        .expect("manifest");
    let mut builder = SegmentBuilder::new(Vec::new());
    builder
        .push(&event_row("event-2", 300, "run-2").fields())
        .expect("push");
    let file = write_segment(dir, EID, builder, &|| false).expect("segment");
    let run = NewSegment {
        kind: SegmentKind::Run,
        run_id: "run-2".to_string(),
        file: file.clone(),
        rows: 1,
        file_rows: 0,
        source: "2026-02-01T00:00:00Z".to_string(),
    };
    // run-2 supersedes run-1: run-1's file is retired.
    let retired = publish_run(&conn, &run, &["run-1".to_string()])
        .expect("publish")
        .expect("built");
    assert_eq!(retired.len(), 1);
    remove_segment_files(dir, EID, &retired);
    let view = TimelineView::open(dir, EID)
        .expect("view")
        .expect("manifest");
    let rows: Vec<String> = page(&view, all(), 0, 10, true)
        .items
        .into_iter()
        .map(|row| row.oid)
        .collect();
    assert_eq!(rows, ["a", "event-2"]);
    drop(view);

    let retired = remove_runs(&conn, &["run-2".to_string()]).expect("remove");
    assert_eq!(retired, file.into_iter().collect::<Vec<_>>());
    let view = TimelineView::open(dir, EID)
        .expect("view")
        .expect("manifest");
    assert_eq!(view.record_count(), 1);
}

#[test]
fn a_hook_before_the_first_build_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = open_writer(dir.path(), EID).expect("manifest");
    let run = NewSegment {
        kind: SegmentKind::Run,
        run_id: "run-1".to_string(),
        file: None,
        rows: 0,
        file_rows: 0,
        source: String::new(),
    };
    assert_eq!(publish_run(&conn, &run, &[]).expect("publish"), None);
    assert_eq!(load_manifest(&conn).expect("manifest"), Manifest::default());
}

#[test]
fn heal_drops_an_unreadable_manifest_and_collects_stray_files() {
    let published = publish_rows(&[file_row("a", 100)], &[]);
    let dir = published.dir.path().to_path_buf();
    drop(published.view);
    let timeline_dir = case_paths::timeline_dir(&dir, EID);
    std::fs::write(timeline_dir.join("segment-stray.lct"), b"x").expect("stray");
    heal(&dir, EID);
    let named = TimelineView::open(&dir, EID)
        .expect("view")
        .expect("manifest")
        .manifest()
        .files();
    let on_disk: Vec<String> = std::fs::read_dir(&timeline_dir)
        .expect("dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(on_disk, named);

    // A manifest of another schema (an earlier build's projection table).
    let manifest = case_paths::evidence_db_path(&dir, EID, EvidenceDb::Timeline);
    case_paths::remove_database_files(&manifest).expect("remove");
    let old = Connection::open(&manifest).expect("old");
    old.execute_batch(
        "CREATE TABLE timeline (id INTEGER PRIMARY KEY);
         PRAGMA application_id = 1279480908; PRAGMA user_version = 1;",
    )
    .expect("old schema");
    drop(old);
    heal(&dir, EID);
    assert!(!manifest.exists());
    assert_eq!(std::fs::read_dir(&timeline_dir).expect("dir").count(), 0);
}

#[test]
fn heal_drops_a_timeline_whose_segment_is_damaged() {
    let published = publish_rows(
        &[file_row("a", 100)],
        &[("run-1", vec![event_row("e", 200, "run-1")])],
    );
    let dir = published.dir.path().to_path_buf();
    let files = published.view.manifest().files();
    drop(published.view);
    let timeline_dir = case_paths::timeline_dir(&dir, EID);
    std::fs::write(timeline_dir.join(&files[1]), b"not a segment").expect("damage");
    heal(&dir, EID);
    assert!(TimelineView::open(&dir, EID).expect("view").is_none());
    assert_eq!(std::fs::read_dir(&timeline_dir).expect("dir").count(), 0);
    drop(published.dir);
}

#[test]
fn unit_ladder_drills_and_parses() {
    assert_eq!(TimelineUnit::Year.drill_down(), TimelineUnit::Month);
    assert_eq!(TimelineUnit::Hour.drill_down(), TimelineUnit::Minute);
    assert_eq!(TimelineUnit::Second.drill_down(), TimelineUnit::Second);
    assert_eq!(
        TimelineUnit::parse("minute").expect("parse"),
        TimelineUnit::Minute
    );
    assert!(TimelineUnit::parse("week").is_err());
    assert_eq!(TimelineUnit::Minute.strftime_format(), "%Y-%m-%d %H:%M");
}
