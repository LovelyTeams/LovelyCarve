//! The query model of the flat file listing ("全显": `deepsearch` in the
//! frontend, `allowAllFiles` in the backend).
//!
//! A flat query is a list request with one more flag: with it set, the
//! subtree below the current node is flattened into its files and paged
//! with `skip` / `limit`, and the source applies the keyword and expression
//! filters, the order and the total.
//!
//! A flat listing has two sources: a volume index and a live walk. This
//! module holds what both share — the filter predicate and the comparator,
//! which define the result — and the assembler that cuts one page out of
//! several windows each sorted by that comparator, so that both sources
//! (and several volumes merged, and deleted directories spliced in live)
//! answer the same query alike. The index states the same filters as column
//! tests (`core::catalog::volume_index`); tests hold the two together.

mod filter;
#[cfg(test)]
use filter::*;
pub use filter::{flat_filter_keeps, node_filter_keeps};

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::core::common::natsort::natural_cmp;
use crate::core::filesystem::tree::fs_tree::{FsNode, FsWalkEntry, NodeKind};

/// 全显分页默认页大小,供滚动预取。
pub const FLAT_PAGE_DEFAULT_SIZE: usize = 100;

/// The largest page of a flat listing, the page cap of the index queries.
/// The frontend fills in deep jumps with large pages (2000); the backend
/// still caps them here.
pub const FLAT_PAGE_MAX_SIZE: usize = 5_000;

/// The safety cap of one live walk, 5,000,000 rows: it keeps a walk through
/// the loops of a damaged filesystem from growing without end, and equals
/// the entry cap of an index walk (a volume that can be indexed in full can
/// be listed live in full).
pub const FLAT_WALK_SAFETY_CAP: usize = 5_000_000;

/// 全显视图只铺文件(datatype=file):目录导航交给左侧树,平铺结果不含
/// 目录行;符号链接按文件对待(带指向目标的文件记录)。
fn is_flat_kind(node: &FsNode) -> bool {
    matches!(node.kind, NodeKind::File | NodeKind::Symlink)
}

/// 列排序键。与前端表格列一一对应;默认(无排序键)按「类型,名称」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlatSortKey {
    Kind,
    Name,
    Ext,
    Size,
    Created,
    Accessed,
    Modified,
    Link,
    Inode,
    Path,
    Deleted,
}

impl FlatSortKey {
    /// 前端列 key → 排序键。派生列(MD5/标签/识别类型等)的数据住在独立
    /// 存档里,三条数据源无法统一排序,不接受。
    pub fn from_column(column: &str) -> Option<Self> {
        match column {
            "kind" => Some(Self::Kind),
            "name" => Some(Self::Name),
            "ext" => Some(Self::Ext),
            "size" => Some(Self::Size),
            "created" => Some(Self::Created),
            "accessed" => Some(Self::Accessed),
            "modified" => Some(Self::Modified),
            "link" => Some(Self::Link),
            "inode" => Some(Self::Inode),
            "path" => Some(Self::Path),
            "deleted" => Some(Self::Deleted),
            _ => None,
        }
    }
}

/// 一次全显查询的排序说明。`desc` 只作用于主键;nid 恒升序兜底,保证分页
/// 翻页时同一行的位置确定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FlatSort {
    pub key: Option<FlatSortKey>,
    pub desc: bool,
}

impl FlatSort {
    /// 比较两条全显行。要求双方路径同源(同为「相对当前节点」的路径)。
    pub fn compare(&self, left: &FsWalkEntry, right: &FsWalkEntry) -> Ordering {
        let key = match self.key {
            // 无排序键:默认「类型, 名称」(Type, Name),不反转。
            None => kind_str(&left.node)
                .cmp(kind_str(&right.node))
                .then_with(|| natural_cmp(&left.node.name, &right.node.name)),
            Some(key) => compare_by_key(key, left, right),
        };
        let key = if self.desc && self.key.is_some() {
            key.reverse()
        } else {
            key
        };
        key.then_with(|| left.node.id.cmp(&right.node.id))
    }
}

/// The name of a node kind, as indexes and queries spell it. The names sort
/// in the order of the kinds: `dir`, `file`, `symlink`, `unallocated`.
pub(crate) fn kind_name(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Dir => "dir",
        NodeKind::File => "file",
        NodeKind::Symlink => "symlink",
        NodeKind::Unallocated => "unallocated",
    }
}

fn kind_str(node: &FsNode) -> &'static str {
    kind_name(node.kind)
}

fn compare_by_key(key: FlatSortKey, left: &FsWalkEntry, right: &FsWalkEntry) -> Ordering {
    match key {
        FlatSortKey::Kind => kind_str(&left.node).cmp(kind_str(&right.node)),
        FlatSortKey::Name => natural_cmp(&left.node.name, &right.node.name),
        FlatSortKey::Ext => flat_ext_of(&left.node).cmp(&flat_ext_of(&right.node)),
        FlatSortKey::Size => left.node.size.cmp(&right.node.size),
        FlatSortKey::Created => {
            raw_timestamp(created_of(&left.node)).cmp(&raw_timestamp(created_of(&right.node)))
        }
        FlatSortKey::Accessed => raw_timestamp(left.node.timestamps.accessed.as_deref())
            .cmp(&raw_timestamp(right.node.timestamps.accessed.as_deref())),
        FlatSortKey::Modified => raw_timestamp(left.node.timestamps.modified.as_deref())
            .cmp(&raw_timestamp(right.node.timestamps.modified.as_deref())),
        FlatSortKey::Link => left
            .node
            .link_target
            .as_deref()
            .unwrap_or_default()
            .cmp(right.node.link_target.as_deref().unwrap_or_default()),
        FlatSortKey::Inode => left.node.inode.cmp(&right.node.inode),
        FlatSortKey::Path => left.path.cmp(&right.path),
        FlatSortKey::Deleted => left.node.deleted.cmp(&right.node.deleted),
    }
}

fn created_of(node: &FsNode) -> Option<&str> {
    node.timestamps
        .created
        .as_deref()
        .or(node.timestamps.birth.as_deref())
}

/// The timestamp a sort compares: a missing one and an empty one both come
/// first; any other compares as the string the walk spelled (the frontend's
/// `sortValueOf` sorts by that string too).
fn raw_timestamp(value: Option<&str>) -> Option<&str> {
    value.filter(|v| !v.is_empty())
}

/// 大小过滤的结构化形态:字节数 `mod divisor = remainder`(找扇区对齐文件
/// 的取证用法)。`divisor = 0` 视为未设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlatSizeMod {
    pub divisor: u64,
    pub remainder: u64,
}

/// 单个时间列的区间过滤。边界是前端显示口径的 `YYYY-MM-DD HH:MM:SS`
/// (UTC——后端时间戳字符串本就是 UTC,显示层不做时区换算);两端均含,
/// 单端可缺。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlatTimeRange {
    pub from: Option<String>,
    pub to: Option<String>,
}

impl FlatTimeRange {
    fn is_effective(&self) -> bool {
        self.from.as_deref().is_some_and(|v| !v.is_empty())
            || self.to.as_deref().is_some_and(|v| !v.is_empty())
    }
}

/// 全显的服务端表达式过滤。字段与前端漏斗一一对应;由前端把各列
/// 漏斗的结构化状态(而非 UI 字符串)序列化进来,后端不解析展示格式。
///
/// 名称/路径语义与逐级浏览的客户端过滤一致:名称支持 `*`/`?` 通配(无
/// 通配符即子串);路径以 `/` 开头为锚定前缀,否则子串——但锚定的基准是
/// **当前节点的相对路径**(全显行本就携带相对路径)。`extensions` 与
/// `other_category_exts` 表达文件类别条:前者是所选类别扩展名的并集,
/// 后者在「其他」类别被选中时给出全部已映射扩展名(补集 + 无扩展名归
/// 「其他」)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct FlatFileFilter {
    /// 关键词命中名称或路径(小写副本 `name_low` /
    /// `full_path_low` 的 contains 语义)。
    pub keyword: Option<String>,
    pub name_query: Option<String>,
    pub path_query: Option<String>,
    pub ext_query: Option<String>,
    pub kind_query: Option<String>,
    pub link_query: Option<String>,
    pub inode_query: Option<String>,
    pub deleted: Option<bool>,
    pub size_ge: Option<u64>,
    pub size_le: Option<u64>,
    pub size_mod: Option<FlatSizeMod>,
    pub time_created: Option<FlatTimeRange>,
    pub time_accessed: Option<FlatTimeRange>,
    pub time_modified: Option<FlatTimeRange>,
    pub extensions: Vec<String>,
    pub other_category_exts: Vec<String>,
}

impl FlatFileFilter {
    /// 归一化:小写化匹配串、去空值、剔除非法整除参数,让谓词与 SQL 两
    /// 侧都只面对干净输入。
    pub fn normalized(self) -> Self {
        let lowercase_needle = |value: Option<String>| {
            value
                .map(|v| v.trim().to_lowercase())
                .filter(|v| !v.is_empty())
        };
        Self {
            keyword: lowercase_needle(self.keyword),
            name_query: self.name_query.and_then(|value| {
                let value = if value.contains(['*', '?']) {
                    value.to_lowercase()
                } else {
                    value.trim().to_lowercase()
                };
                (!value.is_empty()).then_some(value)
            }),
            path_query: lowercase_needle(self.path_query),
            ext_query: lowercase_needle(self.ext_query),
            kind_query: lowercase_needle(self.kind_query),
            link_query: lowercase_needle(self.link_query),
            inode_query: lowercase_needle(self.inode_query),
            deleted: self.deleted,
            size_ge: self.size_ge,
            size_le: self.size_le,
            size_mod: self
                .size_mod
                .filter(|m| m.divisor > 0 && m.remainder < m.divisor),
            time_created: self.time_created.filter(FlatTimeRange::is_effective),
            time_accessed: self.time_accessed.filter(FlatTimeRange::is_effective),
            time_modified: self.time_modified.filter(FlatTimeRange::is_effective),
            extensions: self
                .extensions
                .into_iter()
                .map(|e| e.trim().trim_start_matches('.').to_lowercase())
                .filter(|e| !e.is_empty())
                .collect(),
            other_category_exts: self
                .other_category_exts
                .into_iter()
                .map(|e| e.trim().trim_start_matches('.').to_lowercase())
                .filter(|e| !e.is_empty())
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// 全显一页的返回:`items` 是该页行(路径相对查询起点),`total` 是过滤后
/// 的总命中数,`truncated`
/// 仅在实时遍历撞上安全阀时置位。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsFlatPage {
    pub items: Vec<FsWalkEntry>,
    pub total: u64,
    pub truncated: bool,
}

/// Cuts one page out of several windows, each sorted by `sort`. Every source
/// gives its first `skip + limit` rows of the order (a single index with
/// nothing to splice answers the page itself and needs no assembler); the
/// assembler merges the windows, skips `skip`, takes `limit`, and adds up the
/// sources' totals.
///
/// Why that is enough: a row among the first `skip + limit` of the merged
/// order has no higher a place within its own source (rows of other sources
/// only push it back), so the first `skip + limit` rows of every source cover
/// the first `skip + limit` rows of the merge.
#[derive(Debug)]
pub struct FlatPageAssembler {
    sort: FlatSort,
    skip: usize,
    limit: usize,
    rows: Vec<FsWalkEntry>,
    total: u64,
    truncated: bool,
}

impl FlatPageAssembler {
    pub fn new(sort: FlatSort, skip: usize, limit: usize) -> Self {
        Self {
            sort,
            skip,
            limit,
            rows: Vec::new(),
            total: 0,
            truncated: false,
        }
    }

    /// 追加一个来源的有序窗口。`total` 是该来源过滤后的总数(不是窗口行数)。
    pub fn add_sorted_source(
        &mut self,
        rows: impl IntoIterator<Item = FsWalkEntry>,
        total: u64,
        truncated: bool,
    ) {
        self.rows.extend(rows);
        self.total += total;
        self.truncated |= truncated;
    }

    pub fn finish(mut self) -> FsFlatPage {
        let sort = self.sort;
        // 稳定排序:完全同键(跨卷 nid 撞名)时保持来源追加序,翻页确定。
        self.rows.sort_by(|left, right| sort.compare(left, right));
        let start = self.skip.min(self.rows.len());
        let end = start.saturating_add(self.limit).min(self.rows.len());
        let items: Vec<FsWalkEntry> = self.rows.drain(start..end).collect();
        FsFlatPage {
            items,
            total: self.total,
            truncated: self.truncated,
        }
    }
}

/// A node's extension, as the frontend's `extOf` and the index define it: a
/// directory, a hidden file that starts with its only dot and a name that
/// ends in a dot have none (the empty string); any other name has what
/// follows its last dot, in lowercase.
pub fn flat_ext_of(node: &FsNode) -> String {
    if node.kind == NodeKind::Dir {
        return String::new();
    }
    let Some((_, extension)) = node.name.rsplit_once('.') else {
        return String::new();
    };
    if extension.is_empty() {
        return String::new();
    }
    if node.name.starts_with('.') && !node.name[1..].contains('.') {
        return String::new();
    }
    extension.to_lowercase()
}

/// Node id prefixes of the virtual unallocated spans. The type filter labels
/// them on their own, whatever their node kind.
pub(crate) const UNALLOCATED_SPAN_ID_PREFIXES: [&str; 2] = ["diskgap:", "unalloc:"];

/// Chinese and English type-filter labels of a virtual unallocated span.
pub(crate) const UNALLOCATED_SPAN_LABELS: (&str, &str) = ("未分配空间", "unallocated space");

/// Chinese and English type-filter labels of a node kind.
pub(crate) fn kind_labels(kind: NodeKind) -> (&'static str, &'static str) {
    match kind {
        NodeKind::Dir => ("目录", "folder"),
        NodeKind::File => ("文件", "file"),
        NodeKind::Symlink => ("符号链接", "symbolic link"),
        NodeKind::Unallocated => ("未分配", "unallocated"),
    }
}

/// Chinese and English type-filter labels, including virtual unallocated spans.
fn kind_filter_labels(node: &FsNode) -> (&'static str, &'static str) {
    if UNALLOCATED_SPAN_ID_PREFIXES
        .iter()
        .any(|prefix| node.id.starts_with(prefix))
    {
        return UNALLOCATED_SPAN_LABELS;
    }
    kind_labels(node.kind)
}

#[cfg(test)]
mod tests;
