use crate::cluster::ClustersReader;
use crate::disk::DiskPartition;
use crate::entries::{ClusterAllocation, EntriesReader, EntryType, FileEntry, StreamEntry};
use crate::fat::Fat;
use crate::file::File;
use crate::param::Params;
use crate::timestamp::Timestamps;
use alloc::sync::Arc;
use thiserror::Error;

/// Represents a directory in an exFAT filesystem.
pub struct Directory<D> {
    disk: Arc<D>,
    params: Arc<Params>,
    fat: Arc<Fat>,
    name: String,
    stream: StreamEntry,
    timestamps: Timestamps,
    attributes: crate::FileAttributes,
    entry_offset: u64,
}

impl<D> Directory<D> {
    pub(crate) fn new(
        disk: Arc<D>,
        params: Arc<Params>,
        fat: Arc<Fat>,
        name: String,
        stream: StreamEntry,
        timestamps: Timestamps,
        attributes: crate::FileAttributes,
        entry_offset: u64,
    ) -> Self {
        Self {
            disk,
            params,
            fat,
            name,
            stream,
            timestamps,
            attributes,
            entry_offset,
        }
    }

    pub fn attributes(&self) -> crate::FileAttributes {
        self.attributes
    }
    pub fn entry_offset(&self) -> u64 {
        self.entry_offset
    }

    pub fn name(&self) -> &str {
        self.name.as_ref()
    }

    pub fn timestamps(&self) -> &Timestamps {
        &self.timestamps
    }
}

impl<D: DiskPartition> Directory<D> {
    /// The clusters of the directory. An empty directory may have none.
    fn clusters(&self) -> Result<Option<ClustersReader<&Arc<D>, &Arc<Params>>>, DirectoryError> {
        let alloc = self.stream.allocation();

        if alloc.first_cluster() == 0 {
            return Ok(None);
        }

        ClustersReader::new(
            &self.disk,
            &self.params,
            &self.fat,
            alloc.first_cluster(),
            Some(alloc.data_length()),
            Some(self.stream.no_fat_chain()),
        )
        .map(Some)
        .map_err(|e| DirectoryError::CreateClustersReaderFailed(alloc.clone(), e))
    }

    /// The clusters of the directory as partition offset and length.
    pub fn extents(&self) -> Result<Vec<(u64, u64)>, DirectoryError> {
        let clusters = self.clusters()?;
        Ok(clusters.iter().flat_map(ClustersReader::extents).collect())
    }

    pub fn open(&self) -> Result<Vec<Item<D>>, DirectoryError> {
        // Create an entries reader.
        let Some(clusters) = self.clusters()? else {
            return Ok(Vec::new());
        };
        let mut reader = EntriesReader::new(clusters);

        // Read file entries.
        let mut items: Vec<Item<D>> = Vec::new();

        while !reader.is_at_end() {
            // Read primary entry.
            let entry = match reader.read() {
                Ok(v) => v,
                Err(e) => return Err(DirectoryError::ReadEntryFailed(e)),
            };

            // Check entry type.
            let ty = entry.ty();

            if ty.is_end_marker() {
                break;
            } else if ty.is_remnant() {
                continue;
            } else if ty.type_category() != EntryType::PRIMARY {
                return Err(DirectoryError::NotPrimaryEntry(
                    entry.index(),
                    entry.cluster(),
                ));
            } else if ty.is_benign() {
                reader
                    .skip_secondary_entries(&entry)
                    .map_err(DirectoryError::ReadEntryFailed)?;
                continue;
            } else if ty.type_code() != 5 {
                return Err(DirectoryError::NotFileEntry(entry.index(), entry.cluster()));
            }

            // Parse file entry.
            let file = match FileEntry::load(&entry, &mut reader) {
                Ok(v) => v,
                Err(e) => return Err(DirectoryError::LoadFileEntryFailed(e)),
            };

            // Construct item.
            let name = file.name;
            let attrs = file.attributes;
            let stream = file.stream;
            let timestamps = file.timestamps;

            items.push(if attrs.is_directory() {
                Item::Directory(Self {
                    attributes: attrs,
                    entry_offset: file.offset,
                    disk: self.disk.clone(),
                    params: self.params.clone(),
                    fat: self.fat.clone(),
                    name,
                    stream,
                    timestamps,
                })
            } else {
                match File::new(
                    &self.disk,
                    &self.params,
                    &self.fat,
                    name,
                    stream,
                    timestamps,
                    attrs,
                    file.offset,
                ) {
                    Ok(v) => Item::File(v),
                    Err(e) => {
                        return Err(DirectoryError::CreateFileObjectFailed(
                            entry.index(),
                            entry.cluster(),
                            e,
                        ));
                    }
                }
            });
        }

        Ok(items)
    }
}

/// Represents an item in the directory.
pub enum Item<D> {
    Directory(Directory<D>),
    File(File<D>),
}

/// Represents an error when [`Directory::open()`] fails.
#[derive(Debug, Error)]
pub enum DirectoryError {
    #[error("cannot create a clusters reader for allocation {0}")]
    CreateClustersReaderFailed(ClusterAllocation, #[source] crate::cluster::NewError),

    #[error("cannot read an entry")]
    ReadEntryFailed(#[source] crate::entries::ReaderError),

    #[error("entry #{0} on cluster #{1} is not a primary entry")]
    NotPrimaryEntry(usize, usize),

    #[error("entry #{0} on cluster #{1} is not a file entry")]
    NotFileEntry(usize, usize),

    #[error("cannot load file entry")]
    LoadFileEntryFailed(#[source] crate::entries::FileEntryError),

    #[error("cannot create a file object for directory entry #{0} on cluster #{1}")]
    CreateFileObjectFailed(usize, usize, #[source] crate::file::NewError),
}
