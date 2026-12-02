//! Case ledger `case.db`, including connection policy, schema, case profile, and settings.
//!
//! The ledger is the only database that needs backing up. Its row counts scale with evidence items
//! and manual operations: case profile, evidence registration
//! (`core::casework::case_ledger_evidence`), volume publication
//! (`core::casework::case_ledger_volumes`), plugin tasks (`core::extensions::task_scheduler`), tags
//! (`core::casework::tag_store`), evidence facts such as drive letters and read faults, settings,
//! and the audit chain (`core::casework::case_journal`). Data that scales with file count lives in
//! `evidence/<uid>/`.
//!
//! Keep ledger writes within milliseconds. Begin every read-modify-write with `BEGIN IMMEDIATE` to
//! acquire the write lock up front and avoid `SQLITE_BUSY` on a lock upgrade. Do not perform file
//! I/O or wait on other locks in the transaction. With short writes, [`BUSY_TIMEOUT`] bounds the
//! time queued behind another writer.
//!
//! `application_id` identifies a LovelyCarve case ledger. `user_version` identifies the schema
//! version. Open only the current version, without migration or compatibility conversion.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};

/// `PRAGMA application_id`:ASCII "LCCD"(LovelyCarve Case Database)。
pub const APPLICATION_ID: i32 = 0x4C43_4344;
/// Ledger schema version.
pub const SCHEMA_VERSION: i32 = 1;
/// Ledger connection busy timeout. Transactions are short, so normal writes should acquire the lock
/// well before it expires.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

/// Ledger schema. Foreign keys cascade when an evidence row is removed, including its published
/// volumes, tags, drive letters, read faults, and tasks. The audit chain retains the evidence UID
/// without a cascading foreign key.
const SCHEMA: &str = r#"
CREATE TABLE case_profile (
    singleton    INTEGER PRIMARY KEY CHECK (singleton = 1),
    case_uid     TEXT NOT NULL,
    case_number  TEXT NOT NULL,
    name         TEXT NOT NULL,
    examiner     TEXT NOT NULL,
    description  TEXT NOT NULL DEFAULT '',
    locked       INTEGER NOT NULL DEFAULT 0 CHECK (locked IN (0, 1)),
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);

CREATE TABLE setting (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE evidence (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    uid         TEXT NOT NULL UNIQUE,
    path        TEXT NOT NULL,
    path_key    TEXT NOT NULL UNIQUE,
    format      TEXT NOT NULL,
    size_bytes  INTEGER NOT NULL CHECK (size_bytes >= 0),
    platform    TEXT,
    kind        TEXT,
    detection   TEXT,
    added_at    TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE volume (
    evidence_id     INTEGER NOT NULL REFERENCES evidence (id) ON DELETE CASCADE,
    volume_key      TEXT NOT NULL,
    vol_id          INTEGER NOT NULL,
    source_size     INTEGER NOT NULL CHECK (source_size >= 0),
    fingerprint     TEXT NOT NULL,
    snapshot_file   TEXT NOT NULL,
    built_at        TEXT NOT NULL,
    entry_count     INTEGER NOT NULL CHECK (entry_count >= 0),
    truncated       INTEGER NOT NULL CHECK (truncated IN (0, 1)),
    index_file      TEXT,
    index_built_at  TEXT,
    PRIMARY KEY (evidence_id, volume_key)
) WITHOUT ROWID;

CREATE TABLE tag (
    evidence_id  INTEGER NOT NULL REFERENCES evidence (id) ON DELETE CASCADE,
    node_id      TEXT NOT NULL,
    label        TEXT NOT NULL,
    tagged_at    TEXT NOT NULL,
    PRIMARY KEY (evidence_id, node_id)
) WITHOUT ROWID;
CREATE INDEX tag_by_label ON tag (evidence_id, label);

CREATE TABLE drive_letter (
    evidence_id   INTEGER NOT NULL REFERENCES evidence (id) ON DELETE CASCADE,
    partition_id  INTEGER NOT NULL,
    letter        TEXT NOT NULL,
    ambiguous     INTEGER NOT NULL CHECK (ambiguous IN (0, 1)),
    PRIMARY KEY (evidence_id, partition_id, letter)
) WITHOUT ROWID;

CREATE TABLE read_fault (
    evidence_id  INTEGER NOT NULL REFERENCES evidence (id) ON DELETE CASCADE,
    offset       INTEGER NOT NULL CHECK (offset >= 0),
    length       INTEGER NOT NULL CHECK (length > 0),
    PRIMARY KEY (evidence_id, offset)
) WITHOUT ROWID;

CREATE TABLE task (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    evidence_id      INTEGER NOT NULL REFERENCES evidence (id) ON DELETE CASCADE,
    function         TEXT NOT NULL,
    plugin_id        TEXT NOT NULL,
    analyzer         TEXT NOT NULL,
    display_name     TEXT NOT NULL,
    kind             TEXT NOT NULL,
    depends_on       TEXT NOT NULL DEFAULT '',
    trigger          TEXT NOT NULL CHECK (trigger IN ('auto', 'manually')),
    parent_id        INTEGER,
    params           TEXT NOT NULL,
    status           TEXT NOT NULL CHECK (status IN (
                         'created', 'queued', 'running', 'success',
                         'failed', 'cancel', 'pause', 'offline')),
    progress         INTEGER NOT NULL DEFAULT 0 CHECK (progress BETWEEN 0 AND 100),
    remain_secs      INTEGER,
    error            TEXT,
    result           TEXT,
    can_pause        INTEGER NOT NULL CHECK (can_pause IN (0, 1)),
    single_instance  INTEGER NOT NULL CHECK (single_instance IN (0, 1)),
    internal         INTEGER NOT NULL CHECK (internal IN (0, 1)),
    created_at       TEXT NOT NULL,
    started_at       TEXT,
    finished_at      TEXT,
    updated_at       TEXT NOT NULL
);
CREATE INDEX task_by_status ON task (status, id);
CREATE INDEX task_by_evidence ON task (evidence_id, id);
CREATE UNIQUE INDEX task_single_active ON task (evidence_id, function)
    WHERE single_instance = 1
      AND status IN ('created', 'queued', 'running', 'pause', 'offline');

CREATE TABLE task_followup (
    evidence_id  INTEGER PRIMARY KEY REFERENCES evidence (id) ON DELETE CASCADE,
    actions      TEXT NOT NULL,
    done_at      TEXT
);

CREATE TABLE journal (
    seq       INTEGER PRIMARY KEY,
    at        TEXT NOT NULL,
    actor     TEXT NOT NULL,
    action    TEXT NOT NULL,
    evidence  TEXT,
    detail    TEXT NOT NULL,
    hash      TEXT NOT NULL
);
"#;

/// Ledger timestamps are UTC RFC 3339 with millisecond precision and a trailing `Z`. Lexicographic
/// order matches chronological order.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Whole seconds between two ledger timestamps, or `None` if either cannot be parsed.
pub fn seconds_between(start: &str, end: &str) -> Option<i64> {
    let start = chrono::DateTime::parse_from_rfc3339(start).ok()?;
    let end = chrono::DateTime::parse_from_rfc3339(end).ok()?;
    Some((end - start).num_seconds().max(0))
}

/// Case profile, stored in the sole `case_profile` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseProfile {
    pub case_uid: String,
    pub case_number: String,
    pub name: String,
    pub examiner: String,
    pub description: String,
    pub locked: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Open a ledger write transaction using `BEGIN IMMEDIATE`. Use this when the connection is
/// borrowed immutably.
/// `Connection::transaction`。
pub fn write_transaction(conn: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
}

fn configure(conn: &Connection, busy_timeout: Duration) -> anyhow::Result<()> {
    conn.busy_timeout(busy_timeout)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;",
    )?;
    Ok(())
}

fn validate(conn: &Connection, path: &Path) -> anyhow::Result<()> {
    let application_id: i32 = conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        anyhow::bail!("{} is not a LovelyCarve case database", path.display());
    }
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        anyhow::bail!(
            "case database {} has schema {version}, this build supports {SCHEMA_VERSION}; \
             create a new case",
            path.display()
        );
    }
    Ok(())
}

/// Create a ledger and write the initial case profile. An existing file causes an error to protect
/// the existing case.
pub fn create(path: &Path, profile: &CaseProfile) -> anyhow::Result<Connection> {
    if path.exists() {
        anyhow::bail!("case database {} already exists", path.display());
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("create case database {}", path.display()))?;
    configure(&conn, BUSY_TIMEOUT)?;
    conn.execute_batch("PRAGMA journal_mode = WAL;")?;
    let tx = write_transaction(&conn)?;
    tx.execute_batch(SCHEMA)?;
    tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.execute(
        "INSERT INTO case_profile (singleton, case_uid, case_number, name, examiner, description,
                                   locked, created_at, updated_at)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            profile.case_uid,
            profile.case_number,
            profile.name,
            profile.examiner,
            profile.description,
            profile.locked,
            profile.created_at,
            profile.updated_at,
        ],
    )?;
    tx.commit()?;
    Ok(conn)
}

/// Open an existing ledger. Fail if it is missing, it is not a LovelyCarve ledger, or its schema
/// version differs.
pub fn open(path: &Path) -> anyhow::Result<Connection> {
    open_with_timeout(path, BUSY_TIMEOUT)
}

/// Like [`open`], with a caller-specified busy timeout.
pub fn open_with_timeout(path: &Path, busy_timeout: Duration) -> anyhow::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open case database {}", path.display()))?;
    configure(&conn, busy_timeout)?;
    validate(&conn, path)?;
    Ok(conn)
}

pub fn load_profile(conn: &Connection) -> anyhow::Result<CaseProfile> {
    conn.query_row(
        "SELECT case_uid, case_number, name, examiner, description, locked, created_at, updated_at
         FROM case_profile WHERE singleton = 1",
        [],
        |row| {
            Ok(CaseProfile {
                case_uid: row.get(0)?,
                case_number: row.get(1)?,
                name: row.get(2)?,
                examiner: row.get(3)?,
                description: row.get(4)?,
                locked: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        },
    )
    .context("read case profile")
}

/// Rename the case.
pub fn set_name(tx: &Transaction<'_>, name: &str) -> anyhow::Result<()> {
    tx.execute(
        "UPDATE case_profile SET name = ?1, updated_at = ?2 WHERE singleton = 1",
        params![name, now()],
    )?;
    Ok(())
}

/// Set or clear the logical lock. A locked case rejects renames, evidence removal, and snapshot
/// rebuilds.
pub fn set_locked(tx: &Transaction<'_>, locked: bool) -> anyhow::Result<()> {
    tx.execute(
        "UPDATE case_profile SET locked = ?1, updated_at = ?2 WHERE singleton = 1",
        params![locked, now()],
    )?;
    Ok(())
}

/// Refresh the profile timestamp after changes such as adding or removing evidence.
pub fn touch(tx: &Transaction<'_>) -> anyhow::Result<()> {
    tx.execute(
        "UPDATE case_profile SET updated_at = ?1 WHERE singleton = 1",
        params![now()],
    )?;
    Ok(())
}

/// Return case settings ordered by key. An empty `prefix` matches every setting.
pub fn settings_query(conn: &Connection, prefix: &str) -> anyhow::Result<Vec<(String, String)>> {
    let mut upper = prefix.to_string();
    upper.push(char::MAX);
    let mut statement =
        conn.prepare("SELECT key, value FROM setting WHERE key >= ?1 AND key < ?2 ORDER BY key")?;
    let rows = statement.query_map(params![prefix, upper], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Upsert a case setting, ignoring an empty key.
pub fn settings_save(conn: &Connection, entries: &[(String, String)]) -> anyhow::Result<()> {
    let tx = write_transaction(conn)?;
    {
        let mut statement = tx.prepare(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )?;
        for (key, value) in entries {
            if key.is_empty() {
                continue;
            }
            statement.execute(params![key, value])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Read one setting.
pub fn setting(conn: &Connection, key: &str) -> anyhow::Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM setting WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// Evidence row's integer primary key, or `None` if the item is outside the case.
pub fn evidence_id(conn: &Connection, image_id: &str) -> anyhow::Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM evidence WHERE uid = ?1",
        params![image_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn profile(name: &str) -> CaseProfile {
        let now = now();
        CaseProfile {
            case_uid: uuid::Uuid::new_v4().to_string(),
            case_number: "LC-TEST".to_string(),
            name: name.to_string(),
            examiner: "examiner".to_string(),
            description: String::new(),
            locked: false,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// A fresh ledger in `directory` with one test profile.
    pub(crate) fn ledger(directory: &Path) -> Connection {
        create(&directory.join("case.db"), &profile("test")).expect("create ledger")
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    #[test]
    fn create_stamps_identity_and_round_trips_profile() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("case.db");
        let expected = profile("案件甲");
        drop(create(&path, &expected).expect("create"));
        assert!(create(&path, &expected).is_err(), "never clobbers a case");

        let conn = open(&path).expect("open");
        assert_eq!(load_profile(&conn).expect("profile"), expected);
        let journal_mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("journal mode");
        assert_eq!(journal_mode, "wal");

        let tx = write_transaction(&conn).expect("tx");
        set_name(&tx, "案件乙").expect("rename");
        set_locked(&tx, true).expect("lock");
        tx.commit().expect("commit");
        let renamed = load_profile(&conn).expect("profile");
        assert_eq!((renamed.name.as_str(), renamed.locked), ("案件乙", true));
    }

    #[test]
    fn foreign_and_future_databases_are_refused() {
        let directory = tempfile::tempdir().expect("tempdir");
        let foreign = directory.path().join("foreign.db");
        Connection::open(&foreign)
            .expect("foreign")
            .execute_batch("CREATE TABLE x (y);")
            .expect("seed");
        let error = open(&foreign).expect_err("foreign file");
        assert!(format!("{error:#}").contains("not a LovelyCarve case database"));

        let path = directory.path().join("case.db");
        drop(create(&path, &profile("x")).expect("create"));
        Connection::open(&path)
            .expect("raw")
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .expect("stamp");
        let error = open(&path).expect_err("other schema");
        assert!(format!("{error:#}").contains("create a new case"));
    }

    #[test]
    fn settings_upsert_and_prefix_query() {
        let directory = tempfile::tempdir().expect("tempdir");
        let conn = ledger(directory.path());
        settings_save(
            &conn,
            &[
                ("ui.theme".into(), "dark".into()),
                ("export.timeout".into(), "30".into()),
                (String::new(), "ignored".into()),
            ],
        )
        .expect("save");
        settings_save(&conn, &[("ui.theme".into(), "pink".into())]).expect("update");
        assert_eq!(
            setting(&conn, "ui.theme").expect("get"),
            Some("pink".into())
        );
        assert_eq!(settings_query(&conn, "").expect("all").len(), 2);
        assert_eq!(
            settings_query(&conn, "ui.").expect("prefix"),
            vec![("ui.theme".to_string(), "pink".to_string())]
        );
    }

    #[test]
    fn timestamps_sort_and_measure() {
        let first = now();
        assert!(first.ends_with('Z'));
        assert_eq!(
            seconds_between("2026-10-09T00:00:00.000Z", "2026-10-09T00:01:05.500Z"),
            Some(65)
        );
        assert_eq!(seconds_between("bad", "2026-10-09T00:00:00Z"), None);
    }
}
