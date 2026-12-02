// IPC for structured reports on .gguf files in the native-format view. GGUF is the llama.cpp/ggml
// model weights container. Types mirror the snake_case serialized output of
// `src-tauri/src/core/gguf.rs`.
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

/** Distribution entry grouped by ggml tensor type. */
export interface GgufTypeCount {
  type_name: string;
  count: number;
  parameters: number;
}

/**
 * A metadata key-value pair. For arrays, `value` is an empty string. See `array_len` and
 * `array_preview`.
 */
export interface GgufMetaEntry {
  key: string;
  /**
   * Readable value type, such as `string`, `u32`, or `f32` for scalars, and `string[]` or `f32[]`
   * for arrays.
   */
  type_name: string;
  value: string;
  /** A non-null value identifies an array and gives its element count. */
  array_len: number | null;
  /** Display strings for the first array elements, capped by the backend. */
  array_preview: string[] | null;
}

/** Metadata for one tensor, excluding its weight data. */
export interface GgufTensorEntry {
  name: string;
  /** ggml type name, such as `BF16` or `Q4_K`. Unrecognized types are `"Unknown(id)"`. */
  type_name: string;
  dimensions: number[];
  /** Element count, calculated as the product of the dimensions. */
  parameters: number;
  /** Offset relative to the start of the tensor data area. */
  offset: number;
}

export interface GgufReport {
  version: number;
  /**
   * Total tensor count declared in the header. It can exceed `tensors.length`. See
   * `tensors_truncated`.
   */
  tensor_count: number;
  metadata_kv_count: number;
  file_size: number;
  /** Tensor data alignment, from `general.alignment` or 32 by default. */
  alignment: number;
  /**
   * Start of the tensor data area, calculated by rounding the end of tensor metadata up to the
   * alignment.
   */
  tensor_data_offset: number;
  /** Sum of all tensor element counts, which is the model's parameter count. */
  total_parameters: number;
  architecture: string | null;
  name: string | null;
  /** `general.file_type`, the quantization scheme ID. */
  file_type: number | null;
  /** Readable quantization name for `file_type`, such as `Q4_K_M` or `BF16`. */
  quantization: string | null;
  tensor_types: GgufTypeCount[];
  metadata: GgufMetaEntry[];
  tensors: GgufTensorEntry[];
  /** Whether the tensor detail list hit its cap and was truncated. */
  tensors_truncated: boolean;
  parse_warnings: string[];
}

/**
 * Parse the GGUF structure of a file within the image. Non-GGUF files reject with an error message
 * suitable for display.
 */
export function fsGgufPreview(args: { imageId: ImageId; nodeId: NodeId }): Promise<GgufReport> {
  return invokeCmd<GgufReport>('fs_gguf_preview', args);
}
