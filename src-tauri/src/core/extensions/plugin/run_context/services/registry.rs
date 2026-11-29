//! `registry@1`: a registry hive opened by the native registry view's core
//! (its `.LOG1` / `.LOG2` replayed when the hive was not flushed cleanly),
//! serving keys with typed values.

use std::sync::Arc;

use lovelycarve_plugin::{
    services::wire::{
        RegistryKey, RegistryKeyRequest, RegistryOpen, RegistryOpened, RegistryValue,
    },
    Value,
};
use parking_lot::Mutex;

use super::super::RunContext;
use super::{rpc, source_of, Handle};
use crate::core::{
    common::error::{ErrorCode, Failure},
    extensions::plugin::Result,
    preview::registry::{RegistryHive, RegistryLog, TypedData},
};

/// Largest hive (and transaction log) read.
const MAX_HIVE_BYTES: u64 = 512 * 1024 * 1024;

impl RunContext {
    pub(super) fn registry_open(&self, request: RegistryOpen) -> Result<Option<RegistryOpened>> {
        let Some(file) = self.service_file(&request.file)? else {
            return Ok(None);
        };
        let bytes = self.read_whole(&file, MAX_HIVE_BYTES)?;
        let mut logs = Vec::new();
        for suffix in [".LOG1", ".LOG2"] {
            if let Some(log) = self.sibling(&file, suffix)? {
                logs.push(RegistryLog {
                    name: log.info.name.clone(),
                    bytes: self.read_whole(&log, MAX_HIVE_BYTES)?,
                });
            }
        }
        let (hive, digest) = RegistryHive::open(bytes, logs)
            .map_err(|error| rpc("CORRUPT", format!("{}: {error:#}", file.info.name)))?;
        let handle = self.new_handle(Handle::Registry(Arc::new(Mutex::new(hive))));
        Ok(Some(RegistryOpened {
            handle,
            root: digest.root_name,
            source: source_of(&file),
        }))
    }

    pub(super) fn registry_key(&self, request: RegistryKeyRequest) -> Result<Option<RegistryKey>> {
        let Handle::Registry(hive) = self.handle(&request.handle)? else {
            return Err(rpc("INVALID_HANDLE", "the handle is not a registry hive"));
        };
        let key = match hive.lock().typed_key(&request.path) {
            Ok(key) => key,
            Err(error)
                if error
                    .chain()
                    .filter_map(|cause| cause.downcast_ref::<Failure>())
                    .any(|failure| failure.code() == ErrorCode::NotFound) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(rpc("CORRUPT", format!("{error:#}"))),
        };
        Ok(Some(RegistryKey {
            name: key.name,
            last_written: key.last_written,
            subkeys: key.subkeys,
            values: key
                .values
                .into_iter()
                .map(|value| RegistryValue {
                    name: value.name,
                    kind: value.type_name,
                    deleted: value.deleted,
                    data: match value.data {
                        TypedData::None => Value::Nil,
                        TypedData::Text(text) => Value::from(text),
                        TypedData::Strings(strings) => {
                            Value::Array(strings.into_iter().map(Value::from).collect())
                        }
                        TypedData::Signed(number) => Value::from(number),
                        TypedData::Unsigned(number) => Value::from(number),
                        TypedData::Binary(bytes) => Value::Binary(bytes),
                    },
                })
                .collect(),
        }))
    }
}
