//! Where directories end: at an end marker or, without free entries, with their
//! data.

use crate::cluster::tests::Disk;
use crate::{DirectoryError, Item, Root, RootError};

type Entry = [u8; 32];

/// The entry set of an empty file.
fn file(name: u8) -> [Entry; 3] {
    let mut set = [[0; 32]; 3];
    set[0][..2].copy_from_slice(&[0x85, 2]);
    set[1][..4].copy_from_slice(&[0xc0, 1, 0, 1]);
    set[2][..3].copy_from_slice(&[0xc1, 0, name]);
    set
}

/// The entry set of a directory from cluster 3 on.
fn directory(flags: u8, length: u64) -> [Entry; 3] {
    let mut set = file(b'd');
    set[0][4] = 0x10;
    set[1][1] = flags;
    set[1][8..16].copy_from_slice(&length.to_le_bytes());
    set[1][20] = 3;
    set[1][24..32].copy_from_slice(&length.to_le_bytes());
    set
}

/// A cluster that ends with `entries`. The ones before them are not in use.
fn cluster(entries: &[Entry]) -> Vec<Entry> {
    let mut cluster = vec![[1; 32]; 16 - entries.len()];
    cluster.extend(entries);
    cluster
}

/// A volume whose root directory ends with `root`. The clusters of `directory`
/// are the last ones on the disk.
fn volume(root: &[Entry], directory: &[Vec<Entry>]) -> Disk {
    let mut disk = vec![0; 25 * 512];
    disk[3..11].copy_from_slice(b"EXFAT   ");
    disk[108] = 9;
    disk[110] = 1;
    disk[510..512].copy_from_slice(&[0x55, 0xaa]);
    let boot = [(72, 28), (80, 24), (84, 1), (88, 25), (92, 3), (96, 2)];
    let fat = [(2, u32::MAX), (3, 4), (4, u32::MAX)]
        .map(|(cluster, next)| (24 * 512 + cluster * 4, next));
    for (offset, value) in boot.into_iter().chain(fat) {
        disk[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut entries = vec![[0; 32]; 2];
    entries[0][0] = 0x81; // allocation bitmap
    entries[1][0] = 0x82; // up-case table
    entries.extend(root);
    disk.extend(cluster(&entries).concat());
    disk.extend(directory.concat().concat());
    Disk(disk)
}

/// The names in the directory below the root directory.
fn names(disk: Disk) -> Result<Vec<String>, DirectoryError> {
    let root = Root::open(disk).unwrap();
    let [Item::Directory(directory)] = root.items() else {
        panic!("the root directory holds one directory");
    };
    let items = directory.open()?.into_iter().map(|item| match item {
        Item::Directory(directory) => directory.name().to_string(),
        Item::File(file) => file.name().to_string(),
    });
    Ok(items.collect())
}

#[test]
fn directories_without_an_end_marker_end_with_their_data() {
    // The clusters are linked in the FAT, or adjacent.
    for flags in [1, 3] {
        let clusters = [cluster(&file(b'a')), cluster(&file(b'b'))];
        let disk = volume(&directory(flags, 1024), &clusters);
        assert_eq!(names(disk).unwrap(), ["a", "b"]);
    }
}

#[test]
fn entry_sets_that_run_past_the_end_of_a_directory_are_refused() {
    let set = file(b'a');
    for entries in [&set[..1], &set[..2]] {
        let disk = volume(&directory(1, 1024), &[cluster(&[]), cluster(entries)]);
        let listed = names(disk);
        assert!(matches!(
            listed,
            Err(DirectoryError::LoadFileEntryFailed(_))
        ));
        let root = Root::open(volume(entries, &[]));
        assert!(matches!(root, Err(RootError::LoadFileEntryFailed(_))));
    }
}

#[test]
fn directories_that_end_within_an_entry_or_behind_the_disk_are_refused() {
    let clusters = [cluster(&file(b'a')), cluster(&[])];
    for (length, stored) in [(1000, &clusters[..]), (1024, &clusters[..1])] {
        let listed = names(volume(&directory(1, length), stored));
        assert!(matches!(listed, Err(DirectoryError::ReadEntryFailed(_))));
    }
}
