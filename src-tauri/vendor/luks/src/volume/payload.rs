//! Plaintext reads of the payload: whole encryption sectors are fetched in one
//! call straight into the caller's buffer and decrypted there; only a partial
//! first or last sector goes through scratch.

use crate::error::{LuksError, Result};
use crate::sector_cipher::SectorCipher;

/// Largest encryption sector size LUKS defines.
const MAX_SECTOR_SIZE: usize = 4096;

/// Ciphertext read at explicit container offsets through a shared reference,
/// so several threads can read one unlocked payload at once
/// ([`super::DecryptedPayload::read_at_shared`]). A read fills the whole
/// buffer or fails; a short read is never padded.
pub trait ReadAt {
    /// Fill `buf` with the stored container bytes at `offset`.
    ///
    /// # Errors
    /// I/O failures, including a range past the end of the container.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()>;
}

fn past_end() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "LUKS read past the end of the source",
    )
}

impl<T: AsRef<[u8]>> ReadAt for std::io::Cursor<T> {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let bytes = self.get_ref().as_ref();
        let stored = usize::try_from(offset)
            .ok()
            .and_then(|start| Some(start..start.checked_add(buf.len())?))
            .and_then(|range| bytes.get(range))
            .ok_or_else(past_end)?;
        buf.copy_from_slice(stored);
        Ok(())
    }
}

impl ReadAt for std::fs::File {
    #[cfg(unix)]
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        std::os::unix::fs::FileExt::read_exact_at(self, buf, offset)
    }

    #[cfg(windows)]
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        use std::os::windows::fs::FileExt;
        let mut filled = 0;
        while filled < buf.len() {
            match self.seek_read(&mut buf[filled..], offset + filled as u64) {
                Ok(0) => return Err(past_end()),
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// Where the payload's encryption sectors lie in the container, and the
/// cipher that decrypts them. Reads borrow it immutably; the caller supplies
/// the stored bytes.
pub(crate) struct Payload {
    pub(crate) cipher: SectorCipher,
    /// Container offset of the first payload byte.
    pub(crate) offset: u64,
    /// Payload length, a whole number of sectors.
    pub(crate) size: u64,
    pub(crate) sector_size: usize,
    /// IV of payload sector 0, in 512-byte units.
    pub(crate) iv_tweak: u128,
}

impl Payload {
    /// Fill `buf` with plaintext from payload offset `offset`, fetching stored
    /// bytes with `fetch(container_offset, buf)`.
    pub(crate) fn read(
        &self,
        offset: u64,
        buf: &mut [u8],
        fetch: &mut dyn FnMut(u64, &mut [u8]) -> std::io::Result<()>,
    ) -> Result<()> {
        if offset
            .checked_add(buf.len() as u64)
            .map_or(true, |end| end > self.size)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "read exceeds decrypted data area",
            )
            .into());
        }
        if buf.is_empty() {
            return Ok(());
        }
        let sector = self.sector_size;
        let mut scratch = [0u8; MAX_SECTOR_SIZE];
        let scratch = &mut scratch[..sector];
        let within = (offset % sector as u64) as usize;
        let head = if within != 0 || buf.len() < sector {
            (sector - within).min(buf.len())
        } else {
            0
        };
        let (first, rest) = buf.split_at_mut(head);
        if !first.is_empty() {
            self.read_sectors(offset - within as u64, scratch, fetch)?;
            first.copy_from_slice(&scratch[within..within + head]);
        }
        let position = offset + head as u64;
        let whole = rest.len() / sector * sector;
        let (middle, tail) = rest.split_at_mut(whole);
        self.read_sectors(position, middle, fetch)?;
        if !tail.is_empty() {
            self.read_sectors(position + whole as u64, scratch, fetch)?;
            tail.copy_from_slice(&scratch[..tail.len()]);
        }
        Ok(())
    }

    /// Plaintext of the whole sectors from aligned payload offset `offset`:
    /// one fetch into `buf`, then one in-place decryption of the run.
    fn read_sectors(
        &self,
        offset: u64,
        buf: &mut [u8],
        fetch: &mut dyn FnMut(u64, &mut [u8]) -> std::io::Result<()>,
    ) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let sector = self.sector_size as u64;
        let unit = offset / sector;
        let overflow = || LuksError::from(std::io::Error::other("LUKS IV overflow"));
        let physical = unit
            .checked_mul(sector)
            .and_then(|start| self.offset.checked_add(start))
            .ok_or_else(overflow)?;
        fetch(physical, buf)?;
        let step = u128::from((sector / 512).max(1));
        let tweak = self
            .iv_tweak
            .checked_add(u128::from(unit) * step)
            .ok_or_else(overflow)?;
        self.cipher.decrypt_area(buf, self.sector_size, tweak)
    }
}
