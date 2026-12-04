//! `index export`: every row of a volume's index into a new file, one JSON
//! object per line. A row is the node as `ls --json` shows it, with the
//! address it is read by (`path`) and the node whose listing shows it
//! (`listedUnder`); times stay as the index holds them. The file appears only
//! once the export is complete, and never replaces an existing one.

use std::{
    collections::HashMap,
    io::{BufWriter, Write as _},
    ops::ControlFlow,
    path::Path,
};

use anyhow::Context as _;
use serde_json::{json, Value};

use super::{index_address, volume_key, IndexExportArgs};
use crate::{
    cli::{
        browsing::LastLink,
        cmd::browse::{address_from_root_path, root_ids, volume_address},
        exec::Exec,
        unreadable::Unreadable,
        wire::Camel,
        CliError, Output,
    },
    commands::filesystem::filesystem_snapshot_index::{index_targets, IndexCoverage},
    core::{
        catalog::volume_index::{self, IndexedNode, VolumeIndex},
        filesystem::fs_all::ROOT_VOLUME_KEY,
    },
};

/// How the paths of an index become addresses.
enum Addresses {
    /// A volume: the address of its root, then the path.
    Volume(String),
    /// A folder or an archive: the evidence, then the path with its first
    /// level written as the root entry's ID.
    Root {
        alias: String,
        ids: HashMap<String, String>,
    },
}

impl Addresses {
    fn of(&self, path: &str) -> String {
        match self {
            Self::Volume(root) => format!("{root}{path}"),
            Self::Root { alias, ids } => address_from_root_path(alias, ids, path),
        }
    }
}

/// What an export wrote.
#[derive(Debug, PartialEq, Eq)]
struct Written {
    rows: u64,
    bytes: u64,
}

pub async fn export(exec: &Exec, args: IndexExportArgs) -> Result<Output, CliError> {
    let destination = args.output.as_path().to_path_buf();
    if destination.exists() {
        return Err(CliError::new(
            "alreadyExists",
            format!(
                "{} 已存在：导出从不覆盖已有文件，什么也没有写入；请换一个新的输出路径",
                args.output.text()
            ),
        ));
    }
    let target = exec.target(&args.volume, LastLink::Follow).await?;
    let key = volume_key(exec, &target).await?;
    let image_id = target.image_id().clone();
    let alias = target.evidence.alias.clone();
    let address = index_address(&alias, &key);
    let image = exec.image(&image_id).await?;
    let Some(indexed) = index_targets(&exec.state, &image, &image_id, IndexCoverage::Any)
        .await
        .into_iter()
        .find(|indexed| indexed.volume_key.as_str() == &*key)
    else {
        return Err(CliError::new(
            "indexUnavailable",
            format!("{address} 没有可用的卷索引：用 index build {address} 构建；index ls 查看状态"),
        ));
    };
    let addresses = if &*key == ROOT_VOLUME_KEY {
        Addresses::Root {
            ids: root_ids(exec, &image_id).await?,
            alias: alias.clone(),
        }
    } else {
        Addresses::Volume(volume_address(exec, &alias, &image_id, &key).await)
    };
    let (written, said, unreadable) = tokio::task::spawn_blocking(move || {
        let index = indexed.open()?;
        let unreadable = volume_index::unreadable(&index, None)?;
        let written = write_rows(&index, &destination, &addresses)?;
        anyhow::Ok((written, volume_index::meta(&index), unreadable))
    })
    .await
    .map_err(crate::cli::internal_error)??;
    let mut value = json!({
        "address": address,
        "evidence": alias,
        "volumeKey": key,
        "output": args.output.text(),
        "count": written.rows,
        "bytes": written.bytes,
        "builtAt": said.built_at,
        "truncated": said.truncated,
    });
    let mut missing = Unreadable::default();
    missing.add_indexed(&alias, &unreadable.into_iter().collect());
    missing.insert_into(&mut value);
    Ok(Output::json(value))
}

/// One row as a line of the export.
fn row_value(row: &IndexedNode<'_>, addresses: &Addresses) -> anyhow::Result<Value> {
    let mut value = serde_json::to_value(Camel(&row.node)).context("serialize index row")?;
    if let Some(fields) = value.as_object_mut() {
        fields.insert("path".into(), json!(addresses.of(row.path)));
        fields.insert("listedUnder".into(), json!(row.parent));
    }
    Ok(value)
}

/// Writes every row of `index` to the new file `destination`, in index order
/// (a directory, then everything below it). The rows go to a temporary file
/// beside the destination, which takes its name only when all of them are
/// written; an existing file is never replaced.
fn write_rows(
    index: &VolumeIndex,
    destination: &Path,
    addresses: &Addresses,
) -> anyhow::Result<Written> {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("create a file in {}", parent.display()))?;
    let mut rows = 0u64;
    {
        let mut writer = BufWriter::new(file.as_file_mut());
        let complete = volume_index::visit_nodes(index, &mut |row| {
            serde_json::to_writer(&mut writer, &row_value(&row, addresses)?)
                .context("write index row")?;
            writer.write_all(b"\n").context("write index row")?;
            rows += 1;
            Ok(ControlFlow::Continue(()))
        })?;
        anyhow::ensure!(
            complete == ControlFlow::Continue(()),
            "the index export stopped early"
        );
        writer.flush().context("write index rows")?;
    }
    file.as_file().sync_all().context("flush index rows")?;
    let bytes = file
        .as_file()
        .metadata()
        .context("size of the index export")?
        .len();
    file.persist_noclobber(destination)
        .map_err(|error| anyhow::Error::new(error.error))
        .with_context(|| format!("save {}", destination.display()))?;
    Ok(Written { rows, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::catalog::volume_index::{
        index_entries,
        test_support::{entry, source},
    };
    use crate::core::filesystem::tree::fs_tree::NodeKind;

    fn index() -> VolumeIndex {
        let mut link = entry("dir-b", "link-d", "d", NodeKind::Symlink, "/b/d");
        link.node.link_target = Some("/a".into());
        link.node.timestamps.modified = Some("2024-05-06T07:08:09.120+08:00".into());
        let mut gone = entry(
            "dir-b",
            "file-c",
            "c 文件.txt",
            NodeKind::File,
            "/b/c 文件.txt",
        );
        gone.node.deleted = true;
        index_entries(
            [
                entry("part:0", "dir-b", "b", NodeKind::Dir, "/b"),
                entry("part:0", "file-a", "a", NodeKind::File, "/a"),
                gone,
                link,
            ],
            &source("part:0"),
            1024,
        )
        .expect("lay out")
        .into_index()
        .expect("open")
    }

    fn lines(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .expect("read export")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"))
            .collect()
    }

    #[test]
    fn every_row_is_one_line_with_its_address() {
        let directory = tempfile::tempdir().expect("tempdir");
        let output = directory.path().join("index.jsonl");
        let written = write_rows(
            &index(),
            &output,
            &Addresses::Volume("/ev/part:0".to_owned()),
        )
        .expect("export");
        assert_eq!(
            written,
            Written {
                rows: 4,
                bytes: std::fs::metadata(&output).expect("metadata").len(),
            }
        );
        let rows = lines(&output);
        // Index order: a directory before the rows below it, names in
        // natural order.
        assert_eq!(
            rows.iter()
                .map(|row| (
                    row["path"].as_str().expect("path"),
                    row["listedUnder"].as_str().expect("listed under"),
                ))
                .collect::<Vec<_>>(),
            vec![
                ("/ev/part:0/a", "part:0"),
                ("/ev/part:0/b", "part:0"),
                ("/ev/part:0/b/c 文件.txt", "dir-b"),
                ("/ev/part:0/b/d", "dir-b"),
            ]
        );
        assert_eq!(
            rows[3],
            json!({
                "id": "link-d",
                "name": "d",
                "parentId": null,
                "kind": "symlink",
                "size": 123,
                "deleted": false,
                "inode": 42,
                "timestamps": {
                    "modified": "2024-05-06T07:08:09.120+08:00",
                    "accessed": null,
                    "created": null,
                    "mftChanged": null,
                    "birth": null,
                },
                "linkTarget": "/a",
                "hasSnapshot": false,
                "path": "/ev/part:0/b/d",
                "listedUnder": "dir-b",
            })
        );
        assert_eq!(rows[2]["deleted"], json!(true));
        // Nothing but the export is left in the directory.
        assert_eq!(
            std::fs::read_dir(directory.path()).expect("list").count(),
            1
        );
    }

    #[test]
    fn a_logical_source_addresses_its_first_level_by_id() {
        let directory = tempfile::tempdir().expect("tempdir");
        let output = directory.path().join("index.jsonl");
        let index = index_entries(
            [
                entry("root", "folder:", "data", NodeKind::Dir, "/data"),
                entry("folder:", "file-a", "a", NodeKind::File, "/data/a"),
            ],
            &source("root"),
            1024,
        )
        .expect("lay out")
        .into_index()
        .expect("open");
        let addresses = Addresses::Root {
            alias: "ev".to_owned(),
            ids: [("data".to_owned(), "folder:".to_owned())].into(),
        };
        write_rows(&index, &output, &addresses).expect("export");
        assert_eq!(
            lines(&output)
                .iter()
                .map(|row| row["path"].clone())
                .collect::<Vec<_>>(),
            vec![json!("/ev/folder:"), json!("/ev/folder:/a")]
        );
    }

    #[test]
    fn an_existing_file_is_never_replaced() {
        let directory = tempfile::tempdir().expect("tempdir");
        let output = directory.path().join("index.jsonl");
        std::fs::write(&output, b"kept").expect("write");
        let error = write_rows(
            &index(),
            &output,
            &Addresses::Volume("/ev/part:0".to_owned()),
        )
        .expect_err("refused");
        assert!(format!("{error:#}").contains("save"), "{error:#}");
        assert_eq!(std::fs::read(&output).expect("read"), b"kept");
        assert_eq!(
            std::fs::read_dir(directory.path()).expect("list").count(),
            1
        );
    }
}
