//! Docker's containerd image store (the default for new Docker Engine 29+
//! installs).
//!
//! With it, container layers are not overlay2 graph-driver layers but
//! snapshots of containerd's overlayfs snapshotter. Its bbolt metadata
//! (`io.containerd.snapshotter.v1.overlayfs/metadata.db`, bucket
//! `v1/snapshots`) names every snapshot `<namespace>/<sequence>/<key>` and
//! records its numeric `id` (a uvarint) and the key of its parent. Docker keys
//! a container's writable snapshot by the container id; its parent is the
//! `<id>-init` layer, whose parents are the image layers down to the bottom
//! one. Snapshot `<id>` keeps its files in `snapshots/<id>/fs`.

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, bail, ensure, Result};

use crate::core::common::error::Failure;
use crate::core::filesystem::docker::bolt::{uvarint, BoltDb, Value};
use crate::core::filesystem::docker::ext4_directory::Ext4Directory;
use crate::core::filesystem::volumes::ext4::Ext4Volume;

/// The snapshotter directory below a containerd root.
pub(in crate::core) const OVERLAYFS_SNAPSHOTTER: &str = "io.containerd.snapshotter.v1.overlayfs";
const METADATA_LIMIT: u64 = 256 * 1024 * 1024;
/// `snapshots.Kind`: 1 view, 2 active, 3 committed.
const ACTIVE: u8 = 2;
/// Docker allows 125 image layers; anything far beyond is a damaged chain.
const MAX_CHAIN: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    id: u64,
    kind: u8,
    parent: Option<String>,
}

/// The overlayfs snapshotter of one containerd root.
pub(in crate::core) struct SnapshotStore {
    /// Inode of the snapshotter's `snapshots` directory.
    snapshots_inode: u64,
    snapshots: HashMap<String, Snapshot>,
}

impl SnapshotStore {
    /// Read the snapshotter directory at `snapshotter_inode`; `None` when it
    /// has no metadata or no `snapshots` directory.
    pub(in crate::core) fn read(
        volume: &Ext4Volume,
        snapshotter_inode: u64,
    ) -> Result<Option<Self>> {
        let directory = Ext4Directory::read(volume, snapshotter_inode)?;
        let Some(snapshots_inode) = directory.directory(volume, "snapshots") else {
            return Ok(None);
        };
        let Some(metadata_inode) = directory
            .node(volume, "metadata.db")
            .and_then(|node| node.inode)
        else {
            return Ok(None);
        };
        let metadata = volume.read_inode(metadata_inode)?;
        ensure!(
            metadata.size <= METADATA_LIMIT,
            Failure::resource_limit(format!(
                "containerd snapshot metadata exceeds {METADATA_LIMIT} bytes"
            ))
        );
        let bytes = volume.read_inode_data(&metadata, usize::try_from(metadata.size)?)?;
        Ok(Some(Self {
            snapshots_inode,
            snapshots: parse_snapshots(&bytes)?,
        }))
    }

    pub(in crate::core) fn snapshots_inode(&self) -> u64 {
        self.snapshots_inode
    }

    /// Snapshot ids of the container's layers, bottom first: the image
    /// layers, the init layer and the writable layer. `None` when this store
    /// holds no writable snapshot for the container.
    pub(in crate::core) fn container_layers(&self, container_id: &str) -> Result<Option<Vec<u64>>> {
        let mut writable = self.snapshots.iter().filter(|(key, snapshot)| {
            snapshot.kind == ACTIVE && key.splitn(3, '/').nth(2) == Some(container_id)
        });
        let Some((key, _)) = writable.next() else {
            return Ok(None);
        };
        ensure!(
            writable.next().is_none(),
            Failure::corrupt(format!(
                "containerd holds several writable snapshots for container {container_id}"
            ))
        );
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        let mut current = Some(key.as_str());
        while let Some(key) = current {
            ensure!(
                visited.insert(key) && chain.len() < MAX_CHAIN,
                Failure::corrupt(format!(
                    "containerd snapshot chain of container {container_id} loops or is too long"
                ))
            );
            let snapshot = self.snapshots.get(key).ok_or_else(|| {
                anyhow!(Failure::not_found(format!(
                    "containerd snapshot not found: {key}"
                )))
            })?;
            chain.push(snapshot.id);
            current = snapshot.parent.as_deref();
        }
        chain.reverse();
        Ok(Some(chain))
    }
}

fn parse_snapshots(bytes: &[u8]) -> Result<HashMap<String, Snapshot>> {
    let db = BoltDb::open(bytes)?;
    let Some(bucket) = db
        .root()
        .bucket(b"v1")?
        .map(|v1| v1.bucket(b"snapshots"))
        .transpose()?
        .flatten()
    else {
        bail!(Failure::corrupt(
            "containerd snapshot metadata has no v1/snapshots bucket"
        ));
    };
    let mut snapshots = HashMap::new();
    for entry in bucket.entries()? {
        let Value::Bucket(fields) = entry.value else {
            continue;
        };
        let key = text(entry.key, "snapshot key")?;
        let mut id = None;
        let mut kind = 0;
        let mut parent = None;
        for field in fields.entries()? {
            let Value::Data(value) = field.value else {
                continue;
            };
            match field.key {
                b"id" => id = Some(uvarint(value)?),
                b"kind" => kind = value.first().copied().unwrap_or(0),
                b"parent" => parent = Some(text(value, "snapshot parent")?),
                _ => {}
            }
        }
        let id = id.ok_or_else(|| {
            anyhow!(Failure::corrupt(format!(
                "containerd snapshot {key} has no id"
            )))
        })?;
        snapshots.insert(key, Snapshot { id, kind, parent });
    }
    Ok(snapshots)
}

fn text(bytes: &[u8], what: &str) -> Result<String> {
    String::from_utf8(bytes.to_vec())
        .map_err(|_| anyhow!(Failure::corrupt(format!("containerd {what} is not UTF-8"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::filesystem::docker::bolt::tests::{data, Item, Tree, Writer};

    const CONTAINER: &str = "da35abb2d36d42252393e581d408adae9dd966d3d953ee0659d48c17112438b5";

    /// Go's `binary.PutUvarint`.
    fn uvarint_bytes(mut value: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value >= 0x80 {
            bytes.push((value as u8) | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    }

    fn snapshot(id: u64, kind: u8, parent: Option<&str>) -> Item {
        let mut fields = vec![("id", data(&uvarint_bytes(id))), ("kind", data(&[kind]))];
        if let Some(parent) = parent {
            fields.push(("parent", data(parent.as_bytes())));
        }
        Item::Bucket(Tree::inline(fields))
    }

    fn metadata(snapshots: Vec<(&str, Item)>) -> Vec<u8> {
        let v1 = Tree::inline(vec![("snapshots", Item::Bucket(Tree::paged(snapshots, 2)))]);
        let root = Tree::paged(vec![("v1", Item::Bucket(v1))], 2);
        Writer::new(4096).finish([&root, &root], [2, 1])
    }

    fn store(bytes: &[u8]) -> SnapshotStore {
        SnapshotStore {
            snapshots_inode: 11,
            snapshots: parse_snapshots(bytes).unwrap(),
        }
    }

    #[test]
    fn container_chain_runs_from_the_image_base_to_the_writable_layer() {
        let init = format!("moby/1033/{CONTAINER}-init");
        let writable = format!("moby/1034/{CONTAINER}");
        let bytes = metadata(vec![
            ("moby/29/sha256:base", snapshot(29, 3, None)),
            (
                "moby/149/sha256:middle",
                snapshot(149, 3, Some("moby/29/sha256:base")),
            ),
            (
                init.as_str(),
                snapshot(100, 3, Some("moby/149/sha256:middle")),
            ),
            (writable.as_str(), snapshot(101, 2, Some(&init))),
            (
                "moby/1039/xjq3o1gh84w22u1dvbdvgxkoo",
                snapshot(102, 2, Some(&init)),
            ),
        ]);
        let store = store(&bytes);
        assert_eq!(
            store.container_layers(CONTAINER).unwrap(),
            Some(vec![29, 149, 100, 101])
        );
        assert_eq!(store.container_layers("unknown").unwrap(), None);
        // The init layer is committed, never a container's writable layer.
        assert_eq!(
            store
                .container_layers(&format!("{CONTAINER}-init"))
                .unwrap(),
            None
        );
        assert_eq!(store.snapshots_inode(), 11);
    }

    #[test]
    fn broken_chains_are_errors() {
        let looping = metadata(vec![
            ("moby/1/a", snapshot(1, 3, Some("moby/2/b"))),
            ("moby/2/b", snapshot(2, 3, Some("moby/1/a"))),
            ("moby/3/container", snapshot(3, 2, Some("moby/1/a"))),
        ]);
        assert!(store(&looping).container_layers("container").is_err());

        let dangling = metadata(vec![(
            "moby/3/container",
            snapshot(3, 2, Some("moby/9/gone")),
        )]);
        assert!(store(&dangling).container_layers("container").is_err());

        let twice = metadata(vec![
            ("moby/3/container", snapshot(3, 2, None)),
            ("k8s.io/4/container", snapshot(4, 2, None)),
        ]);
        assert!(store(&twice).container_layers("container").is_err());
    }

    #[test]
    fn metadata_without_snapshots_or_ids_is_rejected() {
        let root = Tree::paged(vec![("v1", Item::Bucket(Tree::inline(vec![])))], 2);
        let empty = Writer::new(4096).finish([&root, &root], [1, 0]);
        assert!(parse_snapshots(&empty).is_err());
        let without_id = metadata(vec![(
            "moby/1/container",
            Item::Bucket(Tree::inline(vec![("kind", data(&[2]))])),
        )]);
        assert!(parse_snapshots(&without_id).is_err());
    }
}
