//! Decrypted logical volumes use complete validated segment maps and logical-sector tweaks.
use crate::{unlock::VolumeKeys, xts, FileVaultError};
use aes::Aes128;
use std::io::{self, Read, Seek, SeekFrom};
use xts_mode::{get_tweak_default, Xts128};
const SECTOR_SIZE: usize = 512;

/// Ciphertext read at explicit physical offsets through a shared reference, so
/// several threads can read one unlocked volume at once
/// ([`DecryptedVolume::read_at_shared`]). A read fills the whole buffer or
/// fails; a short read is never padded.
pub trait ReadAt {
    /// Fill `buf` with the stored bytes at physical `offset`.
    ///
    /// # Errors
    /// I/O failures, including a range past the end of the source.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

fn past_end() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "FileVault read past the end of the source",
    )
}

impl<T: AsRef<[u8]>> ReadAt for io::Cursor<T> {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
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
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        std::os::unix::fs::FileExt::read_exact_at(self, buf, offset)
    }

    #[cfg(windows)]
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        use std::os::windows::fs::FileExt;
        let mut filled = 0;
        while filled < buf.len() {
            match self.seek_read(&mut buf[filled..], offset + filled as u64) {
                Ok(0) => return Err(past_end()),
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// A contiguous mapping from logical volume bytes to physical evidence bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub logical_offset: u64,
    pub physical_offset: u64,
    pub length: u64,
}

/// The validated segment map and the XTS cipher of one logical volume. Reads
/// borrow it immutably; the caller supplies the stored bytes.
struct Layout {
    /// Built once from the volume keys; the key schedules zeroize on drop.
    cipher: Xts128<Aes128>,
    segments: Vec<Segment>,
    size: u64,
}

impl Layout {
    /// Fill `output` with logical bytes from `offset`, clamped to the volume,
    /// fetching ciphertext with `fetch(physical, buf)`. A partial first or last
    /// sector is decrypted whole into scratch; the sectors between are fetched
    /// straight into `output`, one call per segment, and decrypted there.
    fn read(
        &self,
        offset: u64,
        output: &mut [u8],
        fetch: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>,
    ) -> Result<usize, FileVaultError> {
        let wanted = (output.len() as u64).min(self.size.saturating_sub(offset)) as usize;
        if wanted == 0 {
            return Ok(0);
        }
        let output = &mut output[..wanted];
        let mut scratch = [0u8; SECTOR_SIZE];
        let within = (offset % SECTOR_SIZE as u64) as usize;
        let head = if within != 0 || wanted < SECTOR_SIZE {
            (SECTOR_SIZE - within).min(wanted)
        } else {
            0
        };
        let (first, rest) = output.split_at_mut(head);
        if !first.is_empty() {
            self.read_sectors(offset - within as u64, &mut scratch, fetch)?;
            first.copy_from_slice(&scratch[within..within + head]);
        }
        let position = offset + head as u64;
        let whole = rest.len() / SECTOR_SIZE * SECTOR_SIZE;
        let (middle, tail) = rest.split_at_mut(whole);
        self.read_sectors(position, middle, fetch)?;
        if !tail.is_empty() {
            self.read_sectors(position + whole as u64, &mut scratch, fetch)?;
            tail.copy_from_slice(&scratch[..tail.len()]);
        }
        Ok(wanted)
    }

    /// Plaintext of the whole sectors from aligned logical `logical`. Logical
    /// sector `n` is decrypted under tweak `n`.
    fn read_sectors(
        &self,
        logical: u64,
        buf: &mut [u8],
        fetch: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>,
    ) -> Result<(), FileVaultError> {
        let mut done = 0usize;
        while done < buf.len() {
            let position = logical + done as u64;
            let segment = self
                .segments
                .iter()
                .find(|segment| {
                    position >= segment.logical_offset
                        && position - segment.logical_offset < segment.length
                })
                .ok_or_else(|| crate::storage_metadata::invalid("unmapped logical sector"))?;
            let inside = position - segment.logical_offset;
            let count = (buf.len() - done)
                .min(usize::try_from(segment.length - inside).unwrap_or(usize::MAX));
            let physical = segment
                .physical_offset
                .checked_add(inside)
                .ok_or_else(|| crate::storage_metadata::invalid("physical offset overflow"))?;
            let run = &mut buf[done..done + count];
            fetch(physical, run)?;
            self.cipher.decrypt_area(
                run,
                SECTOR_SIZE,
                u128::from(position / SECTOR_SIZE as u64),
                get_tweak_default,
            );
            done += count;
        }
        Ok(())
    }
}

/// The XTS cipher of `keys`. The raw key bytes are zeroized as soon as the key
/// schedules exist; the schedules zeroize when the volume drops.
fn key_schedules(keys: VolumeKeys) -> Xts128<Aes128> {
    let cipher = xts::cipher(&keys.vmk, &keys.tweak_key);
    drop(keys);
    cipher
}

pub struct DecryptedVolume<R: Read + Seek> {
    reader: R,
    layout: Layout,
    position: u64,
}

impl<R: Read + Seek> std::fmt::Debug for DecryptedVolume<R> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DecryptedVolume")
            .field("segments", &self.layout.segments)
            .field("size", &self.layout.size)
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

impl<R: Read + Seek> DecryptedVolume<R> {
    #[cfg(test)]
    pub(crate) fn new(reader: R, keys: VolumeKeys, physical_base: u64, size: u64) -> Self {
        Self {
            reader,
            layout: Layout {
                cipher: key_schedules(keys),
                segments: vec![Segment {
                    logical_offset: 0,
                    physical_offset: physical_base,
                    length: size,
                }],
                size,
            },
            position: 0,
        }
    }
    /// Validate complete, non-overlapping, sector-aligned mappings before publishing bytes.
    pub fn with_segments(
        reader: R,
        keys: VolumeKeys,
        mut segments: Vec<Segment>,
        size: u64,
        source_size: u64,
    ) -> Result<Self, FileVaultError> {
        if size == 0 || !size.is_multiple_of(512) {
            return Err(crate::storage_metadata::invalid(
                "logical volume sector alignment",
            ));
        }
        segments.sort_by_key(|segment| segment.logical_offset);
        let mut covered = 0u64;
        for segment in &segments {
            if segment.logical_offset != covered
                || segment.length == 0
                || !segment.length.is_multiple_of(512)
                || !segment.physical_offset.is_multiple_of(512)
                || segment
                    .physical_offset
                    .checked_add(segment.length)
                    .is_none_or(|end| end > source_size)
            {
                return Err(crate::storage_metadata::invalid(
                    "segment gap, overlap, alignment or physical bound",
                ));
            }
            covered = covered
                .checked_add(segment.length)
                .ok_or_else(|| crate::storage_metadata::invalid("segment length overflow"))?;
        }
        if covered < size {
            return Err(crate::storage_metadata::invalid(
                "segments do not cover logical volume",
            ));
        }
        Ok(Self {
            reader,
            layout: Layout {
                cipher: key_schedules(keys),
                segments,
                size,
            },
            position: 0,
        })
    }
    #[must_use]
    pub fn size(&self) -> u64 {
        self.layout.size
    }
    /// Read logical bytes. Every enclosing ciphertext sector must be completely readable.
    pub fn read_at(&mut self, offset: u64, output: &mut [u8]) -> Result<usize, FileVaultError> {
        let Self { reader, layout, .. } = self;
        layout.read(offset, output, &mut |physical, stored| {
            reader.seek(SeekFrom::Start(physical))?;
            read_full_or_eof(reader, stored)
        })
    }
}
impl<R: Read + Seek + ReadAt> DecryptedVolume<R> {
    /// [`Self::read_at`] through a shared reference: ciphertext comes from
    /// [`ReadAt`] and is decrypted on the calling thread, so concurrent reads
    /// of one volume proceed side by side.
    pub fn read_at_shared(&self, offset: u64, output: &mut [u8]) -> Result<usize, FileVaultError> {
        self.layout.read(offset, output, &mut |physical, stored| {
            self.reader.read_exact_at(physical, stored)
        })
    }
}
fn read_full_or_eof<R: Read>(reader: &mut R, bytes: &mut [u8]) -> io::Result<()> {
    reader.read_exact(bytes)
}
impl<R: Read + Seek> Read for DecryptedVolume<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self
            .read_at(self.position, output)
            .map_err(io::Error::other)?;
        self.position += count as u64;
        Ok(count)
    }
}
impl<R: Read + Seek> Seek for DecryptedVolume<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.position = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.layout.size.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid logical seek"))?;
        Ok(self.position)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn keys() -> VolumeKeys {
        VolumeKeys {
            vmk: [0x55u8; 16],
            tweak_key: [0x66u8; 16],
        }
    }

    /// Build a backing image: `physical_base` bytes of padding, then XTS-encrypted
    /// sectors whose plaintext is known. Logical sector N uses tweak N.
    fn build_backing(base: u64, plaintext: &[u8], keys: &VolumeKeys) -> Vec<u8> {
        let mut cipher = plaintext.to_vec();
        crate::xts::encrypt_units(&mut cipher, &keys.vmk, &keys.tweak_key, SECTOR_SIZE, 0);
        let mut image = vec![0u8; base as usize];
        image.extend_from_slice(&cipher);
        image
    }

    #[test]
    fn read_at_decrypts_aligned_sector() {
        let k = keys();
        let plaintext: Vec<u8> = (0..1024u32).map(|i| (i & 0xff) as u8).collect();
        let image = build_backing(4096, &plaintext, &k);
        let mut vol =
            DecryptedVolume::new(Cursor::new(image), keys(), 4096, plaintext.len() as u64);
        let mut buf = [0u8; 512];
        assert_eq!(vol.read_at(0, &mut buf).unwrap(), 512);
        assert_eq!(&buf[..], &plaintext[..512]);
        assert_eq!(vol.read_at(512, &mut buf).unwrap(), 512);
        assert_eq!(&buf[..], &plaintext[512..1024]);
    }

    #[test]
    fn read_at_handles_unaligned_window() {
        let k = keys();
        let plaintext: Vec<u8> = (0..1024u32).map(|i| (i & 0xff) as u8).collect();
        let image = build_backing(0, &plaintext, &k);
        let mut vol = DecryptedVolume::new(Cursor::new(image), keys(), 0, plaintext.len() as u64);
        let mut buf = [0u8; 300];
        // Offset 600 spans sector 1 and sector 2 boundary crossing.
        assert_eq!(vol.read_at(600, &mut buf).unwrap(), 300);
        assert_eq!(&buf[..], &plaintext[600..900]);
    }

    /// Two segments stored in reverse order: logical sectors 0..4 at physical
    /// 8192 and 4..8 at physical 1024, each under its logical-sector tweaks.
    fn two_segment_volume() -> (DecryptedVolume<Cursor<Vec<u8>>>, Vec<u8>) {
        let k = keys();
        let plaintext: Vec<u8> = (0..4096u32).map(|i| (i * 7 + 1) as u8).collect();
        let mut image = vec![0u8; 12288];
        let mut first = plaintext[..2048].to_vec();
        crate::xts::encrypt_units(&mut first, &k.vmk, &k.tweak_key, SECTOR_SIZE, 0);
        let mut second = plaintext[2048..].to_vec();
        crate::xts::encrypt_units(&mut second, &k.vmk, &k.tweak_key, SECTOR_SIZE, 4);
        image[8192..10240].copy_from_slice(&first);
        image[1024..3072].copy_from_slice(&second);
        let segments = vec![
            Segment {
                logical_offset: 2048,
                physical_offset: 1024,
                length: 2048,
            },
            Segment {
                logical_offset: 0,
                physical_offset: 8192,
                length: 2048,
            },
        ];
        let volume =
            DecryptedVolume::with_segments(Cursor::new(image), keys(), segments, 4096, 12288)
                .unwrap();
        (volume, plaintext)
    }

    #[test]
    fn reads_of_every_shape_cross_segments_and_share_the_volume() {
        let (mut volume, plaintext) = two_segment_volume();
        let mut whole = vec![0u8; 4096];
        assert_eq!(volume.read_at(0, &mut whole).unwrap(), 4096);
        assert_eq!(whole, plaintext);
        for (offset, length) in [(0, 4096), (1, 4095), (511, 2), (2047, 2), (1500, 1100)] {
            let mut window = vec![0u8; length];
            assert_eq!(
                volume.read_at_shared(offset as u64, &mut window).unwrap(),
                length
            );
            assert_eq!(window, plaintext[offset..offset + length]);
            assert_eq!(volume.read_at(offset as u64, &mut window).unwrap(), length);
            assert_eq!(window, plaintext[offset..offset + length]);
        }
        let mut past = [0u8; 16];
        assert_eq!(volume.read_at_shared(4090, &mut past).unwrap(), 6);
        assert_eq!(past[..6], plaintext[4090..]);
        let volume = &volume;
        std::thread::scope(|scope| {
            for thread in 0..4u64 {
                let plaintext = &plaintext;
                scope.spawn(move || {
                    for step in 0..32u64 {
                        let offset = ((thread * 131 + step * 389) % 3000) as usize;
                        let mut window = vec![0u8; 1093];
                        volume.read_at_shared(offset as u64, &mut window).unwrap();
                        assert_eq!(window, plaintext[offset..offset + 1093]);
                    }
                });
            }
        });
    }

    #[test]
    fn shared_reads_fail_on_truncated_ciphertext() {
        let (volume, _) = two_segment_volume();
        let mut truncated = volume.reader.get_ref().clone();
        truncated.truncate(9000);
        let layout = volume.layout;
        let truncated = DecryptedVolume {
            reader: Cursor::new(truncated),
            layout,
            position: 0,
        };
        assert!(truncated.read_at_shared(0, &mut [0u8; 512]).is_ok());
        assert!(truncated.read_at_shared(1536, &mut [0u8; 512]).is_err());
    }

    #[test]
    fn read_at_past_end_returns_zero() {
        let mut vol = DecryptedVolume::new(Cursor::new(vec![0u8; 4096]), keys(), 0, 512);
        let mut buf = [0u8; 16];
        assert_eq!(vol.read_at(512, &mut buf).unwrap(), 0);
        assert_eq!(vol.read_at(1000, &mut buf).unwrap(), 0);
    }

    #[test]
    fn read_at_truncates_to_volume_end() {
        let k = keys();
        let plaintext: Vec<u8> = (0..512u32).map(|i| (i & 0xff) as u8).collect();
        let image = build_backing(0, &plaintext, &k);
        let mut vol = DecryptedVolume::new(Cursor::new(image), keys(), 0, 512);
        let mut buf = [0u8; 512];
        // Ask for 512 from offset 256 → only 256 available.
        assert_eq!(vol.read_at(256, &mut buf).unwrap(), 256);
        assert_eq!(&buf[..256], &plaintext[256..512]);
    }

    #[test]
    fn empty_buffer_reads_nothing() {
        let mut vol = DecryptedVolume::new(Cursor::new(vec![0u8; 4096]), keys(), 0, 512);
        assert_eq!(vol.read_at(0, &mut []).unwrap(), 0);
    }

    #[test]
    fn size_accessor() {
        let vol = DecryptedVolume::new(Cursor::new(vec![0u8; 16]), keys(), 0, 167_772_160);
        assert_eq!(vol.size(), 167_772_160);
    }

    #[test]
    fn read_and_seek_impls() {
        let k = keys();
        let plaintext: Vec<u8> = (0..1024u32).map(|i| (i & 0xff) as u8).collect();
        let image = build_backing(0, &plaintext, &k);
        let mut vol = DecryptedVolume::new(Cursor::new(image), keys(), 0, plaintext.len() as u64);
        let mut buf = [0u8; 512];
        assert_eq!(std::io::Read::read(&mut vol, &mut buf).unwrap(), 512);
        assert_eq!(&buf[..], &plaintext[..512]);
        // Seek to sector 1 and read.
        assert_eq!(vol.seek(SeekFrom::Start(512)).unwrap(), 512);
        assert_eq!(std::io::Read::read(&mut vol, &mut buf).unwrap(), 512);
        assert_eq!(&buf[..], &plaintext[512..1024]);
        // SeekFrom::End / Current.
        assert_eq!(vol.seek(SeekFrom::End(0)).unwrap(), 1024);
        assert_eq!(vol.seek(SeekFrom::Current(-1024)).unwrap(), 0);
    }

    #[test]
    fn seek_out_of_range_errors() {
        let mut vol = DecryptedVolume::new(Cursor::new(vec![0u8; 16]), keys(), 0, 512);
        assert!(vol.seek(SeekFrom::Current(-1)).is_err());
        assert!(vol.seek(SeekFrom::End(1)).is_ok());
    }

    /// A reader that yields one `Interrupted`, then one hard error after N bytes.
    struct FlakyReader {
        data: Vec<u8>,
        pos: usize,
        interrupted_once: bool,
    }

    impl Read for FlakyReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !self.interrupted_once {
                self.interrupted_once = true;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if self.pos >= self.data.len() {
                return Err(io::Error::other("backing read failed"));
            }
            let n = (buf.len()).min(self.data.len() - self.pos).min(4);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn read_full_or_eof_retries_interrupt_and_propagates_error() {
        // Interrupted is retried; a subsequent hard error propagates.
        let mut r = FlakyReader {
            data: vec![1u8; 8],
            pos: 0,
            interrupted_once: false,
        };
        let mut buf = [0u8; 16];
        let err = read_full_or_eof(&mut r, &mut buf).unwrap_err();
        assert_eq!(err.to_string(), "backing read failed");
        // The 8 available bytes were read before the error (interrupt was retried).
        assert_eq!(&buf[..8], &[1u8; 8]);
    }

    /// A reader that returns clean EOF (Ok(0)) immediately.
    struct EofReader;
    impl Read for EofReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }

    #[test]
    fn read_full_or_eof_stops_at_clean_eof() {
        let mut r = EofReader;
        let mut buf = [0xffu8; 8];
        assert_eq!(
            read_full_or_eof(&mut r, &mut buf).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        // Untouched (zero bytes read, no error).
        assert_eq!(buf, [0xffu8; 8]);
    }
}
