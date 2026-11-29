//! The registry hive base block ("regf"): sequence numbers, last write time,
//! version, the embedded file name and the checksum.

use anyhow::Result;

use crate::core::common::error::Failure;
use crate::core::preview::filetime;

pub(super) const BASE_BLOCK_SIZE: usize = 4096;
const CHECKSUM_OFFSET: usize = 508;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BaseBlock {
    pub primary_sequence: u32,
    pub secondary_sequence: u32,
    pub last_written: Option<String>,
    pub major_version: u32,
    pub minor_version: u32,
    /// 0 for a primary hive file; transaction logs use 1, 2 and 6.
    pub file_type: u32,
    pub hive_bins_size: u32,
    /// The last 31 characters of the path the hive was loaded from.
    pub file_name: String,
    pub checksum_ok: bool,
}

impl BaseBlock {
    /// The hive was not flushed cleanly; its transaction logs hold newer data.
    pub(super) fn dirty(&self) -> bool {
        self.primary_sequence != self.secondary_sequence
    }
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    bytes.get(offset..offset + 4).map_or(0, |raw| {
        u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]])
    })
}

/// XOR of the first 127 little-endian words, with 0 and -1 remapped.
pub(super) fn checksum(block: &[u8]) -> u32 {
    let value = (0..CHECKSUM_OFFSET)
        .step_by(4)
        .fold(0u32, |sum, offset| sum ^ u32_at(block, offset));
    match value {
        0xFFFF_FFFF => 0xFFFF_FFFE,
        0 => 1,
        other => other,
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<BaseBlock> {
    anyhow::ensure!(
        bytes.len() >= BASE_BLOCK_SIZE && bytes.starts_with(b"regf"),
        Failure::unsupported("不是注册表配置单元（regf）")
    );
    let file_name_units: Vec<u16> = bytes[48..112]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    let last_written = bytes
        .get(12..20)
        .and_then(|raw| raw.try_into().ok())
        .map(u64::from_le_bytes)
        .filter(|ticks| *ticks != 0)
        .and_then(filetime::iso_u64);
    Ok(BaseBlock {
        primary_sequence: u32_at(bytes, 4),
        secondary_sequence: u32_at(bytes, 8),
        last_written,
        major_version: u32_at(bytes, 20),
        minor_version: u32_at(bytes, 24),
        file_type: u32_at(bytes, 28),
        hive_bins_size: u32_at(bytes, 40),
        file_name: String::from_utf16_lossy(&file_name_units),
        checksum_ok: checksum(bytes) == u32_at(bytes, CHECKSUM_OFFSET),
    })
}
