//! Opening an evidence container stored inside another loaded evidence item.
//!
//! Recognition follows the host order of [`ImageSource::open_observed`] over
//! the nested file's name and leading / trailing bytes; each container reader
//! pulls its bytes through the parent (see [`crate::core::evidence::nested`]).
//! Disk-image containers read in place: EWF (E01 / Ex01 / L01 sets), RAW and
//! split RAW, VMDK (single-file, descriptor + extents, delta chains), VHD,
//! VHDX (with parents), QCOW (with backing files) and VDI. A DMG decompresses
//! its main partition into a delete-on-close temporary file, as it does on
//! the host. Logical containers that need their whole file mapped or host
//! files beside them are refused with an explicit error.

use super::*;
use crate::core::common::error::Failure;
use crate::core::evidence::nested::{
    ConcatFile, NestedContainer, NestedCursor, NestedFile, NestedReadAt,
};

mod discovery;
use discovery::{ewf_segment_name, ewf_segment_names, split_raw_names, EwfSegmentName};

/// QCOW backing chains deeper than this are refused, as on the host.
const MAX_QCOW_LAYERS: usize = 32;

impl DiskImage {
    /// Open the container in `container` as evidence `id`, reading it in
    /// place from `parent`. `origin` becomes its `nested://` locator path.
    pub fn open_nested(
        id: impl Into<ImageId>,
        origin: NestedOrigin,
        container: NestedContainer,
        parent: &DiskImage,
        progress: OpenObserver<'_>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !cancel.is_cancelled(),
            Failure::cancelled("image load cancelled")
        );
        progress(OpenProgress::Opening);
        let parent_sources = parent.source_file_stability_snapshots_at_open();
        let source = ImageSource::open_nested(&container)
            .with_context(|| format!("failed to open {}", container.file.name()))?;
        anyhow::ensure!(
            !cancel.is_cancelled(),
            Failure::cancelled("image load cancelled")
        );
        let mut image = Self::from_source_cancellable(
            id.into(),
            PathBuf::from(origin.locator()),
            source,
            progress,
            cancel,
        )?;
        image.on_disk_bytes = Some(container.opened_bytes());
        image.nested = Some(NestedImage {
            origin,
            parent_sources,
        });
        Ok(image)
    }
}

impl ImageSource {
    /// Recognize the format of a nested container and open its reader.
    fn open_nested(container: &NestedContainer) -> anyhow::Result<Self> {
        let file = &container.file;
        let name = file.name();
        let lower = name.to_ascii_lowercase();
        let extension = lower.rsplit_once('.').map(|(_, extension)| extension);
        let head = read_head(file.as_ref())?;
        let tail = read_tail(file.as_ref())?;

        if let Some(kind) = unsupported_kind(&lower, extension, &head) {
            anyhow::bail!(Failure::unsupported(format!(
                "检材内的{kind}暂不支持直接打开：{name}"
            )));
        }

        let ewf_signature = head.get(..8).is_some_and(|signature| {
            signature == ewf::EVF_SIGNATURE
                || signature == ewf::sections::LVF_SIGNATURE
                || signature == EVF2_SIGNATURE
                || signature == LEF2_SIGNATURE
        });
        // A later segment carries the signature too; the opener names its first.
        if extension.is_some_and(is_ewf_extension) || ewf_signature {
            return open_nested_ewf(container);
        }

        // RAW has no signature: numbered families come before any probe of
        // guest bytes as another container, as on the host.
        let siblings = container.sibling_names()?;
        if let Some(members) = split_raw_names(name, &siblings)? {
            let mut files = Vec::with_capacity(members.len());
            for member in &members {
                files.push(if member.eq_ignore_ascii_case(name) {
                    Arc::clone(file)
                } else {
                    container.companion(member)?
                });
            }
            let file: Arc<dyn NestedFile> = match <[_; 1]>::try_from(files) {
                Ok([single]) => single,
                Err(files) => Arc::new(ConcatFile::new(files)?),
            };
            return Ok(Self::NestedRaw { file });
        }

        if matches!(extension, Some("qcow" | "qcow2")) || head.starts_with(b"QFI\xfb") {
            let reader = open_nested_qcow2(container, Arc::clone(file), &mut Vec::new())?;
            let size_bytes = reader.guest_size();
            return Ok(Self::NestedQcow2 { reader, size_bytes });
        }

        if extension == Some("vdi") || head.get(64..68) == Some(&[0x7f, 0x10, 0xda, 0xbe][..]) {
            let reader = vdi::VdiDisk::open(NestedReadAt(Arc::clone(file)))
                .with_context(|| format!("failed to parse VDI image: {name}"))?;
            let size_bytes = reader.disk_size();
            let sector_size = usize::try_from(reader.sector_size())
                .context("VDI sector size does not fit this platform")?;
            return Ok(Self::Vdi {
                reader,
                size_bytes,
                sector_size,
            });
        }

        if extension == Some("vmdk") {
            if lower.ends_with("-flat.vmdk") {
                let Some(descriptor) = flat_extent_descriptor(container)? else {
                    tracing::info!(
                        "VMDK flat extent {name} has no matching descriptor; opening as a raw sector stream"
                    );
                    return Ok(Self::NestedRaw {
                        file: Arc::clone(file),
                    });
                };
                let reader = VmdkHandle::open_nested(&descriptor)?;
                return Ok(Self::Vmdk {
                    size_bytes: reader.media_size(),
                    reader: ReaderPool::single(reader),
                });
            }
            let reader = VmdkHandle::open_nested(container)?;
            return Ok(Self::Vmdk {
                size_bytes: reader.media_size(),
                reader: ReaderPool::single(reader),
            });
        }

        let is_vhdx = extension == Some("vhdx") || head.starts_with(b"vhdxfile");
        if is_vhdx || extension == Some("vhd") || tail.starts_with(b"conectix") {
            let (format, reader) = if is_vhdx {
                (ImageFormat::Vhdx, VhdHandle::open_vhdx_nested(container)?)
            } else {
                (
                    ImageFormat::Vhd,
                    VhdHandle::open_vhd_nested(Arc::clone(file))?,
                )
            };
            // Read through the parent's filesystem: one instance, no reopen.
            return Ok(Self::VhdFamily {
                size_bytes: reader.media_size(),
                sector_size: reader.bytes_per_sector(),
                reader: ReaderPool::single(reader),
                format,
            });
        }

        if tail.starts_with(b"koly") {
            return open_nested_dmg(Arc::clone(file));
        }

        Ok(Self::NestedRaw {
            file: Arc::clone(file),
        })
    }
}

/// The container kinds that cannot be read in place: their readers map the
/// whole file or open further host files themselves.
fn unsupported_kind(lower: &str, extension: Option<&str>, head: &[u8]) -> Option<&'static str> {
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        return Some(" TAR.GZ 归档");
    }
    if head.starts_with(b"ANDROID BACKUP\n") || head.starts_with(b"MIUI BACKUP\n") {
        return Some(" Android 备份");
    }
    if head.starts_with(b"ADSEGMENTEDFILE") {
        return Some(" AD1 逻辑镜像");
    }
    if lower == "diskdescriptor.xml"
        || lower == "diskdescriptor.xml.backup"
        || head.get(..16).is_some_and(phdi::is_sparse_signature)
    {
        return Some(" Parallels 磁盘");
    }
    match extension? {
        "zip" => Some(" ZIP 压缩包"),
        "7z" => Some(" 7z 压缩包"),
        "tar" => Some(" TAR 归档"),
        "ad1" => Some(" AD1 逻辑镜像"),
        "ab" => Some(" Android 备份"),
        "ldbk" => Some("雷电模拟器备份"),
        "cue" => Some(" CUE 光盘镜像"),
        "hdd" | "hds" => Some(" Parallels 磁盘"),
        "pmfx" => Some(" PMFX 镜像"),
        _ => None,
    }
}

/// The first bytes of the file (fewer when it is shorter).
fn read_head(file: &dyn NestedFile) -> anyhow::Result<Vec<u8>> {
    let mut head = vec![0u8; 512.min(usize::try_from(file.len()).unwrap_or(512))];
    let read = file.read_at(0, &mut head)?;
    head.truncate(read);
    Ok(head)
}

/// The last 512 bytes of the file, or nothing when it is shorter.
fn read_tail(file: &dyn NestedFile) -> anyhow::Result<Vec<u8>> {
    let Some(offset) = file.len().checked_sub(512) else {
        return Ok(Vec::new());
    };
    let mut tail = vec![0u8; 512];
    let read = file.read_at(offset, &mut tail)?;
    tail.truncate(read);
    Ok(tail)
}

fn open_nested_ewf(container: &NestedContainer) -> anyhow::Result<ImageSource> {
    let name = container.file.name();
    if let EwfSegmentName::Later { first } = ewf_segment_name(name) {
        anyhow::bail!(Failure::invalid_input(format!(
            "这是 EWF 镜像的后续分段，请打开第一个分段：{first}"
        )));
    }
    let siblings = container.sibling_names()?;
    let mut sources = Vec::new();
    for segment in ewf_segment_names(name, &siblings) {
        let file = if segment.eq_ignore_ascii_case(name) {
            Arc::clone(&container.file)
        } else {
            container.companion(&segment)?
        };
        sources.push(ewf::SegmentSource::from_backing(Arc::new(NestedReadAt(
            file,
        ))));
    }
    let reader = EwfHandle::open_sources(sources)
        .with_context(|| format!("failed to open EWF image: {name}"))?;
    Ok(ImageSource::Ewf {
        size_bytes: reader.media_size(),
        sector_size: reader.bytes_per_sector(),
        reader: Box::new(reader),
    })
}

/// A QCOW layer and its backing chain, resolved beside the container.
/// `chain` holds the lower-cased names opened so far, for cycle detection.
fn open_nested_qcow2(
    container: &NestedContainer,
    file: Arc<dyn NestedFile>,
    chain: &mut Vec<String>,
) -> anyhow::Result<qcow2::Qcow2<NestedReadAt>> {
    anyhow::ensure!(
        chain.len() < MAX_QCOW_LAYERS,
        Failure::resource_limit(format!(
            "QCOW backing chain exceeds {MAX_QCOW_LAYERS} layers"
        ))
    );
    let name = file.name().to_owned();
    let key = name.to_ascii_lowercase();
    anyhow::ensure!(
        !chain.contains(&key),
        Failure::corrupt("QCOW backing chain contains a cycle")
    );
    chain.push(key);
    let mut reader = qcow2::Qcow2::open(NestedReadAt(file))
        .with_context(|| format!("failed to parse QCOW image: {name}"))?;
    anyhow::ensure!(
        !reader.is_locked(),
        Failure::unsupported(format!("检材内的加密 QCOW 镜像暂不支持直接打开：{name}"))
    );
    let info = reader.info();
    let Some(backing) = info.backing_filename else {
        return Ok(reader);
    };
    let backing = backing.to_string_lossy().into_owned();
    let parent = container.companion(&backing)?;
    // The host chain rules: an explicit backing format wins, else the signature.
    let is_qcow = match info.backing_format.as_deref() {
        Some("raw") => false,
        Some("qcow" | "qcow2") => true,
        Some(format) => anyhow::bail!(Failure::unsupported(format!(
            "QCOW backing format {format}"
        ))),
        None => qcow2::check_signature(&NestedReadAt(Arc::clone(&parent)))?,
    };
    let parent: Arc<dyn qcow2::BackingSource> = if is_qcow {
        Arc::new(open_nested_qcow2(container, parent, chain)?)
    } else {
        let parent_key = parent.name().to_ascii_lowercase();
        anyhow::ensure!(
            chain.len() < MAX_QCOW_LAYERS && !chain.contains(&parent_key),
            Failure::corrupt("QCOW backing chain cycle or depth exceeds 32")
        );
        chain.push(parent_key);
        Arc::new(NestedReadAt(parent))
    };
    reader
        .set_backing(parent)
        .with_context(|| format!("failed to attach QCOW backing file {backing}"))?;
    Ok(reader)
}

/// The text descriptor beside a `-flat.vmdk` extent that references it, as a
/// container of its own, or `None` when there is none.
fn flat_extent_descriptor(container: &NestedContainer) -> anyhow::Result<Option<NestedContainer>> {
    let name = container.file.name();
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix("-flat.vmdk") else {
        return Ok(None);
    };
    let preferred = format!("{}.vmdk", &name[..stem.len()]);
    let mut candidates = vec![preferred.clone()];
    candidates.extend(container.sibling_names()?.into_iter().filter(|sibling| {
        sibling.to_ascii_lowercase().ends_with(".vmdk")
            && !sibling.eq_ignore_ascii_case(name)
            && !sibling.eq_ignore_ascii_case(&preferred)
    }));
    let Some(directory) = &container.directory else {
        return Ok(None);
    };
    for candidate in candidates {
        let Some(file) = directory.open(&candidate)? else {
            continue;
        };
        if file.len() > VMDK_DESCRIPTOR_SCAN_LIMIT {
            continue;
        }
        let text = match vmdk::VmdkFileReader::read_descriptor_text(NestedCursor::new(Arc::clone(
            &file,
        ))) {
            Ok(Some(text)) => text,
            Ok(None) => continue,
            Err(error) => {
                tracing::debug!("VMDK descriptor probe skipped {candidate}: {error}");
                continue;
            }
        };
        let references = text.lines().any(|line| {
            line.split('"')
                .nth(1)
                .is_some_and(|extent| extent.eq_ignore_ascii_case(name))
        });
        if references {
            return Ok(Some(container.with_file(file)));
        }
    }
    Ok(None)
}

/// Decompress a nested DMG's main HFS+ / HFSX / APFS partition into a
/// delete-on-close temporary file, as [`open_dmg`] does for host files.
fn open_nested_dmg(file: Arc<dyn NestedFile>) -> anyhow::Result<ImageSource> {
    let name = file.name().to_owned();
    let mut reader = udif::DmgReader::new(NestedCursor::new(file))
        .with_context(|| format!("failed to open DMG: {name}"))?;
    let partition_id = reader
        .main_partition_id()
        .with_context(|| format!("DMG has no main HFS+/HFSX/APFS partition: {name}"))?;
    let mut temporary =
        tempfile::tempfile().context("failed to create tempfile for DMG extraction")?;
    let extracted = reader
        .decompress_partition_to(partition_id, &mut temporary)
        .with_context(|| format!("failed to decompress DMG main partition: {name}"))?;
    temporary.flush()?;
    let mmap = unsafe { Mmap::map(&temporary)? };
    let size_bytes = mmap.len() as u64;
    anyhow::ensure!(
        size_bytes > 0,
        "DMG main partition decompressed to 0 bytes (extracted={extracted}): {name}"
    );
    Ok(ImageSource::Dmg {
        mmap,
        size_bytes,
        _tempfile: temporary,
    })
}

#[cfg(test)]
#[path = "nested_open_tests.rs"]
mod tests;
