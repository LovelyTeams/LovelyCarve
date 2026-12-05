//! Where an evidence item keeps the data of an iOS device.
//!
//! iOS mounts its data volume at `/private/var`, and everything worth analyzing
//! lies below it. Extractions show it in different places, so the system view of
//! an iOS device mounts it where iOS has it and analyzers know one layout:
//!
//! | Evidence | System volume | Data volume |
//! | --- | --- | --- |
//! | full file system | `/` | `/private/var` |
//! | split extraction, APFS container, two partitions | a directory or volume | another one |
//! | data only | none | `/private/var`, or the data volume itself |
//! | local backup | none | one directory per domain |

use std::{io::Cursor, sync::Arc};

use super::{
    os_detect::{DetectedOs, OsFamily, OsFingerprint},
    os_detect_adapters::{apfs_roots, Fingerprint, MAX_NESTED_SYSTEM_ROOTS},
    systems::SystemMount,
};
use crate::core::{
    evidence::partitions::PartitionKind,
    filesystem::{
        evidence_session::EvidenceSession,
        fs_all::{directory_root, FsEntry, ROOT_VOLUME_KEY},
        tree::fs_tree::{self, FsNode, NodeKind},
    },
};

/// Where iOS mounts its data volume.
const DATA_PATH: &str = "private/var";
/// Directories of the data volume. Two of them tell it from any other directory
/// with a `mobile`, the user's home, in it.
const DATA_DIRECTORIES: [&str; 8] = [
    "mobile/Containers",
    "mobile/Library",
    "mobile/Media",
    "containers",
    "installd",
    "Keychains",
    "preferences",
    "wireless",
];
/// Names the installed build, relative to the data volume.
const BUILD_INFO: &str = "installd/Library/MobileInstallation/LastBuildInfo.plist";
const BUILD_INFO_LIMIT: usize = 64 * 1024;
/// What the extraction tool read from the keychain, beside the volumes.
const KEYCHAIN_DUMP: &str = "extra/KeychainDump";

/// A directory or volume holding the data volume of an iOS device.
struct DataVolume {
    /// Volume key.
    root: String,
    /// The directory iOS has at `/private/var`.
    data: Place,
    /// The directory it was found below, when it is at its path there: the
    /// root of the device's file system.
    system: Option<Place>,
}

/// A directory and its path inside its volume.
#[derive(Clone)]
struct Place {
    node: String,
    path: String,
}

/// The iOS data of one evidence item, to be taken by the systems it belongs to.
pub(super) struct IosData {
    volumes: Vec<DataVolume>,
    keychain: Option<Place>,
}

/// An iOS system without a system volume.
pub(super) struct IosSystem {
    pub detected: DetectedOs,
    /// Volume key.
    pub root: String,
    /// The system's place inside that volume.
    pub place: String,
    pub mounts: Vec<SystemMount>,
}

impl IosData {
    pub fn find<'a>(
        image: &Arc<EvidenceSession>,
        entries: impl IntoIterator<Item = &'a FsEntry>,
    ) -> Self {
        Self {
            volumes: entries
                .into_iter()
                .flat_map(|entry| data_volumes(image, entry))
                .collect(),
            keychain: keychain_dump(image),
        }
    }

    /// Mounts what belongs to the iOS system rooted at `node`.
    pub fn mount(&mut self, node: &str, mounts: &mut Vec<SystemMount>) {
        self.mount_data(node, mounts);
        mount_keychain(self.keychain.as_ref(), mounts);
    }

    fn mount_data(&mut self, node: &str, mounts: &mut Vec<SystemMount>) {
        let own = |volume: &DataVolume| {
            volume
                .system
                .as_ref()
                .is_some_and(|system| system.node == node)
        };
        // Data at its path below the system's root shows there already.
        if let Some(index) = self.volumes.iter().position(own) {
            self.volumes.remove(index);
            return;
        }
        let bare = |volume: &DataVolume| volume.system.is_none();
        if let Some(index) = self.volumes.iter().position(bare) {
            let volume = self.volumes.remove(index);
            mounts.push(mount(DATA_PATH, &volume.root, volume.data, "data"));
        }
    }

    /// The data volumes no system took, each a system of its own, and the local
    /// backup the evidence may be.
    pub fn into_systems(self, image: &Arc<EvidenceSession>) -> Vec<IosSystem> {
        let keychain = self.keychain;
        let mut systems: Vec<IosSystem> = self
            .volumes
            .into_iter()
            .map(|volume| {
                let detected = installed_build(image, &volume.data);
                let root = volume.root;
                let (place, mut mounts) = match volume.system {
                    Some(system) => (system.path.clone(), vec![mount("", &root, system, "root")]),
                    None => (
                        volume.data.path.clone(),
                        vec![mount(DATA_PATH, &root, volume.data, "data")],
                    ),
                };
                mount_keychain(keychain.as_ref(), &mut mounts);
                IosSystem {
                    detected,
                    root,
                    place,
                    mounts,
                }
            })
            .collect();
        systems.extend(backup_system(image));
        systems
    }
}

fn mount(path: &str, root: &str, place: Place, source: &'static str) -> SystemMount {
    SystemMount {
        path: path.to_owned(),
        root: root.to_owned(),
        node: place.node,
        node_path: place.path,
        source,
        listed: true,
    }
}

fn keychain_dump(image: &Arc<EvidenceSession>) -> Option<Place> {
    let root = directory_root(image, ROOT_VOLUME_KEY).ok()?;
    Some(Place {
        node: descend(image, &root, KEYCHAIN_DUMP)?,
        path: KEYCHAIN_DUMP.to_owned(),
    })
}

/// Shows the keychain dump at its place in the evidence, unless the system's own
/// root is there.
fn mount_keychain(dump: Option<&Place>, mounts: &mut Vec<SystemMount>) {
    let shown = mounts.iter().any(|mount| {
        mount.path.is_empty() && mount.root == ROOT_VOLUME_KEY && mount.node_path.is_empty()
    });
    if let Some(dump) = dump.filter(|_| !shown) {
        mounts.push(mount(
            KEYCHAIN_DUMP,
            ROOT_VOLUME_KEY,
            dump.clone(),
            "extraction",
        ));
    }
}

/// The data volumes on the volume of `entry`: below its root or, where systems
/// may lie one level down, below a directory of it.
fn data_volumes(image: &Arc<EvidenceSession>, entry: &FsEntry) -> Vec<DataVolume> {
    let listed = directory_root(image, &entry.volume_key).and_then(|root| {
        let children = if entry.kind == PartitionKind::ApfsContainer {
            apfs_roots(image, &root)
        } else {
            fs_tree::children_for_image(image, &root)
        };
        Ok((root, children?))
    });
    let (root, children) = match listed {
        Ok(listed) => listed,
        Err(error) => {
            tracing::debug!(volume = %entry.volume_key, "iOS data probe: {error:#}");
            return Vec::new();
        }
    };
    let container = entry.kind == PartitionKind::ApfsContainer;
    if !container {
        let place = Place {
            node: root,
            path: String::new(),
        };
        if let Some(volume) = data_volume(image, entry, place, &children) {
            return vec![volume];
        }
        if entry.volume_key != ROOT_VOLUME_KEY {
            return Vec::new();
        }
    }
    children
        .into_iter()
        .filter(|child| child.kind == NodeKind::Dir && !child.deleted)
        .take(MAX_NESTED_SYSTEM_ROOTS)
        .filter_map(|child| {
            let children = match fs_tree::children_for_image(image, &child.id) {
                Ok(children) => children,
                Err(error) => {
                    tracing::debug!(directory = %child.name, "iOS data probe: {error:#}");
                    return None;
                }
            };
            let place = Place {
                node: child.id,
                path: child.name,
            };
            data_volume(image, entry, place, &children)
        })
        .collect()
}

/// The data volume in directory `place`: at its path below it, or the directory
/// itself.
fn data_volume(
    image: &Arc<EvidenceSession>,
    entry: &FsEntry,
    place: Place,
    children: &[FsNode],
) -> Option<DataVolume> {
    let has = |name: &str| {
        children
            .iter()
            .any(|child| child.kind == NodeKind::Dir && !child.deleted && child.name == name)
    };
    let is_dir = |path: &str| {
        Fingerprint::new(Arc::clone(image), place.node.clone())
            .is_dir(path)
            .unwrap_or_else(|error| {
                tracing::debug!(path, "iOS data probe: {error:#}");
                false
            })
    };
    let mut known = DATA_DIRECTORIES.iter().filter(|path| is_dir(path));
    if has("mobile") && known.nth(1).is_some() {
        return Some(DataVolume {
            root: entry.volume_key.clone(),
            data: place,
            system: None,
        });
    }
    if !has("private") || !is_dir(&format!("{DATA_PATH}/mobile")) {
        return None;
    }
    let node = descend(image, &place.node, DATA_PATH)?;
    let path = if place.path.is_empty() {
        DATA_PATH.to_owned()
    } else {
        format!("{}/{DATA_PATH}", place.path)
    };
    Some(DataVolume {
        root: entry.volume_key.clone(),
        data: Place { node, path },
        system: Some(place),
    })
}

/// The directory at `path` below `node`.
fn descend(image: &Arc<EvidenceSession>, node: &str, path: &str) -> Option<String> {
    path.split('/').try_fold(node.to_owned(), |node, name| {
        fs_tree::children_for_image(image, &node)
            .ok()?
            .into_iter()
            .find(|child| child.kind == NodeKind::Dir && child.name == name)
            .map(|child| child.id)
    })
}

/// The build the data volume names; `iOS` when it names none.
fn installed_build(image: &Arc<EvidenceSession>, data: &Place) -> DetectedOs {
    let fingerprint = Fingerprint::new(Arc::clone(image), data.node.clone());
    let info = match fingerprint.read_small(BUILD_INFO, BUILD_INFO_LIMIT) {
        Ok(Some(bytes)) => plist::Value::from_reader(Cursor::new(bytes)).ok(),
        Ok(None) => None,
        Err(error) => {
            tracing::debug!("iOS build info: {error:#}");
            None
        }
    };
    let text = |key: &str| {
        info.as_ref()
            .and_then(plist::Value::as_dictionary)
            .and_then(|info| info.get(key))
            .and_then(plist::Value::as_string)
    };
    let detected = DetectedOs::new(OsFamily::Ios, text("ProductName").unwrap_or("iOS"));
    match text("ProductVersion") {
        Some(version) => detected.with_version(version),
        None => detected,
    }
}

/// The device a local backup was made of, each domain mounted where iOS has
/// its files.
fn backup_system(image: &Arc<EvidenceSession>) -> Option<IosSystem> {
    let info = image.folder.as_ref()?.ios_info()?;
    if info.locked {
        return None;
    }
    let domains = directory_root(image, ROOT_VOLUME_KEY)
        .and_then(|root| fs_tree::children_for_image(image, &root));
    let domains = match domains {
        Ok(domains) => domains,
        Err(error) => {
            tracing::debug!("iOS backup domains: {error:#}");
            return None;
        }
    };
    let mounts = domains
        .into_iter()
        .filter(|domain| domain.kind == NodeKind::Dir)
        .filter_map(|domain| {
            let path = domain_path(image, &domain)?;
            let place = Place {
                node: domain.id,
                path: domain.name,
            };
            Some(mount(&path, ROOT_VOLUME_KEY, place, "backup"))
        })
        .collect();
    let detected = DetectedOs::new(OsFamily::Ios, "iOS");
    Some(IosSystem {
        detected: match &info.product_version {
            Some(version) => detected.with_version(version.as_str()),
            None => detected,
        },
        root: ROOT_VOLUME_KEY.to_owned(),
        place: String::new(),
        mounts,
    })
}

/// Where iOS has the files of a backup domain; `None` for other directories.
fn domain_path(image: &Arc<EvidenceSession>, domain: &FsNode) -> Option<String> {
    const HOME: &str = "private/var/mobile";
    let containers = [
        ("AppDomain-", "mobile/Containers/Data/Application"),
        ("AppDomainGroup-", "mobile/Containers/Shared/AppGroup"),
        ("AppDomainPlugin-", "mobile/Containers/Data/PluginKitPlugin"),
        ("SysContainerDomain-", "containers/Data/System"),
        ("SysSharedContainerDomain-", "containers/Shared/SystemGroup"),
    ];
    for (prefix, directory) in containers {
        if let Some(id) = domain.name.strip_prefix(prefix) {
            return Some(format!("{DATA_PATH}/{directory}/{id}"));
        }
    }
    let directory = match domain.name.as_str() {
        "HomeDomain" | "CameraRollDomain" | "HomeKitDomain" | "KeyboardDomain" | "MediaDomain"
        | "TonesDomain" => HOME.to_owned(),
        // Its paths start below the user's library.
        "HealthDomain" => {
            let below_home = descend(image, &domain.id, "Library").is_some();
            format!("{HOME}{}", if below_home { "" } else { "/Library" })
        }
        "DatabaseDomain" => format!("{DATA_PATH}/db"),
        "InstallDomain" => format!("{DATA_PATH}/installd"),
        "KeychainDomain" => format!("{DATA_PATH}/Keychains"),
        "ManagedPreferencesDomain" => format!("{DATA_PATH}/Managed Preferences"),
        "MobileDeviceDomain" => format!("{DATA_PATH}/MobileDevice"),
        "NetworkDomain" => format!("{DATA_PATH}/networkd"),
        "ProtectedDomain" => format!("{DATA_PATH}/protected"),
        "RootDomain" => format!("{DATA_PATH}/root"),
        "SystemPreferencesDomain" => format!("{DATA_PATH}/preferences"),
        "WirelessDomain" => format!("{DATA_PATH}/wireless"),
        // The backup's own files, which describe the device.
        "__backup" => domain.name.clone(),
        _ => return None,
    };
    Some(directory)
}

#[cfg(test)]
#[path = "ios_layout_tests.rs"]
mod tests;
