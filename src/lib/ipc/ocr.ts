// OCR IPC for the native-format view. The backend's `ocr_scan` runs PP-OCRv6-tiny detection and
// recognition through oar-ocr, reusing ONNX Runtime with CUDA preferred and CPU fallback.
// Individual scans currently emit no progress events, but the backend TaskManager applies CPU and
// GPU resource limits.
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/**
 * One recognized text region. `points` holds the polygon vertices `[x, y]` in original image pixel
 * coordinates.
 */
export interface OcrRegion {
  text: string;
  confidence: number;
  points: [number, number][];
}

/**
 * Result of one OCR scan. `width` and `height` are the decoded source image dimensions used to
 * scale detection boxes.
 */
export interface OcrOutcome {
  regions: OcrRegion[];
  width: number;
  height: number;
  count: number;
}

/**
 * Recognize text in the selected image file node. The backend caches the OCR engine for fast
 * repeat scans.
 */
export function ocrScan(args: { imageId: ImageId; nodeId: NodeId; taskId?: string }): Promise<OcrOutcome> {
  return invokeCmd<OcrOutcome>('ocr_scan', args);
}
