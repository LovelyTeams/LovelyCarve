//! Shell navigation, path resolution and bounded walks over the shared
//! index-first directory pages.
use std::{
    collections::{HashSet, VecDeque},
    future::Future,
};

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::CliError;
pub use crate::core::filesystem::tree::path_resolution::LastLink;
pub(super) use crate::core::filesystem::tree::path_resolution::{display_path, volume_root};
use crate::{
    commands::filesystem::filesystem_page::FsNodePage,
    core::filesystem::tree::{
        fs_tree::{FsNode, NodeKind},
        path_resolution::{CaseRule, FollowedLink, PathError, PathResolution, MAX_LINKS},
        unreadable::{UnreadableDirectories, UnreadableDirectory},
    },
};

const PAGE_SIZE: usize = 500;

/// A node a walk found, with its path below the start.
#[derive(Debug, Serialize)]
pub struct Entry {
    pub path: String,
    pub node: FsNode,
}

/// What a bounded walk found.
#[derive(Debug, Default)]
pub struct Walked {
    pub entries: Vec<Entry>,
    /// The walk stopped at its depth or entry limit.
    pub truncated: bool,
    /// The live directories it could not list.
    pub unreadable: UnreadableDirectories,
}

pub(super) async fn node<F, Fut>(
    location: &[(String, String)],
    page: &mut F,
) -> Result<Option<FsNode>, CliError>
where
    F: FnMut(String, Option<String>, usize) -> Fut,
    Fut: Future<Output = Result<FsNodePage, CliError>>,
{
    let Some((_, target)) = location.last() else {
        return Ok(None);
    };
    let parent = location
        .iter()
        .rev()
        .nth(1)
        .map(|(_, id)| id.as_str())
        .unwrap_or("");
    let mut cursor = None;
    loop {
        let result = page(parent.to_owned(), cursor, PAGE_SIZE).await?;
        if let Some(node) = result.items.into_iter().find(|node| node.id == *target) {
            return Ok(Some(node));
        }
        cursor = result.next_cursor;
        if cursor.is_none() {
            return Err(CliError::invalid("目标节点已不在当前目录中"));
        }
    }
}

/// Resolve `path` from `current` to the names and IDs leading to its node,
/// by the rules of [`PathResolution`] shared with the Python reader: exact
/// names first, a unique case-insensitive match on a volume that folds case,
/// and symbolic links followed as Linux follows them, within the volume that
/// holds each link.
pub(super) async fn resolve<F, Fut, C, CFut>(
    current: &[(String, String)],
    path: &str,
    last_link: LastLink,
    page: &mut F,
    mut case_insensitive: C,
) -> Result<Vec<(String, String)>, CliError>
where
    F: FnMut(String, Option<String>, usize) -> Fut,
    Fut: Future<Output = Result<FsNodePage, CliError>>,
    C: FnMut(String) -> CFut,
    CFut: Future<Output = Result<bool, CliError>>,
{
    let mut resolution = PathResolution::new(current, path, last_link);
    while let Some(mut lookup) = resolution.next_lookup() {
        let parent = lookup.parent().to_owned();
        let listed = async {
            let mut cursor = None;
            loop {
                let result = page(parent.clone(), cursor, PAGE_SIZE).await?;
                if result.truncated {
                    return Err(CliError::invalid("目录列表不完整，无法可靠解析路径"));
                }
                for node in result.items {
                    lookup.offer(node);
                }
                cursor = result.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            Ok(
                if lookup.needs_case_rule() && case_insensitive(parent.clone()).await? {
                    CaseRule::Insensitive
                } else {
                    CaseRule::Sensitive
                },
            )
        }
        .await;
        let case = listed.map_err(|error| while_following(error, resolution.following()))?;
        resolution.enter(lookup, case).map_err(path_error)?;
    }
    Ok(resolution.finish().location)
}

/// A lookup that failed while a symbolic link was being followed names the
/// link.
fn while_following(mut error: CliError, link: Option<&FollowedLink>) -> CliError {
    if let Some(link) = link {
        error.message.push_str(&format!(
            "（跟随符号链接 {} → {} 时）",
            display_path(&link.location),
            link.target
        ));
    }
    error
}

/// A path that does not resolve, with the commands that help.
fn path_error(error: PathError) -> CliError {
    match error {
        PathError::NotFound {
            parent,
            name,
            following,
        } => {
            let mut error = CliError::new(
                "notFound",
                format!(
                    "{} 下找不到「{name}」；用 ls 查看名称",
                    display_path(&parent)
                ),
            );
            // The caller names the parent by its address.
            error.details = Some(serde_json::json!({"missing": name, "parent": parent}));
            while_following(error, following.as_ref())
        }
        PathError::Ambiguous {
            folded, following, ..
        } => while_following(
            CliError::invalid(if folded {
                "忽略大小写后节点不唯一：改用 /<别名>/@<节点ID> 指定（ls -l 显示节点 ID）"
            } else {
                "同名节点不唯一：改用 /<别名>/@<节点ID> 指定（ls -l 显示节点 ID）"
            }),
            following.as_ref(),
        ),
        PathError::TooManyLinks { path } => CliError::invalid(format!(
            "解析 {path} 时跟随了超过 {MAX_LINKS} 个符号链接，链接可能成环"
        )),
        PathError::MissingTarget { link } => CliError::invalid(format!(
            "无法跟随符号链接 {}：卷中没有读到链接目标；用 stat 查看该节点",
            display_path(&link)
        )),
        PathError::WindowsTarget { link, target } => CliError::invalid(format!(
            "不跟随指向 Windows 路径的符号链接 {} → {target}；请在盘符对应的卷中定位目标",
            display_path(&link)
        )),
    }
}

/// Locate an unindexed ID through directory pages, preserving duplicate names.
/// Partition-qualified IDs only search their own partition. Bounds and read
/// failures are reported, rather than returning a partial ancestor chain.
pub(super) async fn locate_id<F, Fut>(
    target: &str,
    cancellation: &CancellationToken,
    page: &mut F,
) -> Result<Vec<(String, String)>, CliError>
where
    F: FnMut(String, Option<String>, usize) -> Fut,
    Fut: Future<Output = Result<FsNodePage, CliError>>,
{
    if target.is_empty() || target == "root" {
        return Ok(Vec::new());
    }
    let parts = target.split(':').collect::<Vec<_>>();
    let partition = parts
        .windows(2)
        .find(|pair| pair[0] == "part")
        .map(|pair| format!("part:{}", pair[1]));
    let mut queue = VecDeque::from([Vec::<(String, String)>::new()]);
    let mut visited = HashSet::new();
    let mut examined = 0usize;
    let mut failure = None;
    while let Some(location) = queue.pop_front() {
        let parent = location.last().map_or("", |(_, id)| id.as_str());
        if !visited.insert(parent.to_owned()) {
            continue;
        }
        let mut cursor = None;
        loop {
            if cancellation.is_cancelled() {
                return Err(CliError::new("cancelled", "节点查找已取消"));
            }
            if examined >= 1_000_000 || location.len() >= 128 {
                return Err(CliError::invalid(
                    "按节点 ID 查找达到目录遍历上限；请等待卷索引完成后重试",
                ));
            }
            let result = match page(parent.to_owned(), cursor, PAGE_SIZE).await {
                Ok(result) => result,
                Err(error) => {
                    failure.get_or_insert(error);
                    break;
                }
            };
            if result.truncated {
                return Err(CliError::invalid("目录列表不完整，无法可靠定位节点 ID"));
            }
            for node in result.items {
                examined += 1;
                let found = node.id == target;
                if found || node.kind == NodeKind::Dir {
                    if !found
                        && location.is_empty()
                        && partition.as_ref().is_some_and(|id| *id != node.id)
                    {
                        continue;
                    }
                    let mut child = location.clone();
                    child.push((node.name, node.id));
                    if found {
                        return Ok(child);
                    }
                    queue.push_back(child);
                }
            }
            cursor = result.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    Err(failure.unwrap_or_else(|| CliError::invalid(format!("找不到节点 ID：{target}"))))
}

/// A directory on a walk's way.
struct Waiting {
    id: String,
    path: String,
    depth: u32,
    /// Neither the directory nor one above it is deleted.
    live: bool,
}

/// Everything below the directory `start`, down to `max_depth` levels and at
/// most `limit` entries. A directory on the way that cannot be listed does not
/// end the walk.
pub(super) async fn walk<F, Fut>(
    start: &str,
    max_depth: u32,
    limit: usize,
    filter: Option<&str>,
    cancellation: &CancellationToken,
    page: &mut F,
) -> Result<Walked, CliError>
where
    F: FnMut(String, Option<String>, usize) -> Fut,
    Fut: Future<Output = Result<FsNodePage, CliError>>,
{
    let mut walked = Walked::default();
    let mut visited = HashSet::new();
    let mut queue = vec![Waiting {
        id: start.to_owned(),
        path: String::new(),
        depth: 0,
        live: true,
    }];
    let mut examined = 0usize;
    while let Some(parent) = queue.pop() {
        if !visited.insert(parent.id.clone()) {
            continue;
        }
        let mut cursor = None;
        let mut directories = Vec::new();
        loop {
            if cancellation.is_cancelled() {
                return Err(CliError::invalid("目录查询已取消"));
            }
            if examined >= limit {
                walked.truncated = true;
                return Ok(walked);
            }
            let page_size = PAGE_SIZE.min(limit - examined);
            let result = match page(parent.id.clone(), cursor, page_size).await {
                Ok(result) => result,
                Err(error) if parent.depth == 0 => return Err(error),
                Err(error) => {
                    // What is left of a deleted directory often cannot be
                    // listed.
                    if parent.live {
                        walked.unreadable.push(UnreadableDirectory {
                            volume_key: String::new(),
                            path: parent.path.clone(),
                            node_id: parent.id.clone(),
                            error: error.message,
                        });
                    }
                    break;
                }
            };
            walked.truncated |= result.truncated;
            for node in result.items {
                examined += 1;
                let path = format!("{}/{}", parent.path, node.name);
                if node.kind == NodeKind::Dir {
                    if parent.depth + 1 < max_depth {
                        directories.push(Waiting {
                            id: node.id.clone(),
                            path: path.clone(),
                            depth: parent.depth + 1,
                            live: parent.live && !node.deleted,
                        });
                    } else if max_depth > 1 {
                        walked.truncated = true;
                    }
                }
                if filter.is_none_or(|filter| node.name.to_lowercase().contains(filter)) {
                    walked.entries.push(Entry { path, node });
                }
            }
            cursor = result.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        queue.extend(directories.into_iter().rev());
    }
    Ok(walked)
}

#[cfg(test)]
#[path = "browsing_tests.rs"]
mod tests;
