//! A small hive written cell by cell: allocated keys with values of each type,
//! a deleted key whose parent link still names `Software`, and an orphaned
//! deleted value.

use super::header::{checksum, BASE_BLOCK_SIZE};
use super::*;
use crate::core::common::error::{code_of, ErrorCode};

const HBIN_SIZE: usize = 4096;
const NONE: u32 = u32::MAX;
const KEY_HIVE_ENTRY: u16 = 0x0004;
const KEY_NO_DELETE: u16 = 0x0008;
const KEY_COMP_NAME: u16 = 0x0020;
const REG_SZ: u32 = 1;
const REG_BINARY: u32 = 3;
const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;
const REG_QWORD: u32 = 11;
/// 2024-04-28T08:30:12.3456789Z
const WRITTEN: u64 = 133_587_666_123_456_789;

/// One hive bin; offsets are relative to its start, as hive cells use them.
struct Bin {
    data: Vec<u8>,
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

impl Bin {
    fn new() -> Self {
        let mut data = vec![0u8; 32];
        data[..4].copy_from_slice(b"hbin");
        data[8..12].copy_from_slice(&(HBIN_SIZE as u32).to_le_bytes());
        Self { data }
    }

    fn cell(&mut self, body: &[u8], free: bool) -> u32 {
        let offset = self.data.len();
        let size = (4 + body.len()).div_ceil(8) * 8;
        let signed = if free { size as i32 } else { -(size as i32) };
        self.data.extend_from_slice(&signed.to_le_bytes());
        self.data.extend_from_slice(body);
        self.data.resize(offset + size, 0);
        offset as u32
    }

    fn put(&mut self, at: u32, value: u32) {
        let at = at as usize;
        self.data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// A key node; subkey and value lists are filled in with `link`.
    fn key(&mut self, name: &str, flags: u16, parent: u32, free: bool) -> u32 {
        let mut body = vec![0u8; 76];
        body[..2].copy_from_slice(b"nk");
        body[2..4].copy_from_slice(&(flags | KEY_COMP_NAME).to_le_bytes());
        body[4..12].copy_from_slice(&WRITTEN.to_le_bytes());
        body[16..20].copy_from_slice(&parent.to_le_bytes());
        for field in [28, 32, 40, 44, 48] {
            body[field..field + 4].copy_from_slice(&NONE.to_le_bytes());
        }
        body[72..74].copy_from_slice(&(name.len() as u16).to_le_bytes());
        body.extend_from_slice(name.as_bytes());
        self.cell(&body, free)
    }

    fn link(&mut self, key: u32, subkeys: &[(u32, &str)], values: &[u32]) {
        let body = key + 4;
        if !subkeys.is_empty() {
            let mut list = b"lf".to_vec();
            list.extend_from_slice(&(subkeys.len() as u16).to_le_bytes());
            for (offset, name) in subkeys {
                list.extend_from_slice(&offset.to_le_bytes());
                let mut hint = [0u8; 4];
                for (slot, byte) in hint.iter_mut().zip(name.bytes()) {
                    *slot = byte;
                }
                list.extend_from_slice(&hint);
            }
            let list = self.cell(&list, false);
            self.put(body + 20, subkeys.len() as u32);
            self.put(body + 28, list);
        }
        if !values.is_empty() {
            let list: Vec<u8> = values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            let list = self.cell(&list, false);
            self.put(body + 36, values.len() as u32);
            self.put(body + 40, list);
        }
    }

    fn value(&mut self, name: &str, kind: u32, data: &[u8], free: bool) -> u32 {
        let mut body = vec![0u8; 20];
        body[..2].copy_from_slice(b"vk");
        body[2..4].copy_from_slice(&(name.len() as u16).to_le_bytes());
        if data.len() <= 4 {
            let mut resident = [0u8; 4];
            resident[..data.len()].copy_from_slice(data);
            body[4..8].copy_from_slice(&(data.len() as u32 | 0x8000_0000).to_le_bytes());
            body[8..12].copy_from_slice(&resident);
        } else {
            let cell = self.cell(data, free);
            body[4..8].copy_from_slice(&(data.len() as u32).to_le_bytes());
            body[8..12].copy_from_slice(&cell.to_le_bytes());
        }
        body[12..16].copy_from_slice(&kind.to_le_bytes());
        body[16..18].copy_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(name.as_bytes());
        self.cell(&body, free)
    }

    fn finish(mut self) -> Vec<u8> {
        let used = self.data.len();
        assert!(used + 8 <= HBIN_SIZE, "fixture outgrew its hive bin");
        let rest = HBIN_SIZE - used;
        self.data.extend_from_slice(&(rest as i32).to_le_bytes());
        self.data.resize(HBIN_SIZE, 0);
        self.data
    }
}

fn base_block(primary: u32, secondary: u32) -> Vec<u8> {
    let mut block = vec![0u8; BASE_BLOCK_SIZE];
    block[..4].copy_from_slice(b"regf");
    block[4..8].copy_from_slice(&primary.to_le_bytes());
    block[8..12].copy_from_slice(&secondary.to_le_bytes());
    block[12..20].copy_from_slice(&WRITTEN.to_le_bytes());
    block[20..24].copy_from_slice(&1u32.to_le_bytes());
    block[24..28].copy_from_slice(&5u32.to_le_bytes());
    block[32..36].copy_from_slice(&1u32.to_le_bytes());
    block[36..40].copy_from_slice(&0x20u32.to_le_bytes());
    block[40..44].copy_from_slice(&(HBIN_SIZE as u32).to_le_bytes());
    block[44..48].copy_from_slice(&1u32.to_le_bytes());
    let name = utf16("\\??\\C:\\Fixture\\TEST.DAT");
    block[48..48 + name.len()].copy_from_slice(&name);
    let sum = checksum(&block);
    block[508..512].copy_from_slice(&sum.to_le_bytes());
    block
}

/// A small synthetic hive: `Software` (string, dword, binary, multi-string
/// and default values) with `Tools`, `System`, a deleted key and value.
pub(crate) fn fixture() -> Vec<u8> {
    let mut bin = Bin::new();
    let root = bin.key("ROOT", KEY_HIVE_ENTRY | KEY_NO_DELETE, 0, false);
    let software = bin.key("Software", 0, root, false);
    let system = bin.key("System", 0, root, false);
    let tools = bin.key("Tools", 0, software, false);

    let path = bin.value("Path", REG_SZ, &utf16("C:\\Tools\\nc.exe\0"), false);
    let count = bin.value("Count", REG_DWORD, &42u32.to_le_bytes(), false);
    let mut blob = vec![0xde, 0xad, 0xbe, 0xef];
    blob.extend_from_slice(&utf16("secret.txt"));
    let blob = bin.value("Blob", REG_BINARY, &blob, false);
    let list = bin.value("List", REG_MULTI_SZ, &utf16("alpha\0beta\0\0"), false);
    let default = bin.value("", REG_SZ, &utf16("default\0"), false);
    let stamp = bin.value(
        "Stamp",
        REG_QWORD,
        &0x1122_3344_5566_7788u64.to_le_bytes(),
        false,
    );

    bin.link(root, &[(software, "Software"), (system, "System")], &[]);
    bin.link(
        software,
        &[(tools, "Tools")],
        &[path, count, blob, list, default],
    );
    bin.link(tools, &[], &[stamp]);

    // A key deleted from Software, with its value list and value.
    let payload = bin.value("Payload", REG_SZ, &utf16("powershell -enc AAAA\0"), true);
    let gone = bin.key("Evil", 0, software, true);
    let values = bin.cell(&payload.to_le_bytes(), true);
    bin.put(gone + 4 + 36, 1);
    bin.put(gone + 4 + 40, values);
    // A deleted value no key lists any more.
    bin.value("Orphan", REG_DWORD, &7u32.to_le_bytes(), true);

    let mut hive = base_block(1, 1);
    hive.extend_from_slice(&bin.finish());
    hive
}

fn open(bytes: Vec<u8>) -> (RegistryHive, RegistryDigest) {
    RegistryHive::open(bytes, Vec::new()).expect("fixture hive opens")
}

fn key_path(path: &str) -> RegistryKeyAddress {
    RegistryKeyAddress::Key { path: path.into() }
}

#[test]
fn typed_keys_carry_the_data_as_stored() {
    use super::value::{TypedData, TypedValue};

    let (mut hive, _) = open(fixture());
    let software = hive.typed_key("software").expect("Software, any case");
    assert_eq!(software.name, "Software");
    assert_eq!(software.subkeys, vec!["Tools".to_owned()]);
    let typed = |name: &str, type_name: &str, data: TypedData| TypedValue {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        deleted: false,
        data,
    };
    let mut blob = vec![0xde, 0xad, 0xbe, 0xef];
    blob.extend_from_slice(&utf16("secret.txt"));
    assert_eq!(
        software.values,
        vec![
            typed(
                "Path",
                "REG_SZ",
                TypedData::Text("C:\\Tools\\nc.exe".to_owned())
            ),
            typed("Count", "REG_DWORD", TypedData::Unsigned(42)),
            typed("Blob", "REG_BINARY", TypedData::Binary(blob)),
            typed(
                "List",
                "REG_MULTI_SZ",
                TypedData::Strings(vec!["alpha".to_owned(), "beta".to_owned()])
            ),
            typed("", "REG_SZ", TypedData::Text("default".to_owned())),
        ]
    );
    assert!(hive.typed_key("Software\\Missing").is_err());
}

#[test]
fn base_block_and_root_are_described() {
    let (_, digest) = open(fixture());
    assert_eq!(
        (
            digest.version.as_str(),
            digest.file_name.as_str(),
            digest.root_name.as_str(),
            digest.last_written.as_deref(),
            digest.dirty,
            digest.checksum_ok,
        ),
        (
            "1.5",
            "\\??\\C:\\Fixture\\TEST.DAT",
            "ROOT",
            Some("2024-04-28T08:30:12.3456789Z"),
            false,
            true,
        )
    );
    let names: Vec<&str> = digest
        .root
        .subkeys
        .iter()
        .map(|key| key.name.as_str())
        .collect();
    assert_eq!(names, vec!["Software", "System"]);
    assert_eq!(digest.root.subkeys[0].subkeys, 1);
    assert_eq!(digest.root.subkeys[0].values, 5);
}

#[test]
fn values_render_by_type() {
    let (mut hive, _) = open(fixture());
    let view = hive.key(&key_path("Software")).expect("Software lists");
    let rows: Vec<(String, String, String)> = view
        .values
        .iter()
        .map(|row| (row.name.clone(), row.type_name.clone(), row.data.clone()))
        .collect();
    let row =
        |name: &str, kind: &str, data: &str| (name.to_owned(), kind.to_owned(), data.to_owned());
    assert_eq!(
        rows,
        vec![
            row("Path", "REG_SZ", "C:\\Tools\\nc.exe"),
            row("Count", "REG_DWORD", "0x0000002a (42)"),
            row(
                "Blob",
                "REG_BINARY",
                "de ad be ef 73 00 65 00 63 00 72 00 65 00 74 00 2e 00 74 00 78 00 74 00"
            ),
            row("List", "REG_MULTI_SZ", "alpha | beta"),
            row("", "REG_SZ", "default"),
        ]
    );
    let list = hive.value(&key_path("Software"), 3).expect("List detail");
    assert_eq!(
        list.strings,
        Some(vec!["alpha".to_owned(), "beta".to_owned()])
    );
    let stamp = hive
        .value(&key_path("Software\\Tools"), 0)
        .expect("Stamp detail");
    assert_eq!(
        (stamp.text.as_deref(), stamp.hex.as_str()),
        (
            Some("0x1122334455667788 (1234605616436508552)"),
            "8877665544332211"
        )
    );
    let missing = hive
        .value(&key_path("Software"), 9)
        .err()
        .expect("no tenth value");
    assert_eq!(code_of(&missing), Some(ErrorCode::NotFound));
    let missing = hive
        .key(&key_path("Software\\Nope"))
        .err()
        .expect("no such key");
    assert_eq!(code_of(&missing), Some(ErrorCode::NotFound));
}

#[test]
fn deleted_cells_are_listed_with_their_location() {
    let (mut hive, digest) = open(fixture());
    assert_eq!(digest.deleted_keys.len(), 1);
    let evil = &digest.deleted_keys[0];
    assert_eq!(
        (evil.name.as_str(), evil.location.as_deref(), evil.deleted),
        ("Evil", Some("Software"), true)
    );
    let view = hive.key(&evil.address).expect("deleted key lists");
    assert_eq!(view.path, "Software\\Evil");
    assert_eq!(
        view.values
            .iter()
            .map(|row| (row.name.as_str(), row.data.as_str(), row.deleted))
            .collect::<Vec<_>>(),
        vec![("Payload", "powershell -enc AAAA", true)]
    );
    let orphans = hive
        .key(&RegistryKeyAddress::DeletedValues)
        .expect("deleted values list");
    let names: Vec<&str> = orphans.values.iter().map(|row| row.name.as_str()).collect();
    assert!(names.contains(&"Orphan"), "{names:?}");
    assert_eq!(digest.deleted_values as usize, orphans.values.len());
    // The root's own list keeps only its allocated values.
    assert!(digest.root.values.is_empty());
}

#[test]
fn search_finds_names_data_and_deleted_cells() {
    let (mut hive, _) = open(fixture());
    let mut run = |query: &str| {
        let mut search = RegistrySearch::new(query).expect("valid query");
        while !search.step(&mut hive, 1).expect("search step") {}
        search.finish(false)
    };
    let tools = run("tools");
    assert_eq!(
        tools
            .hits
            .iter()
            .map(|hit| (hit.path.as_str(), hit.matched))
            .collect::<Vec<_>>(),
        vec![
            ("Software", RegistryMatch::ValueData),
            ("Software\\Tools", RegistryMatch::Key),
        ]
    );
    // Text inside binary data, and a deleted key's value.
    assert_eq!(
        run("SECRET.TXT").hits[0].value_name.as_deref(),
        Some("Blob")
    );
    let payload = run("-enc");
    assert!(
        payload.hits.iter().all(|hit| hit.deleted),
        "{:?}",
        payload.hits
    );
    assert!(payload.hits.iter().any(|hit| hit.path == "Software\\Evil"));
    assert_eq!(run("1122334455667788").hits[0].path, "Software\\Tools");
    assert!(RegistrySearch::new("  ").is_err());
}

#[test]
fn damaged_hives_fail_or_degrade() {
    let error = RegistryHive::open(vec![0u8; 8192], Vec::new())
        .err()
        .expect("not a hive");
    assert_eq!(code_of(&error), Some(ErrorCode::UnsupportedFormat));

    // A transaction log is not a hive.
    let mut log = fixture();
    log[28..32].copy_from_slice(&2u32.to_le_bytes());
    assert!(RegistryHive::open(log, Vec::new()).is_err());

    // A bad checksum and a dirty header are reported, and the tree still reads.
    let mut dirty = fixture();
    dirty[8..12].copy_from_slice(&0u32.to_le_bytes());
    let (_, digest) = open(dirty);
    assert!(digest.dirty && !digest.checksum_ok);
    assert_eq!(digest.root.subkeys.len(), 2);

    // Garbage in the hive bin never panics.
    let mut bytes = fixture();
    for offset in (BASE_BLOCK_SIZE + 40..BASE_BLOCK_SIZE + HBIN_SIZE).step_by(37) {
        bytes[offset] ^= 0xA5;
    }
    if let Ok((mut hive, _)) = RegistryHive::open(bytes, Vec::new()) {
        let _listing = hive.key(&key_path("Software"));
        let mut search = RegistrySearch::new("a").expect("valid query");
        let _done = search.step(&mut hive, 100);
    }
}
