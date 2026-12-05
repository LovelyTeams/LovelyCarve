//! Check the journal replay with an ext3/4 volume that was unmounted.
//!
//! Such a volume has every committed transaction in place. Replaying what is left
//! of its log must therefore change nothing, wherever the replay starts. The probe
//! makes the volume look as if it had not been unmounted, with a different start
//! each time, and compares the blocks that ext4-view then takes from the journal
//! with the ones in their place. Free blocks are left out: what a deleted file had
//! in the journal need not reach its place.
//!
//! Usage: just run-example-fast probe_ext_replay <evidence> [--volume KEY] [--starts N]

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, ensure, Context, Result};
use ext4_view::{Ext4, Ext4Read, JournalControlBlock, JournalLayout, MemIoError};
use lovelycarve_lib::core::evidence::image::PartitionKind;
use lovelycarve_lib::core::evidence::partitions::lvm2::layout::LinearLayout;
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::volumes::ext4::{open_ext4_in_session, Ext4Source};
use lovelycarve_lib::core::filesystem::volumes::lvm::LvmVolume;

/// An ext volume with other bytes in some places.
#[derive(Clone)]
struct Volume {
    image: Arc<EvidenceSession>,
    layout: Option<LinearLayout>,
    offset: u64,
    length: u64,
    changes: Vec<(u64, Vec<u8>)>,
}

impl Volume {
    fn bytes(&self, start: u64, length: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; length];
        self.clone()
            .read(start, &mut bytes)
            .map_err(|error| anyhow::anyhow!(error))?;
        Ok(bytes)
    }

    /// Whether the bitmap of its group has `block` as free.
    fn is_free(&self, block: u64) -> Result<bool> {
        let superblock = self.bytes(1024, 1024)?;
        let field = |bytes: &[u8], offset: usize| {
            u64::from(u32::from_le_bytes(
                [0, 1, 2, 3].map(|index| bytes[offset + index]),
            ))
        };
        let block_size = 1024 << field(&superblock, 0x18);
        let blocks_per_group = field(&superblock, 0x20);
        let within = block - field(&superblock, 0x14);
        let is_64bit = field(&superblock, 0x60) & 0x80 != 0;
        let descriptor_size = if is_64bit {
            field(&superblock, 0xfc) >> 16
        } else {
            32
        };
        let group = within / blocks_per_group;
        let descriptors = (1024 / block_size + 1) * block_size;
        let descriptor = self.bytes(descriptors + group * descriptor_size, 64)?;
        if field(&descriptor, 0x10) & 0x2_0000 != 0 {
            return Ok(true); // the bitmap was never written
        }
        let high = if is_64bit {
            field(&descriptor, 0x20)
        } else {
            0
        };
        let bitmap = (high << 32 | field(&descriptor, 0)) * block_size;
        let bit = within % blocks_per_group;
        Ok(self.bytes(bitmap + bit / 8, 1)?[0] >> (bit % 8) & 1 == 0)
    }
}

impl Ext4Read for Volume {
    fn read(
        &mut self,
        start: u64,
        buffer: &mut [u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        let offset = self.offset + start;
        let bytes = match &self.layout {
            Some(layout) => layout.read(self.image.disk_image().as_ref(), offset, buffer.len())?,
            None => self.image.read_range(offset, buffer.len())?,
        };
        let end = start + buffer.len() as u64;
        if bytes.len() != buffer.len() || end > self.length {
            return Err(MemIoError::new(start, buffer.len(), self.length).into());
        }
        buffer.copy_from_slice(&bytes);
        for (at, change) in &self.changes {
            let from = start.max(*at);
            let to = end.min(at + change.len() as u64);
            if from < to {
                let change = &change[(from - at) as usize..(to - at) as usize];
                buffer[(from - start) as usize..(to - start) as usize].copy_from_slice(change);
            }
        }
        Ok(())
    }
}

/// The ext volumes of `image` by their keys.
fn ext_volumes(image: &Arc<EvidenceSession>) -> Result<BTreeMap<String, (Ext4Source, Volume)>> {
    let mut volumes = BTreeMap::new();
    let mut add = |key: String, source, layout, offset, length| {
        let volume = Volume {
            image: Arc::clone(image),
            layout,
            offset,
            length,
            changes: Vec::new(),
        };
        volumes.insert(key, (source, volume));
    };
    for partition in &image.partitions {
        let part_id = partition.id;
        let sector_size = image.sector_size as u64;
        if partition.kind == PartitionKind::Ext4 {
            add(
                format!("part:{part_id}"),
                Ext4Source::Partition(part_id),
                None,
                partition.start_lba * sector_size,
                partition.length_lba * sector_size,
            );
        }
        if partition.kind != PartitionKind::Lvm {
            continue;
        }
        for volume in &LvmVolume::open(image, partition)?.logical_volumes {
            if volume.kind == PartitionKind::Ext4 {
                let lv_index = volume.index;
                let (offset, layout) = volume.reader_geometry()?;
                add(
                    format!("lvm:{part_id}:{lv_index}"),
                    Ext4Source::Lvm { part_id, lv_index },
                    layout,
                    offset,
                    volume.size_bytes,
                );
            }
        }
    }
    Ok(volumes)
}

fn put(block: &mut [u8], offset: usize, bytes: [u8; 4]) {
    block[offset..offset + 4].copy_from_slice(&bytes);
}

/// The kernel's `crc32c(~0, bytes)`.
fn crc32c(bytes: &[u8]) -> u32 {
    bytes.iter().fold(!0, |checksum, byte| {
        (0..8).fold(checksum ^ u32::from(*byte), |checksum, _| {
            (checksum >> 1) ^ (0x82f6_3b78 & (checksum & 1).wrapping_neg())
        })
    })
}

/// Where a transaction starts in the log.
struct Start {
    sequence: u32,
    position: u32,
}

/// The transactions in the log that are followed by all later ones, oldest first.
fn starts(layout: &JournalLayout, journal: &[u8]) -> Vec<Start> {
    let block_size = layout.block_size() as usize;
    let mut sequences = BTreeMap::new();
    for position in layout.log_blocks() {
        let block = &journal[position as usize * block_size..][..block_size];
        if let Some(JournalControlBlock::Commit { sequence }) = layout.control_block(block) {
            let age = layout.sequence().wrapping_sub(sequence) as i32;
            sequences.insert(age, (sequence, position));
        }
    }
    let commits: Vec<(i32, (u32, u32))> = sequences.into_iter().collect();
    let mut starts: Vec<Start> = commits
        .windows(2)
        .take_while(|pair| pair[1].0 == pair[0].0 + 1)
        .map(|pair| Start {
            sequence: pair[1].1 .0.wrapping_add(1),
            position: layout.advance(pair[1].1 .1, 1),
        })
        .collect();
    starts.reverse();
    starts
}

fn main() -> Result<()> {
    const USAGE: &str = "usage: probe_ext_replay <evidence> [--volume KEY] [--starts N]";
    let (mut evidence, mut key, mut count) = (None, None, 20usize);
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--volume" => key = Some(arguments.next().context(USAGE)?),
            "--starts" => count = arguments.next().context(USAGE)?.parse()?,
            _ if evidence.is_none() => evidence = Some(argument),
            _ => bail!(USAGE),
        }
    }
    let image = Arc::new(EvidenceSession::open_with_id(
        "probe-ext-replay",
        evidence.context(USAGE)?,
    )?);
    let volumes = ext_volumes(&image)?;
    let mut checked = 0;
    let mut different = 0;
    for (key, (source, volume)) in volumes
        .iter()
        .filter(|(found, _)| key.as_ref().is_none_or(|key| key == *found))
    {
        checked += 1;
        let blocks = check(key, &image, *source, volume, count)?;
        different += blocks;
    }
    ensure!(checked > 0, "no such ext volume among {:?}", volumes.keys());
    ensure!(different == 0, "{different} blocks differ");
    Ok(())
}

/// Replays the log of `volume` from `count` starts. Returns how many blocks were
/// not the ones in their place.
fn check(
    key: &str,
    image: &Arc<EvidenceSession>,
    source: Ext4Source,
    volume: &Volume,
    count: usize,
) -> Result<usize> {
    let opened = open_ext4_in_session(image, source)?;
    let info = opened.volume_info()?;
    let Some(journal_inode) = opened.journal_inode()? else {
        println!("{key}: no journal");
        return Ok(0);
    };
    if info.incompatible_features & 0x4 != 0 {
        println!("{key}: was not unmounted");
        return Ok(0);
    }
    let history = opened.read_journal_history()?;
    let runs = history.journal_runs();
    let journal_start =
        runs.first().context("empty journal")?.physical_offset - opened.base_offset();

    let fs = Ext4::load(Box::new(volume.clone()))?;
    let mut journal = Vec::new();
    fs.open_inode_by_index(u32::try_from(journal_inode)?)?
        .read_to_end(&mut journal)?;
    let block_size = info.block_size as usize;
    let num_blocks = u32::try_from(journal.len() / block_size)?;
    let layout = JournalLayout::from_superblock(&journal[..block_size], num_blocks)?;
    let starts = starts(&layout, &journal);
    println!(
        "{key}: {} transactions in a log of {} blocks, features {:#x}",
        starts.len(),
        layout.log_blocks().len(),
        u32::from_be_bytes(journal[0x28..0x2c].try_into()?),
    );

    let mut superblock = volume.bytes(1024, 1024)?;
    put(
        &mut superblock,
        0x60,
        (info.incompatible_features | 0x4).to_le_bytes(),
    );
    if info.read_only_compatible_features & 0x400 != 0 {
        let checksum = crc32c(&superblock[..0x3fc]);
        put(&mut superblock, 0x3fc, checksum.to_le_bytes());
    }
    let superblock_block = 1024 / u64::from(info.block_size);

    let mut different = 0;
    for start in starts
        .iter()
        .step_by(starts.len().div_ceil(count.max(1)).max(1))
    {
        let mut journal_superblock = journal[..1024].to_vec();
        put(&mut journal_superblock, 0x18, start.sequence.to_be_bytes());
        put(&mut journal_superblock, 0x1c, start.position.to_be_bytes());
        put(&mut journal_superblock, 0xfc, [0; 4]);
        let checksum = crc32c(&journal_superblock);
        put(&mut journal_superblock, 0xfc, checksum.to_be_bytes());
        let unclean = Volume {
            changes: vec![
                (1024, superblock.clone()),
                (journal_start, journal_superblock),
            ],
            ..volume.clone()
        };
        let started = Instant::now();
        let fs = Ext4::load(Box::new(unclean))?;
        let elapsed = started.elapsed();
        let blocks = fs.layout().replayed_blocks(0..u64::MAX);
        let mut differing = Vec::new();
        let mut free = 0;
        let mut replayed = vec![0; block_size];
        for block in blocks {
            // The superblock changes when the volume is unmounted.
            if block.block_index == superblock_block {
                continue;
            }
            fs.read_block(block.block_index, &mut replayed)?;
            let in_place = volume.bytes(block.block_index * block_size as u64, block_size)?;
            if replayed != in_place {
                if volume.is_free(block.block_index)? {
                    free += 1;
                } else {
                    differing.push(block.block_index);
                }
            }
        }
        println!(
            "  from {} at block {}: {} blocks in {:.1} ms, {free} of deleted files, {} differ {:?}{}",
            start.sequence,
            start.position,
            blocks.len(),
            elapsed.as_secs_f64() * 1000.0,
            differing.len(),
            &differing[..differing.len().min(8)],
            match fs.layout().journal_problem() {
                Some(problem) => format!(", {problem}"),
                None => String::new(),
            }
        );
        different += differing.len();
    }
    Ok(different)
}
