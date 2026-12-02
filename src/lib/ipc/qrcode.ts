// QR code recognition IPC for the native-format view. The backend's `qr_scan` uses the OpenCV
// WeChat detector and brute-force scanning with image transforms. Progress arrives through
// `qr-scan-progress`. Cancel with `taskCancel({ taskId })`.
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/**
 * One recognized QR code. `points` contains its four `[x, y]` corners in source image pixels and
 * may be empty.
 */
export interface QrFinding {
  text: string;
  points: [number, number][];
  transform: string;
}

/**
 * Result of one scan. `width` and `height` are the decoded source image dimensions used to scale
 * detection boxes.
 */
export interface QrScanOutcome {
  codes: QrFinding[];
  width: number;
  height: number;
  attempts: number;
  cancelled: boolean;
  detector: string;
}

/** Payload of the `qr-scan-progress` event. Filter by `task_id`. */
export interface QrScanProgress {
  task_id: string;
  attempts: number;
  total: number;
  found: number;
}

/**
 * Scan the selected file node for QR codes. Progress arrives on `qr-scan-progress` and
 * cancellation uses `taskCancel({ taskId })` from `lib/ipc/fs`. The scan stops once it finds
 * `expectedCount` codes.
 */
export function qrScan(args: {
  imageId: ImageId;
  nodeId: NodeId;
  expectedCount: number;
  taskId: string;
}): Promise<QrScanOutcome> {
  return invokeCmd<QrScanOutcome>('qr_scan', args);
}
