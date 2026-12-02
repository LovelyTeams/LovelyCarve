use crate::error::{Result, UbiDumpError};
use crate::utils::crc::crc32_jamcrc;
use byteorder::{BigEndian, ReadBytesExt};
use std::io::{Cursor, Read};

#[derive(Debug, Clone)]
/// UBI volume table record.
pub struct UbiVtblRecord {
    /// Number of reserved physical eraseblocks.
    pub reserved_pebs: u32,
    /// Volume alignment.
    pub alignment: u32,
    /// Data padding size.
    pub data_pad: u32,
    /// Volume type.
    pub vol_type: u8,
    /// Update marker.
    pub upd_marker: u8,
    /// Volume name length.
    pub name_len: u16,
    /// Volume name.
    pub name: Vec<u8>,
    /// Flags.
    pub flags: u8,
    /// Record CRC.
    pub _crc: u32,
}

impl UbiVtblRecord {
    /// Volume table record size.
    pub const RECORD_SIZE: usize = 172;

    /// Parse a binary volume table record.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < Self::RECORD_SIZE {
            return Err(UbiDumpError::ParseError(format!(
                "卷表记录数据不足: 预期 {} 字节, 实际 {} 字节",
                Self::RECORD_SIZE,
                data.len()
            )));
        }

        let mut cursor = Cursor::new(data);

        // Read the reserved PEB count, alignment, and data padding.
        let reserved_pebs = cursor.read_u32::<BigEndian>()?;
        let alignment = cursor.read_u32::<BigEndian>()?;
        let data_pad = cursor.read_u32::<BigEndian>()?;

        // Read the volume type, update marker, and name length.
        let vol_type = cursor.read_u8()?;
        let upd_marker = cursor.read_u8()?;
        let name_len = cursor.read_u16::<BigEndian>()?;

        // Read the 128-byte volume name field.
        let mut name_buffer = vec![0u8; 128];
        cursor.read_exact(&mut name_buffer)?;

        // Actual name length.
        let actual_name_len = name_len as usize;
        if actual_name_len > 127 {
            return Err(UbiDumpError::ParseError(
                "UBI volume name exceeds 127 bytes".into(),
            ));
        }
        let name = name_buffer[..actual_name_len].to_vec();

        // Read the flags.
        let flags = cursor.read_u8()?;

        // Skip 23 reserved bytes.
        cursor.set_position(cursor.position() + 23);

        // Read the CRC.
        let crc = cursor.read_u32::<BigEndian>()?;

        // Validate the CRC.
        let computed_crc = crc32_jamcrc(&data[..Self::RECORD_SIZE - 4]);
        if computed_crc != crc {
            return Err(UbiDumpError::CrcError {
                expected: crc,
                actual: computed_crc,
            });
        }

        Ok(Self {
            reserved_pebs,
            alignment,
            data_pad,
            vol_type,
            upd_marker,
            name_len,
            name,
            flags,
            _crc: crc,
        })
    }

    /// Check whether the volume table record is empty.
    pub fn is_empty(&self) -> bool {
        self.reserved_pebs == 0
            && self.alignment == 0
            && self.data_pad == 0
            && self.vol_type == 0
            && self.upd_marker == 0
            && self.name_len == 0
            && self.name.is_empty()
            && self.flags == 0
    }
}

impl std::fmt::Display for UbiVtblRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name_str = String::from_utf8_lossy(&self.name);
        write!(
            f,
            "VREC: rsvpebs={}, align={}, datapad={}, voltype={}, updmark={}, flags=0x{:x}, name={}",
            self.reserved_pebs,
            self.alignment,
            self.data_pad,
            self.vol_type,
            self.upd_marker,
            self.flags,
            name_str
        )
    }
}
