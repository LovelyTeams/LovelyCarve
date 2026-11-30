//! Sequential reads of files that cannot seek.
//!
//! Members of compressed archives, and files of filesystems without ranged
//! reads, are readable only as a stream from their start. A stream runs on a
//! thread of its own and hands chunks over a short queue, so reading such a
//! file front to back takes one pass instead of one pass per read.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, PoisonError,
    },
    thread::{JoinHandle, Thread},
    time::Duration,
};

use anyhow::bail;
use lovelycarve_lib::core::filesystem::{
    evidence_session::EvidenceSession, tree::fs_tree::FsSession,
};

use crate::{
    errors::{Closed, ReadFault},
    image::FaultPolicy,
};

/// A stream reads at most `QUEUE` chunks of `CHUNK` bytes ahead of its reader.
const CHUNK: usize = 1024 * 1024;
const QUEUE: usize = 4;
/// How long a stream with a full queue waits before it checks again whether
/// its image was closed; a reader that takes a chunk wakes it at once.
const WAIT: Duration = Duration::from_millis(50);

enum Chunk {
    Data(Vec<u8>),
    End,
    Failed(anyhow::Error),
}

/// A stream thread stopped early: its reader went away or the image closed.
#[derive(Debug, thiserror::Error)]
#[error("stream stopped")]
struct Stopped;

/// The stream threads of one image.
pub(crate) struct Streams {
    closed: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Streams {
    pub(crate) fn new() -> Self {
        Self {
            closed: Arc::new(AtomicBool::new(false)),
            threads: Mutex::new(Vec::new()),
        }
    }

    /// Stream `length` bytes of `node` from `offset` on a new thread.
    pub(crate) fn start(
        &self,
        session: &Arc<EvidenceSession>,
        node: &str,
        offset: u64,
        length: u64,
        policy: FaultPolicy,
    ) -> anyhow::Result<Stream> {
        let mut threads = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
        if self.closed.load(Ordering::Acquire) {
            bail!(Closed);
        }
        threads.retain(|thread| !thread.is_finished());
        let (sender, chunks) = mpsc::sync_channel(QUEUE);
        let session = Arc::clone(session);
        let node = node.to_owned();
        let closed = Arc::clone(&self.closed);
        let thread = std::thread::Builder::new()
            .name("lovelycarve-stream".into())
            .spawn(move || produce(&session, &node, offset, length, policy, &closed, &sender))?;
        let producer = thread.thread().clone();
        threads.push(thread);
        Ok(Stream {
            position: offset,
            chunks,
            pending: Vec::new(),
            consumed: 0,
            producer,
            closed: Arc::clone(&self.closed),
        })
    }

    /// Stop every stream and wait until its thread has released the image.
    pub(crate) fn shut_down(&self) {
        let threads = {
            let mut threads = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
            self.closed.store(true, Ordering::Release);
            std::mem::take(&mut *threads)
        };
        for thread in &threads {
            thread.thread().unpark();
        }
        for thread in threads {
            // A stream that panicked has already dropped its session.
            if thread.join().is_err() {
                tracing::warn!("stream thread panicked");
            }
        }
    }
}

fn produce(
    session: &Arc<EvidenceSession>,
    node: &str,
    offset: u64,
    length: u64,
    policy: FaultPolicy,
    closed: &AtomicBool,
    sender: &mpsc::SyncSender<Chunk>,
) {
    let (result, report) = session.collect_read_faults(|| {
        let mut volumes = FsSession::new(session);
        volumes.stream_file_range(node, offset, length, CHUNK, |chunk| {
            // A chunk is checked before it leaves: synthesized bytes never
            // reach a strict reader.
            if policy == FaultPolicy::Strict && session.read_faults_collected() {
                bail!(Stopped);
            }
            deliver(sender, closed, Chunk::Data(chunk.to_vec()))
        })
    });
    let last = if policy == FaultPolicy::Strict && report.read_faults_detected {
        Chunk::Failed(ReadFault { report }.into())
    } else {
        match result {
            Ok(_) => Chunk::End,
            Err(error) if error.is::<Stopped>() => return,
            Err(error) => Chunk::Failed(error),
        }
    };
    // The reader went away or the image closed: nobody waits for the end.
    if deliver(sender, closed, last).is_err() {
        tracing::debug!("stream end not delivered: its reader is gone");
    }
}

fn deliver(
    sender: &mpsc::SyncSender<Chunk>,
    closed: &AtomicBool,
    mut chunk: Chunk,
) -> anyhow::Result<()> {
    loop {
        if closed.load(Ordering::Acquire) {
            bail!(Stopped);
        }
        match sender.try_send(chunk) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Full(back)) => {
                chunk = back;
                std::thread::park_timeout(WAIT);
            }
            Err(mpsc::TrySendError::Disconnected(_)) => bail!(Stopped),
        }
    }
}

/// The reading end of a stream.
pub(crate) struct Stream {
    position: u64,
    chunks: mpsc::Receiver<Chunk>,
    pending: Vec<u8>,
    consumed: usize,
    producer: Thread,
    closed: Arc<AtomicBool>,
}

impl Stream {
    /// The file offset of the next byte the stream hands out.
    pub(crate) fn position(&self) -> u64 {
        self.position
    }

    /// The next `length` bytes, fewer only at the end of the file.
    pub(crate) fn take(&mut self, length: usize) -> anyhow::Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(length);
        self.pull(length as u64, |part| bytes.extend_from_slice(part))?;
        Ok(bytes)
    }

    /// Pass over the next `length` bytes.
    pub(crate) fn skip(&mut self, length: u64) -> anyhow::Result<()> {
        self.pull(length, |_| {})
    }

    fn pull(&mut self, mut wanted: u64, mut sink: impl FnMut(&[u8])) -> anyhow::Result<()> {
        while wanted > 0 {
            let available = self.pending.len() - self.consumed;
            if available > 0 {
                let part =
                    usize::try_from(wanted).map_or(available, |wanted| wanted.min(available));
                sink(&self.pending[self.consumed..self.consumed + part]);
                self.consumed += part;
                wanted -= part as u64;
                self.position += part as u64;
                continue;
            }
            match self.chunks.recv() {
                Ok(Chunk::Data(bytes)) => {
                    self.producer.unpark();
                    self.pending = bytes;
                    self.consumed = 0;
                }
                Ok(Chunk::End) => break,
                Ok(Chunk::Failed(error)) => return Err(error),
                Err(mpsc::RecvError) if self.closed.load(Ordering::Acquire) => bail!(Closed),
                Err(mpsc::RecvError) => bail!("the stream of this file stopped"),
            }
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // A producer waiting for room notices sooner that its reader left.
        self.producer.unpark();
    }
}
