//! A minimal bbolt writer for tests (meta pages, leaf and branch pages, inline
//! buckets and overflow pages, laid out like bbolt writes them) and the
//! reader tests built on it.

use std::collections::BTreeMap;

use super::*;

const FREELIST_PAGE: u16 = 0x10;

pub(in crate::core) enum Item {
    Data(Vec<u8>),
    Bucket(Tree),
}

pub(in crate::core) struct Tree {
    entries: Vec<(Vec<u8>, Item)>,
    /// Stored as a leaf page inside the parent's value.
    inline: bool,
    /// Most entries per leaf page, and children per branch page.
    capacity: usize,
}

impl Tree {
    pub(in crate::core) fn inline(entries: Vec<(&str, Item)>) -> Self {
        Self::new(entries, true, usize::MAX)
    }

    pub(in crate::core) fn paged(entries: Vec<(&str, Item)>, capacity: usize) -> Self {
        Self::new(entries, false, capacity)
    }

    fn new(entries: Vec<(&str, Item)>, inline: bool, capacity: usize) -> Self {
        let mut entries = entries
            .into_iter()
            .map(|(key, item)| (key.as_bytes().to_vec(), item))
            .collect::<Vec<_>>();
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        Self {
            entries,
            inline,
            capacity: capacity.max(2),
        }
    }
}

pub(in crate::core) fn data(bytes: &[u8]) -> Item {
    Item::Data(bytes.to_vec())
}

pub(in crate::core) struct Writer {
    page_size: usize,
    pages: BTreeMap<u64, Vec<u8>>,
    next_page: u64,
}

impl Writer {
    pub(in crate::core) fn new(page_size: usize) -> Self {
        // Pages 0 and 1 hold the metas, page 2 the (empty) freelist.
        Self {
            page_size,
            pages: BTreeMap::new(),
            next_page: 3,
        }
    }

    /// The file whose two meta pages name `roots[i]` at transaction `txids[i]`.
    pub(in crate::core) fn finish(mut self, roots: [&Tree; 2], txids: [u64; 2]) -> Vec<u8> {
        let root_pages = roots.map(|tree| self.tree_pages(tree));
        let size = usize::try_from(self.next_page).unwrap() * self.page_size;
        let mut file = vec![0u8; size];
        for (index, (root, txid)) in root_pages.iter().zip(txids).enumerate() {
            let page = meta_page(index as u64, self.page_size, *root, self.next_page, txid);
            file[index * self.page_size..][..page.len()].copy_from_slice(&page);
        }
        let freelist = 2 * self.page_size;
        file[freelist..freelist + 8].copy_from_slice(&2u64.to_le_bytes());
        file[freelist + 8..freelist + 10].copy_from_slice(&FREELIST_PAGE.to_le_bytes());
        for (id, page) in self.pages {
            let start = usize::try_from(id).unwrap() * self.page_size;
            file[start..start + page.len()].copy_from_slice(&page);
        }
        file
    }

    fn allocate(&mut self, mut page: Vec<u8>) -> u64 {
        let id = self.next_page;
        let pages = page.len().div_ceil(self.page_size).max(1);
        page[..8].copy_from_slice(&id.to_le_bytes());
        page[12..16].copy_from_slice(&u32::try_from(pages - 1).unwrap().to_le_bytes());
        page.resize(pages * self.page_size, 0);
        self.pages.insert(id, page);
        self.next_page += pages as u64;
        id
    }

    fn tree_pages(&mut self, tree: &Tree) -> u64 {
        if tree.entries.is_empty() {
            return self.allocate(leaf_page(&[]));
        }
        let mut level = Vec::new();
        for chunk in tree.entries.chunks(tree.capacity) {
            let page = self.leaf(chunk);
            level.push((chunk[0].0.clone(), self.allocate(page)));
        }
        while level.len() > 1 {
            level = level
                .chunks(tree.capacity)
                .map(|chunk| (chunk[0].0.clone(), self.allocate(branch_page(chunk))))
                .collect();
        }
        level[0].1
    }

    fn leaf(&mut self, entries: &[(Vec<u8>, Item)]) -> Vec<u8> {
        let elements = entries
            .iter()
            .map(|(key, item)| match item {
                Item::Data(value) => (key.clone(), 0, value.clone()),
                Item::Bucket(tree) => (key.clone(), BUCKET_ELEMENT, self.bucket_value(tree)),
            })
            .collect::<Vec<_>>();
        leaf_page(&elements)
    }

    fn bucket_value(&mut self, tree: &Tree) -> Vec<u8> {
        let mut value = vec![0u8; BUCKET_HEADER];
        if tree.inline {
            let page = self.leaf(&tree.entries);
            value.extend(page);
        } else {
            let root = self.tree_pages(tree);
            value[..8].copy_from_slice(&root.to_le_bytes());
        }
        value
    }
}

fn leaf_page(elements: &[(Vec<u8>, u32, Vec<u8>)]) -> Vec<u8> {
    let table = PAGE_HEADER + ELEMENT * elements.len();
    let mut page = vec![0u8; table];
    page[8..10].copy_from_slice(&LEAF_PAGE.to_le_bytes());
    page[10..12].copy_from_slice(&u16::try_from(elements.len()).unwrap().to_le_bytes());
    for (index, (key, flags, value)) in elements.iter().enumerate() {
        let element = PAGE_HEADER + ELEMENT * index;
        let position = u32::try_from(page.len() - element).unwrap();
        page[element..element + 4].copy_from_slice(&flags.to_le_bytes());
        page[element + 4..element + 8].copy_from_slice(&position.to_le_bytes());
        page[element + 8..element + 12]
            .copy_from_slice(&u32::try_from(key.len()).unwrap().to_le_bytes());
        page[element + 12..element + 16]
            .copy_from_slice(&u32::try_from(value.len()).unwrap().to_le_bytes());
        page.extend_from_slice(key);
        page.extend_from_slice(value);
    }
    page
}

fn branch_page(children: &[(Vec<u8>, u64)]) -> Vec<u8> {
    let table = PAGE_HEADER + ELEMENT * children.len();
    let mut page = vec![0u8; table];
    page[8..10].copy_from_slice(&BRANCH_PAGE.to_le_bytes());
    page[10..12].copy_from_slice(&u16::try_from(children.len()).unwrap().to_le_bytes());
    for (index, (key, child)) in children.iter().enumerate() {
        let element = PAGE_HEADER + ELEMENT * index;
        let position = u32::try_from(page.len() - element).unwrap();
        page[element..element + 4].copy_from_slice(&position.to_le_bytes());
        page[element + 4..element + 8]
            .copy_from_slice(&u32::try_from(key.len()).unwrap().to_le_bytes());
        page[element + 8..element + 16].copy_from_slice(&child.to_le_bytes());
        page.extend_from_slice(key);
    }
    page
}

fn meta_page(id: u64, page_size: usize, root: u64, high_water: u64, txid: u64) -> Vec<u8> {
    let mut page = vec![0u8; PAGE_HEADER + META_CHECKED + 8];
    page[..8].copy_from_slice(&id.to_le_bytes());
    page[8..10].copy_from_slice(&META_PAGE.to_le_bytes());
    let meta = &mut page[PAGE_HEADER..];
    meta[..4].copy_from_slice(&MAGIC.to_le_bytes());
    meta[4..8].copy_from_slice(&VERSION.to_le_bytes());
    meta[8..12].copy_from_slice(&u32::try_from(page_size).unwrap().to_le_bytes());
    meta[16..24].copy_from_slice(&root.to_le_bytes());
    meta[32..40].copy_from_slice(&2u64.to_le_bytes());
    meta[40..48].copy_from_slice(&high_water.to_le_bytes());
    meta[48..56].copy_from_slice(&txid.to_le_bytes());
    let checksum = fnv1a64(&meta[..META_CHECKED]);
    meta[META_CHECKED..META_CHECKED + 8].copy_from_slice(&checksum.to_le_bytes());
    page
}

fn keys(bucket: Bucket<'_>) -> Vec<String> {
    bucket
        .entries()
        .unwrap()
        .into_iter()
        .map(|entry| String::from_utf8_lossy(entry.key).into_owned())
        .collect()
}

#[test]
fn nested_inline_and_paged_buckets_come_back_in_key_order() {
    let names = (0..40)
        .map(|index| format!("moby/{index}/key-{index:03}"))
        .collect::<Vec<_>>();
    let snapshots = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let id = [u8::try_from(index).unwrap()];
            let fields = Tree::inline(vec![("id", data(&id)), ("kind", data(&[3]))]);
            (name.as_str(), Item::Bucket(fields))
        })
        .collect();
    let v1 = Tree::inline(vec![
        ("snapshots", Item::Bucket(Tree::paged(snapshots, 3))),
        ("version", data(b"1")),
    ]);
    let root = Tree::paged(vec![("v1", Item::Bucket(v1))], 3);
    let file = Writer::new(4096).finish([&root, &root], [4, 3]);

    let db = BoltDb::open(&file).unwrap();
    let v1 = db.root().bucket(b"v1").unwrap().expect("v1 bucket");
    assert_eq!(keys(v1), ["snapshots", "version"]);
    let snapshots = v1.bucket(b"snapshots").unwrap().expect("snapshots bucket");
    let listed = keys(snapshots);
    let mut expected = names.clone();
    expected.sort();
    assert_eq!(listed, expected);
    let fields = snapshots
        .bucket(b"moby/17/key-017")
        .unwrap()
        .expect("snapshot bucket");
    match fields.get(b"id").unwrap() {
        Some(Value::Data(id)) => assert_eq!(uvarint(id).unwrap(), 17),
        _ => panic!("id is not data"),
    }
    assert!(fields.bucket(b"id").unwrap().is_none());
    assert!(snapshots.get(b"missing").unwrap().is_none());
}

#[test]
fn overflow_pages_carry_values_larger_than_a_page() {
    let large = (0..10_000u32)
        .map(|value| (value % 251) as u8)
        .collect::<Vec<_>>();
    let root = Tree::paged(vec![("blob", data(&large)), ("small", data(b"x"))], 8);
    let file = Writer::new(4096).finish([&root, &root], [1, 0]);
    let db = BoltDb::open(&file).unwrap();
    match db.root().get(b"blob").unwrap() {
        Some(Value::Data(value)) => assert_eq!(value, &large[..]),
        _ => panic!("blob missing"),
    }
}

#[test]
fn newest_valid_meta_wins_and_a_damaged_one_falls_back() {
    let old = Tree::paged(vec![("generation", data(b"old"))], 4);
    let new = Tree::paged(vec![("generation", data(b"new"))], 4);
    let generation = |file: &[u8]| match BoltDb::open(file).unwrap().root().get(b"generation") {
        Ok(Some(Value::Data(value))) => String::from_utf8(value.to_vec()).unwrap(),
        _ => panic!("generation missing"),
    };
    let file = Writer::new(4096).finish([&old, &new], [5, 9]);
    assert_eq!(generation(&file), "new");
    let mut damaged = file.clone();
    damaged[4096 + PAGE_HEADER + 48] ^= 1;
    assert_eq!(generation(&damaged), "old");
    damaged[PAGE_HEADER] ^= 1;
    assert!(BoltDb::open(&damaged).is_err());
    assert!(BoltDb::open(&file[..50]).is_err());
}

#[test]
fn cycles_and_out_of_range_offsets_are_errors() {
    let names = ["a", "b", "c", "d", "e", "f"];
    let root = Tree::paged(names.iter().map(|name| (*name, data(b"v"))).collect(), 3);
    let file = Writer::new(4096).finish([&root, &root], [1, 0]);
    let root_page = BoltDb::open(&file).unwrap().root;
    let branch = usize::try_from(root_page).unwrap() * 4096;
    assert_eq!(read_u16(&file, branch + 8).unwrap(), BRANCH_PAGE);
    assert_eq!(keys(BoltDb::open(&file).unwrap().root()), names);

    // The second child points back at the branch itself.
    let child = branch + PAGE_HEADER + ELEMENT + 8;
    let mut cyclic = file.clone();
    cyclic[child..child + 8].copy_from_slice(&root_page.to_le_bytes());
    assert!(BoltDb::open(&cyclic).unwrap().root().entries().is_err());

    let mut outside = file.clone();
    outside[child..child + 8].copy_from_slice(&1_000_000u64.to_le_bytes());
    assert!(BoltDb::open(&outside).unwrap().root().entries().is_err());

    // A key length that runs past its leaf page.
    let first_leaf = usize::try_from(read_u64(&file, branch + PAGE_HEADER + 8).unwrap()).unwrap();
    assert_eq!(read_u16(&file, first_leaf * 4096 + 8).unwrap(), LEAF_PAGE);
    let key_size = first_leaf * 4096 + PAGE_HEADER + 8;
    let mut long_key = file.clone();
    long_key[key_size..key_size + 4].copy_from_slice(&1_000_000u32.to_le_bytes());
    assert!(BoltDb::open(&long_key).unwrap().root().entries().is_err());
}

#[test]
fn uvarint_follows_go_binary_encoding() {
    assert_eq!(uvarint(&[0]).unwrap(), 0);
    assert_eq!(uvarint(&[0x7F]).unwrap(), 127);
    assert_eq!(uvarint(&[0x80, 0x01]).unwrap(), 128);
    assert_eq!(uvarint(&[0x93, 0x05]).unwrap(), 659);
    let max = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];
    assert_eq!(uvarint(&max).unwrap(), u64::MAX);
    let mut overflow = max;
    overflow[9] = 0x02;
    assert!(uvarint(&overflow).is_err());
    assert!(uvarint(&[0x80]).is_err());
    assert!(uvarint(&[]).is_err());
}
