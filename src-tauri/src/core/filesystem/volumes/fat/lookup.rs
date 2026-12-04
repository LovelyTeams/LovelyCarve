//! Finding files by path. A directory that is used again keeps its entries, so
//! reading its files one after the other does not scan it for each of them.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use fatfs::{DefaultTimeProvider, DetachedDirEntry, LossyOemCpConverter, StdIoWrapper};

use super::{FatVolume, PartitionCursor};
use crate::core::common::error::Failure;

type Storage = StdIoWrapper<PartitionCursor>;
type FileSystem = fatfs::FileSystem<Storage>;
type Directory<'fs> = fatfs::Dir<'fs, Storage, DefaultTimeProvider, LossyOemCpConverter>;
type Entry<'fs> = fatfs::DirEntry<'fs, Storage, DefaultTimeProvider, LossyOemCpConverter>;
type Error = fatfs::Error<std::io::Error>;

/// The first entry with each long or short name, in upper case.
type Entries = HashMap<String, Arc<DetachedDirEntry>>;

/// A directory on the path that was looked up last.
#[derive(Default)]
pub(super) struct OpenDirectory {
    /// Its entry in the directory above, which the root does not have.
    entry: Option<DetachedDirEntry>,
    /// The first lookup only reads up to the entry it needs: volumes are often
    /// opened for a single file.
    used: bool,
    entries: Entries,
    subdirectory: Option<(String, Box<OpenDirectory>)>,
}

impl FatVolume {
    /// The entry at `path`. Names match long and short names in any case, and the
    /// first entry that matches counts.
    pub(super) fn find_entry<'fs>(&self, fs: &'fs FileSystem, path: &str) -> Result<Entry<'fs>> {
        let relative = path.trim_start_matches('/');
        let (parents, leaf) = relative.rsplit_once('/').unwrap_or(("", relative));
        if leaf.is_empty() {
            bail!("FAT path has no leaf: /{relative}");
        }
        let mut root = self.root.lock();
        let mut directory = &mut *root;
        for name in parents.split('/').filter(|name| !name.is_empty()) {
            let entry = match directory.find(self, fs, name) {
                Ok(entry) if !entry.is_dir() => Err(Error::InvalidInput),
                found => found,
            };
            let entry = entry.map_err(|error| anyhow!("FAT directory {path}: {error}"))?;
            directory = directory.subdirectory(name, entry);
        }
        directory.find(self, fs, leaf).map_err(|error| match error {
            Error::NotFound => {
                anyhow!(Failure::not_found(format!("FAT file not found: {path}")))
            }
            error => anyhow!("FAT entry {path}: {error}"),
        })
    }
}

impl OpenDirectory {
    fn find<'fs>(
        &mut self,
        volume: &FatVolume,
        fs: &'fs FileSystem,
        name: &str,
    ) -> Result<Entry<'fs>, Error> {
        if self.used && self.entries.is_empty() {
            self.entries = self.read_entries(volume);
        }
        self.used = true;
        if let Some(entry) = self.entries.get(&name.to_uppercase()) {
            return Ok(entry.attach(fs));
        }
        for entry in self.open(fs).iter() {
            let entry = entry?;
            if entry.eq_name(name) {
                return Ok(entry);
            }
        }
        Err(Error::NotFound)
    }

    fn open<'fs>(&self, fs: &'fs FileSystem) -> Directory<'fs> {
        match &self.entry {
            Some(entry) => entry.attach(fs).to_dir(),
            None => fs.root_dir(),
        }
    }

    /// The entries in front of the first that cannot be read. Looking for a name
    /// behind it scans the directory, which reports the problem every time.
    fn read_entries(&self, volume: &FatVolume) -> Entries {
        let image = &volume.image;
        let read = |fs: &FileSystem| {
            let entries = self.open(fs).iter().map_while(Result::ok);
            by_name(entries.take_while(|_| !image.read_faults_collected()))
        };
        // Not through the file system of the lookup: it buffers the sector read last,
        // and would serve an unreadable one from there without reporting it.
        let entries = volume.with_fs(|fs| Ok(image.collect_read_faults(|| read(fs)).0));
        entries.unwrap_or_default()
    }

    /// The subdirectory `name`, in place of the one used before.
    fn subdirectory(&mut self, name: &str, entry: Entry<'_>) -> &mut Self {
        self.subdirectory.take_if(|(open, _)| open != name);
        let (_, directory) = self.subdirectory.get_or_insert_with(|| {
            let directory = Self {
                entry: Some(entry.detach()),
                ..Self::default()
            };
            (name.to_string(), Box::new(directory))
        });
        directory
    }
}

fn by_name<'fs>(entries: impl Iterator<Item = Entry<'fs>>) -> Entries {
    let mut first = Entries::new();
    for entry in entries {
        let long_name = entry
            .long_file_name_as_ucs2_units()
            .and_then(|units| String::from_utf16(units).ok());
        let names = [long_name, Some(entry.short_file_name())];
        let entry = Arc::new(entry.detach());
        for name in names.into_iter().flatten() {
            first
                .entry(name.to_uppercase())
                .or_insert_with(|| Arc::clone(&entry));
        }
    }
    first
}
