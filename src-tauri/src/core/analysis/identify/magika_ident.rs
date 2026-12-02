//! Identify file types with Google Magika's standard_v3_3 model and local ONNX inference.
//!
//! Run inference in `lovelycarve_inference` through
//! [`crate::core::platform::components::inference`], so the main executable does not link ONNX
//! Runtime. The model needs one `block_size` (4 KiB) window from each end of the file. Use
//! `stream_file_chunks` to retain just those windows as the file streams through. Memory stays
//! bounded at any file size, and the tail window reaches the real file end.

use std::sync::Arc;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::core::common::error::Failure;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree;
use crate::core::platform::components::inference::{self, SAMPLE_WINDOW};

/// Serialize a single file's identification result to the frontend. `Deserialize` reads the same
/// result back from the evidence item's `facts.db` via `core::casework::facts_store`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypeIdentReport {
    /// Magika type label, for example `pdf`, `elf`, or `python`.
    pub label: String,
    pub mime_type: String,
    /// Broad category such as document, executable, code, or archive.
    pub group: String,
    pub description: String,
    pub extensions: Vec<String>,
    pub is_text: bool,
    /// Confidence between 0 and 1. Direct rules report 1.
    pub score: f32,
    /// True for model inference. False for a direct rule such as the empty-file or short-file
    /// text/unknown fallback.
    pub inferred: bool,
    pub file_len: u64,
}

/// Identify the content type of one file in evidence. The caller runs disk reads in
/// `spawn_blocking`. Poll `cancel` between chunks and stop reading when cancelled.
pub fn identify_file(
    image: &Arc<EvidenceSession>,
    node_id: &str,
    cancel: &CancellationToken,
) -> anyhow::Result<TypeIdentReport> {
    let mut head: Vec<u8> = Vec::with_capacity(SAMPLE_WINDOW);
    let mut tail: Vec<u8> = Vec::with_capacity(2 * SAMPLE_WINDOW);
    let len = fs_tree::stream_file_chunks(image, node_id, 1024 * 1024, |chunk| {
        anyhow::ensure!(!cancel.is_cancelled(), Failure::cancelled("类型识别已取消"));
        if head.len() < SAMPLE_WINDOW {
            let take = (SAMPLE_WINDOW - head.len()).min(chunk.len());
            head.extend_from_slice(&chunk[..take]);
        }
        tail.extend_from_slice(chunk);
        if tail.len() > SAMPLE_WINDOW {
            tail.drain(..tail.len() - SAMPLE_WINDOW);
        }
        Ok(())
    })
    .context("读取文件内容失败")?;

    let content_type = inference::identify(&head, &tail, len)?;
    Ok(TypeIdentReport {
        label: content_type.label,
        mime_type: content_type.mime_type,
        group: content_type.group,
        description: content_type.description,
        extensions: content_type.extensions,
        is_text: content_type.is_text,
        score: content_type.score,
        inferred: content_type.inferred,
        file_len: len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::common::error::{code_of, ErrorCode};

    #[test]
    fn a_cancelled_identification_stops_before_inference() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("hello.txt"), b"plain text sample").unwrap();
        let image = Arc::new(EvidenceSession::open(directory.path()).unwrap());
        let cancel = CancellationToken::new();
        cancel.cancel();

        let error = identify_file(&image, "folder:68656c6c6f2e747874", &cancel).unwrap_err();

        assert_eq!(code_of(&error), Some(ErrorCode::Cancelled));
    }
}
