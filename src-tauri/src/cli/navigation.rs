//! ID ancestry from current indexes, with live directory pages before indexing.
use std::{collections::HashSet, sync::Arc};

use super::{browsing, exec::Exec, CliError};
use crate::{
    commands::filesystem::filesystem_snapshot_index::{index_targets, IndexCoverage},
    core::{
        catalog::filedb::{filedb_file, filedb_query},
        common::ids::ImageId,
        filesystem::{
            evidence_session::EvidenceSession,
            tree::path_resolution::{case_rule, CaseRule},
        },
    },
    task_manager::{TaskKind, TaskOutcome},
};

pub(super) async fn locate_node(
    exec: &Exec,
    image_id: &ImageId,
    node_id: &str,
) -> Result<Vec<(String, String)>, CliError> {
    let task = exec.state.tasks.register(
        exec.task_id("node locate"),
        TaskKind::FlatList,
        Some(image_id.clone()),
    );
    let cancellation = task.token();
    let located = async {
        let _permit = exec
            .state
            .tasks
            .acquire_resources(&task)
            .await
            .map_err(crate::app::error::AppError::from)
            .map_err(super::command_error)?;
        let image = exec.image(image_id).await?;
        let targets = index_targets(&exec.state, &image, image_id, IndexCoverage::Any).await;
        let target = node_id.to_owned();
        let indexed = tokio::task::spawn_blocking(move || {
            for index in targets {
                let connection = filedb_file::open_reader(&index.index)?;
                let mut parent = target.clone();
                let mut chain = Vec::new();
                let mut visited = HashSet::new();
                while let Some(row) = filedb_query::node_row(&connection, &parent)? {
                    anyhow::ensure!(visited.insert(row.nid.clone()), "节点索引父链存在循环");
                    anyhow::ensure!(chain.len() < 1024, "节点索引父链过深");
                    chain.push((row.name, row.nid));
                    parent = row.pid;
                }
                if !chain.is_empty() {
                    chain.reverse();
                    return Ok(Some((parent, chain)));
                }
            }
            anyhow::Ok(None)
        })
        .await
        .map_err(super::internal_error)??;
        let mut page = |parent: String, cursor, limit| exec.page(image_id, parent, cursor, limit);
        match indexed {
            Some((parent, chain)) => {
                let mut location = browsing::locate_id(&parent, &cancellation, &mut page).await?;
                location.extend(chain);
                Ok(location)
            }
            None => browsing::locate_id(node_id, &cancellation, &mut page).await,
        }
    }
    .await;
    task.finish(match &located {
        Ok(_) => TaskOutcome::Succeeded,
        Err(_) if cancellation.is_cancelled() => TaskOutcome::Cancelled,
        Err(error) => TaskOutcome::Failed {
            error: error.message.clone(),
        },
    });
    located
}

/// Whether names in the directory `parent` ignore case, by the
/// [`case_rule`] the Python reader shares. An APFS directory reads its
/// volume superblock, so the rule runs off the async workers.
pub(super) async fn case_insensitive(
    image: Arc<EvidenceSession>,
    parent: String,
) -> Result<bool, CliError> {
    tokio::task::spawn_blocking(move || case_rule(&image, &parent))
        .await
        .map_err(super::internal_error)?
        .map(|rule| rule == CaseRule::Insensitive)
        .map_err(CliError::from)
}
