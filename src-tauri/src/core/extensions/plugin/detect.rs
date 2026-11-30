//! The detectors of the installed packages on one evidence item: their
//! declarative rules ([`lovelycarve_plugin::detector`]) evaluated over the
//! evidence view and over the view of every identified system they look
//! in, without running plugin code.
//!
//! A directory a detector finds becomes a target of the detector's kind, its
//! id the directory's place in its volume (`app.chrome@part:3/Users/…`).
//! The same directory reached through two parents (two systems mounting one
//! `/home`) is kept once, under the first. Listing errors leave that
//! directory out; a detector cut short by its limits is logged.

use std::{
    collections::{hash_map::DefaultHasher, HashMap, HashSet},
    hash::{Hash, Hasher},
    sync::Arc,
};

use lovelycarve_plugin::{
    descriptor::{system_kind, EVIDENCE_TARGET},
    detector::{DetectorDescriptor, DirectoryTree},
    protocol::MAX_LIST_PAGE,
};

use super::{
    view::{HostView, Located},
    PluginDefinition,
};
use crate::core::{
    analysis::identify::{
        systems::DetectedSystem,
        targets::{EvidenceTargets, FoundTarget, TargetCache},
    },
    filesystem::evidence_session::EvidenceSession,
};

/// One installed detector.
#[derive(Clone, Debug, PartialEq)]
pub struct PackageDetector {
    pub plugin_id: String,
    pub detector: DetectorDescriptor,
}

/// The detectors of the installed packages, in package order.
pub fn package_detectors(definitions: &[PluginDefinition]) -> Vec<PackageDetector> {
    definitions
        .iter()
        .flat_map(|definition| {
            definition
                .manifest
                .detectors
                .iter()
                .map(|detector| PackageDetector {
                    plugin_id: definition.manifest.id.clone(),
                    detector: detector.clone(),
                })
        })
        .collect()
}

/// Identifies a set of detectors: targets found with one set are cached
/// under its key ([`TargetCache::targets`]).
pub fn detectors_key(detectors: &[PackageDetector]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for package in detectors {
        package.plugin_id.hash(&mut hasher);
        package.detector.hash(&mut hasher);
    }
    hasher.finish()
}

/// The systems of `image` and the targets the installed detectors find on
/// it, cached in `cache`. Blocking.
pub fn evidence_targets(
    cache: &TargetCache,
    image: &Arc<EvidenceSession>,
    definitions: &[PluginDefinition],
) -> EvidenceTargets {
    let detectors = package_detectors(definitions);
    cache.targets(image, detectors_key(&detectors), |systems| {
        find_targets(image, systems, &detectors)
    })
}

/// The targets [`evidence_targets`] found on `image_id` with the installed
/// detectors, while the cache holds them; finds nothing itself.
pub fn cached_evidence_targets(
    cache: &TargetCache,
    image_id: &str,
    definitions: &[PluginDefinition],
) -> Option<EvidenceTargets> {
    cache.cached(image_id, detectors_key(&package_detectors(definitions)))
}

/// Every target `detectors` find on `image`: in the evidence view, and in
/// the view of each of `systems` a detector looks in. Blocking.
pub fn find_targets(
    image: &Arc<EvidenceSession>,
    systems: &[DetectedSystem],
    detectors: &[PackageDetector],
) -> Vec<FoundTarget> {
    let mut found = Vec::new();
    let mut ids = HashSet::new();
    let mut evidence_view = None;
    let mut system_views: HashMap<&str, HostView> = HashMap::new();
    for package in detectors {
        if package.detector.looks_in(EVIDENCE_TARGET) {
            let view = evidence_view.get_or_insert_with(|| {
                HostView::evidence(
                    format!("detect.{}", image.id),
                    String::new(),
                    Arc::clone(image),
                )
            });
            collect(view, None, package, &mut found, &mut ids);
        }
        for system in systems
            .iter()
            .filter(|system| package.detector.looks_in(&system_kind(&system.family)))
        {
            let view = system_views.entry(&system.id).or_insert_with(|| {
                HostView::system(format!("detect.{}", system.id), system, Arc::clone(image))
            });
            collect(view, Some(&system.id), package, &mut found, &mut ids);
        }
    }
    found
}

fn collect(
    view: &HostView,
    parent: Option<&str>,
    package: &PackageDetector,
    found: &mut Vec<FoundTarget>,
    ids: &mut HashSet<String>,
) {
    let detector = &package.detector;
    let findings = detector.find(&ViewTree(view));
    if findings.truncated {
        tracing::warn!(
            plugin = %package.plugin_id,
            kind = %detector.kind,
            parent = parent.unwrap_or(EVIDENCE_TARGET),
            "detector stopped at its limit; later directories were not looked at"
        );
    }
    for directory in findings.found {
        let Some(place) = volume_place(view, &directory.path) else {
            continue;
        };
        let id = format!("{}@{place}", detector.kind);
        if !ids.insert(id.clone()) {
            continue;
        }
        found.push(FoundTarget {
            kind: detector.kind.clone(),
            id,
            label: directory.label,
            parent: parent.map(str::to_owned),
            root: directory.path,
            detector: package.plugin_id.clone(),
        });
    }
}

/// `<volume key>/<path in the volume>` of a directory of `view`.
fn volume_place(view: &HostView, path: &str) -> Option<String> {
    match view.resolve(path) {
        Ok(Some(resolved)) => match resolved.located {
            Located::Node {
                root, root_path, ..
            } => Some(if root_path.is_empty() {
                root
            } else {
                format!("{root}/{root_path}")
            }),
            // A directory only mounts sit below is no place of its own.
            Located::Virtual => None,
        },
        Ok(None) => None,
        Err(error) => {
            tracing::debug!(path, "detector match not resolved: {error}");
            None
        }
    }
}

/// A view as the directory tree detectors walk: live directories only.
struct ViewTree<'a>(&'a HostView);

impl DirectoryTree for ViewTree<'_> {
    fn directories(&self, path: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut skip = 0;
        loop {
            let page = match self.0.list(path, skip, MAX_LIST_PAGE) {
                Ok(page) => page,
                Err(error) => {
                    tracing::debug!(path, "detector listing failed: {error}");
                    return names;
                }
            };
            let listed = page.nodes.len() as u64;
            names.extend(
                page.nodes
                    .into_iter()
                    .filter(|node| node.kind == "dir" && !node.deleted)
                    .map(|node| node.name),
            );
            skip += listed;
            if listed == 0 || skip >= page.total {
                return names;
            }
        }
    }

    fn exists(&self, path: &str) -> bool {
        matches!(self.0.stat(path), Ok(Some(_)))
    }
}
