//! Filesystem file reads, ranges, streaming and metadata.
use super::*;
use crate::core::common::error::Failure;

/// Most files whose data map a volume keeps.
const MAX_FILES: usize = 1024;

impl ZfsVolume {
    pub fn read_file(
        &self,
        dataset_path: &str,
        file_path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        self.read_file_range(dataset_path, file_path, 0, max_bytes)
    }

    pub fn read_file_range(
        &self,
        dataset_path: &str,
        file_path: &str,
        offset: u64,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        self.with_file(dataset_path, file_path, |size, read_at| {
            range_read::read_range(read_at, size, offset, max_bytes)
        })
    }

    pub fn stream_file<F>(
        &self,
        dataset_path: &str,
        file_path: &str,
        chunk_size: usize,
        mut visitor: F,
    ) -> Result<u64>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        let chunk_size = chunk_size.max(STREAM_FLOOR);
        self.with_file(dataset_path, file_path, |size, read_at| {
            range_read::stream(read_at, 0, size, chunk_size, &mut visitor)
        })
    }

    /// Runs `run` with a positioned reader over a file.
    pub fn with_range_reader(
        &self,
        dataset_path: &str,
        file_path: &str,
        run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
    ) -> Result<()> {
        self.with_file(dataset_path, file_path, |_, read_at| run(read_at))
    }

    /// Opens a file and runs `run` with its size and a positioned reader over
    /// it.
    fn with_file<T>(
        &self,
        dataset_path: &str,
        file_path: &str,
        run: impl FnOnce(u64, RangeRead<'_>) -> Result<T>,
    ) -> Result<T> {
        let content = self.content(dataset_path, file_path)?;
        let mut reader = content.reader(self.drive.get());
        run(content.size(), &mut |offset, buffer| {
            range_read::read_stream_at(&mut reader, offset, buffer)
                .map_err(|err| anyhow!("ZFS read {file_path}: {err}"))
        })
    }

    /// Where the data of a file lies. Finding the file walks the metadata of
    /// the pool, so the result is kept for the next range of the file.
    fn content(&self, dataset_path: &str, file_path: &str) -> Result<Arc<ZfsFileContent>> {
        let key = format!("{dataset_path}\0{file_path}");
        if let Some(content) = self.files.lock().get(&key) {
            return Ok(Arc::clone(content.get()));
        }
        let traced = Traced::read(|| {
            self.with_entry(dataset_path, file_path, |file| {
                let content = file
                    .content()
                    .map_err(|err| anyhow!("ZFS reader {file_path}: {err}"))?;
                Ok(Arc::new(content))
            })
        })?;
        let content = Arc::clone(traced.get());
        let mut files = self.files.lock();
        if files.len() == MAX_FILES {
            files.clear();
        }
        files.insert(key, traced);
        Ok(content)
    }

    /// Looks a regular file up and hands it to `run`.
    fn with_entry<T>(
        &self,
        dataset_path: &str,
        file_path: &str,
        run: impl FnOnce(&ZfsZPLFile<'_, '_, PoolDrive>) -> Result<T>,
    ) -> Result<T> {
        if file_path.is_empty() {
            bail!("cannot read ZFS filesystem root as a file");
        }
        let mos = self
            .drive
            .get()
            .get_most_recent_mos()
            .map_err(|err| anyhow!("ZFS get_most_recent_mos: {err}"))?;
        let dsl_dir = walk_dsl_dir(&mos, dataset_path)?;
        let dataset = dsl_dir.get_head_dataset()?;
        let os = dataset.get_object_set()?;
        let zpl = os
            .as_zpl()
            .ok_or_else(|| anyhow!("dataset {dataset_path} is not a ZPL filesystem"))?;

        let (parent_path, leaf) = split_path(file_path);
        let dir = walk_zpl_dir(&zpl, parent_path)?;
        let key = ZapString::from_byte_slice(leaf.as_bytes())
            .ok_or_else(|| anyhow!("filename {leaf} contains a NUL byte"))?;
        let entry = dir
            .get_child(&key)
            .map_err(|err| anyhow!("ZFS get_child {leaf}: {err}"))?
            .ok_or_else(|| {
                anyhow!(Failure::not_found(format!(
                    "ZFS file not found: {file_path}"
                )))
            })?;
        match entry {
            ZfsDirEntry::File(file) => run(&file),
            ZfsDirEntry::Dir(_) => bail!("{file_path} is a directory, not a file"),
        }
    }

    pub fn file_stat(&self, dataset_path: &str, file_path: &str, node_id: &str) -> Result<FsStat> {
        self.with_entry(dataset_path, file_path, |file| {
            let content = file
                .content()
                .map_err(|err| anyhow!("ZFS reader {file_path}: {err}"))?;
            let mut sample = vec![0; SAMPLE_BYTES.min(content.size() as usize)];
            let mut reader = content.reader(self.drive.get());
            let read = range_read::read_stream_at(&mut reader, 0, &mut sample)
                .map_err(|err| anyhow!("ZFS sample {file_path}: {err}"))?;
            sample.truncate(read);
            // ZFS stores file content as a tree of `BlockPtr`s with up to six
            // indirection levels — surfacing `FsDataRun`s would require walking
            // every indirect block per file, which `zfs-rs` does not expose.
            let data_runs = Vec::new();
            let mode = zpl_file_mode(file);
            Ok(build_stat(
                node_id,
                content.size(),
                None,
                mode,
                &sample,
                data_runs,
            ))
        })
    }
}

pub(super) fn zpl_file_size<Z>(file: &ZfsZPLFile<'_, '_, Z>) -> Option<u64>
where
    Z: zfs_rs::ZAP + zfs_rs::SPA,
{
    let attrs = file.list_attributes().ok()?;
    for (attr, value) in &attrs {
        if attr.name.as_byte_slice() == b"ZPL_SIZE" {
            if let SAValue::U64(values) = value {
                if values.len() == 1 {
                    return Some(values[0]);
                }
            }
        }
    }
    None
}

pub(super) fn zpl_file_mode<Z>(file: &ZfsZPLFile<'_, '_, Z>) -> Option<u16>
where
    Z: zfs_rs::ZAP + zfs_rs::SPA,
{
    let attrs = file.list_attributes().ok()?;
    for (attr, value) in &attrs {
        if attr.name.as_byte_slice() == b"ZPL_MODE" {
            if let SAValue::U64(values) = value {
                if values.len() == 1 {
                    return Some(values[0] as u16);
                }
            }
        }
    }
    None
}

pub(super) fn zpl_file_timestamps<Z>(file: &ZfsZPLFile<'_, '_, Z>) -> Mactb
where
    Z: zfs_rs::ZAP + zfs_rs::SPA,
{
    let mut ts = Mactb::default();
    let attrs = match file.list_attributes() {
        Ok(v) => v,
        Err(_) => return ts,
    };
    for (attr, value) in &attrs {
        let secs = match value {
            // ZPL timestamps are stored as U64Array of length 2: [seconds, nanos].
            SAValue::U64(values) if !values.is_empty() => values[0],
            _ => continue,
        };
        let bytes = attr.name.as_byte_slice();
        let formatted = format_zfs_time(secs);
        match bytes {
            b"ZPL_ATIME" => ts.accessed = Some(formatted),
            b"ZPL_MTIME" => ts.modified = Some(formatted),
            b"ZPL_CTIME" => ts.mft_changed = Some(formatted),
            b"ZPL_CRTIME" => {
                ts.created = Some(formatted.clone());
                ts.birth = Some(formatted);
            }
            _ => {}
        }
    }
    ts
}

pub(super) fn format_zfs_time(seconds: u64) -> String {
    DateTime::<Utc>::from_timestamp(seconds as i64, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default()
}
