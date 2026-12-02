use crate::error::{Result, UbiDumpError};
use crate::ubifs::common::UBI_EC_MAGIC;
use crate::utils::crc::crc32_jamcrc;
use byteorder::{BigEndian, ReadBytesExt};
use std::io::{Cursor, Read};

/// UBI erase counter header.
#[derive(Debug, Clone)]
pub struct UbiEcHeader {
    /// Magic number.
    pub magic: [u8; 4],
    /// Header version.
    pub version: u8,
    /// Erase counter.
    pub erase_count: u64,
    /// Volume identifier header offset.
    pub vid_hdr_ofs: u32,
    /// Data offset.
    pub data_ofs: u32,
    /// Image sequence number.
    pub image_seq: u32,
    /// Header CRC.
    pub _hdr_crc: u32,
}

impl UbiEcHeader {
    /// Erase counter header size.
    pub const HDR_SIZE: usize = 64;

    /// Parse the binary erase counter header.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < Self::HDR_SIZE {
            return Err(UbiDumpError::ParseError(format!(
                "EC头数据不足: 预期 {} 字节, 实际 {} 字节",
                Self::HDR_SIZE,
                data.len()
            )));
        }

        let mut cursor = Cursor::new(data);

        // Read the magic number.
        let mut magic = [0u8; 4];
        cursor.read_exact(&mut magic)?;

        // Validate the magic number.
        if magic != *UBI_EC_MAGIC {
            return Err(UbiDumpError::ParseError(format!(
                "EC头魔术数字错误: 预期 {:?}, 实际 {:?}",
                UBI_EC_MAGIC, magic
            )));
        }

        // Read the version.
        let version = cursor.read_u8()?;

        // Skip three reserved bytes.
        cursor.set_position(cursor.position() + 3);

        // Read the erase counter.
        let erase_count = cursor.read_u64::<BigEndian>()?;

        // Read the VID header offset.
        let vid_hdr_ofs = cursor.read_u32::<BigEndian>()?;

        // Read the data offset.
        let data_ofs = cursor.read_u32::<BigEndian>()?;

        // Read the image sequence number.
        let image_seq = cursor.read_u32::<BigEndian>()?;

        // Skip 32 reserved bytes.
        cursor.set_position(cursor.position() + 32);

        // Read the CRC.
        let hdr_crc = cursor.read_u32::<BigEndian>()?;

        // Validate the CRC.
        let computed_crc = crc32_jamcrc(&data[..60]);
        if computed_crc != hdr_crc {
            return Err(UbiDumpError::CrcError {
                expected: hdr_crc,
                actual: computed_crc,
            });
        }

        Ok(Self {
            magic,
            version,
            erase_count,
            vid_hdr_ofs,
            data_ofs,
            image_seq,
            _hdr_crc: hdr_crc,
        })
    }
}

impl std::fmt::Display for UbiEcHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "EC: magic={:?}, v{}, ec={}, vidhdr=0x{:x}, data=0x{:x}, imgseq=0x{:x}",
            self.magic,
            self.version,
            self.erase_count,
            self.vid_hdr_ofs,
            self.data_ofs,
            self.image_seq
        )
    }
}
