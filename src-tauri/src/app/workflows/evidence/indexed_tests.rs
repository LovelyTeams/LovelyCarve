use super::*;
use crate::core::catalog::snapshot::volume_snapshot::SnapshotEntry;
use crate::core::catalog::volume_index::IndexSource;
use crate::core::evidence::image::{ImageFormat, INDEX_ONLY_READ_ERROR};
use crate::core::filesystem::tree::fs_tree;

#[tokio::test]
async fn offline_case_publishes_stable_runtime_and_serves_indexed_pages_and_filters(
) -> anyhow::Result<()> {
    use crate::commands::filesystem::filesystem_snapshot_index::{
        case_index_targets, IndexCoverage,
    };
    use crate::core::casework::case::test_support::{case_with_evidence, publish_volume};
    use crate::core::catalog::{
        directory_query::DirectoryQuery, snapshot::volume_snapshot::SnapshotEntry,
    };
    let directory = tempfile::tempdir()?;
    let mut case = case_with_evidence(directory.path(), "saved-image");
    let node = FsNode {
        id: "ntfs:0:42".into(),
        name: "saved.txt".into(),
        parent_id: Some("part:0".into()),
        kind: NodeKind::File,
        size: 12,
        deleted: false,
        inode: Some(42),
        timestamps: Mactb::default(),
        link_target: None,
        has_snapshot: false,
    };
    publish_volume(
        &mut case,
        "saved-image",
        "part:0",
        "2026-10-11T00:00:00Z",
        &[SnapshotEntry {
            parent: "part:0".into(),
            node: node.clone(),
            path: "/saved.txt".into(),
        }],
    );
    let state = AppState::new();
    *state.active_case.lock().await = Some(case);
    let image = open_indexed_evidence(&state, "saved-image", "/evidence/saved-image.E01")
        .await
        .expect("restore indexed runtime")
        .ok_or_else(|| anyhow::anyhow!("expected offline runtime"))?;
    assert!(Arc::ptr_eq(
        &image,
        state
            .images
            .lock()
            .await
            .get("saved-image")
            .expect("published runtime")
    ));
    let targets = {
        let active = state.active_case.lock().await;
        case_index_targets(
            active.as_ref().expect("active case"),
            &image,
            "saved-image",
            IndexCoverage::Any,
        )
    };
    assert_eq!(targets.len(), 1);
    let mut query = DirectoryQuery::default();
    query.filter.extensions = vec!["txt".into()];
    let index = targets[0].open()?;
    let page =
        volume_index::indexed_page(&index, "part:0", &query, None, 1)?.expect("indexed page");
    assert_eq!(
        (page.items[0].id.as_str(), page.total, page.next_cursor),
        (node.id.as_str(), Some(1), None)
    );
    query.filter.size_ge = Some(100);
    assert!(
        volume_index::indexed_page(&index, "part:0", &query, None, 1)?
            .expect("filtered page")
            .items
            .is_empty()
    );
    assert!(
        open_indexed_evidence(&state, "saved-image", "/evidence/other.E01")
            .await
            .expect("resolve other evidence path")
            .is_none()
    );
    state.active_case.lock().await.take();
    assert!(
        open_indexed_evidence(&state, "saved-image", "/evidence/saved-image.E01")
            .await
            .expect("resolve a closed case")
            .is_none()
    );
    Ok(())
}

/// A published one-file volume: its record, and its index file in `directory`.
fn fixture(directory: &std::path::Path) -> anyhow::Result<(EvidenceRef, VolumeRecord, PathBuf)> {
    let path = directory.join("index.lcx");
    let record = VolumeRecord {
        image_id: "saved-image".into(),
        volume_key: "part:0".into(),
        vol_id: 0,
        source_size: 4096,
        fingerprint: "saved-fingerprint".into(),
        index_file: "index.lcx".into(),
        built_at: "2026-10-11T00:00:00Z".into(),
        entry_count: 1,
        truncated: false,
    };
    let node = FsNode {
        id: "ntfs:0:42".into(),
        name: "saved.txt".into(),
        parent_id: Some("part:0".into()),
        kind: NodeKind::File,
        size: 12,
        deleted: false,
        inode: Some(42),
        timestamps: Mactb::default(),
        link_target: None,
        has_snapshot: false,
    };
    let built = volume_index::index_entries(
        [SnapshotEntry {
            parent: "part:0".into(),
            node,
            path: "/saved.txt".into(),
        }],
        &IndexSource {
            image_id: &record.image_id,
            volume_key: &record.volume_key,
            vol_id: record.vol_id,
            built_at: &record.built_at,
            fingerprint: &record.fingerprint,
            truncated: record.truncated,
        },
        record.source_size,
    )?;
    volume_index::write_verified(&built, &path)?;
    let evidence = EvidenceRef {
        image_id: record.image_id.clone(),
        path: directory.join("missing.E01").display().to_string(),
        source_format: ImageFormat::Ewf,
        size_bytes: 4096,
        added_at: record.built_at.clone(),
        platform: None,
        manual_platform: None,
        evidence_type: None,
        parent_image_id: None,
    };
    Ok((evidence, record, path))
}

#[test]
fn offline_indexes_restore_saved_identity_and_directory_without_source_bytes() -> anyhow::Result<()>
{
    let directory = tempfile::tempdir()?;
    let (evidence, record, index) = fixture(directory.path())?;
    let session = restore_indexed_session(evidence.clone(), &[(record, index.clone())])?
        .ok_or_else(|| anyhow::anyhow!("expected offline session"))?;
    let session = Arc::new(session);
    assert_eq!(
        (
            session.info().id,
            session.info().source_format,
            session.info().size_bytes,
            session.info().index_only,
            session.info().sector_size
        ),
        (evidence.image_id, ImageFormat::Ewf, 4096, true, 0)
    );
    assert_eq!(
        fs_tree::children_for_image(&session, "root")?
            .iter()
            .map(|node| node.id.as_str())
            .collect::<Vec<_>>(),
        vec!["part:0"]
    );
    let opened = volume_index::open(&index)?;
    let indexed = volume_index::children(&opened, "part:0")?
        .ok_or_else(|| anyhow::anyhow!("expected indexed children"))?;
    assert_eq!(
        indexed
            .iter()
            .map(|node| (node.id.as_str(), node.name.as_str(), node.size))
            .collect::<Vec<_>>(),
        vec![("ntfs:0:42", "saved.txt", 12)]
    );
    assert!(fs_tree::children_for_image(&session, "unindexed-directory").is_err());
    for (offset, length) in [(0, 1), (4096, 0), (8192, 16)] {
        assert_eq!(
            session
                .read_range(offset, length)
                .expect_err("offline read must fail")
                .to_string(),
            INDEX_ONLY_READ_ERROR
        );
    }
    assert!(session.validate_source_file_stable().is_err());
    assert!(fs_tree::read_file_limited(&session, "ntfs:0:42", 12).is_err());
    assert!(fs_tree::stream_file_chunks(&session, "ntfs:0:42", 1024, |_| Ok(())).is_err());
    let existing = directory.path().join("existing.txt");
    std::fs::write(&existing, b"preserve existing content")?;
    let cancel = tokio_util::sync::CancellationToken::new();
    assert!(fs_tree::export_file(&session, "ntfs:0:42", &existing, &cancel).is_err());
    assert_eq!(std::fs::read(&existing)?, b"preserve existing content");
    let output_directory = directory.path().join("exported");
    let output_zip = directory.path().join("exported.zip");
    assert!(fs_tree::export_dir(&session, "root", &output_directory, &cancel, &|_, _| {}).is_err());
    assert!(fs_tree::export_dir_zip(&session, "root", &output_zip, &cancel, &|_, _| {}).is_err());
    assert!(!output_directory.exists());
    assert!(!output_zip.exists());
    Ok(())
}

#[test]
fn offline_indexes_reject_stale_mismatched_missing_and_corrupt_publications() -> anyhow::Result<()>
{
    let directory = tempfile::tempdir()?;
    let (evidence, record, index) = fixture(directory.path())?;
    verified_index(&record, &index)?;
    for changed in [
        VolumeRecord {
            image_id: "different".into(),
            ..record.clone()
        },
        VolumeRecord {
            fingerprint: "different".into(),
            ..record.clone()
        },
        // The index of another walk of the same volume.
        VolumeRecord {
            built_at: "2026-10-12T00:00:00Z".into(),
            ..record.clone()
        },
        VolumeRecord {
            entry_count: 2,
            ..record.clone()
        },
    ] {
        assert!(verified_index(&changed, &index).is_err());
        assert!(restore_indexed_session(evidence.clone(), &[(changed, index.clone())])?.is_none());
    }
    let missing = directory.path().join("absent.lcx");
    assert!(
        restore_indexed_session(evidence.clone(), &[(record.clone(), missing.clone())])?.is_none()
    );
    assert!(!missing.exists());
    let corrupt = directory.path().join("corrupt.lcx");
    std::fs::write(&corrupt, b"not a volume index")?;
    assert!(restore_indexed_session(evidence.clone(), &[(record.clone(), corrupt)])?.is_none());

    // One changed byte of a name: the header still says the right volume and
    // the file still opens, but the section no longer matches its checksum.
    let mut bytes = std::fs::read(&index)?;
    let name = bytes
        .windows(9)
        .position(|window| window == b"saved.txt")
        .ok_or_else(|| anyhow::anyhow!("the name is stored as text"))?;
    bytes[name] = b'S';
    let damaged = directory.path().join("damaged.lcx");
    std::fs::write(&damaged, bytes)?;
    volume_index::open(&damaged)?;
    let error = verified_index(&record, &damaged).expect_err("a damaged section is refused");
    assert!(
        format!("{error:#}").contains("verify volume index"),
        "{error:#}"
    );
    assert!(restore_indexed_session(evidence.clone(), &[(record, damaged)])?.is_none());
    assert!(restore_indexed_session(evidence, &[])?.is_none());
    Ok(())
}
