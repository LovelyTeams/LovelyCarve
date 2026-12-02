//! Parse GGUF, the llama.cpp and ggml model container, for the native structured preview.
//!
//! Use byteorder to read the header, metadata key-value pairs, and tensor descriptors at the start
//! of the file. Skip the tensor weights, which take gigabytes even when a 7B model's header is only
//! a few hundred KiB. Support GGUF v2 and v3 because their header layouts agree. Reject obsolete v1
//! with its u32 counts and lengths.
//!
//! Report unknown quantization IDs as `Unknown(id)` in `parse_warnings` and keep other fields.
//! Return `Err` for non-GGUF input, unsupported versions, or broken or truncated headers. Treat
//! every count and length as untrusted. Grow vectors as needed instead of allocating from a
//! declared count. For large arrays such as vocabularies, retain only an initial preview and skip
//! the rest without allocating.

use std::io::{Cursor, Read};

use anyhow::{bail, Result};
use byteorder::{LittleEndian, ReadBytesExt};
use serde::Serialize;

use crate::core::common::error::Failure;

/// Magic bytes `GGUF` read as a little-endian u32.
const GGUF_MAGIC: u32 = 0x4655_4747;

// ── GGUF metadata value tags stored as u32 ──
const VT_UINT8: u32 = 0;
const VT_INT8: u32 = 1;
const VT_UINT16: u32 = 2;
const VT_INT16: u32 = 3;
const VT_UINT32: u32 = 4;
const VT_INT32: u32 = 5;
const VT_FLOAT32: u32 = 6;
const VT_BOOL: u32 = 7;
const VT_STRING: u32 = 8;
const VT_ARRAY: u32 = 9;
const VT_UINT64: u32 = 10;
const VT_INT64: u32 = 11;
const VT_FLOAT64: u32 = 12;

/// Keep only a prefix of large array values in the preview. Tokenizer vocabularies and merges can
/// contain hundreds of thousands of entries.
const MAX_ARRAY_PREVIEW: usize = 16;
/// Cap displayed tensor rows. `total_parameters` and `tensor_types` still summarize every tensor,
/// including those omitted from the preview.
const MAX_TENSORS: usize = 2048;
/// Cap one GGUF string to prevent huge allocations from a corrupt length field. Normal keys,
/// values, and tensor names are much smaller.
const MAX_STRING_LEN: u64 = 64 * 1024 * 1024;
/// Allow up to eight tensor dimensions as headroom over ggml's usual four, while bounding corrupt
/// n_dims values.
const MAX_DIMS: u32 = 8;
/// Default tensor-data alignment when metadata omits `general.alignment`, which GGUF defines as 32.
const DEFAULT_ALIGNMENT: u64 = 32;

#[derive(Debug, Serialize)]
pub struct GgufReport {
    pub version: u32,
    /// Tensor count declared in the header. It may exceed `tensors.len()` when `tensors_truncated`
    /// is true.
    pub tensor_count: u64,
    pub metadata_kv_count: u64,
    pub file_size: u64,
    /// Tensor-data alignment from `general.alignment`, or 32 by default.
    pub alignment: u64,
    /// Start of tensor data, aligned up from the end of the tensor descriptors.
    pub tensor_data_offset: u64,
    /// Total elements across tensors, obtained by summing each tensor's dimension product. This is
    /// the model parameter count.
    pub total_parameters: u64,
    /// `general.architecture`, such as `llama`, `qwen2`, or `hunyuan-dense`.
    pub architecture: Option<String>,
    /// `general.name`。
    pub name: Option<String>,
    /// `general.file_type`, the quantization scheme ID.
    pub file_type: Option<u32>,
    /// Display name for `file_type`, such as `Q4_K_M` or `BF16`.
    pub quantization: Option<String>,
    /// Distribution by ggml tensor type across every tensor.
    pub tensor_types: Vec<TypeCount>,
    /// All metadata key-value pairs. Scalars have `value`. Arrays have `array_len` and a prefix
    /// preview.
    pub metadata: Vec<MetaEntry>,
    /// Tensor details, capped at `MAX_TENSORS` entries.
    pub tensors: Vec<TensorEntry>,
    /// Whether the detail list hit the tensor cap.
    pub tensors_truncated: bool,
    pub parse_warnings: Vec<String>,
}

/// One entry in the distribution by ggml tensor type.
#[derive(Debug, Serialize)]
pub struct TypeCount {
    pub type_name: String,
    pub count: u64,
    pub parameters: u64,
}

/// One metadata key-value pair.
#[derive(Debug, Serialize)]
pub struct MetaEntry {
    pub key: String,
    /// Readable value type such as `string`, `u32`, `f32`, `string[]`, or `f32[]`.
    pub type_name: String,
    /// Formatted scalar value. For arrays this is empty; use `array_len` and `array_preview`.
    pub value: String,
    /// `Some(n)` means this metadata value is an array of n elements.
    pub array_len: Option<u64>,
    /// Formatted first `MAX_ARRAY_PREVIEW` elements of the array.
    pub array_preview: Option<Vec<String>>,
}

/// One tensor descriptor, without the weight bytes.
#[derive(Debug, Serialize)]
pub struct TensorEntry {
    pub name: String,
    /// ggml type name, such as `BF16` or `Q4_K`. Unknown IDs use `Unknown(id)`.
    pub type_name: String,
    pub dimensions: Vec<u64>,
    /// Element count, computed as the product of the dimensions.
    pub parameters: u64,
    /// Offset relative to the start of tensor data.
    pub offset: u64,
}

/// Read the GGUF header region. `data` holds an available prefix, possibly truncated by the read
/// limit, and `file_size` is the actual length for validation and display.
pub fn parse(data: &[u8], file_size: u64) -> Result<GgufReport> {
    let mut cur = Cursor::new(data);

    let magic = cur
        .read_u32::<LittleEndian>()
        .map_err(|_| anyhow::anyhow!("文件过短，不是 GGUF 文件"))?;
    if magic != GGUF_MAGIC {
        bail!("不是 GGUF 文件（magic = 0x{magic:08X}）");
    }

    let version = cur.read_u32::<LittleEndian>()?;
    if version != 2 && version != 3 {
        bail!(Failure::unsupported(format!(
            "不支持的 GGUF 版本 v{version}（当前仅支持 v2 / v3）"
        )));
    }

    let tensor_count = cur.read_u64::<LittleEndian>()?;
    let metadata_kv_count = cur.read_u64::<LittleEndian>()?;

    let mut warnings: Vec<String> = Vec::new();

    // ── Metadata key-value pairs ──
    // Treat counts as untrusted and grow storage only as entries are read. If a value fails to
    // parse, return an error. After losing the current position, the remaining metadata and tensor
    // descriptors cannot be read reliably.
    let mut metadata: Vec<MetaEntry> = Vec::new();
    for i in 0..metadata_kv_count {
        match parse_metadata_kv(&mut cur) {
            Ok(entry) => metadata.push(entry),
            Err(e) => bail!(Failure::corrupt(format!(
                "解析第 {} 个元数据项失败（文件损坏或头区超出读取上限）：{e}",
                i + 1
            ))),
        }
    }

    // ── Tensor descriptors ──
    // Summarize every tensor and retain the first MAX_TENSORS detail entries.
    let mut tensors: Vec<TensorEntry> = Vec::new();
    let mut total_parameters: u64 = 0;
    let mut type_acc: Vec<TypeCount> = Vec::new();
    let mut unknown_types: Vec<u32> = Vec::new();
    let mut tensors_truncated = false;

    for i in 0..tensor_count {
        let t = match parse_tensor_info(&mut cur, &mut unknown_types) {
            Ok(t) => t,
            Err(e) => bail!(Failure::corrupt(format!(
                "解析第 {} 个张量信息失败（文件损坏或头区超出读取上限）：{e}",
                i + 1
            ))),
        };
        total_parameters = total_parameters.saturating_add(t.parameters);
        match type_acc.iter_mut().find(|tc| tc.type_name == t.type_name) {
            Some(tc) => {
                tc.count += 1;
                tc.parameters = tc.parameters.saturating_add(t.parameters);
            }
            None => type_acc.push(TypeCount {
                type_name: t.type_name.clone(),
                count: 1,
                parameters: t.parameters,
            }),
        }
        if tensors.len() < MAX_TENSORS {
            tensors.push(t);
        } else {
            tensors_truncated = true;
        }
    }

    // ── Derived fields and summaries ──
    let alignment = numeric_meta(&metadata, "general.alignment")
        .filter(|&a| a > 0)
        .unwrap_or(DEFAULT_ALIGNMENT);
    let info_end = cur.position();
    let tensor_data_offset = info_end.div_ceil(alignment).saturating_mul(alignment);

    let architecture = string_meta(&metadata, "general.architecture");
    let name = string_meta(&metadata, "general.name");
    let file_type =
        numeric_meta(&metadata, "general.file_type").and_then(|v| u32::try_from(v).ok());
    let quantization = file_type.map(|ft| file_type_name(ft).to_string());

    for id in unknown_types {
        warnings.push(format!("张量含未识别的 ggml 类型 id={id}，按 Unknown 显示"));
    }
    if file_size > 0 && tensor_data_offset > file_size {
        warnings.push(format!(
            "张量数据起点 {tensor_data_offset} 超过文件实际大小 {file_size}，文件可能被截断"
        ));
    }

    Ok(GgufReport {
        version,
        tensor_count,
        metadata_kv_count,
        file_size,
        alignment,
        tensor_data_offset,
        total_parameters,
        architecture,
        name,
        file_type,
        quantization,
        tensor_types: type_acc,
        metadata,
        tensors,
        tensors_truncated,
        parse_warnings: warnings,
    })
}

// ── Metadata parsing ──

fn parse_metadata_kv(cur: &mut Cursor<&[u8]>) -> Result<MetaEntry> {
    let key = read_string(cur)?;
    let vtype = cur.read_u32::<LittleEndian>()?;

    if vtype == VT_ARRAY {
        let elem_type = cur.read_u32::<LittleEndian>()?;
        if elem_type == VT_ARRAY {
            bail!(Failure::unsupported("GGUF 不支持嵌套数组"));
        }
        let count = cur.read_u64::<LittleEndian>()?;
        // Keep only the first MAX_ARRAY_PREVIEW elements and skip the remainder without allocating.
        // Vocabulary arrays can have hundreds of thousands of entries.
        let mut preview: Vec<String> = Vec::new();
        for i in 0..count {
            if (i as usize) < MAX_ARRAY_PREVIEW {
                preview.push(read_scalar_display(cur, elem_type)?);
            } else {
                skip_scalar(cur, elem_type)?;
            }
        }
        return Ok(MetaEntry {
            key,
            type_name: format!("{}[]", value_type_name(elem_type)),
            value: String::new(),
            array_len: Some(count),
            array_preview: Some(preview),
        });
    }

    let value = read_scalar_display(cur, vtype)?;
    Ok(MetaEntry {
        key,
        type_name: value_type_name(vtype).to_string(),
        value,
        array_len: None,
        array_preview: None,
    })
}

/// Read and format one scalar value. GGUF array elements are scalars or strings because the format
/// prohibits nested arrays. Format floats with their native `Display` for the shortest round-trip
/// representation.
fn read_scalar_display(cur: &mut Cursor<&[u8]>, vtype: u32) -> Result<String> {
    Ok(match vtype {
        VT_UINT8 => cur.read_u8()?.to_string(),
        VT_INT8 => cur.read_i8()?.to_string(),
        VT_UINT16 => cur.read_u16::<LittleEndian>()?.to_string(),
        VT_INT16 => cur.read_i16::<LittleEndian>()?.to_string(),
        VT_UINT32 => cur.read_u32::<LittleEndian>()?.to_string(),
        VT_INT32 => cur.read_i32::<LittleEndian>()?.to_string(),
        VT_FLOAT32 => cur.read_f32::<LittleEndian>()?.to_string(),
        VT_BOOL => (cur.read_u8()? != 0).to_string(),
        VT_STRING => read_string(cur)?,
        VT_UINT64 => cur.read_u64::<LittleEndian>()?.to_string(),
        VT_INT64 => cur.read_i64::<LittleEndian>()?.to_string(),
        VT_FLOAT64 => cur.read_f64::<LittleEndian>()?.to_string(),
        VT_ARRAY => bail!(Failure::unsupported("GGUF 不支持嵌套数组")),
        other => bail!("未知的 GGUF 值类型：{other}"),
    })
}

/// Skip one scalar without allocating. Used for elements after the array preview window.
fn skip_scalar(cur: &mut Cursor<&[u8]>, vtype: u32) -> Result<()> {
    match scalar_size(vtype) {
        Some(n) => advance(cur, n),
        None if vtype == VT_STRING => {
            let len = cur.read_u64::<LittleEndian>()?;
            if len > MAX_STRING_LEN {
                bail!("GGUF 字符串长度异常：{len}");
            }
            advance(cur, len)
        }
        None => bail!(Failure::corrupt(format!("数组元素类型非法：{vtype}"))),
    }
}

/// Fixed width in bytes of a scalar type, or None for strings, arrays, and unknown types.
fn scalar_size(vtype: u32) -> Option<u64> {
    match vtype {
        VT_UINT8 | VT_INT8 | VT_BOOL => Some(1),
        VT_UINT16 | VT_INT16 => Some(2),
        VT_UINT32 | VT_INT32 | VT_FLOAT32 => Some(4),
        VT_UINT64 | VT_INT64 | VT_FLOAT64 => Some(8),
        _ => None,
    }
}

/// Move the cursor forward `n` bytes. Return an error if the range is out of bounds without reading
/// it.
fn advance(cur: &mut Cursor<&[u8]>, n: u64) -> Result<()> {
    let new = cur.position().saturating_add(n);
    if new > cur.get_ref().len() as u64 {
        bail!(Failure::corrupt("读取越界（文件被截断或头区超出读取上限）"));
    }
    cur.set_position(new);
    Ok(())
}

/// Read a u64 byte length followed by UTF-8 bytes. The length governs the field, and there is no
/// NUL terminator. Replace invalid UTF-8 so readable portions remain available for forensic
/// inspection.
fn read_string(cur: &mut Cursor<&[u8]>) -> Result<String> {
    let len = cur.read_u64::<LittleEndian>()?;
    if len > MAX_STRING_LEN {
        bail!("GGUF 字符串长度异常：{len}");
    }
    let mut buf = vec![0u8; len as usize];
    cur.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy_owned(buf))
}

// ── Tensor descriptor parsing ──

fn parse_tensor_info(cur: &mut Cursor<&[u8]>, unknown_types: &mut Vec<u32>) -> Result<TensorEntry> {
    let name = read_string(cur)?;

    let n_dims = cur.read_u32::<LittleEndian>()?;
    if n_dims > MAX_DIMS {
        bail!("张量维度数异常：{n_dims}");
    }
    let mut dimensions = Vec::with_capacity(n_dims as usize);
    for _ in 0..n_dims {
        dimensions.push(cur.read_u64::<LittleEndian>()?);
    }

    let type_id = cur.read_u32::<LittleEndian>()?;
    let type_name = match ggml_type_name(type_id) {
        Some(s) => s.to_string(),
        None => {
            if !unknown_types.contains(&type_id) {
                unknown_types.push(type_id);
            }
            format!("Unknown({type_id})")
        }
    };

    let offset = cur.read_u64::<LittleEndian>()?;
    let parameters = dimensions
        .iter()
        .copied()
        .fold(1u64, |acc, d| acc.saturating_mul(d));

    Ok(TensorEntry {
        name,
        type_name,
        dimensions,
        parameters,
        offset,
    })
}

// ── Metadata lookup helpers ──

/// Get a string-valued metadata scalar.
fn string_meta(meta: &[MetaEntry], key: &str) -> Option<String> {
    meta.iter()
        .find(|m| m.key == key && m.array_len.is_none() && m.type_name == "string")
        .map(|m| m.value.clone())
}

/// Read an integer metadata scalar by parsing its formatted value as u64.
fn numeric_meta(meta: &[MetaEntry], key: &str) -> Option<u64> {
    meta.iter()
        .find(|m| m.key == key && m.array_len.is_none())
        .and_then(|m| m.value.parse::<u64>().ok())
}

// ── Type name mappings ──

fn value_type_name(vtype: u32) -> &'static str {
    match vtype {
        VT_UINT8 => "u8",
        VT_INT8 => "i8",
        VT_UINT16 => "u16",
        VT_INT16 => "i16",
        VT_UINT32 => "u32",
        VT_INT32 => "i32",
        VT_FLOAT32 => "f32",
        VT_BOOL => "bool",
        VT_STRING => "string",
        VT_ARRAY => "array",
        VT_UINT64 => "u64",
        VT_INT64 => "i64",
        VT_FLOAT64 => "f64",
        _ => "unknown",
    }
}

/// Resolve the ggml tensor type enum to a name. Return None for unknown IDs, displayed as
/// `Unknown(id)`.
fn ggml_type_name(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        6 => "Q5_0",
        7 => "Q5_1",
        8 => "Q8_0",
        9 => "Q8_1",
        10 => "Q2_K",
        11 => "Q3_K",
        12 => "Q4_K",
        13 => "Q5_K",
        14 => "Q6_K",
        15 => "Q8_K",
        16 => "IQ2_XXS",
        17 => "IQ2_XS",
        18 => "IQ3_XXS",
        19 => "IQ1_S",
        20 => "IQ4_NL",
        21 => "IQ3_S",
        22 => "IQ2_S",
        23 => "IQ4_XS",
        24 => "I8",
        25 => "I16",
        26 => "I32",
        27 => "I64",
        28 => "F64",
        29 => "IQ1_M",
        30 => "BF16",
        // IDs 31, 32, and 33 were Q4_0_4_4, Q4_0_4_8, and Q4_0_8_8. These runtime repacking types
        // no longer appear in files.
        34 => "TQ1_0",
        35 => "TQ2_0",
        39 => "MXFP4",
        _ => return None,
    })
}

/// Map `general.file_type` to a quantization name using llama.cpp's `llama_ftype` enum. These IDs
/// are separate from ggml tensor type IDs.
fn file_type_name(file_type: u32) -> &'static str {
    match file_type {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        // Removed IDs 4, 5, and 6 were Q4_1_SOME_F16, Q4_2, and Q4_3.
        7 => "Q8_0",
        8 => "Q5_0",
        9 => "Q5_1",
        10 => "Q2_K",
        11 => "Q3_K_S",
        12 => "Q3_K_M",
        13 => "Q3_K_L",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        19 => "IQ2_XXS",
        20 => "IQ2_XS",
        21 => "Q2_K_S",
        22 => "IQ3_XS",
        23 => "IQ3_XXS",
        24 => "IQ1_S",
        25 => "IQ4_NL",
        26 => "IQ3_S",
        27 => "IQ3_M",
        28 => "IQ2_S",
        29 => "IQ2_M",
        30 => "IQ4_XS",
        31 => "IQ1_M",
        32 => "BF16",
        // Keep file type IDs 33, 34, and 35 to recognize historical Q4_0_4_4, Q4_0_4_8, and
        // Q4_0_8_8 files.
        33 => "Q4_0_4_4",
        34 => "Q4_0_4_8",
        35 => "Q4_0_8_8",
        36 => "TQ1_0",
        37 => "TQ2_0",
        38 => "MXFP4_MOE",
        39 => "NVFP4",
        40 => "Q1_0",
        _ => "Unknown",
    }
}

// ── Unit tests ──

#[cfg(test)]
mod tests {
    use super::*;

    fn put_str(b: &mut Vec<u8>, s: &str) {
        b.extend_from_slice(&(s.len() as u64).to_le_bytes());
        b.extend_from_slice(s.as_bytes());
    }

    /// Build a minimal GGUF v3 with two metadata entries (architecture string and file_type 29 for
    /// BF16) and one BF16 tensor named token_embd.weight with dimensions [4,8].
    fn minimal_gguf() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&GGUF_MAGIC.to_le_bytes());
        b.extend_from_slice(&3u32.to_le_bytes()); // version
        b.extend_from_slice(&1u64.to_le_bytes()); // tensor_count
        b.extend_from_slice(&2u64.to_le_bytes()); // metadata_kv_count

        put_str(&mut b, "general.architecture");
        b.extend_from_slice(&VT_STRING.to_le_bytes());
        put_str(&mut b, "llama");

        put_str(&mut b, "general.file_type");
        b.extend_from_slice(&VT_UINT32.to_le_bytes());
        b.extend_from_slice(&32u32.to_le_bytes()); // BF16 (llama_ftype 32)

        put_str(&mut b, "token_embd.weight");
        b.extend_from_slice(&2u32.to_le_bytes()); // n_dims
        b.extend_from_slice(&4u64.to_le_bytes()); // dim 0
        b.extend_from_slice(&8u64.to_le_bytes()); // dim 1
        b.extend_from_slice(&30u32.to_le_bytes()); // ggml type BF16
        b.extend_from_slice(&0u64.to_le_bytes()); // offset

        // Add alignment padding and weight bytes for 32 BF16 elements at two bytes each. Put the
        // tensor-data start inside file_size so the fixture does not produce an EOF truncation
        // warning.
        b.resize(b.len().div_ceil(32) * 32, 0);
        b.extend_from_slice(&[0u8; 64]);
        b
    }

    #[test]
    fn parses_minimal_gguf() {
        let buf = minimal_gguf();
        let r = parse(&buf, buf.len() as u64).unwrap();
        assert_eq!(r.version, 3);
        assert_eq!(r.tensor_count, 1);
        assert_eq!(r.metadata_kv_count, 2);
        assert_eq!(r.architecture.as_deref(), Some("llama"));
        assert_eq!(r.file_type, Some(32));
        assert_eq!(r.quantization.as_deref(), Some("BF16"));
        assert_eq!(r.total_parameters, 32); // 4 * 8
        assert_eq!(r.tensors.len(), 1);
        assert_eq!(r.tensors[0].type_name, "BF16");
        assert_eq!(r.tensors[0].parameters, 32);
        assert_eq!(r.tensor_types.len(), 1);
        assert_eq!(r.tensor_types[0].type_name, "BF16");
        assert_eq!(r.tensor_types[0].count, 1);
        assert_eq!(r.alignment, DEFAULT_ALIGNMENT);
        assert!(r.parse_warnings.is_empty());
    }

    #[test]
    fn array_value_is_previewed_and_counted() {
        let mut b = Vec::new();
        b.extend_from_slice(&GGUF_MAGIC.to_le_bytes());
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes()); // tensor_count
        b.extend_from_slice(&1u64.to_le_bytes()); // metadata_kv_count

        // tokenizer.ggml.tokens = ["a", "bb", "ccc"] (string[])
        put_str(&mut b, "tokenizer.ggml.tokens");
        b.extend_from_slice(&VT_ARRAY.to_le_bytes());
        b.extend_from_slice(&VT_STRING.to_le_bytes()); // elem type
        b.extend_from_slice(&3u64.to_le_bytes()); // count
        put_str(&mut b, "a");
        put_str(&mut b, "bb");
        put_str(&mut b, "ccc");

        let r = parse(&b, b.len() as u64).unwrap();
        let entry = &r.metadata[0];
        assert_eq!(entry.key, "tokenizer.ggml.tokens");
        assert_eq!(entry.type_name, "string[]");
        assert_eq!(entry.array_len, Some(3));
        assert_eq!(
            entry.array_preview.as_ref().unwrap(),
            &vec!["a".to_string(), "bb".to_string(), "ccc".to_string()]
        );
    }

    #[test]
    fn rejects_bad_magic() {
        let mut b = Vec::new();
        b.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        assert!(parse(&b, b.len() as u64).is_err());
    }

    #[test]
    fn rejects_unsupported_version() {
        let mut b = Vec::new();
        b.extend_from_slice(&GGUF_MAGIC.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes()); // v1 unsupported
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        assert!(parse(&b, b.len() as u64).is_err());
    }

    #[test]
    fn unknown_tensor_type_warns_not_fails() {
        let mut b = Vec::new();
        b.extend_from_slice(&GGUF_MAGIC.to_le_bytes());
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&1u64.to_le_bytes()); // tensor_count
        b.extend_from_slice(&0u64.to_le_bytes()); // metadata_kv_count
        put_str(&mut b, "weird.weight");
        b.extend_from_slice(&1u32.to_le_bytes()); // n_dims
        b.extend_from_slice(&2u64.to_le_bytes()); // dim
        b.extend_from_slice(&9999u32.to_le_bytes()); // unknown ggml type
        b.extend_from_slice(&0u64.to_le_bytes()); // offset

        let r = parse(&b, b.len() as u64).unwrap();
        assert_eq!(r.tensors[0].type_name, "Unknown(9999)");
        assert!(!r.parse_warnings.is_empty());
    }

    #[test]
    fn truncated_header_errors() {
        let mut b = minimal_gguf();
        b.truncate(20); // Truncate partway through the header.
        assert!(parse(&b, 20).is_err());
    }
}
