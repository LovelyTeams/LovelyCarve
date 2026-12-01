//! VirtualBox VDI images opened by path, for reads from many threads.
//!
//! The vendored `vdi` reader reads through positioned-io2's `ReadAt`. Its
//! implementation for `File` maps a view of the file for every read on Windows,
//! after asking the file for its length, and the one handle queues every
//! concurrent reader: Windows serialises reads on a synchronous file object
//! even when each read carries its own offset. The host hands the reader a
//! `qcow2::ImageFile` instead, the file the QCOW2 reader reads through:
//! positioned reads (`seek_read` / `pread`), and further handles reopened by
//! path while many threads read, used only while the file is unchanged.

use std::path::Path;

use anyhow::Context;

/// A `qcow2::ImageFile` behind positioned-io2's `ReadAt`.
struct VdiFile(qcow2::ImageFile);

impl positioned_io2::ReadAt for VdiFile {
    fn read_at(&self, position: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        positioned_io::ReadAt::read_at(&self.0, position, buf)
    }
}

/// Open the VDI image at `path`.
pub(in crate::core::evidence) fn open_vdi(path: &Path) -> anyhow::Result<vdi::VdiDisk> {
    let file = qcow2::ImageFile::open(path)
        .with_context(|| format!("failed to open VDI image: {}", path.display()))?;
    vdi::VdiDisk::open(VdiFile(file))
        .with_context(|| format!("failed to parse VDI image: {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 4096;
    const BLOCKS: usize = 96;
    const MAP_AT: usize = 512;
    const DATA_AT: usize = 1024;

    /// A dynamic VDI of 4 KiB blocks stored out of order, every fifth block
    /// unallocated, and the guest bytes it holds.
    fn image() -> (Vec<u8>, Vec<u8>) {
        let mut bytes = vec![0_u8; DATA_AT];
        bytes[..0x40].fill(b' ');
        let mut put =
            |at: usize, value: u32| bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        put(64, vdi::header::VdiHeader::SIGNATURE);
        put(68, vdi::header::VdiHeader::VERSION);
        put(72, vdi::header::VdiHeader::MINIMUM_BODY_SIZE);
        put(76, 1);
        put(340, MAP_AT as u32);
        put(344, DATA_AT as u32);
        put(360, 512);
        put(376, BLOCK as u32);
        put(384, BLOCKS as u32);
        bytes[368..376].copy_from_slice(&((BLOCKS * BLOCK) as u64).to_le_bytes());
        let mut guest = vec![0_u8; BLOCKS * BLOCK];
        let mut stored = 0_u32;
        for block in (0..BLOCKS).rev() {
            let entry = MAP_AT + block * 4;
            if block % 5 == 0 {
                bytes[entry..entry + 4].copy_from_slice(&u32::MAX.to_le_bytes());
                continue;
            }
            bytes[entry..entry + 4].copy_from_slice(&stored.to_le_bytes());
            let data: Vec<u8> = (0..BLOCK)
                .map(|index| ((block * 7 + index) % 251) as u8)
                .collect();
            guest[block * BLOCK..(block + 1) * BLOCK].copy_from_slice(&data);
            bytes.extend_from_slice(&data);
            stored += 1;
        }
        bytes[388..392].copy_from_slice(&stored.to_le_bytes());
        (bytes, guest)
    }

    #[test]
    fn many_threads_read_the_guest_bytes() {
        let (bytes, guest) = image();
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("disk.vdi");
        std::fs::write(&path, bytes).expect("write VDI");
        let disk = open_vdi(&path).expect("open VDI");
        assert_eq!(disk.disk_size(), guest.len() as u64);
        // More threads than the image file opens handles, so some reads wait.
        std::thread::scope(|scope| {
            for worker in 0..24_usize {
                let (disk, guest) = (&disk, &guest);
                scope.spawn(move || {
                    for step in 0..200_usize {
                        let position = (worker * 7919 + step * 104_729) % guest.len();
                        let length = [512, 4096, 10_000, 65_536][step % 4];
                        let mut buffer = vec![0xA5_u8; length];
                        let read = disk.read_at(position as u64, &mut buffer).expect("read");
                        let end = (position + length).min(guest.len());
                        assert_eq!(read, end - position);
                        assert_eq!(&buffer[..read], &guest[position..end]);
                    }
                });
            }
        });
    }
}
