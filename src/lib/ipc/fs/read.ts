import { invokeCmd } from '../client';
import type { ImageId, NodeId } from '../ids';



/** Read up to `maxBytes` of a file (backend hard-caps at 2 MiB) as raw bytes.
 *  Returns an `ArrayBuffer` (Tauri raw IPC response) — wrap with `new Uint8Array(buf)`.
 *  Feeds the detail panel's hex view, and its text / code / Markdown views after
 *  decoding with the label from `fsPreviewTextEncoding`. */
export function fsPreview(args: { imageId: ImageId; nodeId: NodeId; maxBytes: number }): Promise<ArrayBuffer> {
  return invokeCmd<ArrayBuffer>('fs_preview', args);
}

/** Read a whole file as raw bytes. The backend rejects files over 16 MiB even
 *  if a caller skips its frontend size guard. */
export function fsRead(args: { imageId: ImageId; nodeId: NodeId }): Promise<ArrayBuffer> {
  return invokeCmd<ArrayBuffer>('fs_read', args);
}

/** Whole-file read for the Flyfish File Viewer rich preview path, with a much
 *  higher cap than `fsRead` (backend `fs_read_large`, 16 MiB). Larger files
 *  take the `fsMediaTemp` asset-protocol path instead. */
export function fsReadLarge(args: { imageId: ImageId; nodeId: NodeId; taskId: string }): Promise<ArrayBuffer> {
  return invokeCmd<ArrayBuffer>('fs_read_large', args);
}

/** Read one logical file range as raw bytes. The backend hard-caps each call at
 *  16 MiB and rejects offset + length overflow. */
export function fsReadRange(args: {
  imageId: ImageId;
  nodeId: NodeId;
  offset: number;
  length: number;
}): Promise<ArrayBuffer> {
  return invokeCmd<ArrayBuffer>('fs_read_range', args);
}

/**
 * Text preview detected with chardetng and decoded with encoding_rs on the backend
 * (`core::text_decode::DecodedText`). Native-format views for text, code, Markdown, and structured
 * formats render `text` directly, avoiding garbled output from treating GBK, GB18030, Big5,
 * Shift-JIS, or other non-UTF-8 text as UTF-8.
 */
export interface DecodedText {
  /** Text decoded to UTF-8 using the detected encoding, ready for the frontend to render. */
  text: string;
  /**
   * The WHATWG canonical name for the encoding actually used, such as `"UTF-8"`, `"GBK"`,
   * `"Big5"`, or `"Shift_JIS"`.
   */
  encoding: string;
  /**
   * The file starts with a BOM that explicitly declares the encoding. The UI labels this as
   * BOM-declared rather than statistically detected.
   */
  from_bom: boolean;
  /**
   * Decoding replaced unmappable bytes with U+FFFD. This may indicate that the encoding was
   * misidentified or the input is binary.
   */
  had_errors: boolean;
  /** Starting byte offset of this chunk within the file. */
  offset?: number;
  /**
   * Starting offset of the next chunk, aligned to a character boundary so any partial character
   * can be decoded in the next chunk. Null at EOF.
   */
  next_offset?: number | null;
}

/**
 * Read and decode file text using automatic detection with chardetng and encoding_rs. The caller
 * supplies `maxBytes` and the backend caps it at 2 MiB. The hex view uses raw `fsPreview` bytes
 * and text views use this result. Both pass `PREVIEW_CAP` to cover the same prefix. A WHATWG
 * `encoding` label skips detection. An `offset` reads a chunk from inside the file. If no encoding
 * is provided, detection uses the start of the file.
 */
export function fsPreviewText(args: {
  imageId: ImageId;
  nodeId: NodeId;
  maxBytes: number;
  offset?: number;
  encoding?: string;
}): Promise<DecodedText> {
  return invokeCmd<DecodedText>('fs_preview_text', args);
}

/**
 * Encoding detection result for the first chunk of `fsPreviewText`, without decoded text
 * (`core::text_decode::TextEncodingGuess`).
 */
export interface TextEncodingGuess {
  /** Canonical WHATWG name, usable directly as a `TextDecoder` label. */
  encoding: string;
  from_bom: boolean;
  had_errors: boolean;
  /**
   * More data follows these bytes. Exclude a trailing partial character from the text by passing
   * `stream: true` to `TextDecoder`.
   */
  continues: boolean;
}

/**
 * Detect the encoding of the same prefix used by `fsPreview`, using the first-chunk detection
 * logic from `fsPreviewText`. Return only the encoding result. encoding_rs and `TextDecoder`
 * implement the same WHATWG Encoding Standard, so the frontend can decode its existing bytes with
 * `encoding` to get the same text. Pass the same `maxBytes` (`PREVIEW_CAP`) to both commands.
 */
export function fsPreviewTextEncoding(args: { imageId: ImageId; nodeId: NodeId; maxBytes: number }): Promise<TextEncodingGuess> {
  return invokeCmd<TextEncodingGuess>('fs_preview_text_encoding', args);
}
