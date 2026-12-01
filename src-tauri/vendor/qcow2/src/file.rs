//! Image files read by many threads at once.
//!
//! positioned-io's `ReadAt for File` maps a view of the file for every read on
//! Windows, after asking the file for its length, and many threads reading that
//! way spend most of their time waiting on the mappings. [`ImageFile`] reads
//! with `seek_read` instead, and opens further handles for concurrent readers.
use positioned_io::{ReadAt, Size};
use std::{
    fmt,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        OnceLock,
    },
    time::SystemTime,
};

/// Most handles one image file opens for concurrent reads.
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

/// A host image file opened by path, for positioned reads from many threads.
///
/// Windows serialises reads on one synchronous file object even when each read
/// carries its own offset, and a duplicated handle shares the file object; only
/// opening the path again gives another. A read takes the first handle that is
/// not busy, and when all are busy the path opens again for one more, up to 16.
/// A reopened handle is used only while the file keeps the length, modification
/// time and creation time seen when it was opened first. When every handle is
/// busy a read waits on one chosen by its thread. Single-threaded use keeps one
/// handle, and other platforms read one descriptor with `pread`.
pub struct ImageFile {
    path: PathBuf,
    first: File,
    /// The length of a regular file at open, as `Size for File` reports it;
    /// `None` for other files such as block devices.
    size: Option<u64>,
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    /// One slot per handle; slot 0 is `first`, the others open on demand
    /// (`None` once a reopen failed or found a different file).
    slots: Box<[Slot]>,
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

impl ImageFile {
    /// Open the file at `path` for reading.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let first = File::open(path)?;
        let metadata = first.metadata()?;
        Ok(Self {
            path: path.to_path_buf(),
            first,
            size: metadata.is_file().then_some(metadata.len()),
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            slots: (0..MAX_HANDLES)
                .map(|_| Slot {
                    busy: AtomicBool::new(false),
                    file: OnceLock::new(),
                })
                .collect(),
        })
    }

    /// The path the file was opened by.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Handles opened so far (diagnostics and tests).
    #[doc(hidden)]
    pub fn open_handles(&self) -> usize {
        1 + self.slots[1..]
            .iter()
            .filter(|slot| matches!(slot.file.get(), Some(Some(_))))
            .count()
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
        let file = File::open(&self.path).ok()?;
        let metadata = file.metadata().ok()?;
        (metadata.len() == self.len
            && metadata.modified().ok() == self.modified
            && metadata.created().ok() == self.created)
            .then_some(file)
    }
}

impl ReadAt for ImageFile {
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        if self.slots.len() == 1 {
            return pread(&self.first, buffer, position);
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
                return pread(file, buffer, position);
            }
        }
        pread(self.queue(), buffer, position)
    }
}

impl Size for ImageFile {
    fn size(&self) -> io::Result<Option<u64>> {
        Ok(self.size)
    }
}

impl fmt::Debug for ImageFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ImageFile")
            .field("path", &self.path)
            .field("size", &self.size)
            .field("handles", &self.open_handles())
            .finish_non_exhaustive()
    }
}

/// Read into `buffer` from `position` without moving a shared cursor.
#[cfg(windows)]
fn pread(file: &File, buffer: &mut [u8], position: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, position)
}

/// Read into `buffer` from `position` without moving a shared cursor.
#[cfg(unix)]
fn pread(file: &File, buffer: &mut [u8], position: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, position)
}

/// Positioned reads are only wired up for Unix and Windows.
#[cfg(not(any(unix, windows)))]
fn pread(_file: &File, _buffer: &mut [u8], _position: u64) -> io::Result<usize> {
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
        let image = ImageFile::open(file.path()).unwrap();
        assert_eq!(image.size().unwrap(), Some(bytes.len() as u64));
        std::thread::scope(|scope| {
            for thread in 0..24u64 {
                let (image, bytes) = (&image, &bytes);
                scope.spawn(move || {
                    let mut buffer = vec![0u8; 4099];
                    for step in 0..400u64 {
                        let offset = (thread * 7919 + step * 104_729) % bytes.len() as u64;
                        let count = image.read_at(offset, &mut buffer).unwrap();
                        let start = offset as usize;
                        assert_eq!(count, buffer.len().min(bytes.len() - start));
                        assert_eq!(&buffer[..count], &bytes[start..start + count]);
                    }
                });
            }
        });
        assert!((1..=MAX_HANDLES).contains(&image.open_handles()));
        let mut tail = [0u8; 8];
        assert_eq!(image.read_at(bytes.len() as u64, &mut tail).unwrap(), 0);
    }

    #[test]
    fn a_file_that_changed_is_not_reopened() {
        let file = temporary(b"image bytes");
        let image = ImageFile::open(file.path()).unwrap();
        assert!(image.reopen().is_some(), "an unchanged file reopens");
        std::fs::OpenOptions::new()
            .append(true)
            .open(file.path())
            .unwrap()
            .write_all(b" and more")
            .unwrap();
        assert!(image.reopen().is_none(), "a grown file is another file");
        // Reads still go through the handle opened first.
        let mut buffer = [0u8; 5];
        assert_eq!(image.read_at(0, &mut buffer).unwrap(), 5);
        assert_eq!(&buffer, b"image");
        assert_eq!(image.size().unwrap(), Some(11));
    }
}
