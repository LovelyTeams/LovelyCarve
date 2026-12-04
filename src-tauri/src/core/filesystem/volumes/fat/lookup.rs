//! Finding files and directories by path. A directory that is used again keeps its
//! entries, so reading its files or listing its subdirectories one after the other
//! does not scan it for each of them.

use std::collections::HashMap;

use anyhow::{anyhow, bail, Result};
use fatfs::{DefaultTimeProvider, DetachedDirEntry, LossyOemCpConverter, StdIoWrapper};

use super::{FatVolume, PartitionCursor};
use crate::core::common::error::Failure;
use crate::core::filesystem::volumes::fat_names;

type Storage = StdIoWrapper<PartitionCursor>;
type FileSystem = fatfs::FileSystem<Storage>;
type Directory<'fs> = fatfs::Dir<'fs, Storage, DefaultTimeProvider, LossyOemCpConverter>;
type Entry<'fs> = fatfs::DirEntry<'fs, Storage, DefaultTimeProvider, LossyOemCpConverter>;
type Error = fatfs::Error<std::io::Error>;

/// The first entry listed under each name.
type Entries = HashMap<String, DetachedDirEntry>;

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
    /// The entry at `path`.
    pub(super) fn find_entry<'fs>(&self, fs: &'fs FileSystem, path: &str) -> Result<Entry<'fs>> {
        let relative = path.trim_start_matches('/');
        let (parents, leaf) = relative.rsplit_once('/').unwrap_or(("", relative));
        if leaf.is_empty() {
            bail!("FAT path has no leaf: /{relative}");
        }
        let mut root = self.root.lock();
        let directory = root
            .descend(self, fs, parents)
            .map_err(|error| anyhow!("FAT directory {path}: {error}"))?;
        directory.find(self, fs, leaf).map_err(|error| match error {
            Error::NotFound => {
                anyhow!(Failure::not_found(format!("FAT file not found: {path}")))
            }
            error => anyhow!("FAT entry {path}: {error}"),
        })
    }

    /// The directory at `path` and the cluster it starts at, 0 for the root.
    pub(super) fn find_directory<'fs>(
        &self,
        fs: &'fs FileSystem,
        path: &str,
    ) -> Result<(Directory<'fs>, u32), Error> {
        let mut root = self.root.lock();
        let directory = root.descend(self, fs, path)?;
        let entry = directory.entry.as_ref().map(|entry| entry.attach(fs));
        let cluster = entry.and_then(|entry| entry.first_cluster());
        Ok((directory.open(fs), cluster.unwrap_or(0)))
    }
}

impl OpenDirectory {
    /// The directory at `path` below this one.
    fn descend(
        &mut self,
        volume: &FatVolume,
        fs: &FileSystem,
        path: &str,
    ) -> Result<&mut Self, Error> {
        let mut directory = self;
        for name in path.split('/').filter(|name| !name.is_empty()) {
            let entry = directory.find(volume, fs, name)?;
            if !entry.is_dir() {
                return Err(Error::InvalidInput);
            }
            directory = directory.subdirectory(name, entry);
        }
        Ok(directory)
    }

    /// The first entry listed as `name`, or else the first that has it as its long or
    /// short name in any case.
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
        if let Some(entry) = self.entries.get(name) {
            return Ok(entry.attach(fs));
        }
        let listed = |entry: &Entry<'_>| listed_name(entry) == name;
        // Damaged names are listed with replacement characters. `eq_name` does not match
        // them in long names, and in short ones takes them for any byte.
        let damaged = name.contains(char::REPLACEMENT_CHARACTER);
        let found = self.first(fs, |entry| {
            if damaged || undecoded_name(entry).is_some() {
                listed_name(entry).to_uppercase() == name.to_uppercase()
            } else {
                entry.eq_name(name)
            }
        })?;
        // Names in a damaged directory can differ in case only, so the entry listed as
        // `name` may be behind this one.
        if !listed(&found) && unreported(volume, |fs| self.first(fs, listed).is_ok()) {
            return self.first(fs, listed);
        }
        Ok(found)
    }

    /// Scans the directory up to the first entry that `matches`.
    fn first<'fs>(
        &self,
        fs: &'fs FileSystem,
        matches: impl Fn(&Entry<'fs>) -> bool,
    ) -> Result<Entry<'fs>, Error> {
        for entry in self.open(fs).iter() {
            let entry = entry?;
            if matches(&entry) {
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
        unreported(volume, |fs| {
            let mut entries = Entries::new();
            let readable = self.open(fs).iter().map_while(Result::ok);
            for entry in readable.take_while(|_| !volume.image.read_faults_collected()) {
                let name = listed_name(&entry);
                entries.entry(name).or_insert_with(|| entry.detach());
            }
            entries
        })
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

/// The name `entry` is listed under.
pub(super) fn listed_name(entry: &Entry<'_>) -> String {
    match undecoded_name(entry) {
        Some(name) => fat_names::decode(name),
        None => entry.file_name(),
    }
}

/// The short name of an entry without a long one if it is not ASCII, which is all that
/// `fatfs` decodes.
fn undecoded_name<'entry>(entry: &'entry Entry<'_>) -> Option<&'entry [u8]> {
    let name = entry.short_file_name_as_bytes();
    (entry.long_file_name_as_ucs2_units().is_none() && !name.is_ascii()).then_some(name)
}

/// Runs `read` without reporting the unreadable sectors it meets. It does not get the
/// file system of the lookup: that buffers the sector read last, and would serve an
/// unreadable one from there without reporting it.
fn unreported<R: Default>(volume: &FatVolume, read: impl FnOnce(&FileSystem) -> R) -> R {
    let read = |fs: &FileSystem| Ok(volume.image.collect_read_faults(|| read(fs)).0);
    volume.with_fs(read).unwrap_or_default()
}
