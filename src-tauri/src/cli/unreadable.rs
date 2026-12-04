//! What a result lacks because live directories could not be read: how many,
//! and the first of them by the address each is read by. One read from the
//! volume indexes also names the volumes without a complete index. A result
//! that covers everything carries none of these fields.
use std::collections::HashMap;

use serde_json::{json, Value};

use super::{
    cmd::{
        browse::{address_from_root_path, root_ids},
        tasks::index_address,
    },
    exec::Exec,
    output, render,
    workspace::Target,
    CliError,
};
use crate::core::{
    casework::case_ledger_volumes::IndexGaps,
    filesystem::tree::unreadable::{UnreadableDirectories, UnreadableDirectory},
};

/// Addresses for the paths a walk reports below the directory it starts at.
pub struct WalkPaths {
    alias: String,
    start: String,
    /// Set for a walk from the evidence root, whose first level addresses
    /// write as IDs.
    root_ids: Option<HashMap<String, String>>,
}

impl WalkPaths {
    pub async fn below(exec: &Exec, start: &Target) -> Result<Self, CliError> {
        let root_ids = if start.location.is_empty() {
            Some(root_ids(exec, start.image_id()).await?)
        } else {
            None
        };
        Ok(Self {
            alias: start.evidence.alias.clone(),
            start: start.address(),
            root_ids,
        })
    }

    /// The address of `path`: `/…`, or empty for the start itself.
    pub fn address(&self, path: &str) -> String {
        match &self.root_ids {
            Some(ids) => address_from_root_path(&self.alias, ids, path),
            None => format!("{}{path}", self.start),
        }
    }
}

/// The live directories, and the volumes, a result lacks.
#[derive(Default)]
pub struct Unreadable {
    count: u64,
    directories: Vec<Value>,
    unindexed: Vec<String>,
}

impl Unreadable {
    fn add(
        &mut self,
        found: &UnreadableDirectories,
        address: impl Fn(&UnreadableDirectory) -> String,
    ) {
        self.count += found.count;
        self.directories.extend(
            found
                .directories
                .iter()
                .map(|directory| json!({ "path": address(directory), "error": directory.error })),
        );
    }

    /// Adds those a walk had to leave out.
    pub fn add_walked(&mut self, paths: &WalkPaths, found: &UnreadableDirectories) {
        self.add(found, |directory| paths.address(&directory.path));
    }

    /// Adds those the volume indexes of the evidence `alias` lack. Evidence
    /// need not be open for that.
    pub fn add_indexed(&mut self, alias: &str, found: &UnreadableDirectories) {
        self.add(found, |directory| {
            // A directory whose own record could not be read has no path.
            if directory.path.is_empty() && directory.node_id != directory.volume_key {
                format!("/{alias}/@{}", directory.node_id)
            } else {
                let volume = index_address(alias, &directory.volume_key);
                format!("{volume}{}", directory.path)
            }
        });
    }

    /// Adds what a read over the volume indexes of the evidence `alias` lacks.
    pub fn add_gaps(&mut self, alias: &str, gaps: &IndexGaps) {
        self.add_indexed(alias, &gaps.unreadable);
        let volumes = gaps.unindexed.iter();
        self.unindexed
            .extend(volumes.map(|volume| index_address(alias, volume)));
    }

    /// Writes the fields into a result or a row that lacks something.
    pub fn insert_into(self, result: &mut Value) {
        if self.count > 0 {
            result["unreadableDirCount"] = json!(self.count);
            result["unreadableDirs"] = json!(self.directories);
        }
        if !self.unindexed.is_empty() {
            result["unindexed"] = json!(self.unindexed);
        }
    }
}

/// The directories the rows of a list lack, as a table that follows it.
pub fn render_rows(rows: &[Value]) -> String {
    let directories: Vec<Value> = rows
        .iter()
        .filter_map(|row| row["unreadableDirs"].as_array())
        .flatten()
        .cloned()
        .collect();
    if directories.is_empty() {
        return String::new();
    }
    let count: u64 = rows
        .iter()
        .filter_map(|row| row["unreadableDirCount"].as_u64())
        .sum();
    let mut out = format!(
        "\n{}",
        render::table(&directories, &[("读不出的目录", "path"), ("错误", "error")])
    );
    let unnamed = count.saturating_sub(directories.len() as u64);
    if unnamed > 0 {
        out.push_str(&output::paint(
            output::Role::Muted,
            &format!("… 另有 {unnamed} 个读不出的目录\n"),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::filesystem::tree::unreadable::UnreadableDirectory;

    fn found(volume_key: &str, path: &str, node_id: &str) -> UnreadableDirectories {
        UnreadableDirectories::from_iter([UnreadableDirectory {
            volume_key: volume_key.into(),
            path: path.into(),
            node_id: node_id.into(),
            error: "no clusters".into(),
        }])
    }

    #[test]
    fn an_index_names_directories_below_its_volume() {
        for (volume_key, path, node_id, address) in [
            ("part:0", "/a/b", "dir-b", "/ev/part:0/a/b"),
            ("part:0", "", "part:0", "/ev/part:0"),
            ("part:0", "", "ntfs:part:0:42", "/ev/@ntfs:part:0:42"),
            ("root", "/data/b", "dir-b", "/ev/data/b"),
        ] {
            let mut missing = Unreadable::default();
            missing.add_indexed("ev", &found(volume_key, path, node_id));
            let mut result = json!({});
            missing.insert_into(&mut result);
            assert_eq!(result["unreadableDirs"][0]["path"], address);
        }
    }

    #[test]
    fn a_walk_names_directories_below_its_start() {
        let below = WalkPaths {
            alias: "ev".into(),
            start: "/ev/part:0/home".into(),
            root_ids: None,
        };
        assert_eq!(below.address(""), "/ev/part:0/home");
        let mut missing = Unreadable::default();
        missing.add_walked(&below, &found("", "/a/b", "dir-b"));
        let mut result = json!({ "total": 4 });
        missing.insert_into(&mut result);
        assert_eq!(
            result,
            json!({
                "total": 4,
                "unreadableDirCount": 1,
                "unreadableDirs": [{"path": "/ev/part:0/home/a/b", "error": "no clusters"}],
            })
        );
        // From the evidence root the first level is written as its ID.
        let root = WalkPaths {
            alias: "ev".into(),
            start: "/ev".into(),
            root_ids: Some([("a".to_owned(), "part:0".to_owned())].into()),
        };
        assert_eq!(root.address("/a/b"), "/ev/part:0/b");
        assert_eq!(root.address(""), "/ev");
    }

    #[test]
    fn a_complete_result_is_left_as_it_is() {
        let mut result = json!({ "total": 4 });
        Unreadable::default().insert_into(&mut result);
        assert_eq!(result, json!({ "total": 4 }));
        assert_eq!(render_rows(&[result]), "");
    }

    #[test]
    fn rows_are_followed_by_the_directories_they_lack() {
        let row = json!({
            "unreadableDirCount": 30,
            "unreadableDirs": [{"path": "/ev/part:0/a", "error": "no clusters"}],
        });
        assert_eq!(
            render_rows(&[json!({}), row]),
            "\n读不出的目录  错误\n/ev/part:0/a  no clusters\n… 另有 29 个读不出的目录\n"
        );
    }
}
