//! Native-preview QR engine based on LoveLy-QRCode-Scanner. Try OpenCV decoding on combinations of
//! grayscale, contrast, brightness, Gaussian blur, scaling, inversion, and thresholding until the
//! expected count is reached or the search ends. This helps recover QR codes that are AI-stylized,
//! degraded, or partially obscured. Strong blur with kernels up to 25 can remove decorative texture
//! while preserving finder and alignment patterns, allowing the standard detector to decode some of
//! these images.
//!
//! Order the stages by expected success and cost. Detector cost grows with image area, and heavy
//! blur is most useful at small sizes.
//! 1. Try the original image with minimal changes to return quickly on clean codes.
//! 2. Downscale and apply strong Gaussian blur for stylized or degraded codes. Tiger-style samples
//!    first decoded in this stage.
//! 3. Try even smaller images for badly blurred small codes.
//! 4. Apply only cheap transforms at larger sizes.
//! 5. Try small images with inversion and strong exposure changes. This reduced the stylized-code
//!    benchmark from roughly 1,300 tries and tens of seconds to under a second.
//!
//! `qrcode` uses OpenCV's standard `objdetect::QRCodeDetector` from an ordinary OpenCV build.
//! `qrcode-wechat` also requires contrib for the WeChat detector. Either feature builds the OpenCV
//! Rust bindings and needs system OpenCV and LLVM. With both disabled, `scan` explains how to
//! enable support, and the default build has no OpenCV dependency.

use serde::Serialize;

/// One decoded QR code.
#[derive(Debug, Clone, Serialize)]
pub struct QrFinding {
    /// Decoded text.
    pub text: String,
    /// Four `[x, y]` corners in original-image pixels, adjusted for the detection scale so the
    /// frontend can draw an outline. The standard detector returns four corners. Some WeChat
    /// results have no corners and are shown as text only.
    pub points: Vec<[f32; 2]>,
    /// Description of the successful transform combination for reproduction, for example scale ×2,
    /// grayscale, threshold.
    pub transform: String,
}

/// Result of one scan.
#[derive(Debug, Clone, Serialize)]
pub struct QrScanOutcome {
    /// All decoded results after deduplication.
    pub codes: Vec<QrFinding>,
    /// Width and height of the original decoded image in pixels for aligning the SVG boxes to
    /// `<img>`.
    pub width: u32,
    pub height: u32,
    /// Number of transform combinations attempted.
    pub attempts: u32,
    /// Whether the user cancelled. Cancellation returns the codes found up to that point.
    pub cancelled: bool,
    /// Detector that ran, either `"wechat"` or `"standard"`.
    pub detector: String,
}

#[cfg(feature = "qrcode-wechat")]
pub use enabled::scan;

/// Stub with the same `scan` signature when `qrcode-wechat` is unavailable. This keeps feature
/// handling outside the command layer. The error explains how to enable support.
#[cfg(not(feature = "qrcode-wechat"))]
pub fn scan(
    _bytes: &[u8],
    _expected: u32,
    _on_progress: impl FnMut(u32, u32, u32),
    _is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<QrScanOutcome> {
    anyhow::bail!(
        "二维码识别未启用：请用 `just build-full`（或 `just dev-full`）构建，并预装带 contrib（wechat_qrcode）的 OpenCV + LLVM 后重试。"
    )
}

#[cfg(feature = "qrcode-wechat")]
mod enabled {
    use super::{QrFinding, QrScanOutcome};
    #[cfg(feature = "qrcode-wechat")]
    use crate::core::platform::resources::resource_path;
    use anyhow::Context;
    use opencv::core::{self, Mat, Point2f, Size, Vector};
    use opencv::prelude::*;
    #[cfg(feature = "qrcode-wechat")]
    use opencv::wechat_qrcode;
    use opencv::{imgcodecs, imgproc, objdetect};

    // ---- Cost-ordered transform stages with early exit ----
    /// Transform combinations grouped into stages. Try a few cheap, likely variants at the original
    /// size first. A small image with strong Gaussian blur gives a low-cost route for stylized or
    /// degraded QR codes. Use only light processing at larger sizes to avoid the high cost of
    /// strong blur.
    struct Stage {
        scales: &'static [f64],
        contrasts: &'static [f64],
        brightnesses: &'static [f64],
        blurs: &'static [i32],
        binarize: &'static [bool],
        invert: &'static [bool],
    }

    const STAGES: &[Stage] = &[
        // 1. Fast path for clean codes. Use the original size and minimal transforms, including
        //    inversion and thresholding, to cover ordinary and negative codes. Stop on a hit.
        Stage {
            scales: &[1.0],
            contrasts: &[1.0],
            brightnesses: &[0.0],
            blurs: &[0],
            binarize: &[false, true],
            invert: &[false, true],
        },
        // 2. Main path for stylized and degraded codes. Downscale to make each attempt cheap and
        //    apply strong blur to flatten decorative textures while preserving finder patterns. Try
        //    contrast 2 and blur 23 first. Tiger-style samples decoded on the first attempt in this
        //    stage.
        Stage {
            scales: &[0.5, 0.4, 0.6, 0.7],
            contrasts: &[2.0, 3.0, 1.0],
            brightnesses: &[0.0, -25.0],
            blurs: &[23, 25, 21, 19, 17, 15, 13, 11, 9, 7, 5, 3, 0],
            binarize: &[false, true],
            invert: &[false],
        },
        // 3. Try very small images at lower cost to pick up more blurred or smaller codes.
        Stage {
            scales: &[0.3, 0.25, 0.2],
            contrasts: &[2.0, 1.0, 3.0],
            brightnesses: &[0.0],
            blurs: &[0, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25],
            binarize: &[false, true],
            invert: &[false],
        },
        // 4. Use larger images and light processing for small or dense codes. Avoid the high cost
        //    of strong blur on a large image.
        Stage {
            scales: &[1.0, 1.3, 2.0],
            contrasts: &[1.0, 2.0, 3.0],
            brightnesses: &[0.0, -25.0, 25.0],
            blurs: &[0, 3, 5],
            binarize: &[false, true],
            invert: &[false],
        },
        // 5. Try small inverted images with strong exposure changes for negative, overexposed, or
        //    underexposed codes.
        Stage {
            scales: &[0.5, 0.3],
            contrasts: &[2.0, 1.0, 3.0],
            brightnesses: &[-75.0, -50.0, -25.0, 50.0, 75.0],
            blurs: &[0, 11, 23],
            binarize: &[false, true],
            invert: &[true],
        },
    ];

    /// Maximum center distance in pixels for two corner sets to represent the same QR code.
    const DUP_DIST: f32 = 50.0;

    /// Detector abstraction that tries WeChat when contrib is available and falls back to the
    /// standard `QRCodeDetector`.
    enum Detector {
        #[cfg(feature = "qrcode-wechat")]
        WeChat(wechat_qrcode::WeChatQRCode),
        Standard(objdetect::QRCodeDetector),
    }

    impl Detector {
        /// Detect and decode one transformed image. Return text and corners in the transformed
        /// image's coordinate system.
        fn detect(&mut self, img: &Mat) -> opencv::Result<Vec<(String, Vec<[f32; 2]>)>> {
            match self {
                #[cfg(feature = "qrcode-wechat")]
                Detector::WeChat(d) => {
                    let mut pts = Vector::<Mat>::new();
                    let texts = d.detect_and_decode(img, &mut pts)?;
                    let mut out = Vec::with_capacity(texts.len());
                    for i in 0..texts.len() {
                        let text = texts.get(i)?;
                        let corners = pts.get(i).ok().map(|m| corners_of(&m)).unwrap_or_default();
                        out.push((text, corners));
                    }
                    Ok(out)
                }
                Detector::Standard(d) => {
                    let mut texts = Vector::<String>::new();
                    let mut pts = Mat::default();
                    let mut straight = Vector::<Mat>::new();
                    let found =
                        d.detect_and_decode_multi(img, &mut texts, &mut pts, &mut straight)?;
                    if !found {
                        return Ok(Vec::new());
                    }
                    // The standard detector stores four corners per code in a single Mat, in
                    // detection order.
                    let flat = corners_of(&pts);
                    let mut out = Vec::with_capacity(texts.len());
                    for i in 0..texts.len() {
                        let text = texts.get(i)?;
                        let corners = flat
                            .get(i * 4..i * 4 + 4)
                            .map(<[[f32; 2]]>::to_vec)
                            .unwrap_or_default();
                        out.push((text, corners));
                    }
                    Ok(out)
                }
            }
        }
    }

    /// Read `[x, y]` points from a corner Mat in either `CV_32FC2` (Point2f) or `CV_32F` (N×2)
    /// layout.
    fn corners_of(m: &Mat) -> Vec<[f32; 2]> {
        if m.empty() {
            return Vec::new();
        }
        if let Ok(pts) = m.data_typed::<Point2f>() {
            return pts.iter().map(|p| [p.x, p.y]).collect();
        }
        if let Ok(flat) = m.data_typed::<f32>() {
            return flat.chunks_exact(2).map(|c| [c[0], c[1]]).collect();
        }
        Vec::new()
    }

    /// Scan image bytes for QR codes. Stop at `expected` matches. `on_progress` receives attempts,
    /// total combinations, and codes found. Poll `is_cancelled` for cooperative cancellation.
    pub fn scan(
        bytes: &[u8],
        expected: u32,
        mut on_progress: impl FnMut(u32, u32, u32),
        is_cancelled: impl Fn() -> bool,
    ) -> anyhow::Result<QrScanOutcome> {
        let buf = Vector::<u8>::from_slice(bytes);
        let base =
            imgcodecs::imdecode(&buf, imgcodecs::IMREAD_COLOR).context("opencv 解码图像失败")?;
        if base.empty() {
            anyhow::bail!("无法解码为图像（可能不是受支持的位图格式）");
        }
        let width = base.cols().max(0) as u32;
        let height = base.rows().max(0) as u32;

        let (mut detector, detector_name) = build_detector()?;

        // Plan stages by cost. Total attempts are the sum of each stage's Cartesian product, in the
        // order documented by STAGES.
        let total: u32 = STAGES
            .iter()
            .map(|s| {
                (s.scales.len()
                    * s.invert.len()
                    * s.binarize.len()
                    * s.contrasts.len()
                    * s.brightnesses.len()
                    * s.blurs.len()) as u32
            })
            .sum();
        let mut attempts = 0u32;
        let mut codes: Vec<QrFinding> = Vec::new();
        let mut cancelled = false;

        'sweep: for stage in STAGES {
            for &factor in stage.scales {
                let scaled = match resized(&base, factor) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                for &invert in stage.invert {
                    for &binarize in stage.binarize {
                        for &contrast in stage.contrasts {
                            for &brightness in stage.brightnesses {
                                for &blur in stage.blurs {
                                    if is_cancelled() {
                                        cancelled = true;
                                        break 'sweep;
                                    }
                                    attempts += 1;
                                    on_progress(attempts, total, codes.len() as u32);

                                    let adjusted = match adjust(
                                        &scaled, invert, binarize, contrast, brightness, blur,
                                    ) {
                                        Ok(m) => m,
                                        Err(_) => continue,
                                    };
                                    let hits = match detector.detect(&adjusted) {
                                        Ok(h) => h,
                                        Err(_) => continue,
                                    };
                                    for (text, corners) in hits {
                                        if text.is_empty() {
                                            continue;
                                        }
                                        // Map corners from the scaled image back to the original
                                        // pixel coordinates.
                                        let points: Vec<[f32; 2]> = corners
                                            .iter()
                                            .map(|p| [p[0] / factor as f32, p[1] / factor as f32])
                                            .collect();
                                        if is_duplicate(&codes, &text, &points) {
                                            continue;
                                        }
                                        codes.push(QrFinding {
                                            text,
                                            points,
                                            transform: describe(
                                                factor, invert, binarize, contrast, brightness,
                                                blur,
                                            ),
                                        });
                                        if codes.len() as u32 >= expected {
                                            break 'sweep;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(QrScanOutcome {
            codes,
            width,
            height,
            attempts,
            cancelled,
            detector: detector_name,
        })
    }

    /// Try the WeChat detector and bundled models under `qrcode-wechat` first. Otherwise, construct
    /// the standard detector.
    fn build_detector() -> anyhow::Result<(Detector, String)> {
        #[cfg(feature = "qrcode-wechat")]
        {
            match wechat_detector() {
                Ok(d) => return Ok((Detector::WeChat(d), "wechat".to_string())),
                Err(err) => {
                    tracing::warn!("WeChat 二维码检测器不可用，改用标准检测器：{err}");
                }
            }
        }
        let d = objdetect::QRCodeDetector::default().context("构造标准 QRCodeDetector 失败")?;
        Ok((Detector::Standard(d), "standard".to_string()))
    }

    /// Build the WeChat detector from the four external Caffe files in `resources/qrcode/`,
    /// resolved by [`resource_path`]. The detector takes paths on disk.
    #[cfg(feature = "qrcode-wechat")]
    fn wechat_detector() -> anyhow::Result<wechat_qrcode::WeChatQRCode> {
        let p = |rel: &str| -> anyhow::Result<String> {
            Ok(resource_path(rel)?.to_string_lossy().into_owned())
        };
        let detector = wechat_qrcode::WeChatQRCode::new(
            &p("qrcode/detect.prototxt")?,
            &p("qrcode/detect.caffemodel")?,
            &p("qrcode/sr.prototxt")?,
            &p("qrcode/sr.caffemodel")?,
        )
        .context("初始化 WeChat 检测器失败")?;
        Ok(detector)
    }

    /// Resample by the scale factor. Return the original when the factor is approximately one.
    fn resized(src: &Mat, factor: f64) -> opencv::Result<Mat> {
        if (factor - 1.0).abs() < f64::EPSILON {
            return src.try_clone();
        }
        let w = (src.cols() as f64 * factor).round() as i32;
        let h = (src.rows() as f64 * factor).round() as i32;
        if w < 1 || h < 1 {
            return src.try_clone();
        }
        let mut dst = Mat::default();
        imgproc::resize(
            src,
            &mut dst,
            Size::new(w, h),
            0.0,
            0.0,
            imgproc::INTER_LINEAR,
        )?;
        Ok(dst)
    }

    /// Invert, convert to grayscale, threshold, adjust contrast/brightness, and blur in that order.
    /// Always convert to grayscale. Thresholding needs a single channel.
    fn adjust(
        src: &Mat,
        invert: bool,
        binarize: bool,
        contrast: f64,
        brightness: f64,
        blur: i32,
    ) -> opencv::Result<Mat> {
        let mut work = src.try_clone()?;
        if invert {
            let mut dst = Mat::default();
            core::bitwise_not_def(&work, &mut dst)?;
            work = dst;
        }
        // Convert to grayscale.
        {
            let mut dst = Mat::default();
            imgproc::cvt_color_def(&work, &mut dst, imgproc::COLOR_BGR2GRAY)?;
            work = dst;
        }
        if binarize && work.channels() == 1 {
            let mut dst = Mat::default();
            imgproc::threshold(
                &work,
                &mut dst,
                128.0,
                255.0,
                imgproc::THRESH_BINARY | imgproc::THRESH_OTSU,
            )?;
            work = dst;
        }
        if (contrast - 1.0).abs() > f64::EPSILON || brightness != 0.0 {
            let mut dst = Mat::default();
            core::convert_scale_abs(&work, &mut dst, contrast, brightness)?;
            work = dst;
        }
        if blur > 0 {
            let k = if blur % 2 == 0 { blur + 1 } else { blur };
            let mut dst = Mat::default();
            imgproc::gaussian_blur_def(&work, &mut dst, Size::new(k, k), 0.0)?;
            work = dst;
        }
        Ok(work)
    }

    /// Multiple transforms can decode the same code. Deduplicate matching text when centers are
    /// close. If either detection lacks corners, deduplicate by text alone.
    fn is_duplicate(found: &[QrFinding], text: &str, points: &[[f32; 2]]) -> bool {
        for f in found {
            if f.text != text {
                continue;
            }
            if points.is_empty() || f.points.is_empty() {
                return true;
            }
            let (cx, cy) = centroid(points);
            let (fx, fy) = centroid(&f.points);
            if ((cx - fx).powi(2) + (cy - fy).powi(2)).sqrt() < DUP_DIST {
                return true;
            }
        }
        false
    }

    fn centroid(points: &[[f32; 2]]) -> (f32, f32) {
        let n = points.len().max(1) as f32;
        let (sx, sy) = points
            .iter()
            .fold((0.0f32, 0.0f32), |(ax, ay), p| (ax + p[0], ay + p[1]));
        (sx / n, sy / n)
    }

    fn describe(
        factor: f64,
        invert: bool,
        binarize: bool,
        contrast: f64,
        brightness: f64,
        blur: i32,
    ) -> String {
        let mut parts = vec![format!("缩放×{factor}")];
        if invert {
            parts.push("反色".to_string());
        }
        parts.push("灰度".to_string());
        if binarize {
            parts.push("二值化".to_string());
        }
        if (contrast - 1.0).abs() > f64::EPSILON {
            parts.push(format!("对比度×{contrast}"));
        }
        if brightness != 0.0 {
            parts.push(format!("亮度{brightness:+}"));
        }
        if blur > 0 {
            parts.push(format!("模糊{blur}"));
        }
        parts.join(" · ")
    }
}
