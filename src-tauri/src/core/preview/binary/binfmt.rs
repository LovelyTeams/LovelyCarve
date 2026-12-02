//! Entry point for native binary previews. Dispatch by file magic to goblin-based ELF, Mach-O, PE,
//! or Unix ar parsers.
//!
//! Use goblin's [`peek_bytes`](goblin::peek_bytes) to inspect the first 16 bytes and choose a
//! parser. For PE, use [`binfmt_pe`](crate::core::preview::binary::binfmt_pe) in Permissive mode to
//! tolerate truncated or hostile evidence. The frontend selects its viewer using the returned
//! `kind` tag.

use goblin::{archive, elf, mach, Hint};
use serde::Serialize;

pub use crate::core::preview::binary::binfmt_archive::ArchiveReport;
pub use crate::core::preview::binary::binfmt_elf::ElfReport;
pub use crate::core::preview::binary::binfmt_macho::MachoReport;
pub use crate::core::preview::binary::binfmt_pe::PeReport;

use crate::core::common::error::Failure;

/// Tagged union of reports for four binary formats. `#[serde(tag = "kind")]` lets the frontend
/// select the ELF, Mach-O, PE, or archive viewer from `report.kind`.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum NativeReport {
    Elf(ElfReport),
    Macho(MachoReport),
    Pe(PeReport),
    Archive(ArchiveReport),
}

/// `data` is the available prefix, which can be truncated by the read cap. `file_size` is the full
/// file length. Return an explanatory `Err` for unsupported input so the frontend can display the
/// reason.
pub fn parse(data: &[u8], file_size: u64) -> anyhow::Result<NativeReport> {
    let hint_bytes: &[u8; 16] = data
        .get(0..16)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| anyhow::anyhow!("文件太小，无法识别二进制格式（不足 16 字节）"))?;
    let hint =
        goblin::peek_bytes(hint_bytes).map_err(|e| anyhow::anyhow!("二进制识别失败：{e}"))?;
    match hint {
        Hint::PE => Ok(NativeReport::Pe(
            crate::core::preview::binary::binfmt_pe::build(data, file_size)?,
        )),
        Hint::Elf(_) => {
            let elf = elf::Elf::parse(data).map_err(|e| anyhow::anyhow!("ELF 解析失败：{e}"))?;
            Ok(NativeReport::Elf(
                crate::core::preview::binary::binfmt_elf::build(&elf, data, file_size),
            ))
        }
        Hint::Mach(_) | Hint::MachFat(_) => {
            let mach =
                mach::Mach::parse(data).map_err(|e| anyhow::anyhow!("Mach-O 解析失败：{e}"))?;
            Ok(NativeReport::Macho(
                crate::core::preview::binary::binfmt_macho::build(&mach, data, file_size),
            ))
        }
        Hint::Archive => {
            let ar = archive::Archive::parse(data)
                .map_err(|e| anyhow::anyhow!("ar 归档解析失败：{e}"))?;
            Ok(NativeReport::Archive(
                crate::core::preview::binary::binfmt_archive::build(&ar, data, file_size),
            ))
        }
        Hint::TE => anyhow::bail!(Failure::unsupported(
            "TE（EFI Terse Executable）暂不支持结构化视图"
        )),
        Hint::COFF => anyhow::bail!(Failure::unsupported(
            "COFF 目标文件（.obj）暂不支持结构化视图"
        )),
        Hint::Unknown(magic) => {
            anyhow::bail!("无法识别为受支持的二进制格式（magic = 0x{magic:x}）")
        }
        // goblin's Hint is non-exhaustive. Add an explicit branch here when supporting a newly
        // introduced format.
        _ => anyhow::bail!(Failure::unsupported("不支持的二进制格式")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_elf64() -> Vec<u8> {
        let mut d = vec![0u8; 64];
        d[0..4].copy_from_slice(b"\x7fELF");
        d[4] = 2; // ELFCLASS64
        d[5] = 1; // ELFDATA2LSB
        d[6] = 1;
        d[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
        d[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        d[20..24].copy_from_slice(&1u32.to_le_bytes());
        d[52..54].copy_from_slice(&64u16.to_le_bytes());
        d
    }

    #[test]
    fn dispatch_rejects_too_small() {
        assert!(parse(b"MZ", 2).is_err());
    }

    #[test]
    fn dispatch_routes_elf() {
        let d = minimal_elf64();
        let report = parse(&d, d.len() as u64).expect("elf dispatch");
        assert!(matches!(report, NativeReport::Elf(_)));
    }

    #[test]
    fn dispatch_rejects_plain_text() {
        let d = b"#!/bin/sh\necho hello world, this is just a script\n";
        assert!(parse(d, d.len() as u64).is_err());
    }
}
