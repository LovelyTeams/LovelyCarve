//! The `run.blob` uploads of one run: media the plugin decoded itself,
//! sent in chunks before the record that carries them. Each upload is a
//! file under the run's temporary directory until the run ends; the record
//! writer reads it into `records.db` when a record names it. Values over
//! [`MAX_BLOB_BYTES`] and uploads past the run's [`MAX_RUN_BLOB_BYTES`] are
//! refused before their bytes travel.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
};

use lovelycarve_plugin::{
    protocol::BlobPut,
    schema::{self, MAX_BLOB_BYTES, MAX_RUN_BLOB_BYTES},
};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use super::{PluginError, Result};
use crate::core::analysis::results::record_store::{BlobSource, StoredBlob};

struct Upload {
    path: PathBuf,
    mime: String,
    size: u64,
    written: u64,
    /// Open while chunks arrive.
    writer: Option<(BufWriter<File>, Sha256)>,
    /// Set once the last chunk arrived.
    sha256: Option<String>,
}

#[derive(Default)]
struct Uploads {
    next: u64,
    total: u64,
    by_id: HashMap<String, Upload>,
}

/// The uploads of one run (see the module docs).
#[derive(Default)]
pub(super) struct RunBlobs {
    uploads: Mutex<Uploads>,
}

fn invalid(message: impl Into<String>) -> PluginError {
    PluginError::Rpc {
        code: "INVALID_PARAMS".to_owned(),
        message: message.into(),
    }
}

fn store_failed(error: std::io::Error) -> PluginError {
    PluginError::Rpc {
        code: "HOST_STORE_FAILED".to_owned(),
        message: format!("the blob could not be kept: {error}"),
    }
}

impl RunBlobs {
    /// Takes one chunk into `directory`. `Ok(Err(reason))` when the value is
    /// refused; the caller records the warning.
    pub(super) fn put(
        &self,
        directory: &Path,
        run_id: &str,
        put: BlobPut,
    ) -> Result<std::result::Result<String, String>> {
        let mut uploads = self.uploads.lock();
        let id = match &put.blob_id {
            None => {
                schema::validate_mime(&put.mime).map_err(invalid)?;
                if put.size > MAX_BLOB_BYTES {
                    return Ok(Err(format!(
                        "a {} byte {} value exceeds the {MAX_BLOB_BYTES} byte limit",
                        put.size, put.mime
                    )));
                }
                if uploads.total + put.size > MAX_RUN_BLOB_BYTES {
                    return Ok(Err(format!(
                        "a {} byte {} value would take the run past {MAX_RUN_BLOB_BYTES} bytes of blobs",
                        put.size, put.mime
                    )));
                }
                if put.offset != 0 {
                    return Err(invalid("the first chunk of a blob starts at offset 0"));
                }
                fs::create_dir_all(directory).map_err(store_failed)?;
                uploads.next += 1;
                let id = format!("{run_id}.b{}", uploads.next);
                let path = directory.join(format!("b{}.bin", uploads.next));
                let file = File::options()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(store_failed)?;
                uploads.total += put.size;
                uploads.by_id.insert(
                    id.clone(),
                    Upload {
                        path,
                        mime: put.mime.clone(),
                        size: put.size,
                        written: 0,
                        writer: Some((BufWriter::new(file), Sha256::new())),
                        sha256: None,
                    },
                );
                id
            }
            Some(id) => id.clone(),
        };
        let upload = uploads
            .by_id
            .get_mut(&id)
            .ok_or_else(|| invalid("the blob id does not belong to this run"))?;
        let length = put.data.0.len() as u64;
        if put.offset != upload.written || upload.written + length > upload.size {
            return Err(invalid(format!(
                "blob chunks arrive in order within the declared {} bytes",
                upload.size
            )));
        }
        let Some((writer, hasher)) = upload.writer.as_mut() else {
            return Err(invalid("the blob is already complete"));
        };
        writer.write_all(&put.data.0).map_err(store_failed)?;
        hasher.update(&put.data.0);
        upload.written += length;
        if upload.written == upload.size {
            if let Some((mut writer, hasher)) = upload.writer.take() {
                writer.flush().map_err(store_failed)?;
                upload.sha256 = Some(hex::encode(hasher.finalize()));
            }
        }
        Ok(Ok(id))
    }
}

impl BlobSource for RunBlobs {
    fn complete(&self, id: &str) -> bool {
        self.uploads
            .lock()
            .by_id
            .get(id)
            .is_some_and(|upload| upload.sha256.is_some())
    }

    fn take(&self, id: &str) -> anyhow::Result<StoredBlob> {
        let (path, mime, sha256) = {
            let uploads = self.uploads.lock();
            let upload = uploads
                .by_id
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("blob {id} was not uploaded"))?;
            let sha256 = upload
                .sha256
                .clone()
                .ok_or_else(|| anyhow::anyhow!("blob {id} is incomplete"))?;
            (upload.path.clone(), upload.mime.clone(), sha256)
        };
        let bytes = fs::read(&path)?;
        Ok(StoredBlob {
            mime,
            bytes,
            sha256,
        })
    }
}

#[cfg(test)]
mod tests {
    use lovelycarve_plugin::protocol::ByteData;

    use super::*;

    fn put(blob_id: Option<&str>, size: u64, offset: u64, data: &[u8]) -> BlobPut {
        BlobPut {
            run_id: "run-1".to_owned(),
            blob_id: blob_id.map(str::to_owned),
            mime: "image/png".to_owned(),
            size,
            offset,
            data: ByteData(data.to_vec()),
        }
    }

    #[test]
    fn chunks_assemble_into_a_hashed_value_and_limits_refuse_early() {
        let directory = tempfile::tempdir().expect("directory");
        let blobs = RunBlobs::default();
        let id = blobs
            .put(directory.path(), "run-1", put(None, 6, 0, b"abc"))
            .expect("first")
            .expect("accepted");
        assert!(!blobs.complete(&id));
        blobs
            .put(directory.path(), "run-1", put(Some(&id), 6, 3, b"def"))
            .expect("second")
            .expect("accepted");
        let stored = blobs.take(&id).expect("stored");
        assert_eq!(
            (
                stored.bytes.as_slice(),
                stored.mime.as_str(),
                stored.sha256.as_str()
            ),
            (
                b"abcdef".as_slice(),
                "image/png",
                "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721"
            )
        );
        assert!(blobs
            .put(directory.path(), "run-1", put(Some(&id), 6, 3, b"x"))
            .is_err());
        let refused = blobs
            .put(
                directory.path(),
                "run-1",
                put(None, MAX_BLOB_BYTES + 1, 0, b""),
            )
            .expect("refusal");
        assert!(refused.is_err());
    }
}
