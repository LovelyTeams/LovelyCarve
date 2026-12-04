//! Going through the file records of a volume: read in large pieces, one after
//! another, and parsed side by side.
use std::collections::BTreeMap;
use std::ops::{ControlFlow, Range};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use ntfs::{NtfsFile, NtfsFileRecords};
use parking_lot::Mutex;

use super::*;
use crate::core::common::error::Failure;
use crate::core::evidence::image::Traced;

/// `$MFT` bytes read at once, and parsed by one thread. The volumes of tests
/// are small and still need several threads.
const WINDOW_BYTES: u64 = if cfg!(test) { 8 << 10 } else { 4 << 20 };
/// More threads than this wait for the one that reads.
const MAX_THREADS: usize = 12;

/// Consecutive file records. Where they cannot be read together, they are read
/// one by one: a damaged spot costs no more than the records in it, and only
/// an operation that uses one of those reports it.
pub(super) struct RecordWindow<'n> {
    ntfs: &'n Ntfs,
    numbers: Range<u64>,
    records: NtfsFileRecords<'n>,
    read_together: bool,
}

impl<'n> RecordWindow<'n> {
    pub(super) fn new(ntfs: &'n Ntfs) -> Self {
        Self {
            ntfs,
            numbers: 0..0,
            records: NtfsFileRecords::new(ntfs),
            read_together: false,
        }
    }

    /// Reads the records `numbers`, which replace the ones held so far.
    pub(super) fn read(&mut self, fs: &mut PartitionReader<'_>, numbers: Range<u64>) {
        let image = fs.backing.image;
        let (read, faults) = image.collect_read_faults(|| self.records.read(fs, numbers.clone()));
        self.read_together = match read {
            Ok(()) => !faults.read_faults_detected,
            Err(err) => {
                tracing::debug!("NTFS MFT records {numbers:?} are read one by one: {err}");
                false
            }
        };
        self.numbers = numbers;
    }

    /// Calls `visit` with the record `number`, one of those read last.
    pub(super) fn with_file<R>(
        &mut self,
        fs: &mut PartitionReader<'_>,
        number: u64,
        visit: impl FnOnce(&mut PartitionReader<'_>, &NtfsFile<'n>) -> R,
    ) -> ntfs::Result<R> {
        if self.read_together {
            self.records.file(number).map(|file| visit(fs, file))
        } else {
            self.ntfs.file(fs, number).map(|file| visit(fs, &file))
        }
    }

    /// Calls `visit` with every readable record. A slot without a valid record
    /// is skipped.
    pub(super) fn for_each(
        &mut self,
        fs: &mut PartitionReader<'_>,
        mut visit: impl FnMut(&mut PartitionReader<'_>, &NtfsFile<'n>),
    ) {
        for number in self.numbers.clone() {
            if let Err(err) = self.with_file(fs, number, &mut visit) {
                tracing::trace!("NTFS MFT record {number} unreadable: {err}");
            }
        }
    }
}

/// Puts the results of a scan back into record order.
struct InOrder<R, M> {
    expected: u64,
    /// Results that came early, by the first record they cover.
    waiting: BTreeMap<u64, (u64, Traced<R>)>,
    merge: M,
}

impl<R, M: FnMut(u64, R) -> ControlFlow<()>> InOrder<R, M> {
    /// Takes the result for the records `taken` and merges the ones whose turn
    /// has come.
    fn take(&mut self, taken: Range<u64>, scanned: Traced<R>) -> ControlFlow<()> {
        self.waiting.insert(taken.start, (taken.end, scanned));
        while let Some((end, scanned)) = self.waiting.remove(&self.expected) {
            self.expected = end;
            (self.merge)(end, scanned.into_value())?;
        }
        ControlFlow::Continue(())
    }
}

impl NtfsVolume<'_> {
    /// Runs `scan` on windows of the file records `numbers` and hands every
    /// result to `merge`, in record order and on this thread, with the number
    /// of the record that follows the window. `merge` ends the scan by breaking.
    ///
    /// One thread at a time reads a window, in the order they lie in the
    /// `$MFT`: the evidence sees a single sequential read, which is what hard
    /// disks and compressed images answer fastest.
    pub(super) fn scan_records<R: Send>(
        &self,
        numbers: Range<u64>,
        cancel: &CancellationToken,
        scan: impl Fn(&mut PartitionReader<'_>, &mut RecordWindow<'_>) -> R + Sync,
        merge: impl FnMut(u64, R) -> ControlFlow<()>,
    ) -> Result<()> {
        let step = (WINDOW_BYTES / u64::from(self.ntfs.file_record_size().max(1))).max(1);
        let Range { start, end } = numbers;
        // The first record no thread has taken yet.
        let next = Mutex::new(start);
        let stopped = AtomicBool::new(false);
        let work = |deliver: &mut dyn FnMut(Range<u64>, Traced<R>) -> ControlFlow<()>| {
            let mut fs = self.reader();
            let mut window = RecordWindow::new(&self.ntfs);
            loop {
                let mut next = next.lock();
                let done = stopped.load(Ordering::Relaxed) || cancel.is_cancelled();
                if done || *next >= end {
                    return;
                }
                let taken = *next..end.min(*next + step);
                *next = taken.end;
                let scanned = Traced::of(|| {
                    window.read(&mut fs, taken.clone());
                    drop(next);
                    scan(&mut fs, &mut window)
                });
                if deliver(taken, scanned).is_break() {
                    return;
                }
            }
        };
        let mut results = InOrder {
            expected: start,
            waiting: BTreeMap::new(),
            merge,
        };
        let windows = end.saturating_sub(start).div_ceil(step);
        let threads = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_THREADS)
            .min(usize::try_from(windows).unwrap_or(MAX_THREADS));
        if threads <= 1 {
            work(&mut |taken, scanned| results.take(taken, scanned));
        } else {
            std::thread::scope(|scope| -> Result<()> {
                let (sender, scanned) = mpsc::channel();
                for _ in 0..threads {
                    let sender = sender.clone();
                    let work = &work;
                    std::thread::Builder::new()
                        .name("ntfs-scan".into())
                        .spawn_scoped(scope, move || {
                            // Nobody takes results any more once the scan ends.
                            work(&mut |taken, scanned| match sender.send((taken, scanned)) {
                                Ok(()) => ControlFlow::Continue(()),
                                Err(_) => ControlFlow::Break(()),
                            });
                        })?;
                }
                drop(sender);
                while let Ok((taken, scanned)) = scanned.recv() {
                    if results.take(taken, scanned).is_break() {
                        stopped.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                Ok(())
            })?;
        }
        anyhow::ensure!(
            !cancel.is_cancelled(),
            Failure::cancelled("snapshot build cancelled")
        );
        Ok(())
    }
}
