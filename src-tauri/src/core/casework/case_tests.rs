use super::*;
use crate::core::casework::case_journal;
use crate::core::catalog::volume_index::test_support::entry;
use crate::core::evidence::image::ImageFormat;
use crate::core::filesystem::tree::fs_tree::NodeKind;

fn options(name: &str) -> CreateCaseOptions {
    CreateCaseOptions {
        name: name.to_string(),
        ..CreateCaseOptions::default()
    }
}

fn evidence(image_id: &str, path: &str) -> EvidenceRef {
    EvidenceRef {
        image_id: image_id.to_string(),
        path: path.to_string(),
        source_format: ImageFormat::Ewf,
        size_bytes: 1,
        added_at: "2026-10-09T00:00:00.000Z".to_string(),
        platform: None,
        manual_platform: None,
        evidence_type: None,
        parent_image_id: None,
    }
}

/// Publishes a one-file index of `volume_key` as the walk that started at
/// `built_at`.
fn publish_volume(case: &mut CaseState, image_id: &str, volume_key: &str, built_at: &str) {
    let file = entry(volume_key, "file-a", "a.txt", NodeKind::File, "/a.txt");
    test_support::publish_volume(case, image_id, volume_key, built_at, &[file]);
}

fn journal_actions(case: &CaseState) -> Vec<String> {
    let mut actions: Vec<String> = case_journal::recent(&case.ledger, 100)
        .expect("journal")
        .into_iter()
        .map(|entry| entry.action)
        .collect();
    actions.reverse();
    actions
}

#[test]
fn create_then_open_round_trips_through_the_ledger() {
    let dir = tempfile::tempdir().expect("tempdir");
    let case = create_case(dir.path(), options("Operation Test")).expect("create");
    assert!(case.profile().case_number.starts_with("LC-"));
    assert!(dir.path().join("case.db").is_file());
    assert!(dir.path().join("evidence").is_dir());
    assert!(dir.path().join("staging").is_dir());
    let id = case.info().id;
    case.close();

    let reopened = open_case(dir.path()).expect("open");
    let info = reopened.info();
    assert_eq!(
        (info.id.as_str(), info.name.as_str(), info.locked),
        (id.as_str(), "Operation Test", false)
    );
    assert_eq!(info.schema_version, case_ledger::SCHEMA_VERSION);
    assert_eq!(
        journal_actions(&reopened),
        vec!["case.create", "case.close", "case.open"]
    );
    assert_eq!(
        case_journal::verify(&reopened.ledger, &id)
            .expect("verify")
            .first_broken_seq,
        None
    );
}

#[test]
fn existing_and_legacy_cases_are_never_clobbered() {
    let dir = tempfile::tempdir().expect("tempdir");
    create_case(dir.path(), options("first"))
        .expect("create")
        .close();
    assert!(create_case(dir.path(), options("second")).is_err());

    let legacy = tempfile::tempdir().expect("tempdir");
    std::fs::write(legacy.path().join("old.carve"), b"sqlite").expect("legacy case");
    let error = open_case(legacy.path()).expect_err("legacy refused");
    assert!(format!("{error:#}").contains("older LovelyCarve layout"));
    assert!(create_case(legacy.path(), options("x")).is_err());

    let empty = tempfile::tempdir().expect("tempdir");
    let error = open_case(empty.path()).expect_err("not a case");
    assert!(format!("{error:#}").contains("no LovelyCarve case"));
}

#[test]
fn a_case_is_open_in_one_place_at_a_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let case = create_case(dir.path(), options("held")).expect("create");
    assert!(open_case(dir.path()).is_err());
    case.close();
    open_case(dir.path()).expect("open after close").close();
}

#[test]
fn evidence_registration_is_idempotent_and_one_per_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut case = create_case(dir.path(), options("c")).expect("create");
    assert_eq!(
        case.register_evidence(&evidence("img", "/x.E01"))
            .expect("add"),
        EvidenceRegistration::Added
    );
    assert!(dir.path().join("evidence").join("img").is_dir());
    let mut resized = evidence("img", "/x.E01");
    resized.size_bytes = 20;
    assert_eq!(
        case.register_evidence(&resized).expect("refresh"),
        EvidenceRegistration::Known
    );
    assert_eq!(case.evidence_refs()[0].size_bytes, 20);
    assert_eq!(
        case.register_evidence(&evidence("other", "/x.E01"))
            .expect("conflict"),
        EvidenceRegistration::SourceTaken {
            existing_image_id: "img".to_string()
        }
    );
    assert_eq!(
        case.evidence_image_id_for_path("/x.E01").as_deref(),
        Some("img")
    );
    case.close();
    let reopened = open_case(dir.path()).expect("open");
    let listed = reopened.evidence_refs();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].source_format, ImageFormat::Ewf);
    assert_eq!(listed[0].added_at, "2026-10-09T00:00:00.000Z");
}

#[test]
fn published_volume_files_live_in_the_volume_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut case = create_case(dir.path(), options("c")).expect("create");
    case.register_evidence(&evidence("img", "/x.E01"))
        .expect("add");
    publish_volume(&mut case, "img", "part:1", "2026-10-09T01:00:00.000Z");
    let record = case.volume("img", "part:1").expect("volume").clone();
    let volume_dir = dir
        .path()
        .join("evidence")
        .join("img")
        .join("volumes")
        .join("part-1");
    assert!(
        record.index_file.starts_with("index-") && record.index_file.ends_with(".lcx"),
        "{}",
        record.index_file
    );
    assert_eq!(
        case.index_path(&record),
        volume_dir.join(&record.index_file)
    );
    assert!(case.index_path(&record).is_file());
    assert_eq!(
        std::fs::read_dir(case.staging_dir())
            .expect("staging")
            .count(),
        0,
        "published files leave staging"
    );

    // A rebuild retires the previous generation's file.
    let previous_index = volume_dir.join(&record.index_file);
    publish_volume(&mut case, "img", "part:1", "2026-10-09T02:00:00.000Z");
    assert!(!previous_index.exists());
    assert_eq!(
        std::fs::read_dir(&volume_dir).expect("volume dir").count(),
        1
    );
    case.close();

    let reopened = open_case(dir.path()).expect("open");
    assert_eq!(reopened.snapshot_refs().len(), 1);
    assert!(reopened.snapshot_refs()[0].indexed);
}

#[test]
fn an_index_kept_in_memory_is_listed_until_a_walk_is_published() {
    use crate::core::catalog::volume_index::{self, IndexSource};

    let dir = tempfile::tempdir().expect("tempdir");
    let mut case = create_case(dir.path(), options("c")).expect("create");
    case.register_evidence(&evidence("img", "/x.E01"))
        .expect("add");
    let kept = volume_index::index_entries(
        [entry("part:1", "file-a", "a.txt", NodeKind::File, "/a.txt")],
        &IndexSource {
            image_id: "img",
            volume_key: "part:1",
            vol_id: 3,
            built_at: "2026-10-09T01:00:00.000Z",
            fingerprint: "fp",
            truncated: false,
        },
        4096,
    )
    .expect("lay out")
    .into_index()
    .expect("keep");
    case.install_memory_index(Arc::new(kept));
    assert!(case.volumes().is_empty(), "the ledger records nothing");
    assert_eq!(
        case.snapshot_refs(),
        vec![SnapshotRef {
            image_id: "img".into(),
            volume_key: "part:1".into(),
            entry_count: 1,
            truncated: false,
            built_at: "2026-10-09T01:00:00.000Z".into(),
            source_volume_size: 4096,
            indexed: false,
            unreadable: Default::default(),
        }]
    );
    assert_eq!(case.memory_indexes("img").count(), 1);
    assert_eq!(case.memory_indexes("other").count(), 0);

    // A published walk of the volume takes over.
    publish_volume(&mut case, "img", "part:1", "2026-10-09T02:00:00.000Z");
    assert!(case.memory_index("img", "part:1").is_none());
    assert_eq!(case.snapshot_refs().len(), 1);
    assert!(case.snapshot_refs()[0].indexed);
}

#[test]
fn removing_evidence_cascades_rows_and_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut case = create_case(dir.path(), options("c")).expect("create");
    for image_id in ["a", "b"] {
        case.register_evidence(&evidence(image_id, &format!("/{image_id}.E01")))
            .expect("add");
        publish_volume(&mut case, image_id, "part:0", "2026-10-09T01:00:00.000Z");
    }
    case.ledger
        .execute(
            "INSERT INTO tag (evidence_id, node_id, label, tagged_at)
             SELECT id, 'node', '重点', 'now' FROM evidence",
            [],
        )
        .expect("tags");

    case.remove_evidence("a").expect("remove");

    assert_eq!(case.evidence_refs().len(), 1);
    assert!(case.volume("a", "part:0").is_none());
    assert!(!dir.path().join("evidence").join("a").exists());
    assert!(dir.path().join("evidence").join("b").is_dir());
    let tags: i64 = case
        .ledger
        .query_row("SELECT COUNT(*) FROM tag", [], |row| row.get(0))
        .expect("count tags");
    assert_eq!(tags, 1, "only b's tag remains");
    assert_eq!(
        journal_actions(&case).last().map(String::as_str),
        Some("evidence.remove")
    );
}

#[test]
fn heal_prunes_orphans_and_repairs_records() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut case = create_case(dir.path(), options("c")).expect("create");
    case.register_evidence(&evidence("img", "/x.E01"))
        .expect("add");
    case.register_evidence(&evidence("gone", "/y.E01"))
        .expect("add");
    publish_volume(&mut case, "img", "part:0", "2026-10-09T01:00:00.000Z");
    publish_volume(&mut case, "img", "part:1", "2026-10-09T01:00:00.000Z");
    publish_volume(&mut case, "gone", "part:0", "2026-10-09T01:00:00.000Z");
    let keep = case.volume("img", "part:0").expect("keep").clone();
    let lost_index = case.volume("img", "part:1").expect("lost").clone();
    let damaged_index = case.volume("gone", "part:0").expect("damaged").clone();
    // A volume of the earlier two-file layout: a snapshot and its SQLite index.
    case.ledger
        .execute(
            "INSERT INTO volume (evidence_id, volume_key, vol_id, source_size, fingerprint,
                                 snapshot_file, built_at, entry_count, truncated,
                                 index_file, index_built_at)
             SELECT id, 'part:5', 5, 4096, 'fp', 'tree-old.dirz', '2026-10-08T01:00:00.000Z',
                    3, 0, 'index-old.db', '2026-10-08T01:00:00.000Z'
             FROM evidence WHERE uid = 'img'",
            [],
        )
        .expect("an earlier volume row");
    case.close();

    let volume_dir = |image_id: &str, segment: &str| {
        dir.path()
            .join("evidence")
            .join(image_id)
            .join("volumes")
            .join(segment)
    };
    std::fs::write(dir.path().join("staging").join("half.lcx"), b"x").expect("stale staging");
    std::fs::create_dir_all(dir.path().join("evidence").join("ghost")).expect("orphan dir");
    std::fs::write(volume_dir("img", "part-0").join("index-old.db"), b"x").expect("old gen");
    std::fs::create_dir_all(volume_dir("img", "part-9")).expect("orphan volume");
    std::fs::create_dir_all(volume_dir("img", "part-5")).expect("earlier volume");
    for file in ["tree-old.dirz", "index-old.db"] {
        std::fs::write(volume_dir("img", "part-5").join(file), b"x").expect("earlier file");
    }
    std::fs::remove_file(volume_dir("img", "part-1").join(&lost_index.index_file))
        .expect("lose index");
    std::fs::write(
        volume_dir("gone", "part-0").join(&damaged_index.index_file),
        b"not a volume index",
    )
    .expect("damage index");

    let reopened = open_case(dir.path()).expect("open heals");
    assert_eq!(
        std::fs::read_dir(dir.path().join("staging"))
            .expect("staging")
            .count(),
        0
    );
    assert!(!dir.path().join("evidence").join("ghost").exists());
    assert!(!volume_dir("img", "part-0").join("index-old.db").exists());
    assert!(!volume_dir("img", "part-9").exists());
    assert_eq!(reopened.volume("img", "part:0"), Some(&keep));
    // A record without a readable index file is no publication: the volume
    // is walked again when its evidence loads.
    assert!(reopened.volume("img", "part:1").is_none());
    assert!(reopened.volume("gone", "part:0").is_none());
    assert!(!volume_dir("img", "part-1").exists());
    assert!(!volume_dir("gone", "part-0").exists());
    // The earlier layout is not served, and its files are reclaimed.
    assert!(!volume_dir("img", "part-5").exists());
    let rows: i64 = reopened
        .ledger
        .query_row("SELECT COUNT(*) FROM volume", [], |row| row.get(0))
        .expect("count volume rows");
    assert_eq!(rows, 1);
    reopened.close();
    // Idempotent.
    let again = open_case(dir.path()).expect("open again");
    assert_eq!(again.volumes(), [keep]);
}

fn refused_edit(error: anyhow::Error) -> Option<LockedEdit> {
    error.downcast_ref::<CaseLocked>().map(|locked| locked.edit)
}

#[test]
fn a_locked_case_refuses_locked_edits_and_keeps_upkeep() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut case = create_case(dir.path(), options("c")).expect("create");
    case.register_evidence(&evidence("img", "/x.E01"))
        .expect("add");
    publish_volume(&mut case, "img", "part:0", "2026-10-09T01:00:00.000Z");
    case.set_locked(true).expect("lock");
    let journaled = journal_actions(&case).len();

    assert_eq!(
        [
            refused_edit(case.rename("other").expect_err("rename")),
            refused_edit(
                case.register_evidence(&evidence("new", "/new.E01"))
                    .expect_err("add")
            ),
            refused_edit(
                case.set_evidence_platform("img", Some("windows"))
                    .expect_err("platform")
            ),
            refused_edit(case.detach_evidence("img").err().expect("remove")),
        ],
        [
            Some(LockedEdit::Rename),
            Some(LockedEdit::AddEvidence),
            Some(LockedEdit::SetPlatform),
            Some(LockedEdit::RemoveEvidence),
        ]
    );
    assert_eq!(
        case.ensure_unlocked(LockedEdit::BuildSnapshot),
        Err(CaseLocked {
            edit: LockedEdit::BuildSnapshot
        })
    );
    // A source that already is other evidence still says so.
    assert_eq!(
        case.register_evidence(&evidence("alias", "/x.E01"))
            .expect("alias"),
        EvidenceRegistration::SourceTaken {
            existing_image_id: "img".to_string()
        }
    );

    // Upkeep continues: relinking registered evidence, detection write-back
    // and the first snapshot of a volume that has none.
    assert_eq!(
        case.register_evidence(&evidence("img", "/moved/x.E01"))
            .expect("relink"),
        EvidenceRegistration::Known
    );
    assert!(case
        .record_evidence_detection("img", Some("windows"), "disk", "{}")
        .expect("detection"));
    publish_volume(&mut case, "img", "part:1", "2026-10-09T02:00:00.000Z");

    assert_eq!(case.info().name, "c");
    assert_eq!(case.evidence_refs().len(), 1);
    assert_eq!(case.volumes().len(), 2);
    assert_eq!(journal_actions(&case)[journaled..], ["evidence.relink"]);
    case.set_locked(false).expect("unlock");
    case.rename("renamed").expect("rename after unlock");
}

#[test]
fn lock_rename_and_remove_keep_foreign_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let case_dir = dir.path().join("case");
    let mut case = create_case(&case_dir, options("c")).expect("create");
    case.rename("renamed").expect("rename");
    assert!(case.rename("  ").is_err());
    case.set_locked(true).expect("lock");
    assert!(case.info().locked);
    case.close();

    let peeked = peek_case(&case_dir).expect("peek");
    assert!(peeked.locked);
    assert_eq!(peeked.name, "renamed");

    std::fs::write(case_dir.join("notes.txt"), b"examiner notes").expect("foreign file");
    remove_case(&case_dir).expect("remove");
    assert!(
        case_dir.join("notes.txt").is_file(),
        "foreign files survive"
    );
    assert!(!case_dir.join("case.db").exists());
    assert!(!case_dir.join("evidence").exists());
    assert!(remove_case(&case_dir).is_err());

    let bare = dir.path().join("bare");
    create_case(&bare, options("bare")).expect("create").close();
    remove_case(&bare).expect("remove");
    assert!(!bare.exists(), "an emptied case directory is removed");
}
