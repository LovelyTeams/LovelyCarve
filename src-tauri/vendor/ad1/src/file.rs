//! Segment files read by many threads at once.
//!
//! Windows serialises reads on one synchronous file object even when each read
//! carries its own offset, and a duplicated handle shares the file object; only
//! opening the path again gives another. With one handle per segment, a reader
//! shared by many threads queued on that handle. A [`SegmentFile`] reads with
//! the first of its handles that is not busy and, when all are busy, opens the
//! path again for one more, up to [`MAX_HANDLES`]. A reopened handle is used
//! only while the file keeps the length, modification time and creation time
//! seen when it was opened first. When every handle is busy a read waits on one
//! chosen by its thread, so waiting threads spread over the handles.
//! Single-threaded use keeps one handle, and other platforms read one
//! descriptor with `pread`.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::SystemTime;

/// Most handles one segment file opens for concurrent reads.
#[cfg(windows)]
const MAX_HANDLES: usize = 16;
/// `pread` on one descriptor already runs concurrently outside Windows.
#[cfg(not(windows))]
const MAX_HANDLES: usize = 1;

/// Hands every thread a number on its first read that has to wait for a
/// handle, so that waiting threads spread over the handles.
static NEXT_TICKET: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TICKET: usize = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
}

/// A segment file opened by path, for positioned reads from many threads.
pub(crate) struct SegmentFile {
    path: PathBuf,
    first: File,
    /// Length, modification and creation time at open; `None` when the file
    /// could not report them, which also rules out further handles.
    identity: Option<Identity>,
    /// One slot per handle; slot 0 is `first`, the others open on demand
    /// (`None` once a reopen failed or found a different file).
    slots: Box<[Slot]>,
}

#[derive(PartialEq, Eq)]
struct Identity {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}

impl Identity {
    fn of(file: &File) -> Option<Self> {
        let metadata = file.metadata().ok()?;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
        })
    }
}

struct Slot {
    busy: AtomicBool,
    file: OnceLock<Option<File>>,
}

/// Marks a handle slot free again when its read finishes.
struct Free<'a>(&'a AtomicBool);

impl Drop for Free<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl SegmentFile {
    /// Open the segment at `path`.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let first = File::open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            identity: Identity::of(&first),
            first,
            slots: (0..MAX_HANDLES)
                .map(|_| Slot {
                    busy: AtomicBool::new(false),
                    file: OnceLock::new(),
                })
                .collect(),
        })
    }

    /// The file length at open, 0 when it could not be read.
    pub(crate) fn len(&self) -> u64 {
        self.identity.as_ref().map_or(0, |identity| identity.len)
    }

    /// Handles opened so far (diagnostics and tests).
    pub(crate) fn open_handles(&self) -> usize {
        1 + self.slots[1..]
            .iter()
            .filter(|slot| matches!(slot.file.get(), Some(Some(_))))
            .count()
    }

    /// Fill `buf` from `offset`; running out of file is `UnexpectedEof`.
    pub(crate) fn read_exact_at(&self, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
        while !buf.is_empty() {
            match self.read_at(buf, offset) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(read) => {
                    let rest = std::mem::take(&mut buf);
                    buf = &mut rest[read..];
                    offset += read as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        if self.slots.len() == 1 {
            return pread(&self.first, buf, offset);
        }
        // First fit: a handle opens only when every lower one is in use.
        for (index, slot) in self.slots.iter().enumerate() {
            if slot
                .busy
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                continue;
            }
            let _free = Free(&slot.busy);
            if let Some(file) = self.handle(index) {
                return pread(file, buf, offset);
            }
        }
        pread(self.queue(), buf, offset)
    }

    /// Handle `index`, opening it first if needed; `None` when it cannot be
    /// used.
    fn handle(&self, index: usize) -> Option<&File> {
        if index == 0 {
            return Some(&self.first);
        }
        self.slots[index]
            .file
            .get_or_init(|| self.reopen())
            .as_ref()
    }

    /// Handle `index` if it is open.
    fn opened(&self, index: usize) -> Option<&File> {
        if index == 0 {
            return Some(&self.first);
        }
        self.slots[index].file.get().and_then(Option::as_ref)
    }

    /// The handle a read waits on when every usable one is busy: this thread's,
    /// or the next open one after it.
    fn queue(&self) -> &File {
        let count = self.slots.len();
        let start = TICKET.with(|ticket| *ticket) % count;
        (0..count)
            .find_map(|step| self.opened((start + step) % count))
            .unwrap_or(&self.first)
    }

    /// Another handle to the same file, or `None` when it cannot be opened or
    /// no longer matches the file opened first.
    fn reopen(&self) -> Option<File> {
        let expected = self.identity.as_ref()?;
        let file = File::open(&self.path).ok()?;
        (Identity::of(&file).as_ref() == Some(expected)).then_some(file)
    }
}

impl fmt::Debug for SegmentFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SegmentFile")
            .field("path", &self.path)
            .field("len", &self.len())
            .field("handles", &self.open_handles())
            .finish_non_exhaustive()
    }
}

/// Read into `buf` from `offset` without moving a shared cursor.
#[cfg(unix)]
fn pread(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

/// Read into `buf` from `offset` without moving a shared cursor.
#[cfg(windows)]
fn pread(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

/// Positioned reads are only wired up for Unix and Windows.
#[cfg(not(any(unix, windows)))]
fn pread(_file: &File, _buf: &mut [u8], _offset: u64) -> io::Result<usize> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "positioned reads are not available on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temporary(bytes: &[u8]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        file.flush().unwrap();
        file
    }

    #[test]
    fn concurrent_reads_return_the_file_bytes() {
        let bytes: Vec<u8> = (0..1_000_003u32)
            .map(|index| (index * 7 % 251) as u8)
            .collect();
        let file = temporary(&bytes);
        let segment = SegmentFile::open(file.path()).unwrap();
        assert_eq!(segment.len(), bytes.len() as u64);
        std::thread::scope(|scope| {
            for thread in 0..24u64 {
                let (segment, bytes) = (&segment, &bytes);
                scope.spawn(move || {
                    let mut buffer = vec![0u8; 4099];
                    for step in 0..400u64 {
                        let offset =
                            (thread * 7919 + step * 104_729) % (bytes.len() - buffer.len()) as u64;
                        segment.read_exact_at(&mut buffer, offset).unwrap();
                        let start = offset as usize;
                        assert_eq!(buffer, bytes[start..start + buffer.len()]);
                    }
                });
            }
        });
        assert!((1..=MAX_HANDLES).contains(&segment.open_handles()));
        let mut tail = [0u8; 8];
        let error = segment
            .read_exact_at(&mut tail, bytes.len() as u64 - 4)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_segment_that_changed_is_not_reopened() {
        let file = temporary(b"segment bytes");
        let segment = SegmentFile::open(file.path()).unwrap();
        assert!(segment.reopen().is_some(), "an unchanged file reopens");
        std::fs::OpenOptions::new()
            .append(true)
            .open(file.path())
            .unwrap()
            .write_all(b" and more")
            .unwrap();
        assert!(segment.reopen().is_none(), "a grown file is another file");
        // Reads still go through the handle opened first.
        let mut buffer = [0u8; 7];
        segment.read_exact_at(&mut buffer, 0).unwrap();
        assert_eq!(&buffer, b"segment");
        assert_eq!(segment.len(), 13);
    }
}
