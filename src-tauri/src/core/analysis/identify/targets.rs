//! The targets of an evidence item that analyzers run on, besides the
//! evidence itself and selected files: the operating systems the host
//! identifies ([`super::systems`]) and the targets plugin detectors find in
//! those systems or in the whole evidence.
//!
//! A target has a kind (`os.linux`, `app.chrome`), an id stable within the
//! evidence, a label, the target it was found on and its directory in that
//! parent's view. A system's id is `<family>@<place>` (`linux@part:2`) and
//! its kind `os.<family>`; a found target's id is
//! `<kind>@<volume key>/<path in the volume>`, independent of where a
//! system mounts the volume.
//!
//! Both are cached per loaded image. The found targets carry the key of the
//! detectors that found them and are looked for again once the installed
//! detectors change; unloading an image forgets its entry
//! (`remove_image_runtime`).

use std::{collections::HashMap, sync::Arc};

use lovelycarve_plugin::descriptor::{system_kind, SYSTEM_NAMESPACE};
use serde::Serialize;

use super::systems::{discover, DetectedSystem};
use crate::core::{common::ids::ImageId, filesystem::evidence_session::EvidenceSession};

/// A target a plugin detector found.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundTarget {
    /// `app.chrome`.
    pub kind: String,
    /// `app.chrome@part:3/Users/alice/…/Default`.
    pub id: String,
    pub label: String,
    /// The system it was found in; `None` when found in the evidence view.
    pub parent: Option<String>,
    /// Its directory in the parent's view (the evidence view when there is
    /// no parent).
    pub root: String,
    /// The plugin whose detector found it.
    pub detector: String,
}

/// Every system and found target of one evidence item.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EvidenceTargets {
    pub systems: Arc<Vec<DetectedSystem>>,
    pub found: Arc<Vec<FoundTarget>>,
}

/// One target as task creation and target listings see it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetEntry {
    pub kind: String,
    pub id: String,
    pub label: String,
    pub parent: Option<String>,
    /// The target's directory in the view it is read through; empty for a
    /// system.
    pub root: String,
    /// An operating system: what was identified and how it mounts its
    /// volumes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<DetectedSystem>,
    /// A found target: the plugin whose detector found it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detector: Option<String>,
}

impl EvidenceTargets {
    pub fn system(&self, id: &str) -> Option<&DetectedSystem> {
        self.systems.iter().find(|system| system.id == id)
    }

    pub fn found(&self, id: &str) -> Option<&FoundTarget> {
        self.found.iter().find(|target| target.id == id)
    }

    /// The systems in volume order, then the found targets in the order
    /// their detectors found them.
    pub fn entries(&self) -> Vec<TargetEntry> {
        let systems = self.systems.iter().map(|system| TargetEntry {
            kind: system_kind(&system.family),
            id: system.id.clone(),
            label: system.label.clone(),
            parent: None,
            root: String::new(),
            system: Some(system.clone()),
            detector: None,
        });
        let found = self.found.iter().map(|target| TargetEntry {
            kind: target.kind.clone(),
            id: target.id.clone(),
            label: target.label.clone(),
            parent: target.parent.clone(),
            root: target.root.clone(),
            system: None,
            detector: Some(target.detector.clone()),
        });
        systems.chain(found).collect()
    }
}

/// The kind of the target an id names: `os.<family>` for a system id
/// (`linux@part:2`), the dotted kind before the `@` of a found target's id;
/// `None` for an id of neither form.
pub fn kind_of_id(id: &str) -> Option<String> {
    let (prefix, _) = id.split_once('@')?;
    if prefix.is_empty() {
        return None;
    }
    if prefix.contains('.') {
        return (!prefix.starts_with(&format!("{SYSTEM_NAMESPACE}."))).then(|| prefix.to_owned());
    }
    Some(system_kind(prefix))
}

/// The targets found on one image and the key of the detectors that found
/// them.
type FoundTargets = (u64, Arc<Vec<FoundTarget>>);

/// Targets by image id (see the module docs).
#[derive(Default)]
pub struct TargetCache {
    systems: parking_lot::Mutex<HashMap<ImageId, Arc<Vec<DetectedSystem>>>>,
    found: parking_lot::Mutex<HashMap<ImageId, FoundTargets>>,
}

impl TargetCache {
    /// The systems of `image`, identified on first use. Blocking.
    pub fn systems(&self, image: &Arc<EvidenceSession>) -> Arc<Vec<DetectedSystem>> {
        if let Some(systems) = self.systems.lock().get(&image.id) {
            return Arc::clone(systems);
        }
        let systems = Arc::new(discover(image));
        self.systems
            .lock()
            .entry(image.id.clone())
            .or_insert_with(|| Arc::clone(&systems))
            .clone()
    }

    /// The systems of `image` and the targets `find` finds with the
    /// detectors whose key is `detectors`: cached, and found again when that
    /// key differs from the cached one. Blocking.
    pub fn targets(
        &self,
        image: &Arc<EvidenceSession>,
        detectors: u64,
        find: impl FnOnce(&[DetectedSystem]) -> Vec<FoundTarget>,
    ) -> EvidenceTargets {
        let systems = self.systems(image);
        let cached = self
            .found
            .lock()
            .get(&image.id)
            .filter(|(key, _)| *key == detectors)
            .map(|(_, found)| Arc::clone(found));
        let found = match cached {
            Some(found) => found,
            None => {
                let found = Arc::new(find(&systems));
                self.found
                    .lock()
                    .insert(image.id.clone(), (detectors, Arc::clone(&found)));
                found
            }
        };
        EvidenceTargets { systems, found }
    }

    /// What [`Self::targets`] cached for `image_id` with the detectors whose
    /// key is `detectors`, without identifying or finding anything; `None`
    /// until both were cached.
    pub fn cached(&self, image_id: &str, detectors: u64) -> Option<EvidenceTargets> {
        let systems = self.systems.lock().get(image_id).cloned()?;
        let found = self
            .found
            .lock()
            .get(image_id)
            .filter(|(key, _)| *key == detectors)
            .map(|(_, found)| Arc::clone(found))?;
        Some(EvidenceTargets { systems, found })
    }

    pub fn forget(&self, image_id: &str) {
        self.systems.lock().remove(image_id);
        self.found.lock().remove(image_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_name_the_kind_of_their_target() {
        assert_eq!(kind_of_id("linux@part:2"), Some("os.linux".to_owned()));
        assert_eq!(kind_of_id("ios@root/iphone"), Some("os.ios".to_owned()));
        assert_eq!(
            kind_of_id("app.chrome@part:3/Users/alice/Default"),
            Some("app.chrome".to_owned())
        );
        // A found target cannot pass for a system.
        assert_eq!(kind_of_id("os.linux@part:2"), None);
        assert_eq!(kind_of_id(""), None);
        assert_eq!(kind_of_id("ntfs:part:0:42"), None);
    }
}
