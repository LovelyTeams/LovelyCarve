//! Native-preview OCR uses PP-OCRv6-tiny detection and recognition through oar-ocr in
//! `lovelycarve_inference`. See [`crate::core::platform::components::inference`]. It shares the
//! component's ONNX Runtime with Magika. Resolve the three external model files in `resources/ocr/`
//! next to the executable or in the repository using [`resource_path`] and pass their paths to the
//! component.
//!
//! The component's build features control OCR availability and use of CUDA or CPU. Full builds
//! prefer CUDA with CPU fallback. [`ensure_available`] and [`recognize`] explain how to enable OCR
//! when the component lacks it.

use anyhow::bail;
use lovelycarve_component_abi::inference::RecognizeParams;

use crate::core::platform::components::inference;
use crate::core::platform::resources::resource_path;

pub use lovelycarve_component_abi::inference::{OcrOutcome, OcrRegion};

/// Load the component and confirm OCR support before registering the task. Its execution provider
/// determines whether the task needs a CPU or GPU slot.
pub fn ensure_available() -> anyhow::Result<()> {
    if inference::load()?.capabilities().ocr.is_none() {
        bail!(
            "文字识别（OCR）未启用：请用 `just build-full`（或 `just dev-full`）构建；\
             完整构建启用 OCR，无可用 CUDA 时回退 CPU。"
        );
    }
    Ok(())
}

/// Run OCR on image bytes. Region points use original-image pixels.
pub fn recognize(bytes: &[u8]) -> anyhow::Result<OcrOutcome> {
    ensure_available()?;
    let models = RecognizeParams {
        detection_model: resource_path("ocr/pp-ocrv6_tiny_det.onnx")?,
        recognition_model: resource_path("ocr/pp-ocrv6_tiny_rec.onnx")?,
        dictionary: resource_path("ocr/ppocrv6_tiny_dict.txt")?,
    };
    inference::recognize(bytes, &models)
}
