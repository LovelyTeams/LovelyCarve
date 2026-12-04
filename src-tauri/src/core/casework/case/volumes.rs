//! Volume publication, retirement, and the indexes kept in memory.
use super::*;

impl CaseState {
    // ----- volumes ----------------------------------------------------------

    pub fn volumes(&self) -> &[VolumeRecord] {
        &self.volumes
    }

    pub fn volume(&self, image_id: &str, volume_key: &str) -> Option<&VolumeRecord> {
        self.volumes
            .iter()
            .find(|record| record.image_id == image_id && record.volume_key == volume_key)
    }

    /// Every walked volume in wire form: the published ones, then those whose
    /// index is kept in memory. A volume that has both shows the index in
    /// memory, which is the later walk.
    pub fn snapshot_refs(&self) -> Vec<SnapshotRef> {
        let mut refs: Vec<SnapshotRef> = self
            .volumes
            .iter()
            .filter(|record| {
                self.memory_index(&record.image_id, &record.volume_key)
                    .is_none()
            })
            .map(|record| snapshot_ref(record, &self.index_path(record)))
            .collect();
        let mut kept: Vec<SnapshotRef> = self
            .memory_indexes
            .values()
            .map(|index| memory_snapshot_ref(index))
            .collect();
        kept.sort_by(|left, right| {
            (&left.image_id, &left.volume_key).cmp(&(&right.image_id, &right.volume_key))
        });
        refs.extend(kept);
        refs
    }

    pub fn volume_dir(&self, image_id: &str, volume_key: &str) -> PathBuf {
        case_paths::volume_dir(&self.dir, image_id, volume_key)
    }

    /// The path of the index file a record names.
    pub fn index_path(&self, record: &VolumeRecord) -> PathBuf {
        self.volume_dir(&record.image_id, &record.volume_key)
            .join(&record.index_file)
    }

    pub fn staging_dir(&self) -> PathBuf {
        case_paths::staging_dir(&self.dir)
    }

    pub(super) fn cache_volume(&mut self, record: VolumeRecord) {
        match self.volumes.iter_mut().find(|existing| {
            existing.image_id == record.image_id && existing.volume_key == record.volume_key
        }) {
            Some(existing) => *existing = record,
            None => self.volumes.push(record),
        }
    }

    pub(super) fn retire_volume_files(&self, image_id: &str, volume_key: &str, files: &[String]) {
        let directory = self.volume_dir(image_id, volume_key);
        for file in files {
            remove_file_quietly(&directory.join(file), "retired volume file");
        }
    }

    /// Publishes a walked volume: the staged index file moves into the volume
    /// directory, the ledger records it in one transaction, and the files it
    /// replaces are reclaimed. `publication.index_file` is filled in here.
    /// A locked case accepts publications too.
    pub fn publish_volume(
        &mut self,
        staged: &Path,
        mut publication: VolumePublication,
    ) -> anyhow::Result<VolumePublish> {
        if !self.has_evidence(&publication.image_id) {
            remove_file_quietly(staged, "discarded volume index");
            return Ok(VolumePublish::Discarded);
        }
        let directory = self.volume_dir(&publication.image_id, &publication.volume_key);
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create volume directory {}", directory.display()))?;
        let file_name = case_paths::index_file_name(&case_paths::new_token());
        let target = directory.join(&file_name);
        std::fs::rename(staged, &target).with_context(|| {
            format!(
                "move volume index {} into {}",
                staged.display(),
                target.display()
            )
        })?;
        publication.index_file = file_name;
        let tx = case_ledger::write_transaction(&self.ledger)?;
        let outcome = match ledger_volumes::publish(&tx, &publication) {
            Ok(outcome) => {
                tx.commit()?;
                outcome
            }
            Err(error) => {
                drop(tx);
                remove_file_quietly(&target, "unpublished volume index");
                return Err(error);
            }
        };
        match outcome {
            PublishOutcome::Published { record, retired } => {
                self.retire_volume_files(&record.image_id, &record.volume_key, &retired);
                // The file serves the volume from here on.
                self.remove_memory_index(&record.image_id, &record.volume_key);
                self.cache_volume((*record).clone());
                Ok(VolumePublish::Published(*record))
            }
            PublishOutcome::Superseded | PublishOutcome::EvidenceGone => {
                remove_file_quietly(&target, "superseded volume index");
                Ok(VolumePublish::Discarded)
            }
        }
    }

    /// Deletes a volume's publication and all of its files.
    pub fn drop_volume(&mut self, image_id: &str, volume_key: &str) -> anyhow::Result<()> {
        let tx = case_ledger::write_transaction(&self.ledger)?;
        ledger_volumes::delete(&tx, image_id, volume_key)?;
        tx.commit()?;
        self.volumes
            .retain(|record| !(record.image_id == image_id && record.volume_key == volume_key));
        self.remove_memory_index(image_id, volume_key);
        let directory = self.volume_dir(image_id, volume_key);
        if let Err(error) = case_paths::remove_dir_if_exists(&directory) {
            tracing::debug!(
                "case: remove volume directory {} deferred: {error}",
                directory.display()
            );
        }
        Ok(())
    }

    // ----- indexes kept in memory (their file could not be written) ---------

    /// Keeps the index of a walked volume in memory: its file could not be
    /// written. It serves browsing until the case closes or a later walk of
    /// the volume is published; the ledger does not refer to it. The index
    /// says itself which volume it covers.
    pub fn install_memory_index(&mut self, index: Arc<VolumeIndex>) {
        let identity = index.identity();
        let volume = VolumeRef::new(identity.image_id.as_str(), identity.volume_key.as_str());
        self.memory_indexes.insert(volume, index);
    }

    pub fn remove_memory_index(&mut self, image_id: &str, volume_key: &str) {
        self.memory_indexes
            .remove(&VolumeRef::new(image_id, volume_key));
    }

    /// The index of `volume_key` kept in memory, when there is one.
    pub fn memory_index(&self, image_id: &str, volume_key: &str) -> Option<&Arc<VolumeIndex>> {
        self.memory_indexes
            .get(&VolumeRef::new(image_id, volume_key))
    }

    /// The indexes of `image_id` kept in memory.
    pub fn memory_indexes<'a>(
        &'a self,
        image_id: &'a str,
    ) -> impl Iterator<Item = &'a Arc<VolumeIndex>> + 'a {
        self.memory_indexes
            .iter()
            .filter(move |(volume, _)| volume.image == image_id)
            .map(|(_, index)| index)
    }
}
