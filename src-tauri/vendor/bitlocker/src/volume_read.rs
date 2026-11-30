//! Logical sector mapping, plaintext reads and Read/Seek implementation.
use super::*;

/// Largest logical sector size a volume header can declare.
const MAX_SECTOR_SIZE: usize = 4096;

/// Ciphertext read at explicit volume offsets through a shared reference, so
/// several threads can read one unlocked volume at once
/// ([`DecryptedVolume::read_at_shared`]). A read fills the whole buffer or
/// fails; a short read is never padded.
pub trait ReadAt {
    /// Fill `buf` with the stored volume bytes at `offset`.
    ///
    /// # Errors
    /// I/O failures, including a range past the end of the volume.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()>;
}

impl<T: AsRef<[u8]>> ReadAt for std::io::Cursor<T> {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let bytes = self.get_ref().as_ref();
        let range = usize::try_from(offset)
            .ok()
            .and_then(|start| Some(start..start.checked_add(buf.len())?))
            .and_then(|range| bytes.get(range))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "BitLocker read past the end of the source",
                )
            })?;
        buf.copy_from_slice(range);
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
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "BitLocker read past the end of the source",
                    ))
                }
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// Where the stored bytes of one logical sector come from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sector {
    /// Reads back as zeros: an FVE metadata block, an EOW structure or the
    /// original place of the relocated volume header.
    Zero,
    /// Stored at `physical` in plaintext: past the encrypted size, a used-space
    /// bitmap hole, an unencrypted volume, or a Vista boot region.
    Plain { physical: u64 },
    /// Stored at `physical`, encrypted under that offset's IV / tweak.
    Encrypted { physical: u64 },
}

impl Sector {
    /// The same kind of sector `bytes` further on, stored back to back.
    fn advanced(self, bytes: u64) -> Self {
        match self {
            Self::Zero => Self::Zero,
            Self::Plain { physical } => Self::Plain {
                physical: physical.saturating_add(bytes),
            },
            Self::Encrypted { physical } => Self::Encrypted {
                physical: physical.saturating_add(bytes),
            },
        }
    }
}

/// How the logical sectors of an unlocked volume map to stored bytes, and the
/// cipher that decrypts them. Reads borrow it immutably; the caller supplies
/// the stored bytes.
pub(super) struct Layout {
    pub(super) cipher: SectorCipher,
    pub(super) metadata: FveMetadata,
    pub(super) total_size: u64,
    pub(super) sector_size: usize,
    pub(super) eow: crate::eow::EowMap,
}

impl Layout {
    /// Classify the logical sector at aligned `sector_start`, applying
    /// metadata-region blanking, volume-header relocation, and the
    /// encrypted-volume-size boundary exactly as BitLocker's read path does.
    fn sector(&self, sector_start: u64) -> Result<Sector> {
        // Metadata block regions read back as zero in the decrypted view.
        let meta_size = if self.metadata.version == 1 {
            16 * 1024
        } else {
            64 * 1024
        };
        let in_metadata = self
            .metadata
            .metadata_offsets
            .iter()
            .any(|&m| m != 0 && sector_start >= m && sector_start - m < meta_size);
        let in_relocated_header = self.metadata.volume_header_size > 0
            && sector_start >= self.metadata.volume_header_offset
            && sector_start - self.metadata.volume_header_offset < self.metadata.volume_header_size;
        if in_metadata || in_relocated_header || self.eow.is_metadata(sector_start) {
            return Ok(Sector::Zero);
        }

        // The first `volume_header_size` bytes are stored, encrypted, elsewhere;
        // the physical location doubles as the IV sector address.
        let physical = if sector_start < self.metadata.volume_header_size {
            self.metadata
                .volume_header_offset
                .checked_add(sector_start)
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "BitLocker header relocation overflow",
                    )
                })?
        } else {
            sector_start
        };

        // Not encrypted: a Vista boot region, the NONE method, or past the
        // still-encrypted region.
        let evs = self.metadata.encrypted_volume_size;
        let plain = (self.metadata.version == 1 && physical < 8192)
            || self.metadata.encryption_method == METHOD_NONE
            || (evs != 0 && physical >= evs)
            || self.eow.is_unencrypted(physical);
        Ok(if plain {
            Sector::Plain { physical }
        } else {
            Sector::Encrypted { physical }
        })
    }

    /// Plaintext of the whole sectors from aligned logical `offset`, fetching
    /// stored bytes with `fetch(physical, buf)`. Sectors stored back to back
    /// with the same treatment are fetched with one call straight into `buf`
    /// and decrypted there.
    fn read_sectors(
        &self,
        offset: u64,
        buf: &mut [u8],
        fetch: &mut dyn FnMut(u64, &mut [u8]) -> std::io::Result<()>,
    ) -> Result<()> {
        let sector = self.sector_size;
        let mut done = 0;
        while done < buf.len() {
            let first = self.sector(offset + done as u64)?;
            let mut end = done + sector;
            while end < buf.len()
                && self.sector(offset + end as u64)? == first.advanced((end - done) as u64)
            {
                end += sector;
            }
            let run = &mut buf[done..end];
            match first {
                Sector::Zero => run.fill(0),
                Sector::Plain { physical } => {
                    fetch(physical, run)?;
                    // A Vista volume stores its boot sector in plaintext, with
                    // `-FVE-FS-` and the metadata cluster in place of the NTFS
                    // signature and the MFT mirror cluster; restore both.
                    if self.metadata.version == 1 && physical == 0 {
                        run[3..11].copy_from_slice(b"NTFS    ");
                        run[56..64]
                            .copy_from_slice(&self.metadata.mft_mirror_cluster.to_le_bytes());
                    }
                }
                Sector::Encrypted { physical } => {
                    fetch(physical, run)?;
                    self.cipher.decrypt_sectors(run, physical, sector);
                }
            }
            done = end;
        }
        Ok(())
    }

    /// Fill `buf` with plaintext from logical `offset`. A partial first or
    /// last sector is decrypted whole into scratch; the sectors between go
    /// straight into `buf`.
    fn read(
        &self,
        offset: u64,
        buf: &mut [u8],
        fetch: &mut dyn FnMut(u64, &mut [u8]) -> std::io::Result<()>,
    ) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.total_size)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "BitLocker read outside volume",
            )
            .into());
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
}

impl<R: Read + Seek> DecryptedVolume<R> {
    pub(super) fn open(
        mut reader: R,
        mut metadata: FveMetadata,
        cipher: SectorCipher,
    ) -> Result<Self> {
        let total_size = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;
        let mut boot = [0; 512];
        reader.read_exact(&mut boot)?;
        let header = VolumeHeader::parse(&boot)?;
        let sector_size = usize::from(header.bytes_per_sector);
        if total_size % sector_size as u64 != 0 {
            return Err(BdeError::InvalidData("volume length is not sector aligned"));
        }
        if metadata.volume_header_size > 0
            && (metadata.volume_header_offset % sector_size as u64 != 0
                || metadata.volume_header_size % sector_size as u64 != 0
                || metadata
                    .volume_header_offset
                    .checked_add(metadata.volume_header_size)
                    .is_none_or(|end| end > total_size))
        {
            return Err(BdeError::InvalidData(
                "invalid relocated volume header range",
            ));
        }
        for (index, offset) in metadata.metadata_offsets.iter_mut().enumerate() {
            if *offset == 0 {
                *offset = header.fve_metadata_offsets[index];
            }
        }
        let eow = crate::eow::EowMap::read(&mut reader, &header, total_size)?;
        Ok(Self {
            reader,
            layout: Layout {
                cipher,
                metadata,
                total_size,
                sector_size,
                eow,
            },
            position: 0,
        })
    }

    /// Read decrypted bytes at logical `offset` into `buf`, filling it completely
    /// (out-of-range or truncated source data returns an error).
    ///
    /// # Errors
    /// Propagates I/O errors from the underlying reader.
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let Self { reader, layout, .. } = self;
        layout.read(offset, buf, &mut |physical, stored| {
            reader.seek(SeekFrom::Start(physical))?;
            reader.read_exact(stored)
        })
    }
}

impl<R> DecryptedVolume<R> {
    /// The parsed FVE metadata (cipher, protectors, volume GUID, …).
    #[must_use]
    pub fn metadata(&self) -> &FveMetadata {
        &self.layout.metadata
    }

    /// The total size of the volume in bytes.
    #[must_use]
    pub fn volume_size(&self) -> u64 {
        self.layout.total_size
    }
}

impl<R: ReadAt> DecryptedVolume<R> {
    /// [`Self::read_at`] through a shared reference: ciphertext comes from
    /// [`ReadAt`] and is decrypted on the calling thread, so concurrent reads
    /// of one volume proceed side by side.
    ///
    /// # Errors
    /// Out-of-range reads and the source's I/O errors.
    pub fn read_at_shared(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.layout.read(offset, buf, &mut |physical, stored| {
            self.reader.read_exact_at(physical, stored)
        })
    }
}

impl<R: Read + Seek> Read for DecryptedVolume<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let total_size = self.layout.total_size;
        if self.position >= total_size {
            return Ok(0);
        }
        let remaining = total_size - self.position;
        let n = (buf.len() as u64).min(remaining) as usize;
        self.read_at(self.position, &mut buf[..n])
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        self.position += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for DecryptedVolume<R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let new = match pos {
            SeekFrom::Start(o) => i128::from(o),
            SeekFrom::End(o) => i128::from(self.layout.total_size) + i128::from(o),
            SeekFrom::Current(o) => i128::from(self.position) + i128::from(o),
        };
        if new < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.position = u64::try_from(new).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "BitLocker seek overflow")
        })?;
        Ok(self.position)
    }
}
