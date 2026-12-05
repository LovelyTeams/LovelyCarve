//! `plist@1`: an XML or binary property list as one value tree.

use lovelycarve_plugin::{
    plist,
    services::wire::{PlistDocument, PlistRead},
};

use super::super::RunContext;
use super::{rpc, source_of};
use crate::core::extensions::plugin::Result;

/// Largest property list read.
const MAX_PLIST_BYTES: u64 = 64 * 1024 * 1024;

impl RunContext {
    pub(super) fn plist_read(&self, request: PlistRead) -> Result<Option<PlistDocument>> {
        let Some(file) = self.service_file(&request.file)? else {
            return Ok(None);
        };
        let bytes = self.read_whole(&file, MAX_PLIST_BYTES)?;
        let value = plist::parse(&bytes)
            .map_err(|error| rpc("CORRUPT", format!("{}: {}", file.info.name, error.message)))?;
        Ok(Some(PlistDocument {
            value,
            format: if bytes.starts_with(b"bplist") {
                "binary"
            } else {
                "xml"
            }
            .to_owned(),
            source: source_of(&file),
        }))
    }
}
