//! A thread that reads one evidence item for callers on other threads.
//!
//! An [`FsSession`] keeps the volumes it opened, but it cannot leave its
//! thread. [`SessionThread`] owns one, so many small reads from elsewhere (the
//! reader of a nested container, the host calls of a plugin run) open a volume
//! once instead of once per read. The thread keeps the evidence session alive
//! until the last handle on it is dropped.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;

use anyhow::Context;

use crate::core::common::error::Failure;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::FsSession;

/// Filesystem readers recurse as deep as on the command threads.
const STACK_BYTES: usize = 16 * 1024 * 1024;

const STOPPED: &str = "the reader of the evidence did not answer";

type Job = Box<dyn FnOnce(&mut FsSession<'_>) + Send>;

#[derive(Clone)]
pub struct SessionThread {
    jobs: SyncSender<Job>,
}

impl SessionThread {
    pub fn spawn(evidence: Arc<EvidenceSession>, name: &str) -> anyhow::Result<Self> {
        let (jobs, receiver) = sync_channel::<Job>(32);
        std::thread::Builder::new()
            .name(name.to_owned())
            .stack_size(STACK_BYTES)
            .spawn(move || {
                let mut session = FsSession::new(&evidence);
                while let Ok(job) = receiver.recv() {
                    // A panicking job drops its reply sender, which its caller
                    // sees as a failed read; start over with fresh volumes.
                    if catch_unwind(AssertUnwindSafe(|| job(&mut session))).is_err() {
                        tracing::warn!("evidence reader recovered from a panic");
                        session = FsSession::new(&evidence);
                    }
                }
            })
            .context("start the evidence reader")?;
        Ok(Self { jobs })
    }

    /// Runs `job` on the thread, after those handed over before it, and waits
    /// for what it returns.
    pub fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut FsSession<'_>) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let (reply, answer) = sync_channel(1);
        self.jobs
            .send(Box::new(move |session| {
                if reply.send(job(session)).is_err() {
                    tracing::debug!("evidence read abandoned by its caller");
                }
            }))
            .map_err(|_| anyhow::anyhow!(Failure::io(STOPPED)))?;
        answer
            .recv()
            .map_err(|_| anyhow::anyhow!(Failure::io(STOPPED)))?
    }
}
