use super::test_support::{page_query, sample_hit, sample_meta};
use super::*;
use crate::core::casework::case_paths;

fn live(search_ids: &[&str]) -> HashSet<String> {
    search_ids.iter().map(|id| id.to_string()).collect()
}

/// A separate connection holds the write lock on this evidence item's `search.db`, simulating
/// another search's completion transaction.
fn hold_store_write_lock(case_dir: &Path, image_id: &str) -> Connection {
    let writer = open_store(case_dir, image_id).expect("store");
    writer
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("take store write lock");
    writer
}

#[test]
fn task_lifecycle_round_trip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut meta = sample_meta("search-1", "running");
    create_running(dir.path(), &meta).expect("create running");

    let entries = history_list(dir.path(), "image-1", 50, || live(&["search-1"])).expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].status, "running");
    assert_eq!(entries[0].keywords, vec!["password".to_string()]);
    assert_eq!(entries[0].regexes, vec![r"\d{4}".to_string()]);

    // Persist the hits and compute record_count from the actual row count.
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[
            sample_hit(0, "a.txt", "password here"),
            sample_hit(1, "a.txt", "password again"),
            sample_hit(2, "b.txt", "no match text"),
        ],
    )
    .expect("append");

    meta.status = "success".to_string();
    meta.finished_ms = Some(2000);
    meta.matched_file_count = 2;
    meta.total_matches = 3;
    finish(dir.path(), &meta).expect("finish");
    let stored = history_get(dir.path(), "image-1", "search-1")
        .expect("get")
        .expect("present");
    assert_eq!(stored.status, "success");
    assert_eq!(stored.record_count, 3);
}

#[test]
fn paging_keyword_and_incremental() {
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create");
    let hits: Vec<GlobalSearchHit> = (0..5)
        .map(|seq| {
            let context = if seq % 2 == 0 { "hit ALPHA" } else { "miss" };
            sample_hit(seq, &format!("f{seq}.txt"), context)
        })
        .collect();
    append_hits(dir.path(), "image-1", "search-1", &hits).expect("append");

    // Basic paging.
    let first = page(dir.path(), "image-1", &page_query("search-1")).expect("page");
    assert_eq!(first.items.len(), 5);
    assert_eq!(first.total, 5);

    // Incremental read after sequence 2.
    let mut query = page_query("search-1");
    query.after_seq = Some(2);
    let incremental = page(dir.path(), "image-1", &query).expect("page");
    assert_eq!(incremental.items.len(), 2);
    assert_eq!(incremental.items[0].hit_seq, 3);
    assert_eq!(incremental.total, 2);

    // Match the keyword against context_low.
    let mut query = page_query("search-1");
    query.keyword = Some("alpha".to_string());
    let filtered = page(dir.path(), "image-1", &query).expect("page");
    assert_eq!(filtered.items.len(), 3);
    assert_eq!(filtered.total, 3);

    // Skip rows for paging.
    let mut query = page_query("search-1");
    query.skip = 3;
    query.limit = 2;
    let skipped = page(dir.path(), "image-1", &query).expect("page");
    assert_eq!(skipped.items.len(), 2);
    assert_eq!(skipped.items[0].hit_seq, 3);
}

#[test]
fn distinct_file_and_sha256() {
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create");
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[
            sample_hit(0, "a.txt", "x"),
            sample_hit(1, "a.txt", "x"),
            sample_hit(2, "b.txt", "y"),
        ],
    )
    .expect("append");
    set_source_hashes(dir.path(), "image-1", "search-1", "a.txt", "m1", "s1").expect("hash a");
    set_source_hashes(dir.path(), "image-1", "search-1", "b.txt", "m2", "s1").expect("hash b");

    let mut query = page_query("search-1");
    query.distinct = GlobalSearchDistinct::File;
    let by_file = page(dir.path(), "image-1", &query).expect("page");
    assert_eq!(by_file.items.len(), 2);
    assert_eq!(by_file.items[0].hit_seq, 0);
    assert_eq!(by_file.items[1].hit_seq, 2);

    // Files a and b share a digest, so deduplicating by SHA-256 keeps the first hit.
    let mut query = page_query("search-1");
    query.distinct = GlobalSearchDistinct::Sha256;
    let by_hash = page(dir.path(), "image-1", &query).expect("page");
    assert_eq!(by_hash.items.len(), 1);
    assert_eq!(by_hash.items[0].hit_seq, 0);
}

#[test]
fn distinct_md5_groups_hashed_files_and_keeps_unhashed_ones_apart() {
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create");
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[
            sample_hit(0, "a.txt", "x"),
            sample_hit(1, "b.txt", "y"),
            sample_hit(2, "c.txt", "z"),
            sample_hit(3, "d.txt", "w"),
            sample_hit(4, "a.txt", "x"),
        ],
    )
    .expect("append");
    set_source_hashes(dir.path(), "image-1", "search-1", "a.txt", "m1", "").expect("hash a");
    set_source_hashes(dir.path(), "image-1", "search-1", "b.txt", "m1", "").expect("hash b");

    let mut query = page_query("search-1");
    query.distinct = GlobalSearchDistinct::Md5;
    let by_md5 = page(dir.path(), "image-1", &query).expect("page");
    let kept: Vec<u64> = by_md5.items.iter().map(|hit| hit.hit_seq).collect();
    assert_eq!((kept, by_md5.total), (vec![0, 2, 3], 3));
    assert_eq!(
        unhashed_file_sources(dir.path(), "image-1", "search-1").expect("unhashed"),
        ["c.txt", "d.txt"].map(String::from)
    );
}

#[test]
fn an_empty_digest_keeps_the_stored_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[sample_hit(0, "a.txt", "x")],
    )
    .expect("append");
    set_source_hashes(dir.path(), "image-1", "search-1", "a.txt", "m1", "s1").expect("calc hash");
    set_source_hashes(dir.path(), "image-1", "search-1", "a.txt", "m2", "").expect("md5 pass");

    let stored = page(dir.path(), "image-1", &page_query("search-1")).expect("page");
    let digests: Vec<(&str, &str)> = stored
        .items
        .iter()
        .map(|hit| (hit.md5.as_str(), hit.sha256.as_str()))
        .collect();
    assert_eq!(digests, vec![("m2", "s1")]);
}

#[test]
fn unhashed_sources_skip_regions_and_missing_stores() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        unhashed_file_sources(dir.path(), "image-1", "search-1").expect("no store"),
        Vec::<String>::new()
    );
    let region = GlobalSearchHit {
        source_kind: "unallocated".to_string(),
        ..sample_hit(1, "unalloc:part:0", "x")
    };
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[sample_hit(0, "a.txt", "x"), region],
    )
    .expect("append");
    assert_eq!(
        unhashed_file_sources(dir.path(), "image-1", "search-1").expect("unhashed"),
        vec!["a.txt".to_string()]
    );
    assert_eq!(
        unhashed_file_sources(dir.path(), "image-1", "other").expect("other search"),
        Vec::<String>::new()
    );
}

#[test]
fn delete_removes_task_and_hits() {
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create");
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[sample_hit(0, "a.txt", "x")],
    )
    .expect("append");
    assert!(delete(dir.path(), "image-1", "search-1").expect("delete"));
    assert!(history_list(dir.path(), "image-1", 50, HashSet::new)
        .expect("list")
        .is_empty());
    let after_delete = page(dir.path(), "image-1", &page_query("search-1")).expect("page");
    assert!(after_delete.items.is_empty());
}

fn statuses(entries: &[GlobalSearchMeta]) -> Vec<(&str, &str)> {
    let mut statuses: Vec<(&str, &str)> = entries
        .iter()
        .map(|meta| (meta.search_id.as_str(), meta.status.as_str()))
        .collect();
    statuses.sort_unstable();
    statuses
}

/// Expected `meta` after orphan repair. Use the repair timestamp returned in `actual`.
fn orphaned(meta: GlobalSearchMeta, actual: &GlobalSearchMeta) -> GlobalSearchMeta {
    GlobalSearchMeta {
        status: "failed".to_string(),
        error: Some(ORPHANED_ERROR.to_string()),
        finished_ms: actual.finished_ms,
        ..meta
    }
}

#[test]
fn orphaned_running_marked_failed() {
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create 1");
    create_running(dir.path(), &sample_meta("search-2", "running")).expect("create 2");
    let entries = history_list(dir.path(), "image-1", 50, || live(&["search-2"])).expect("list");
    assert_eq!(
        statuses(&entries),
        vec![("search-1", "failed"), ("search-2", "running")]
    );

    // List again after persistence. Both are live, so no repair is needed and the result holds.
    let stored = history_list(dir.path(), "image-1", 50, || {
        live(&["search-1", "search-2"])
    })
    .expect("relist");
    assert_eq!(statuses(&stored), statuses(&entries));
    let orphan = history_get(dir.path(), "image-1", "search-1")
        .expect("get")
        .expect("present");
    assert!(orphan.finished_ms.is_some());
    assert_eq!(
        orphan,
        orphaned(sample_meta("search-1", "running"), &orphan)
    );
}

#[test]
fn orphaned_running_with_no_live_searches_clears_all() {
    // After restart, the live set is empty and all running rows are orphans.
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create 1");
    create_running(dir.path(), &sample_meta("search-2", "running")).expect("create 2");
    let entries = history_list(dir.path(), "image-1", 50, HashSet::new).expect("list");
    assert_eq!(
        statuses(&entries),
        vec![("search-1", "failed"), ("search-2", "failed")]
    );
}

#[test]
fn search_finishing_during_listing_keeps_its_status() {
    // The row was running when read but finishes and unregisters before the live-set snapshot. It
    // must remain completed.
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create");
    let mut finished = sample_meta("search-1", "success");
    finished.finished_ms = Some(2000);
    let entries = history_list(dir.path(), "image-1", 50, || {
        finish(dir.path(), &finished).expect("finish");
        HashSet::new()
    })
    .expect("list");
    assert_eq!(entries, vec![finished.clone()]);
    let stored = history_get(dir.path(), "image-1", "search-1")
        .expect("get")
        .expect("present");
    assert_eq!(stored, finished);
}

#[test]
fn reads_without_a_store_create_nothing() {
    // An evidence item with no prior search returns empty reads and deletes without creating a
    // database.
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        history_list(dir.path(), "image-1", 50, HashSet::new).expect("list"),
        Vec::new()
    );
    assert_eq!(
        history_get(dir.path(), "image-1", "search-1").expect("get"),
        None
    );
    let empty = page(dir.path(), "image-1", &page_query("search-1")).expect("page");
    assert_eq!((empty.items, empty.total), (Vec::new(), 0));
    assert_eq!(
        export_rows(dir.path(), "image-1", &page_query("search-1"), |_| Ok(())).expect("export"),
        0
    );
    assert!(!delete(dir.path(), "image-1", "search-1").expect("delete"));
    assert!(!dir.path().join(case_paths::EVIDENCE_DIR).exists());
}

#[test]
fn searches_of_different_evidence_do_not_queue() {
    // Each evidence item gets its own search.db. One item's final write lock must not delay
    // another's startup, hit writes, digest updates, finalization, list, paging, or deletion for
    // the 60-second busy timeout.
    let dir = tempfile::tempdir().expect("tempdir");
    let _other = hold_store_write_lock(dir.path(), "image-2");
    let started = std::time::Instant::now();

    let mut meta = sample_meta("search-1", "running");
    create_running(dir.path(), &meta).expect("create running");
    let mut writer = HitWriter::open(dir.path(), "image-1", "search-1").expect("hit writer");
    writer
        .append(&[
            sample_hit(0, "a.txt", "password here"),
            sample_hit(1, "b.txt", "password there"),
        ])
        .expect("append");
    writer
        .set_source_hashes(&[("a.txt".to_string(), "m1".to_string(), "s1".to_string())])
        .expect("hashes");
    drop(writer);
    meta.status = "success".to_string();
    meta.finished_ms = Some(2000);
    finish(dir.path(), &meta).expect("finish");
    let listed = history_list(dir.path(), "image-1", 50, HashSet::new).expect("list");
    let hits = page(dir.path(), "image-1", &page_query("search-1")).expect("page");
    let deleted = delete(dir.path(), "image-1", "search-1").expect("delete");

    let waited = started.elapsed();
    assert!(
        waited < Duration::from_secs(10),
        "search waited {waited:?} for another evidence's search"
    );
    assert_eq!(
        listed,
        vec![GlobalSearchMeta {
            record_count: 2,
            ..meta
        }]
    );
    let mut hashed = sample_hit(0, "a.txt", "password here");
    hashed.md5 = "m1".to_string();
    hashed.sha256 = "s1".to_string();
    assert_eq!(
        (hits.items, hits.total),
        (vec![hashed, sample_hit(1, "b.txt", "password there")], 2)
    );
    assert!(deleted);
}

#[test]
fn finish_writes_every_counter() {
    // The command inserts a running row with zero counts, then fills them from the scan summary at
    // completion.
    let dir = tempfile::tempdir().expect("tempdir");
    let running = GlobalSearchMeta {
        files_total: 0,
        ..sample_meta("search-1", "running")
    };
    create_running(dir.path(), &running).expect("create");
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[sample_hit(0, "a.txt", "x")],
    )
    .expect("append");
    let finished = GlobalSearchMeta {
        status: "success".to_string(),
        finished_ms: Some(2000),
        files_total: 7,
        files_scanned: 6,
        matched_file_count: 1,
        total_matches: 3,
        record_count: 1,
        read_errors: 1,
        truncated: true,
        unindexed: vec!["part:1".into()],
        ..running
    };
    finish(dir.path(), &finished).expect("finish");
    assert_eq!(
        history_get(dir.path(), "image-1", "search-1").expect("get"),
        Some(finished)
    );
}

#[test]
fn finish_drops_hits_written_after_the_task_was_deleted() {
    // Deleting a running search waits only ten seconds for it to stop. A scanner that continues can
    // write more hits after its task row is removed, which finalization must clean up.
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create");
    assert!(delete(dir.path(), "image-1", "search-1").expect("delete"));
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[sample_hit(0, "a.txt", "x")],
    )
    .expect("late hit");
    finish(dir.path(), &sample_meta("search-1", "cancelled")).expect("finish");
    assert_eq!(
        history_get(dir.path(), "image-1", "search-1").expect("get"),
        None
    );
    let remaining = page(dir.path(), "image-1", &page_query("search-1")).expect("page");
    assert_eq!((remaining.items, remaining.total), (Vec::new(), 0));
}

#[test]
fn searches_stay_with_their_evidence() {
    // Search data belongs to its evidence item. Another item's database cannot list, read, or
    // delete it.
    let dir = tempfile::tempdir().expect("tempdir");
    let meta = sample_meta("search-1", "success");
    create_running(dir.path(), &meta).expect("create");
    append_hits(
        dir.path(),
        "image-1",
        "search-1",
        &[sample_hit(0, "a.txt", "x")],
    )
    .expect("append");

    assert_eq!(
        history_list(dir.path(), "image-2", 50, HashSet::new).expect("list"),
        Vec::new()
    );
    assert_eq!(
        history_get(dir.path(), "image-2", "search-1").expect("get"),
        None
    );
    let foreign = page(dir.path(), "image-2", &page_query("search-1")).expect("page");
    assert_eq!((foreign.items, foreign.total), (Vec::new(), 0));
    assert_eq!(
        export_rows(dir.path(), "image-2", &page_query("search-1"), |_| Ok(())).expect("export"),
        0
    );
    assert!(!delete(dir.path(), "image-2", "search-1").expect("delete"));

    assert_eq!(
        history_list(dir.path(), "image-1", 50, HashSet::new).expect("list own"),
        vec![meta]
    );
    let own = page(dir.path(), "image-1", &page_query("search-1")).expect("page own");
    assert_eq!(own.items, vec![sample_hit(0, "a.txt", "x")]);
    assert!(case_paths::evidence_db_path(dir.path(), "image-1", EvidenceDb::Search).is_file());
    assert!(!case_paths::evidence_dir(dir.path(), "image-2").exists());
}

#[test]
fn orphan_fixup_does_not_wait_for_the_write_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create");
    let writer = hold_store_write_lock(dir.path(), "image-1");

    // When a second search holds this evidence item's write lock, show the orphan as interrupted in
    // the returned list and keep polling responsive. Its stored row can stay running until the next
    // repair.
    let started = std::time::Instant::now();
    let entries = history_list(dir.path(), "image-1", 50, HashSet::new).expect("list");
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_secs(10),
        "listing waited {waited:?}"
    );
    assert_eq!(entries.len(), 1);
    assert!(entries[0].finished_ms.is_some());
    assert_eq!(
        entries,
        vec![orphaned(sample_meta("search-1", "running"), &entries[0])]
    );
    let stored = history_get(dir.path(), "image-1", "search-1")
        .expect("get")
        .expect("present");
    assert_eq!(stored, sample_meta("search-1", "running"));

    // When the write lock clears, the next list call persists the repair.
    writer
        .execute_batch("ROLLBACK;")
        .expect("release write lock");
    history_list(dir.path(), "image-1", 50, HashSet::new).expect("relist");
    let stored = history_get(dir.path(), "image-1", "search-1")
        .expect("get")
        .expect("present");
    assert!(stored.finished_ms.is_some());
    assert_eq!(
        stored,
        orphaned(sample_meta("search-1", "running"), &stored)
    );
}

#[test]
fn history_prunes_beyond_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    for index in 0..(HISTORY_MAX_PER_IMAGE + 5) {
        let mut meta = sample_meta(&format!("search-{index}"), "success");
        meta.started_ms = 1000 + index as i64;
        create_running(dir.path(), &meta).expect("create");
        let mut finished = meta.clone();
        finished.finished_ms = Some(finished.started_ms + 1);
        finish(dir.path(), &finished).expect("finish");
    }
    let entries = history_list(dir.path(), "image-1", 100, HashSet::new).expect("list");
    assert_eq!(entries.len(), HISTORY_MAX_PER_IMAGE);
    assert_eq!(
        entries[0].search_id,
        format!("search-{}", HISTORY_MAX_PER_IMAGE + 4)
    );
}

#[test]
fn heal_drops_damaged_searches_old_stores_and_stray_chunks() {
    let dir = tempfile::tempdir().expect("tempdir");
    for search_id in ["search-1", "search-2"] {
        create_running(dir.path(), &sample_meta(search_id, "running")).expect("create");
        append_hits(
            dir.path(),
            "image-1",
            search_id,
            &[sample_hit(0, "a.txt", "x")],
        )
        .expect("hits");
    }
    let directory = case_paths::search_dir(dir.path(), "image-1");
    let conn = open_reader(dir.path(), "image-1")
        .expect("reader")
        .expect("store");
    let damaged = chunks::chunk_records(&conn, "search-1").expect("chunks")[0]
        .file
        .clone();
    drop(conn);
    std::fs::write(directory.join(&damaged), b"not a chunk").expect("damage");
    std::fs::write(directory.join("hits-stray.lch"), b"x").expect("stray");
    heal(dir.path(), "image-1");
    let left: Vec<String> = history_list(dir.path(), "image-1", 50, || live(&["search-2"]))
        .expect("list")
        .into_iter()
        .map(|meta| meta.search_id)
        .collect();
    assert_eq!(left, ["search-2"]);
    assert_eq!(std::fs::read_dir(&directory).expect("dir").count(), 1);
    assert_eq!(
        page(dir.path(), "image-1", &page_query("search-2"))
            .expect("page")
            .total,
        1
    );

    // A store of another schema goes with its chunks.
    let path = case_paths::evidence_db_path(dir.path(), "image-1", EvidenceDb::Search);
    case_paths::remove_database_files(&path).expect("remove");
    let old = Connection::open(&path).expect("old");
    old.execute_batch("PRAGMA application_id = 1279480658; PRAGMA user_version = 1;")
        .expect("old stamp");
    drop(old);
    heal(dir.path(), "image-1");
    assert!(!path.exists());
    assert_eq!(std::fs::read_dir(&directory).expect("dir").count(), 0);
}

#[test]
fn distinct_parse_rejects_unknown() {
    assert_eq!(
        GlobalSearchDistinct::parse(None).expect("none"),
        GlobalSearchDistinct::None
    );
    assert_eq!(
        GlobalSearchDistinct::parse(Some("file")).expect("file"),
        GlobalSearchDistinct::File
    );
    assert_eq!(
        GlobalSearchDistinct::parse(Some("md5")).expect("md5"),
        GlobalSearchDistinct::Md5
    );
    assert_eq!(
        GlobalSearchDistinct::parse(Some("sha256")).expect("sha"),
        GlobalSearchDistinct::Sha256
    );
    assert!(GlobalSearchDistinct::parse(Some("sha1")).is_err());
}
