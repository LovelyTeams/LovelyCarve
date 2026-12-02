use crate::error::{Result, UbiDumpError};
use crate::ubifs::common::UBI_VID_MAGIC;
use crate::utils::crc::crc32_jamcrc;
use byteorder::{BigEndian, ReadBytesExt};
use std::io::{Cursor, Read};

/// UBI volume identifier header.
#[derive(Debug, Clone)]
pub struct UbiVidHead {
    /// Magic number.
    pub magic: [u8; 4],
    /// Header version.
    pub version: u8,
    /// Volume type.
    pub vol_type: u8,
    /// Copy flag.
    pub copy_flag: u8,
    /// Compatibility flag.
    pub compat: u8,
    /// Volume ID.
    pub vol_id: u32,
    /// Logical eraseblock number.
    pub lnum: u32,
    /// Data size.
    pub data_size: u32,
    /// Used eraseblock count.
    pub used_ebs: u32,
    /// Data padding size.
    pub data_pad: u32,
    /// Data CRC.
    pub data_crc: u32,
    /// Sequence number.
    pub sqnum: u64,
    /// Header CRC.
    pub _hdr_crc: u32,
}

impl UbiVidHead {
    /// Volume identifier header size.
    pub const HDR_SIZE: usize = 64;

    /// Parse the binary volume identifier header.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < Self::HDR_SIZE {
            return Err(UbiDumpError::ParseError(format!(
                "VID头数据不足: 预期 {} 字节, 实际 {} 字节",
                Self::HDR_SIZE,
                data.len()
            )));
        }

        let mut cursor = Cursor::new(data);

        // Read the magic number.
        let mut magic = [0u8; 4];
        cursor.read_exact(&mut magic)?;

        // Validate the magic number.
        if magic != *UBI_VID_MAGIC {
            return Err(UbiDumpError::ParseError(format!(
                "VID头魔术数字错误: 预期 {:?}, 实际 {:?}",
                UBI_VID_MAGIC, magic
            )));
        }

        // Read the version, volume type, copy flag, and compatibility flag.
        let version = cursor.read_u8()?;
        let vol_type = cursor.read_u8()?;
        let copy_flag = cursor.read_u8()?;
        let compat = cursor.read_u8()?;

        // Read the volume ID and logical eraseblock number.
        let vol_id = cursor.read_u32::<BigEndian>()?;
        let lnum = cursor.read_u32::<BigEndian>()?;

        // Skip four reserved bytes.
        cursor.set_position(cursor.position() + 4);

        // Read the data size, used eraseblock count, data padding size, and data CRC.
        let data_size = cursor.read_u32::<BigEndian>()?;
        let used_ebs = cursor.read_u32::<BigEndian>()?;
        let data_pad = cursor.read_u32::<BigEndian>()?;
        let data_crc = cursor.read_u32::<BigEndian>()?;

        // Skip four reserved bytes.
        cursor.set_position(cursor.position() + 4);

        // Read the sequence number.
        let sqnum = cursor.read_u64::<BigEndian>()?;

        // Skip 12 reserved bytes.
        cursor.set_position(cursor.position() + 12);

        // Read the header CRC.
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
            vol_type,
            copy_flag,
            compat,
            vol_id,
            lnum,
            data_size,
            used_ebs,
            data_pad,
            data_crc,
            sqnum,
            _hdr_crc: hdr_crc,
        })
    }
}

impl std::fmt::Display for UbiVidHead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "VID: magic={:?}, v{}, vt={}, cp={}, compat={}, volid=0x{:x}, lnum={}, dsize={}, usedebs={}, datapad={}, datacrc=0x{:x}, sqnum=0x{:x}",
            self.magic,
            self.version,
            self.vol_type,
            self.copy_flag,
            self.compat,
            self.vol_id,
            self.lnum,
            self.data_size,
            self.used_ebs,
            self.data_pad,
            self.data_crc,
            self.sqnum
        )
    }
}
