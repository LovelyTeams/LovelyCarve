use super::*;
use crate::core::filesystem::docker::host_docker;

#[test]
fn filesystem_projections_are_scoped_to_session_and_full_source_identity() {
    let source = tempfile::NamedTempFile::new().expect("source");
    std::fs::write(source.path(), vec![0; 4096]).expect("write");
    let image = Arc::new(DiskImage::open(source.path()).expect("open"));
    let session = Arc::new(EvidenceSession::from(Arc::clone(&image)));
    let fresh_session = EvidenceSession::from(Arc::clone(&image));
    let snapshot = Arc::new(NtfsDeletedSnapshot::default());
    let projection = Arc::downgrade(&snapshot);
    session.install_ntfs_deleted_snapshot(NtfsSource::Partition(1), Arc::clone(&snapshot));
    assert!(Arc::ptr_eq(
        &session
            .ntfs_deleted_snapshot(NtfsSource::Partition(1))
            .expect("cached"),
        &snapshot
    ));
    assert!(session
        .ntfs_deleted_snapshot(NtfsSource::Lvm {
            part_id: 1,
            lv_index: 0
        })
        .is_none());
    assert!(fresh_session
        .ntfs_deleted_snapshot(NtfsSource::Partition(1))
        .is_none());
    assert!(host_docker::catalog(&session).is_none());
    assert!(matches!(session.host_docker.get(), Some(None)));
    assert!(fresh_session.host_docker.get().is_none());
    drop(snapshot);
    drop(session);
    assert!(projection.upgrade().is_none());
    assert!(Arc::ptr_eq(fresh_session.disk_image(), &image));
}
