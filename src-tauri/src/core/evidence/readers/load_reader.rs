//! Cooperative cancellation and input-byte progress for reading archives while
//! they load (parsing, indexing and materialisation).
use std::io::{self, Read, Seek, SeekFrom};
use tokio_util::sync::CancellationToken;

pub(crate) struct LoadReader<'a, R> {
    pub input: R,
    pub cancel: &'a CancellationToken,
    pub progress: &'a dyn Fn(u64),
    pub consumed: u64,
}

impl<R> LoadReader<'_, R> {
    fn check_cancelled(&self) -> io::Result<()> {
        if self.cancel.is_cancelled() {
            // Interrupted is retried automatically by several decoder adapters.
            return Err(io::Error::other("image load cancelled"));
        }
        Ok(())
    }
}

impl<R: Read> Read for LoadReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.check_cancelled()?;
        let read = self.input.read(buffer)?;
        self.consumed = self.consumed.saturating_add(read as u64);
        (self.progress)(self.consumed);
        Ok(read)
    }
}

impl<R: Seek> Seek for LoadReader<'_, R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.check_cancelled()?;
        self.input.seek(position)
    }
}
