//! A read-only SQLite VFS whose databases are read page by page from
//! [`PageSource`]s (evidence files), never copied into memory as a whole:
//! the plugin SQLite service opens large databases through it. The native
//! SQLite view keeps its in-memory VFS ([`super::sqlite_vfs`]); both open
//! connections the same way ([`super::sqlite_preview::open_service_conn`]).
//!
//! A database registers its main file and, when present, its `-wal`
//! ([`register`]); SQLite replays the WAL's committed frames itself, with a
//! heap wal-index (exclusive locking), as with the in-memory VFS. Files
//! SQLite creates on its own (an empty WAL for a WAL-mode header, temporary
//! tables of a query) live in memory and go with the registration. Locks
//! are no-ops: each registration serves one connection.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use anyhow::Context as _;
use rsqlite_vfs::{
    AccessMode, LockLevel, MemChunksFile, OpenAccess, OpenOptions, OpenedFile, OsCallback,
    SQLiteIoMethods, SQLiteVfs, SyncOptions, VfsError, VfsErrorCode, VfsFile, VfsResult, VfsStore,
};
use rusqlite::{config::DbConfig, Connection, OpenFlags};

use super::sqlite_vfs::LovelyCarveSqliteOs;

/// The VFS name SQLite knows the reader by.
pub const VFS_NAME: &str = "lcreader";

/// Bytes a registered database file is read from.
pub trait PageSource: Send + Sync {
    fn size(&self) -> u64;

    /// Reads up to `buffer.len()` bytes at `offset`; fewer only at the end
    /// of the file. A read that fails (an unreadable source) is an error,
    /// never a short read.
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<usize>;
}

type Sources = Arc<Mutex<HashMap<String, Arc<dyn PageSource>>>>;
type Created = Arc<Mutex<HashMap<String, Arc<Mutex<MemChunksFile>>>>>;

#[derive(Clone)]
struct ReaderData {
    os: Arc<LovelyCarveSqliteOs>,
    sources: Sources,
    created: Created,
    error: Arc<Mutex<Option<VfsError>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An open file: a registered source, or a file SQLite created.
enum ReaderFile {
    Source(Arc<dyn PageSource>),
    Created(Arc<Mutex<MemChunksFile>>),
}

fn read_only() -> VfsError {
    VfsError::new(VfsErrorCode::ReadOnly, "the reader VFS is read-only".into())
}

impl VfsFile for ReaderFile {
    fn read(&mut self, buf: &mut [u8], offset: u64) -> VfsResult<usize> {
        match self {
            Self::Source(source) => {
                let mut filled = 0;
                while filled < buf.len() {
                    let read = source
                        .read_at(offset + filled as u64, &mut buf[filled..])
                        .map_err(|error| {
                            VfsError::new(VfsErrorCode::IoRead, error.to_string().into())
                        })?;
                    if read == 0 {
                        break;
                    }
                    filled += read;
                }
                Ok(filled)
            }
            Self::Created(file) => lock(file).read(buf, offset),
        }
    }

    fn write(&mut self, buf: &[u8], offset: u64) -> VfsResult<()> {
        match self {
            Self::Source(_) => Err(read_only()),
            Self::Created(file) => lock(file).write(buf, offset),
        }
    }

    fn truncate(&mut self, size: u64) -> VfsResult<()> {
        match self {
            Self::Source(_) => Err(read_only()),
            Self::Created(file) => lock(file).truncate(size),
        }
    }

    fn sync(&mut self, _options: SyncOptions) -> VfsResult<()> {
        Ok(())
    }

    fn size(&self) -> VfsResult<u64> {
        match self {
            Self::Source(source) => Ok(source.size()),
            Self::Created(file) => lock(file).size(),
        }
    }

    fn lock(&mut self, _level: LockLevel) -> VfsResult<()> {
        Ok(())
    }

    fn unlock(&mut self, _level: LockLevel) -> VfsResult<()> {
        Ok(())
    }

    fn check_reserved_lock(&self) -> VfsResult<bool> {
        Ok(false)
    }
}

#[derive(Clone, Copy, Default)]
struct ReaderStore;

impl VfsStore for ReaderStore {
    type File = ReaderFile;
    type AppData = ReaderData;

    fn record_error(data: &ReaderData, error: VfsError) {
        *lock(&data.error) = Some(error);
    }

    fn last_error(data: &ReaderData) -> Option<VfsError> {
        lock(&data.error).clone()
    }

    fn open_file(
        data: &ReaderData,
        request: rsqlite_vfs::OpenRequest<'_>,
    ) -> VfsResult<OpenedFile<ReaderFile>> {
        let options = request.options;
        let Some(filename) = request.filename else {
            return Ok(OpenedFile {
                file: ReaderFile::Created(Arc::new(Mutex::new(MemChunksFile::default()))),
                access: options.access(),
            });
        };
        let name = filename.path();
        if let Some(source) = lock(&data.sources).get(name) {
            return Ok(OpenedFile {
                file: ReaderFile::Source(Arc::clone(source)),
                access: OpenAccess::ReadOnly,
            });
        }
        let mut created = lock(&data.created);
        if let Some(file) = created.get(name) {
            return Ok(OpenedFile {
                file: ReaderFile::Created(Arc::clone(file)),
                access: options.access(),
            });
        }
        if !options.create() {
            return Err(VfsError::new(
                VfsErrorCode::CantOpen,
                format!("file not found: {name:?}").into(),
            ));
        }
        let file = Arc::new(Mutex::new(MemChunksFile::default()));
        created.insert(name.to_owned(), Arc::clone(&file));
        Ok(OpenedFile {
            file: ReaderFile::Created(file),
            access: options.access(),
        })
    }

    fn close_file(
        data: &ReaderData,
        name: Option<&str>,
        file: ReaderFile,
        options: OpenOptions,
    ) -> VfsResult<()> {
        if let (Some(name), ReaderFile::Created(file)) = (name, &file) {
            if options.delete_on_close() {
                let mut created = lock(&data.created);
                if created
                    .get(name)
                    .is_some_and(|current| Arc::ptr_eq(current, file))
                {
                    created.remove(name);
                }
            }
        }
        Ok(())
    }

    fn access(data: &ReaderData, name: &str, _mode: AccessMode) -> VfsResult<bool> {
        Ok(lock(&data.sources).contains_key(name) || lock(&data.created).contains_key(name))
    }

    fn full_pathname(_data: &ReaderData, name: &str) -> VfsResult<String> {
        Ok(name.to_owned())
    }

    fn delete_file(data: &ReaderData, name: &str, _sync_dir: bool) -> VfsResult<()> {
        // Registered sources are never deleted; SQLite's own files are.
        lock(&data.created).remove(name);
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
struct ReaderIo;

impl SQLiteIoMethods for ReaderIo {
    type Store = ReaderStore;
}

#[derive(Clone, Copy, Default)]
struct ReaderVfs;

impl SQLiteVfs<ReaderIo> for ReaderVfs {
    type Os = dyn OsCallback;

    fn os(data: &ReaderData) -> &Self::Os {
        &*data.os
    }
}

/// The installed VFS's shared tables (registered on first use).
static READER: Mutex<Option<ReaderData>> = Mutex::new(None);

fn installed() -> anyhow::Result<ReaderData> {
    let mut slot = lock(&READER);
    if let Some(data) = slot.as_ref() {
        return Ok(data.clone());
    }
    let data = ReaderData {
        os: Arc::new(LovelyCarveSqliteOs),
        sources: Sources::default(),
        created: Created::default(),
        error: Arc::default(),
    };
    // SAFETY: registration is serialized by READER; the VFS and its data live
    // for the rest of the process (`into_raw`), and ReaderVfs / ReaderIo use
    // the crate's default file layout and callbacks.
    let registration =
        unsafe { rsqlite_vfs::register_vfs::<ReaderIo, ReaderVfs>(VFS_NAME, data.clone(), false) }
            .context("register the SQLite reader VFS")?;
    registration.into_raw();
    *slot = Some(data.clone());
    Ok(data)
}

/// The files of one registered database; dropping it unregisters them
/// (open connections keep their handles).
pub struct Registration {
    data: ReaderData,
    main: String,
}

impl Registration {
    /// The name to open the database by.
    pub fn name(&self) -> &str {
        &self.main
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let wal = format!("{}-wal", self.main);
        let mut sources = lock(&self.data.sources);
        sources.remove(&self.main);
        sources.remove(&wal);
        drop(sources);
        let mut created = lock(&self.data.created);
        created.retain(|name, _| !name.starts_with(&self.main));
    }
}

/// Registers a database and its WAL under a fresh name.
pub fn register(
    main: Arc<dyn PageSource>,
    wal: Option<Arc<dyn PageSource>>,
) -> anyhow::Result<Registration> {
    let data = installed()?;
    let name = format!("lcreader-{}.db", uuid::Uuid::new_v4().simple());
    let mut sources = lock(&data.sources);
    sources.insert(name.clone(), main);
    if let Some(wal) = wal {
        sources.insert(format!("{name}-wal"), wal);
    }
    drop(sources);
    Ok(Registration { data, main: name })
}

/// Opens a registered database read-only, as the in-memory VFS does: a
/// heap wal-index (exclusive locking, which blocks nobody here), and no
/// checkpoint on close.
pub fn open_readonly(registration: &Registration) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags_and_vfs(
        registration.name(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        VFS_NAME,
    )?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    connection.execute_batch("PRAGMA locking_mode = EXCLUSIVE;")?;
    Ok(connection)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Bytes(Vec<u8>);

    impl PageSource for Bytes {
        fn size(&self) -> u64 {
            self.0.len() as u64
        }

        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<usize> {
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(self.0.len());
            let count = buffer.len().min(self.0.len() - start);
            buffer[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }

    /// A WAL-mode database whose last rows exist only in its `-wal`.
    fn wal_database() -> (Vec<u8>, Vec<u8>) {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("chat.db");
        let writer = Connection::open(&path).expect("create");
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE message(body TEXT);
                 INSERT INTO message VALUES ('checkpointed');",
            )
            .expect("schema");
        writer
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint");
        writer
            .execute_batch("INSERT INTO message VALUES ('in the wal');")
            .expect("wal row");
        let main = std::fs::read(&path).expect("main");
        let wal = std::fs::read(directory.path().join("chat.db-wal")).expect("wal");
        drop(writer);
        (main, wal)
    }

    #[test]
    fn databases_read_through_sources_with_their_wal() {
        let (main, wal) = wal_database();
        let registration =
            register(Arc::new(Bytes(main.clone())), Some(Arc::new(Bytes(wal)))).expect("register");
        let connection = open_readonly(&registration).expect("open");
        let bodies: Vec<String> = connection
            .prepare("SELECT body FROM message ORDER BY rowid")
            .expect("prepare")
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(bodies, vec!["checkpointed", "in the wal"]);
        assert!(connection.execute("DELETE FROM message", []).is_err());
        drop(connection);
        drop(registration);

        // Without its WAL the database shows what was checkpointed.
        let registration = register(Arc::new(Bytes(main)), None).expect("register");
        let connection = open_readonly(&registration).expect("open");
        let count: i64 = connection
            .query_row("SELECT count(*) FROM message", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 1);
    }
}
