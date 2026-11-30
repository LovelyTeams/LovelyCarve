//! The byte source of an unlocked volume. Every scheme fetches ciphertext at
//! explicit offsets and decrypts on the reading thread, so concurrent reads of
//! one plaintext view proceed side by side, and a bulk read goes straight into
//! the caller's buffer in a few parallel jobs.

use std::sync::Arc;

use anyhow::ensure;
use rayon::prelude::*;

use super::encrypted_image::EvidenceReader;
use super::{bde_image::BdeVolume, bitlocker, veracrypt_volume};
use crate::core::evidence::image::BadRegion;
use crate::core::evidence::partitions::SectorSource;

/// Smallest part of a read one parallel job takes, so the parent evidence still
/// sees bulk reads (EWF decodes reads of at least 1 MiB in parallel, outside its
/// block cache). Reads under twice this size stay whole.
const MIN_JOB_BYTES: usize = 1024 * 1024;
/// Most jobs one read is split into.
const MAX_JOBS: usize = 4;
/// Job boundaries fall on whole encryption sectors and parent chunks.
const JOB_ALIGNMENT: usize = 64 * 1024;

/// An opened plaintext reader of one scheme.
pub(super) enum Plaintext {
    Bitlocker {
        volume: Box<BdeVolume>,
        _ciphertext: Arc<bitlocker::Ciphertext>,
    },
    Luks(Box<luks::DecryptedPayload<EvidenceReader>>),
    Filevault(Box<filevault::FileVaultVolume<EvidenceReader>>),
    Veracrypt(Box<veracrypt::Volume<EvidenceReader>>),
}

pub(super) struct PlaintextSource {
    pub(super) plaintext: Plaintext,
    pub(super) length: u64,
}

impl PlaintextSource {
    /// Fill `buffer`, which lies inside the volume, with plaintext from `offset`.
    fn read_exact(&self, offset: u64, buffer: &mut [u8]) -> anyhow::Result<()> {
        match &self.plaintext {
            Plaintext::Bitlocker { volume, .. } => {
                let count = volume.read_at(offset, buffer)?;
                ensure!(count == buffer.len(), "short BitLocker plaintext read");
            }
            Plaintext::Luks(volume) => volume.read_at_shared(offset, buffer)?,
            Plaintext::Filevault(volume) => {
                let count = volume.read_at_shared(offset, buffer)?;
                ensure!(count == buffer.len(), "short FileVault plaintext read");
            }
            Plaintext::Veracrypt(volume) => volume
                .read_at(offset, buffer)
                .map_err(veracrypt_volume::map_error)?,
        }
        Ok(())
    }
}

impl SectorSource for PlaintextSource {
    fn size(&self) -> u64 {
        self.length
    }

    fn read(&self, offset: u64, length: usize) -> anyhow::Result<Vec<u8>> {
        let length = (length as u64).min(self.length.saturating_sub(offset)) as usize;
        let mut bytes = vec![0; length];
        let (filled, _) = self.read_into_traced(offset, &mut bytes)?;
        bytes.truncate(filled);
        Ok(bytes)
    }

    /// Decrypts straight into `dst`. The schemes refuse synthesized
    /// ciphertext, so the plaintext never carries synthesized spans.
    fn read_into_traced(
        &self,
        offset: u64,
        dst: &mut [u8],
    ) -> anyhow::Result<(usize, Vec<BadRegion>)> {
        let count = (dst.len() as u64).min(self.length.saturating_sub(offset)) as usize;
        if count == 0 {
            return Ok((0, Vec::new()));
        }
        let dst = &mut dst[..count];
        let jobs = (count / MIN_JOB_BYTES).min(MAX_JOBS);
        if jobs < 2 {
            self.read_exact(offset, dst)?;
        } else {
            let job = count.div_ceil(jobs).next_multiple_of(JOB_ALIGNMENT);
            dst.par_chunks_mut(job)
                .enumerate()
                .try_for_each(|(index, part)| {
                    self.read_exact(offset + (index * job) as u64, part)
                })?;
        }
        Ok((count, Vec::new()))
    }
}

#[cfg(test)]
#[path = "plaintext_tests.rs"]
mod tests;
