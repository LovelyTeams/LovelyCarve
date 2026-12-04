//! Directories a walk could not read, as the browsing commands answer for
//! them once the volume is indexed.

use std::sync::Arc;

use super::{fs_children, fs_children_page};
use crate::app::error::AppError;
use crate::commands::filesystem::filesystem_flat::fs_flat_page;
use crate::core::casework::case::test_support::{case_with_evidence, publish_walk};
use crate::core::catalog::directory_query::DirectoryQuery;
use crate::core::catalog::flat_query::FsFlatPage;
use crate::core::evidence::image::{DiskImage, ImageFormat};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{self, FsNode, Mactb, NodeKind};
use crate::core::filesystem::volumes::exfat::test_support::{
    damaged_volume, evidence, repaired_volume, volume_without_root,
};
use crate::host::State;
use crate::state::AppState;

const IMAGE: &str = "image-1";

/// A case holding the index of the volume in `bytes`, and that volume open.
async fn indexed(bytes: &[u8]) -> ([tempfile::TempDir; 2], AppState, Arc<EvidenceSession>) {
    let (image_dir, image) = evidence(bytes);
    let case_dir = tempfile::tempdir().expect("tempdir");
    let mut case = case_with_evidence(case_dir.path(), IMAGE);
    publish_walk(&mut case, IMAGE, &image, "part:0");
    let state = AppState::new();
    *state.active_case.lock().await = Some(case);
    open(&state, Arc::clone(&image)).await;
    ([image_dir, case_dir], state, image)
}

async fn open(state: &AppState, image: Arc<EvidenceSession>) {
    state.images.lock().await.insert(IMAGE.into(), image);
}

/// The names `parent` lists, by each command that lists a directory.
async fn listings(state: &AppState, parent: &str) -> Vec<Result<Vec<String>, String>> {
    fn names(nodes: Result<Vec<FsNode>, AppError>) -> Result<Vec<String>, String> {
        nodes
            .map(|nodes| nodes.into_iter().map(|node| node.name).collect())
            .map_err(|error| error.message)
    }
    let mut answers = vec![names(
        fs_children(State::new(state), IMAGE.into(), parent.into()).await,
    )];
    for query in [None, Some(DirectoryQuery::default())] {
        let page = fs_children_page(
            State::new(state),
            IMAGE.into(),
            parent.into(),
            None,
            None,
            query,
        )
        .await;
        answers.push(names(page.map(|page| page.items)));
    }
    answers
}

async fn flat(state: &AppState, parent: &str) -> Result<FsFlatPage, AppError> {
    fs_flat_page(
        State::new(state),
        IMAGE.into(),
        parent.into(),
        true,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
}

fn broken() -> String {
    format!("exfat:part:0:{}", hex::encode("/broken"))
}

#[tokio::test]
async fn an_unreadable_directory_is_read_again_when_it_is_opened() {
    let (_directories, state, image) = indexed(&damaged_volume()).await;
    let reported = fs_tree::children_for_image(&image, &broken())
        .map_err(AppError::from)
        .expect_err("unreadable")
        .message;
    assert!(reported.contains("broken"), "{reported}");
    for listing in listings(&state, &broken()).await {
        assert_eq!(listing, Err(reported.clone()));
    }
    assert_eq!(
        flat(&state, &broken()).await.expect_err("flat").message,
        reported
    );
    // Everything below the volume is listed, and says what it lacks.
    let page = flat(&state, "part:0").await.expect("flat page");
    let files: Vec<&str> = page
        .items
        .iter()
        .map(|row| row.path.as_str())
        .filter(|path| !path.contains('$'))
        .collect();
    assert_eq!(files, ["/fine/inner.txt", "/kept.txt"]);
    assert_eq!(page.unreadable.count, 1);
    assert_eq!(page.unreadable.directories[0].path, "/broken");

    let (_repaired_dir, repaired) = evidence(&repaired_volume());
    open(&state, repaired).await;
    for listing in listings(&state, &broken()).await {
        assert_eq!(listing, Ok(vec!["found.txt".to_owned()]));
    }
    assert_eq!(flat(&state, &broken()).await.expect("flat page").total, 1);
}

#[tokio::test]
async fn an_unreadable_top_level_is_not_an_empty_volume() {
    let (_directories, state, _image) = indexed(&volume_without_root()).await;
    for listing in listings(&state, "part:0").await {
        assert!(listing.is_err(), "{listing:?}");
    }
    assert!(flat(&state, "part:0").await.is_err());
    // The evidence as a whole still lists, without that volume's files.
    let page = flat(&state, "").await.expect("flat page");
    assert_eq!((page.total, page.unreadable.count), (0, 1));
    assert_eq!(page.unreadable.directories[0].node_id, "part:0");
}

#[tokio::test]
async fn without_the_source_the_recorded_error_stands() {
    let (_directories, state, _image) = indexed(&damaged_volume()).await;
    let volume = FsNode {
        id: "part:0".into(),
        name: "part:0".into(),
        parent_id: None,
        kind: NodeKind::Dir,
        size: 0,
        deleted: false,
        inode: None,
        timestamps: Mactb::default(),
        link_target: None,
        has_snapshot: false,
    };
    let offline = DiskImage::from_index_metadata(IMAGE, "absent.img".into(), ImageFormat::Raw, 1)
        .expect("offline evidence");
    open(
        &state,
        Arc::new(EvidenceSession::from_indexed_image(offline, vec![volume])),
    )
    .await;
    for listing in listings(&state, &broken()).await {
        let error = listing.expect_err("unreadable");
        assert!(error.starts_with("建立索引时读不出此目录："), "{error}");
        assert!(error.contains("broken"), "{error}");
    }
    let error = flat(&state, &broken()).await.expect_err("flat").message;
    assert!(error.starts_with("建立索引时读不出此目录："), "{error}");
    assert_eq!(
        listings(&state, "part:0").await[0].as_ref().map(Vec::len),
        Ok(4)
    );
}
