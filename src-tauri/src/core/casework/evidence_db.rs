//! Connection policy for the evidence databases assigned to different writers: `facts.db`,
//! `records.db`, `analysis.db`, `timeline.db`, and `search.db`. See
//! [`crate::core::casework::case_paths::EvidenceDb`].
//!
//! - **Writer** [`open_writer`] creates the evidence directory and database if needed. Initialize a
//!   new database with its complete schema, `application_id`, and `user_version` in one
//!   `BEGIN IMMEDIATE` transaction. For an existing database, validate the version without running
//!   DDL.
//! - **Reader** [`open_reader`] returns `None` if the database or schema does not exist yet. It
//!   performs no writes or DDL, so polling readers do not compete for a write lock.
//! - Writers modifying existing rows, such as deletion or orphan repair, use [`open_existing`] to
//!   avoid creating databases. The caller sets the busy timeout.
//!
//! Reject schema-version mismatches. Each evidence database holds derived data that can be rebuilt,
//! and the error explains how to regenerate it.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::core::casework::case_paths::{self, EvidenceDb};

/// Schema declaration for one evidence database.
#[derive(Debug, Clone, Copy)]
pub struct StoreSchema {
    pub db: EvidenceDb,
    /// `PRAGMA application_id` distinguishing database files by type.
    pub application_id: i32,
    /// `PRAGMA user_version`。
    pub version: i32,
    /// DDL used once for a new database.
    pub ddl: &'static str,
    /// Busy timeout for reader and writer connections.
    pub busy_timeout: Duration,
}

fn configure(conn: &Connection, busy_timeout: Duration) -> anyhow::Result<()> {
    conn.busy_timeout(busy_timeout)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;",
    )?;
    Ok(())
}

fn stamp(conn: &Connection) -> anyhow::Result<(i32, i32)> {
    let application_id: i32 = conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok((application_id, version))
}

fn check_stamp(path: &Path, schema: &StoreSchema, stamp: (i32, i32)) -> anyhow::Result<()> {
    let (application_id, version) = stamp;
    if application_id != schema.application_id || version != schema.version {
        anyhow::bail!(
            "{} is not a {} of this build (application id {application_id:#x}, schema \
             {version}); remove the evidence from the case and add it again to rebuild it",
            path.display(),
            schema.db.file_name()
        );
    }
    Ok(())
}

/// Open a writer connection, creating and initializing the database if needed.
pub fn open_writer(
    case_dir: &Path,
    image_id: &str,
    schema: &StoreSchema,
) -> anyhow::Result<Connection> {
    let path = case_paths::evidence_db_path(case_dir, image_id, schema.db);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create evidence directory {}", parent.display()))?;
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open {}", path.display()))?;
    configure(&conn, schema.busy_timeout)?;
    let current = stamp(&conn)?;
    if current == (0, 0) {
        // Serialize database creation in this process. Changing the journal mode to WAL requires an
        // exclusive lock, and one of two concurrent changes may fail without a busy retry. The case
        // process lock prevents other processes from writing to this case.
        let _creating = CREATE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Another writer may have finished creating the database.
        if stamp(&conn)? == (0, 0) {
            // Change journal_mode outside the transaction.
            conn.execute_batch("PRAGMA journal_mode = WAL;")?;
            let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
            tx.execute_batch(schema.ddl)
                .with_context(|| format!("create schema of {}", path.display()))?;
            tx.pragma_update(None, "application_id", schema.application_id)?;
            tx.pragma_update(None, "user_version", schema.version)?;
            tx.commit()?;
        }
        check_stamp(&path, schema, stamp(&conn)?)?;
    } else {
        check_stamp(&path, schema, current)?;
    }
    Ok(conn)
}

/// Serialize initialization of new databases. See [`open_writer`].
static CREATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Connect to an existing database without creating it or running DDL. Return `None` if the file or
/// schema is absent.
pub fn open_existing(
    case_dir: &Path,
    image_id: &str,
    schema: &StoreSchema,
    busy_timeout: Duration,
) -> anyhow::Result<Option<Connection>> {
    let path = case_paths::evidence_db_path(case_dir, image_id, schema.db);
    if !path.is_file() {
        return Ok(None);
    }
    // Open read-write because WAL readers also need the shared-memory index. This function performs
    // no writes.
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open {}", path.display()))?;
    configure(&conn, busy_timeout)?;
    let current = stamp(&conn)?;
    if current == (0, 0) {
        return Ok(None);
    }
    check_stamp(&path, schema, current)?;
    Ok(Some(conn))
}

/// Reader connection. See the module documentation.
pub fn open_reader(
    case_dir: &Path,
    image_id: &str,
    schema: &StoreSchema,
) -> anyhow::Result<Option<Connection>> {
    open_existing(case_dir, image_id, schema, schema.busy_timeout)
}

/// Begin a `BEGIN IMMEDIATE` transaction on the writer.
pub fn write_transaction(conn: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SCHEMA: StoreSchema = StoreSchema {
        db: EvidenceDb::Facts,
        application_id: 0x7465_7374,
        version: 3,
        ddl: "CREATE TABLE item (id INTEGER PRIMARY KEY, value TEXT NOT NULL);",
        busy_timeout: Duration::from_secs(1),
    };

    #[test]
    fn readers_never_create_and_writers_create_once() {
        let directory = tempfile::tempdir().expect("tempdir");
        assert!(open_reader(directory.path(), "img", &TEST_SCHEMA)
            .expect("reader")
            .is_none());
        assert!(
            !directory.path().join("evidence").exists(),
            "reader created nothing"
        );

        let writer = open_writer(directory.path(), "img", &TEST_SCHEMA).expect("writer");
        writer
            .execute("INSERT INTO item (value) VALUES ('a')", [])
            .expect("insert");
        drop(writer);
        // Reopening an existing database runs no DDL.
        drop(open_writer(directory.path(), "img", &TEST_SCHEMA).expect("reopen"));
        let reader = open_reader(directory.path(), "img", &TEST_SCHEMA)
            .expect("reader")
            .expect("exists");
        let count: i64 = reader
            .query_row("SELECT COUNT(*) FROM item", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 1);
        let journal: String = reader
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("journal mode");
        assert_eq!(journal, "wal");
    }

    #[test]
    fn other_versions_are_refused() {
        let directory = tempfile::tempdir().expect("tempdir");
        drop(open_writer(directory.path(), "img", &TEST_SCHEMA).expect("writer"));
        let newer = StoreSchema {
            version: 4,
            ..TEST_SCHEMA
        };
        let error = open_writer(directory.path(), "img", &newer).expect_err("other version");
        assert!(format!("{error:#}").contains("add it again to rebuild it"));
        assert!(open_reader(directory.path(), "img", &newer).is_err());
    }
}
