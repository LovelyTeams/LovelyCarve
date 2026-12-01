//! Pluggable backing store for one EWF segment.
//!
//! The reader historically held a `Vec<File>` — one loose file per `.E01`/`.E02`
//! segment. [`SegmentSource`] generalizes that to three positioned-read backings
//! WITHOUT a boxed trait, so the hot read path stays vtable-free (a `match` the
//! compiler can inline, not a dynamic dispatch):
//!
//! - [`SegmentSource::File`] — a loose segment file (today's path), read with the
//!   OS positioned-read primitive.
//! - [`SegmentSource::Sub`] — a contiguous sub-range of a larger file (a STORED,
//!   i.e. uncompressed, zip entry sits at a fixed offset inside the archive):
//!   `read_at(buf, off)` preads at `base + off`, clamped to `len`.
//! - [`SegmentSource::Mem`] — an in-RAM buffer (a DEFLATED zip entry inflated to
//!   memory once): `read_at` copies from the slice.
//!
//! All three expose the same cursor-free, thread-safe positioned-read API
//! (`read_at` + `len`), so the same `&[SegmentSource]` can mix loose files,
//! in-archive sub-ranges, and inflated buffers — the enabler for reading E01
//! segments straight out of a `.zip` without spilling to temp disk.
//!
//! Segments opened by path are [`SegmentSource::Named`]: on Windows they open
//! extra handles for concurrent readers (see [`SegmentFile`]).

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use crate::reader::pread;

/// Most OS handles one named segment opens for concurrent positioned reads.
/// A read of less than 1 MiB reads every 32 KiB chunk on its own, so each
/// reading thread keeps a handle busy often; 32 handles kept 32 threads
/// reading 64 KiB about 3 % faster than 16.
#[cfg(windows)]
const MAX_SEGMENT_HANDLES: usize = 32;
/// `pread` on one descriptor is already concurrent outside Windows.
#[cfg(not(windows))]
const MAX_SEGMENT_HANDLES: usize = 1;

/// Hands every thread a number on its first read that has to wait for a
/// handle, so that waiting threads spread over the handles.
static NEXT_TICKET: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TICKET: usize = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
}

/// A loose segment file opened by path.
///
/// Windows serialises every read on a synchronous file object, even reads that
/// carry their own offset, so concurrent readers of one handle queue in the
/// kernel and a shared reader stops scaling at a few threads. A duplicated
/// handle shares the file object; only reopening the path gives a new one. A
/// named segment therefore opens another handle when all of its handles are
/// busy, up to [`MAX_SEGMENT_HANDLES`], and uses a reopened handle only while
/// the file still has the length, modification and creation time recorded at
/// open. When every handle is busy, a read waits on the handle chosen by its
/// thread, so that waiting reads spread over the handles instead of all
/// queueing on the first. Single-threaded use never opens a second handle.
pub struct SegmentFile {
    path: PathBuf,
    first: File,
    len_at_open: u64,
    modified_at_open: Option<SystemTime>,
    created_at_open: Option<SystemTime>,
    /// One slot per handle; slot 0 is `first`, the others open on demand
    /// (`None` once a reopen failed or found a different file).
    slots: Box<[HandleSlot]>,
}

struct HandleSlot {
    busy: AtomicBool,
    file: OnceLock<Option<File>>,
}

/// Marks a handle slot free again when its read finishes.
struct BusySlot<'a>(&'a AtomicBool);

impl Drop for BusySlot<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl SegmentFile {
    /// Open the segment at `path`.
    ///
    /// # Errors
    /// Propagates the open or metadata error.
    pub fn open(path: &Path) -> io::Result<Self> {
        let first = File::open(path)?;
        let metadata = first.metadata()?;
        Ok(Self {
            path: path.to_path_buf(),
            first,
            len_at_open: metadata.len(),
            modified_at_open: metadata.modified().ok(),
            created_at_open: metadata.created().ok(),
            slots: (0..MAX_SEGMENT_HANDLES)
                .map(|_| HandleSlot {
                    busy: AtomicBool::new(false),
                    file: OnceLock::new(),
                })
                .collect(),
        })
    }

    /// The segment's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn len(&self) -> u64 {
        self.first.metadata().map_or(0, |metadata| metadata.len())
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
            let _busy = BusySlot(&slot.busy);
            if let Some(file) = self.handle(index) {
                return pread(file, buf, offset);
            }
        }
        pread(self.queue(), buf, offset)
    }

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
        let same = metadata.len() == self.len_at_open
            && metadata.modified().ok() == self.modified_at_open
            && metadata.created().ok() == self.created_at_open;
        if !same {
            log::debug!(
                "segment {} changed since it was opened; not reopening it",
                self.path.display()
            );
        }
        same.then_some(file)
    }

    /// Handles opened so far (diagnostics and tests).
    #[doc(hidden)]
    #[must_use]
    pub fn open_handles(&self) -> usize {
        1 + self.slots[1..]
            .iter()
            .filter(|slot| matches!(slot.file.get(), Some(Some(_))))
            .count()
    }
}

/// A positioned, cursor-free reader over one EWF segment's bytes.
///
/// `read_at(buf, offset)` fills `buf` from logical `offset` within the segment
/// and returns the byte count (short only at end of segment) — never touching a
/// shared cursor, so it is safe to call concurrently through `&self` from many
/// threads, exactly like the underlying `pread`.
pub enum SegmentSource {
    /// A loose segment file: positioned reads go straight to the OS handle.
    File(File),
    /// A loose segment file opened by path, which can open further handles
    /// for concurrent readers ([`SegmentFile`]).
    Named(SegmentFile),
    /// A contiguous sub-range `[base, base+len)` of a larger shared file.
    Sub {
        /// The backing file (shared; positioned reads carry their own offset).
        file: Arc<File>,
        /// Absolute file offset where this segment's bytes begin.
        base: u64,
        /// Length of this segment in bytes.
        len: u64,
    },
    /// An in-RAM segment (e.g. an inflated zip entry).
    Mem(Arc<[u8]>),
    /// A lazy positioned-read backing behind a trait object — the ONE vtable
    /// variant. Used when a compressed segment must be read WITHOUT inflating it
    /// whole into RAM (a zran seekable-DEFLATE reader, or a temp-spill file); the
    /// `File`/`Sub`/`Mem` arms stay inline and vtable-free.
    Backing(Arc<dyn SegmentBacking>),
}

/// A positioned-read backing for a [`SegmentSource::Backing`] segment.
///
/// Lets a caller (e.g. issen) plug in a lazy reader — a zran seekable-DEFLATE
/// reader, or a temp-spill file — so an EWF segment stored compressed inside an
/// archive is read without materializing the whole inflated segment in RAM.
/// `Send + Sync` so a `&[SegmentSource]` stays usable across the reader's worker
/// threads, exactly like the inline backings.
pub trait SegmentBacking: Send + Sync {
    /// Fill `buf` from logical `offset` within the segment; return the byte count
    /// (short only at end of segment).
    ///
    /// # Errors
    /// Propagates the backing's I/O or decode error.
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;

    /// Total length of the segment in bytes.
    fn len(&self) -> u64;

    /// Whether the segment is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl SegmentSource {
    /// Open the loose segment file at `path` as a [`SegmentSource::Named`].
    ///
    /// # Errors
    /// Propagates the open or metadata error.
    pub fn open(path: &Path) -> io::Result<Self> {
        SegmentFile::open(path).map(SegmentSource::Named)
    }

    /// Construct a [`SegmentSource::Sub`] over `[base, base+len)` of `file`.
    #[must_use]
    pub fn sub(file: Arc<File>, base: u64, len: u64) -> Self {
        SegmentSource::Sub { file, base, len }
    }

    /// Construct an in-RAM [`SegmentSource::Mem`] from owned bytes.
    #[must_use]
    pub fn from_bytes(bytes: impl Into<Arc<[u8]>>) -> Self {
        SegmentSource::Mem(bytes.into())
    }

    /// Construct a [`SegmentSource::Backing`] from a lazy positioned-read backing
    /// (a zran reader / temp-spill), so a compressed segment is read without
    /// inflating it whole into RAM.
    #[must_use]
    pub fn from_backing(backing: Arc<dyn SegmentBacking>) -> Self {
        SegmentSource::Backing(backing)
    }

    /// Total length of this segment in bytes.
    #[must_use]
    pub fn len(&self) -> u64 {
        match self {
            SegmentSource::File(f) => f.metadata().map_or(0, |m| m.len()),
            SegmentSource::Named(file) => file.len(),
            SegmentSource::Sub { len, .. } => *len,
            SegmentSource::Mem(b) => b.len() as u64,
            SegmentSource::Backing(b) => b.len(),
        }
    }

    /// Whether the segment is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fill `buf` from logical `offset` within this segment, returning the bytes
    /// read (short only at the segment's end). Cursor-free and thread-safe.
    ///
    /// # Errors
    /// Propagates the underlying I/O error for [`SegmentSource::File`] /
    /// [`SegmentSource::Sub`]; [`SegmentSource::Mem`] never fails.
    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        match self {
            SegmentSource::File(f) => pread(f, buf, offset),
            SegmentSource::Named(file) => file.read_at(buf, offset),
            SegmentSource::Sub { file, base, len } => {
                // Clamp the request to this segment's window so a Sub never reads
                // past its end into a neighbouring entry. A read starting beyond
                // the window yields 0 (clean EOF), mirroring File/Mem behaviour.
                let avail = len.saturating_sub(offset);
                if avail == 0 {
                    return Ok(0);
                }
                let want = (buf.len() as u64).min(avail) as usize;
                pread(file, &mut buf[..want], base + offset)
            }
            SegmentSource::Mem(bytes) => {
                let off = offset.min(bytes.len() as u64) as usize;
                let src = &bytes[off..];
                let n = src.len().min(buf.len());
                buf[..n].copy_from_slice(&src[..n]);
                Ok(n)
            }
            SegmentSource::Backing(b) => b.read_at(buf, offset),
        }
    }
}

impl std::fmt::Debug for SegmentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SegmentSource::File(_) => f.debug_struct("File").field("len", &self.len()).finish(),
            SegmentSource::Named(file) => f
                .debug_struct("Named")
                .field("path", &file.path)
                .field("len", &self.len())
                .finish(),
            SegmentSource::Sub { base, len, .. } => f
                .debug_struct("Sub")
                .field("base", base)
                .field("len", len)
                .finish(),
            SegmentSource::Mem(b) => f.debug_struct("Mem").field("len", &b.len()).finish(),
            SegmentSource::Backing(b) => f.debug_struct("Backing").field("len", &b.len()).finish(),
        }
    }
}

/// A `Read + Seek` cursor layered over a [`SegmentSource`]'s positioned reads.
///
/// The OPEN / index pass walks section descriptors with a mutable cursor
/// (`seek` then `read_exact`). Wrapping a `&SegmentSource` in this adapter lets
/// that existing parsing code run unchanged over any of the three backings —
/// the position lives here, the byte fetch delegates to `read_at`.
pub(crate) struct SegmentCursor<'a> {
    src: &'a SegmentSource,
    pos: u64,
}

impl<'a> SegmentCursor<'a> {
    pub(crate) fn new(src: &'a SegmentSource) -> Self {
        Self { src, pos: 0 }
    }

    /// The underlying segment's length (for `metadata().len()`-style queries the
    /// open path used to make against a `File`).
    pub(crate) fn segment_len(&self) -> u64 {
        self.src.len()
    }
}

impl Read for SegmentCursor<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.src.read_at(buf, self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SegmentCursor<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new_pos: i64 = match pos {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::End(p) => self.src.len() as i64 + p,
            SeekFrom::Current(p) => self.pos as i64 + p,
        };
        if new_pos < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek to negative position",
            ));
        }
        self.pos = new_pos as u64;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod named_tests {
    use super::*;
    use std::io::Write;

    fn temp_segment(bytes: &[u8]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        file.write_all(bytes).expect("write");
        file.flush().expect("flush");
        file
    }

    #[test]
    fn concurrent_reads_return_the_file_bytes() {
        let bytes: Vec<u8> = (0..1_000_003u32)
            .map(|index| (index * 7 % 251) as u8)
            .collect();
        let file = temp_segment(&bytes);
        let source = SegmentSource::open(file.path()).expect("open");
        assert_eq!(source.len(), bytes.len() as u64);
        // More threads than handles, so some reads wait for one.
        std::thread::scope(|scope| {
            for thread in 0..40u64 {
                let (source, bytes) = (&source, &bytes);
                scope.spawn(move || {
                    let mut buffer = vec![0u8; 4099];
                    for step in 0..500u64 {
                        let offset = (thread * 7919 + step * 104_729) % bytes.len() as u64;
                        let count = source.read_at(&mut buffer, offset).expect("read");
                        let start = offset as usize;
                        assert_eq!(count, buffer.len().min(bytes.len() - start));
                        assert_eq!(&buffer[..count], &bytes[start..start + count]);
                    }
                });
            }
        });
        let SegmentSource::Named(named) = &source else {
            panic!("path-opened segment is named");
        };
        assert!((1..=MAX_SEGMENT_HANDLES).contains(&named.open_handles()));
    }

    #[test]
    fn reopen_refuses_a_segment_that_changed_after_open() {
        let file = temp_segment(b"segment bytes");
        let named = SegmentFile::open(file.path()).expect("open");
        assert!(named.reopen().is_some(), "unchanged file reopens");
        std::fs::OpenOptions::new()
            .append(true)
            .open(file.path())
            .expect("reopen for append")
            .write_all(b" and more")
            .expect("append");
        assert!(named.reopen().is_none(), "a grown file is a different file");
        // Reads still go through the first handle.
        let mut buffer = [0u8; 7];
        assert_eq!(named.read_at(&mut buffer, 0).expect("read"), 7);
        assert_eq!(&buffer, b"segment");
    }
}

#[cfg(test)]
mod backing_tests {
    use super::*;

    /// A tiny in-RAM backing standing in for a real zran reader.
    struct VecBacking(Vec<u8>);
    impl SegmentBacking for VecBacking {
        fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
            let off = (offset as usize).min(self.0.len());
            let src = &self.0[off..];
            let n = src.len().min(buf.len());
            buf[..n].copy_from_slice(&src[..n]);
            Ok(n)
        }
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
    }

    #[test]
    fn backing_variant_routes_read_at_and_len() {
        let data: Vec<u8> = (0u8..=200).collect();
        let src = SegmentSource::from_backing(Arc::new(VecBacking(data.clone())));
        assert_eq!(src.len(), data.len() as u64);
        assert!(!src.is_empty());
        let mut buf = [0u8; 10];
        let n = src.read_at(&mut buf, 50).expect("read_at");
        assert_eq!(n, 10);
        assert_eq!(buf, data[50..60]);
        // short read at the tail
        let mut tail = [0u8; 8];
        let n = src.read_at(&mut tail, 198).expect("read_at tail");
        assert_eq!(n, 3, "only 3 bytes (198,199,200) remain");
        assert_eq!(&tail[..3], &data[198..201]);
    }
}
