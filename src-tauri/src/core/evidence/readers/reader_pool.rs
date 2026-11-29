//! Independent instances of one image reader, for container formats whose
//! readers take `&mut self` (VMDK, VHD / VHDX, PMFX).
//!
//! One lock around a single reader made every concurrent read of an image
//! queue behind the slowest one: navigation behind a 16 MiB hash read, and
//! parallel reads behind each other. A pool instead keeps the first instance
//! and opens another one only when every open instance is busy, up to
//! [`MAX_READERS`]. Each instance owns its OS handles and caches, so the reads
//! also run in parallel in the kernel (Windows serialises reads on one
//! synchronous file object, even reads that carry their own offset).

use std::sync::atomic::{AtomicBool, Ordering};

// parking_lot's eventually fair lock, as for the other image readers: a
// waiting reader is handed the instance instead of starving behind a loop.
use parking_lot::Mutex as FairMutex;

/// Most instances one image keeps open.
pub(in crate::core::evidence) const MAX_READERS: usize = 8;

/// Opens another instance that reads the same bytes, or explains why not.
type Reopen<T> = Box<dyn Fn() -> anyhow::Result<T> + Send + Sync>;

pub(in crate::core::evidence) struct ReaderPool<T> {
    first: FairMutex<T>,
    /// Further instances, `None` until opened. They fill in order.
    extra: Box<[FairMutex<Option<T>>]>,
    reopen: Option<Reopen<T>>,
    /// Cleared by the first failed reopen: the pool keeps what it has.
    growable: AtomicBool,
}

impl<T> ReaderPool<T> {
    /// A pool that opens further instances with `reopen`. `reopen` must return
    /// an instance over the same files, or an error.
    pub(in crate::core::evidence) fn new(
        first: T,
        reopen: impl Fn() -> anyhow::Result<T> + Send + Sync + 'static,
    ) -> Self {
        Self {
            first: FairMutex::new(first),
            extra: (1..MAX_READERS).map(|_| FairMutex::new(None)).collect(),
            reopen: Some(Box::new(reopen)),
            growable: AtomicBool::new(true),
        }
    }

    /// A pool of one instance, for a reader that cannot be reopened (an image
    /// read through another evidence item's filesystem).
    pub(in crate::core::evidence) fn single(first: T) -> Self {
        Self {
            first: FairMutex::new(first),
            extra: Box::new([]),
            reopen: None,
            growable: AtomicBool::new(false),
        }
    }

    /// Run `read` on a free instance. When every open instance is busy this
    /// opens another one if the pool has room; when it has none, or opening
    /// fails, it waits for the first instance.
    pub(in crate::core::evidence) fn with<R>(&self, read: impl FnOnce(&mut T) -> R) -> R {
        if let Some(mut first) = self.first.try_lock() {
            return read(&mut first);
        }
        for slot in self.extra.iter() {
            let Some(mut slot) = slot.try_lock() else {
                continue;
            };
            if slot.is_none() {
                *slot = self.open_another();
            }
            if let Some(reader) = slot.as_mut() {
                return read(reader);
            }
        }
        read(&mut self.first.lock())
    }

    fn open_another(&self) -> Option<T> {
        let reopen = self.reopen.as_ref()?;
        if !self.growable.load(Ordering::Relaxed) {
            return None;
        }
        match reopen() {
            Ok(reader) => Some(reader),
            Err(error) => {
                self.growable.store(false, Ordering::Relaxed);
                tracing::warn!(
                    "could not open another reader for concurrent reads; using the open ones: {error:#}"
                );
                None
            }
        }
    }

    /// Inspect the first instance, for facts every instance shares (source
    /// file snapshots). Waits while that instance is reading.
    pub(in crate::core::evidence) fn peek<R>(&self, inspect: impl FnOnce(&T) -> R) -> R {
        inspect(&self.first.lock())
    }

    /// Instances opened so far, including the first.
    #[cfg(test)]
    pub(in crate::core::evidence) fn open_instances(&self) -> usize {
        1 + self
            .extra
            .iter()
            .filter(|slot| slot.lock().is_some())
            .count()
    }
}

#[cfg(test)]
#[path = "reader_pool_tests.rs"]
mod tests;
