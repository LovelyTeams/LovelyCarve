//! Positioned reads of the evidence files one run opened.
//!
//! A plugin reads a file piece by piece, and the host a database page by page,
//! each in a call of its own. The run keeps what those reads would otherwise
//! open again every time: a filesystem session, and a decoded copy of each file
//! that can only be streamed from its start (compressed archive members, some
//! filesystems).

use std::{collections::VecDeque, fs::File, io::Write as _, sync::Arc};

use anyhow::Context as _;
use memmap2::Mmap;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::core::{
    common::error::Failure,
    evidence::image::{record_collected_read_faults, Traced},
    filesystem::{
        evidence_session::EvidenceSession, range_read, session_thread::SessionThread, tree::fs_tree,
    },
};

/// A read that ends within this prefix streams it; one that starts later
/// decodes the file once.
const STREAMED_PREFIX: u64 = 4 * 1024 * 1024;
/// Copies up to this size are kept in memory, larger ones in a temporary file.
const MEMORY_COPY: u64 = 32 * 1024 * 1024;
/// Larger files are streamed again for every read.
const MAX_COPY: u64 = 8 * 1024 * 1024 * 1024;
/// Copies kept at once.
const MAX_COPIES: usize = 4;

/// The decoded bytes of a file.
enum FileCopy {
    Memory(Vec<u8>),
    /// An anonymous file the system deletes with its last handle.
    Mapped {
        bytes: Mmap,
        _file: File,
    },
}

impl FileCopy {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Memory(bytes) => bytes,
            Self::Mapped { bytes, .. } => bytes,
        }
    }
}

/// The copy of one file, decoded by its first reader while the others wait.
type CopySlot = Mutex<Option<Arc<Traced<FileCopy>>>>;

/// The copies of a run, the one read last at the end.
#[derive(Default)]
struct Copies(VecDeque<(String, Arc<CopySlot>)>);

impl Copies {
    fn get(&mut self, node_id: &str) -> Option<Arc<CopySlot>> {
        let index = self.0.iter().position(|(node, _)| node == node_id)?;
        let copy = self.0.remove(index)?;
        let slot = Arc::clone(&copy.1);
        self.0.push_back(copy);
        Some(slot)
    }

    /// The slot of `node_id`. The copy read longest ago makes way for a new one.
    fn get_or_insert(&mut self, node_id: &str) -> Arc<CopySlot> {
        if let Some(slot) = self.get(node_id) {
            return slot;
        }
        if self.0.len() == MAX_COPIES {
            self.0.pop_front();
        }
        let slot = Arc::new(CopySlot::default());
        self.0.push_back((node_id.to_owned(), Arc::clone(&slot)));
        slot
    }
}

/// How the reads of a file follow each other.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ReadOrder {
    /// Mostly from the start on.
    Forward,
    /// In no order: database pages.
    Random,
}

/// See the module docs.
pub(super) struct EvidenceReads {
    image: Arc<EvidenceSession>,
    /// Started by the first read. It serves one call at a time; a call made
    /// meanwhile reads through a session of its own.
    session: Mutex<Option<SessionThread>>,
    copies: Mutex<Copies>,
    cancellation: CancellationToken,
}

impl EvidenceReads {
    pub fn new(image: Arc<EvidenceSession>, cancellation: CancellationToken) -> Self {
        Self {
            image,
            session: Mutex::default(),
            copies: Mutex::default(),
            cancellation,
        }
    }

    /// The bytes `[offset, offset + length)` of file `node_id` of `size` bytes,
    /// cut short at its end. Spans synthesized for unreadable sectors count in
    /// the fault collection of the calling thread.
    pub fn read(
        &self,
        node_id: &str,
        size: u64,
        offset: u64,
        length: usize,
        order: ReadOrder,
    ) -> anyhow::Result<Vec<u8>> {
        let known = self.copies.lock().get(node_id);
        let slot = match known {
            Some(slot) => slot,
            None => {
                if let Some(bytes) = self.read_direct(node_id, offset, length)? {
                    return Ok(bytes);
                }
                let end = offset.saturating_add(length as u64);
                let streams = match order {
                    ReadOrder::Forward => offset == 0 || end <= STREAMED_PREFIX,
                    ReadOrder::Random => false,
                };
                if streams || size > MAX_COPY {
                    return fs_tree::read_file_range(&self.image, node_id, offset, length);
                }
                self.copies.lock().get_or_insert(node_id)
            }
        };
        let copy = {
            let mut slot = slot.lock();
            match &*slot {
                Some(copy) => Arc::clone(copy),
                None => {
                    Arc::clone(slot.insert(Arc::new(Traced::read(|| self.decode(node_id, size))?)))
                }
            }
        };
        let bytes = copy.get().bytes();
        range_read::read_range(
            &mut |offset, buffer| Ok(range_read::copy_at(bytes, offset, buffer)),
            bytes.len() as u64,
            offset,
            length,
        )
    }

    /// A read at any offset; `None` for a file that can only be streamed.
    fn read_direct(
        &self,
        node_id: &str,
        offset: u64,
        length: usize,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(mut session) = self.session.try_lock() else {
            return fs_tree::FsSession::new(&self.image).read_range_direct(node_id, offset, length);
        };
        let thread = match &*session {
            Some(thread) => thread,
            None => session.insert(SessionThread::spawn(
                Arc::clone(&self.image),
                "plugin-evidence",
            )?),
        };
        let node_id = node_id.to_owned();
        let (bytes, faults) = thread.run(move |session| {
            let (bytes, report) = session
                .image()
                .collect_read_faults(|| session.read_range_direct(&node_id, offset, length));
            Ok((bytes?, report.bad_regions))
        })?;
        record_collected_read_faults(faults);
        Ok(bytes)
    }

    /// The whole file, decoded from its start.
    fn decode(&self, node_id: &str, size: u64) -> anyhow::Result<FileCopy> {
        let mut memory = Vec::new();
        let mut file = None;
        if size > MEMORY_COPY {
            file = Some(tempfile::tempfile().context("create a temporary file")?);
        }
        let mut written = 0_u64;
        fs_tree::stream_file_chunks(&self.image, node_id, 1024 * 1024, |chunk| {
            anyhow::ensure!(
                !self.cancellation.is_cancelled(),
                Failure::cancelled("the run was cancelled")
            );
            written += chunk.len() as u64;
            anyhow::ensure!(
                written <= size,
                Failure::corrupt("the file holds more bytes than its size")
            );
            match &mut file {
                Some(file) => file.write_all(chunk)?,
                None => memory.extend_from_slice(chunk),
            }
            Ok(())
        })?;
        anyhow::ensure!(
            written == size,
            Failure::corrupt(format!("the file ended after {written} of {size} bytes"))
        );
        Ok(match file {
            // SAFETY: the file is anonymous and only this process holds it.
            Some(file) => FileCopy::Mapped {
                bytes: unsafe { Mmap::map(&file) }.context("map the decoded file")?,
                _file: file,
            },
            None => FileCopy::Memory(memory),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compressed ZIP member reads like the file it holds, in any order, from
    /// one decoded copy.
    #[test]
    fn compressed_members_read_in_any_order_from_one_copy() {
        let directory = tempfile::tempdir().expect("directory");
        let content: Vec<u8> = (0..6_000_000_u32).flat_map(u32::to_le_bytes).collect();
        let path = directory.path().join("evidence.zip");
        let mut archive = zip::ZipWriter::new(File::create(&path).expect("create"));
        for name in ["large.bin", "small.bin"] {
            archive
                .start_file(name, zip::write::SimpleFileOptions::default())
                .expect("member");
            archive.write_all(&content).expect("content");
        }
        archive.finish().expect("finish");
        let image = Arc::new(EvidenceSession::open(&path).expect("open"));
        let reads = EvidenceReads::new(image, CancellationToken::new());
        let node = format!("zip:{}", hex::encode("large.bin"));
        let size = content.len() as u64;
        let read = |offset: u64, length: usize, order: ReadOrder| {
            reads
                .read(&node, size, offset, length, order)
                .expect("read")
        };

        // The start of the file is streamed, without a copy.
        assert!(read(0, 1000, ReadOrder::Forward) == content[..1000]);
        assert!(reads.copies.lock().0.is_empty());
        for (offset, length) in [(20_000_000, 70_000), (5, 10), (23_999_990, 100)] {
            let expected = &content[offset..(offset + length).min(content.len())];
            assert!(read(offset as u64, length, ReadOrder::Random) == expected);
        }
        assert_eq!(read(size + 5, 10, ReadOrder::Forward), Vec::<u8>::new());
        assert_eq!(reads.copies.lock().0.len(), 1);
    }

    /// A database read between many other files keeps its copy.
    #[test]
    fn the_copy_read_longest_ago_makes_way() {
        let mut copies = Copies::default();
        let database = copies.get_or_insert("database");
        for index in 0..3 * MAX_COPIES {
            copies.get_or_insert(&format!("attachment {index}"));
            let kept = copies.get("database").expect("the copy of the database");
            assert!(Arc::ptr_eq(&kept, &database));
        }
        assert_eq!(copies.0.len(), MAX_COPIES);
        assert!(copies.get("attachment 0").is_none());
    }
}
