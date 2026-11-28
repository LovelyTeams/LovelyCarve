//! Locator, companion and split-container behaviour, plus the in-memory
//! containers the nested opener tests share.

use super::*;

/// A nested file held in memory. Reads overlapping `unreadable` fail, like a
/// parent range the parent could only answer with synthesized bytes.
pub(crate) struct MemoryFile {
    name: String,
    bytes: Vec<u8>,
    unreadable: Option<std::ops::Range<u64>>,
}

impl MemoryFile {
    pub(crate) fn new(name: &str, bytes: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_owned(),
            bytes,
            unreadable: None,
        })
    }

    pub(crate) fn with_unreadable(
        name: &str,
        bytes: Vec<u8>,
        unreadable: std::ops::Range<u64>,
    ) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_owned(),
            bytes,
            unreadable: Some(unreadable),
        })
    }
}

impl NestedFile for MemoryFile {
    fn name(&self) -> &str {
        &self.name
    }

    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> anyhow::Result<usize> {
        let end = offset.saturating_add(buffer.len() as u64);
        if let Some(bad) = &self.unreadable {
            anyhow::ensure!(
                end <= bad.start || offset >= bad.end,
                Failure::corrupt("synthesized parent bytes")
            );
        }
        let start = usize::try_from(offset)?.min(self.bytes.len());
        let available = &self.bytes[start..];
        let read = available.len().min(buffer.len());
        buffer[..read].copy_from_slice(&available[..read]);
        Ok(read)
    }
}

/// A directory of in-memory files.
pub(crate) struct MemoryDirectory {
    files: Vec<Arc<MemoryFile>>,
}

impl NestedDirectory for MemoryDirectory {
    fn file_names(&self) -> anyhow::Result<Vec<String>> {
        Ok(self.files.iter().map(|file| file.name.clone()).collect())
    }

    fn open(&self, name: &str) -> anyhow::Result<Option<Arc<dyn NestedFile>>> {
        let exact = self.files.iter().find(|file| file.name == name);
        let found = exact.or_else(|| {
            self.files
                .iter()
                .find(|file| file.name.eq_ignore_ascii_case(name))
        });
        Ok(found.map(|file| Arc::clone(file) as Arc<dyn NestedFile>))
    }
}

/// A container opened from `selected` in a directory of `files`.
pub(crate) fn memory_container(selected: &str, files: Vec<Arc<MemoryFile>>) -> NestedContainer {
    let file = files
        .iter()
        .find(|file| file.name == selected)
        .map(|file| Arc::clone(file) as Arc<dyn NestedFile>)
        .unwrap_or_else(|| panic!("{selected} is not among the test files"));
    NestedContainer::new(file, Some(Arc::new(MemoryDirectory { files })))
}

/// The files of a host fixture directory whose names start with `prefix`.
pub(crate) fn fixture_files(directory: &std::path::Path, prefix: &str) -> Vec<Arc<MemoryFile>> {
    let mut files = std::fs::read_dir(directory)
        .expect("read fixture directory")
        .map(|entry| entry.expect("fixture entry").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        })
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            MemoryFile::new(name, std::fs::read(&path).expect("read fixture"))
        })
        .collect::<Vec<_>>();
    files.sort_by(|left, right| left.name.cmp(&right.name));
    files
}

#[test]
fn locators_round_trip_node_ids_case_insensitively() {
    let origin = NestedOrigin {
        parent_image_id: ImageId::new("0f6c6a51-6f3f-4c55-9d6e-0c1f0b4e8a10"),
        node_id: NodeId::new("ntfs:part:2:3F2A"),
        directory_id: Some(NodeId::new("ntfs:part:2:5")),
        name: "Disk/One.E01".into(),
    };
    let locator = origin.locator();
    assert!(locator.starts_with("nested://0f6c6a51-6f3f-4c55-9d6e-0c1f0b4e8a10/"));
    assert!(locator.ends_with("/Disk_One.E01"));
    assert_eq!(
        NestedOrigin::parse(&locator).expect("parse locator"),
        NestedOrigin {
            name: "Disk_One.E01".into(),
            ..origin.clone()
        }
    );
    // Evidence path keys fold case on Windows; hex-encoded ids survive it.
    let folded = locator.to_ascii_uppercase();
    let reparsed = NestedOrigin::parse(&folded).expect("parse folded locator");
    assert_eq!(reparsed.node_id, origin.node_id);
    assert_eq!(reparsed.directory_id, origin.directory_id);

    let without_directory = NestedOrigin {
        directory_id: None,
        ..origin
    };
    assert_eq!(
        NestedOrigin::parse(&without_directory.locator())
            .expect("parse")
            .directory_id,
        None
    );
}

#[test]
fn malformed_locators_are_rejected() {
    for locator in [
        "D:/evidence/disk.E01",
        "nested://",
        "nested://parent",
        "nested://parent/-",
        "nested://parent/-/zz/name",
        "nested://parent/-//name",
        "nested:///-/6e/name",
    ] {
        assert!(NestedOrigin::parse(locator).is_err(), "{locator}");
    }
}

#[test]
fn companions_must_sit_beside_the_container() {
    let files = vec![
        MemoryFile::new("disk.vmdk", vec![1]),
        MemoryFile::new("disk-flat.vmdk", vec![2, 3]),
    ];
    let container = memory_container("disk.vmdk", files);
    assert_eq!(
        container
            .companion("./DISK-FLAT.vmdk")
            .expect("companion")
            .len(),
        2
    );
    for reference in [
        "../disk-flat.vmdk",
        "sub/disk-flat.vmdk",
        "C:\\disk.vmdk",
        "..",
    ] {
        let error = container.companion(reference).expect_err(reference);
        assert_eq!(
            crate::core::common::error::code_of(&error),
            Some(crate::core::common::error::ErrorCode::UnsupportedFormat),
            "{reference}"
        );
    }
    let missing = container.companion("other.vmdk").expect_err("missing");
    assert_eq!(
        crate::core::common::error::code_of(&missing),
        Some(crate::core::common::error::ErrorCode::NotFound)
    );
    assert_eq!(container.opened_bytes(), 3);
}

#[test]
fn split_members_read_back_to_back() {
    let members: Vec<Arc<dyn NestedFile>> = vec![
        MemoryFile::new("disk.001", (0..10).collect()),
        MemoryFile::new("disk.002", Vec::new()),
        MemoryFile::new("disk.003", (10..25).collect()),
    ];
    let file = ConcatFile::new(members).expect("concat");
    assert_eq!(file.len(), 25);
    assert_eq!(file.name(), "disk.001");
    let mut buffer = [0u8; 12];
    assert_eq!(
        file.read_at(5, &mut buffer).expect("read across members"),
        12
    );
    assert_eq!(buffer.to_vec(), (5..17).collect::<Vec<u8>>());
    assert_eq!(file.read_at(20, &mut buffer).expect("read to the end"), 5);
    assert_eq!(buffer[..5].to_vec(), (20..25).collect::<Vec<u8>>());
    assert_eq!(file.read_at(25, &mut buffer).expect("read at the end"), 0);
}

#[test]
fn cursor_seeks_from_every_origin() {
    let mut cursor = NestedCursor::new(MemoryFile::new("x", (0..100).collect()));
    assert_eq!(cursor.seek(SeekFrom::End(-10)).expect("seek end"), 90);
    let mut buffer = [0u8; 4];
    cursor.read_exact(&mut buffer).expect("read");
    assert_eq!(buffer, [90, 91, 92, 93]);
    assert_eq!(cursor.seek(SeekFrom::Current(-94)).expect("seek back"), 0);
    assert!(cursor.seek(SeekFrom::Current(-1)).is_err());
}
