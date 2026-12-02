// IPC for structured reports on ELF, Mach-O, PE, and Unix ar files in the native-format view. The
// backend dispatches on file magic (`fs_binary_preview` to `core::binfmt`) and returns a union
// tagged by `kind`. These types mirror the serialized Rust reports in
// `src-tauri/src/core/binfmt*.rs`.
import { invokeCmd } from './client';
import type { ImageId, NodeId } from './ids';

// ───────────────────────── PE ─────────────────────────

export interface PeDataDirEntry {
  name: string;
  rva: number;
  size: number;
}

export interface PeSection {
  name: string;
  virtual_address: number;
  virtual_size: number;
  raw_offset: number;
  raw_size: number;
  characteristics: number;
  /** For example, `"r-x"`. */
  perms: string;
  is_code: boolean;
  /** Shannon entropy from 0 to 8. Null means the section has no file data. */
  entropy: number | null;
}

export interface PeImport {
  dll: string;
  /** Delay-loaded import. */
  delayed: boolean;
  functions: string[];
  /** Actual function count. A value greater than `functions.length` indicates truncation. */
  total: number;
}

export interface PeExportEntry {
  ordinal: number;
  name: string | null;
  rva: number;
  forwarder: string | null;
}

export interface PeExports {
  dll_name: string | null;
  total: number;
  entries: PeExportEntry[];
}

export interface PeDebugEntry {
  kind: string;
  timestamp_utc: string | null;
  pdb_path: string | null;
  guid: string | null;
  age: number | null;
}

export interface PeVersionString {
  key: string;
  value: string;
}

export interface PeVersionInfo {
  file_version: string | null;
  product_version: string | null;
  strings: PeVersionString[];
  translations: string[];
}

export interface PeOverlay {
  offset: number;
  size: number;
}

export interface PeReport {
  format: string;
  machine: number;
  machine_label: string;
  timestamp: number;
  timestamp_utc: string | null;
  characteristics: number;
  characteristic_flags: string[];
  subsystem: number;
  subsystem_label: string;
  dll_characteristics: number;
  dll_characteristic_flags: string[];
  entry_point: number;
  entry_section: string | null;
  /** Hexadecimal string, such as `"0x140000000"`. */
  image_base: string;
  size_of_image: number;
  size_of_headers: number;
  checksum: number;
  linker_version: string;
  os_version: string;
  subsystem_version: string;
  is_dll: boolean;
  is_dotnet: boolean;
  /**
   * The Security directory is nonempty and an Authenticode signature block is present. Signature
   * verification is not performed.
   */
  is_signed: boolean;
  data_directories: PeDataDirEntry[];
  sections: PeSection[];
  imports: PeImport[];
  exports: PeExports | null;
  debug: PeDebugEntry[];
  version_info: PeVersionInfo | null;
  overlay: PeOverlay | null;
  parse_warnings: string[];
  file_size: number;
  truncated: boolean;
}

// ───────────────────────── ELF ─────────────────────────

export interface ElfSegment {
  ptype: string;
  /** For example, `"r-x"`. */
  perms: string;
  offset: number;
  /** Virtual address as a hexadecimal string. */
  vaddr: string;
  filesz: number;
  memsz: number;
}

export interface ElfSection {
  name: string;
  sh_type: string;
  /** For example, `"a-x"` (alloc, write, execute). */
  flags: string;
  /** Section address as a hexadecimal string. */
  addr: string;
  offset: number;
  size: number;
  /** Shannon entropy from 0 to 8. Null for NOBITS sections or sections without file data. */
  entropy: number | null;
}

export interface ElfSymbolSummary {
  dynsym_count: number;
  symtab_count: number;
  stripped: boolean;
  exported: string[];
  imported: string[];
  exported_truncated: boolean;
  imported_truncated: boolean;
}

export interface ElfReport {
  format: string;
  endianness: string;
  machine: number;
  machine_label: string;
  os_abi: number;
  os_abi_label: string;
  elf_type: string;
  is_pie: boolean;
  /** Entry address as a hexadecimal string. */
  entry: string;
  interpreter: string | null;
  soname: string | null;
  needed: string[];
  rpaths: string[];
  runpaths: string[];
  /** GNU build ID in hexadecimal. */
  build_id: string | null;
  security_flags: string[];
  program_headers: ElfSegment[];
  sections: ElfSection[];
  symbol_summary: ElfSymbolSummary;
  file_size: number;
  truncated: boolean;
  parse_warnings: string[];
}

// ──────────────────────── Mach-O ───────────────────────

export interface MachoArch {
  cpu_label: string;
  offset: number;
  size: number;
}

export interface MachoLoadCmd {
  name: string;
  count: number;
}

export interface MachoSection {
  name: string;
  segname: string;
  /** Section address as a hexadecimal string. */
  addr: string;
  size: number;
  offset: number;
  entropy: number | null;
}

export interface MachoSegment {
  name: string;
  /** Virtual address as a hexadecimal string. */
  vmaddr: string;
  vmsize: number;
  fileoff: number;
  filesize: number;
  /** Initial protection permissions, such as `"r-x"`. */
  initprot: string;
  /** Maximum protection permissions, such as `"rwx"`. */
  maxprot: string;
  nsects: number;
  sections: MachoSection[];
}

export interface MachoSymbolSummary {
  total: number;
  defined: number;
  undefined: number;
  stripped: boolean;
  truncated: boolean;
}

export interface MachoReport {
  format: string;
  is_fat: boolean;
  arches: MachoArch[];
  cpu: number;
  cpu_label: string;
  filetype: number;
  filetype_label: string;
  flags: string[];
  /** Entry address as a hexadecimal string. */
  entry: string;
  uuid: string | null;
  min_os: string | null;
  libs: string[];
  load_commands: MachoLoadCmd[];
  segments: MachoSegment[];
  symbol_summary: MachoSymbolSummary;
  /** `LC_CODE_SIGNATURE` is present. */
  code_signature: boolean;
  /** `LC_ENCRYPTION_INFO` is present and `cryptid` is nonzero. */
  encrypted: boolean;
  file_size: number;
  truncated: boolean;
  parse_warnings: string[];
}

// ──────────────────────── Archive ──────────────────────

export interface ArchiveMember {
  name: string;
  size: number;
  /** File offset of member data within the archive, as a hexadecimal string. */
  data_offset: string;
  symbol_count: number;
  member_format: string;
}

export interface ArchiveReport {
  format: string;
  member_count: number;
  total_symbols: number;
  members: ArchiveMember[];
  file_size: number;
  truncated: boolean;
  parse_warnings: string[];
}

// Tagged union and command

/**
 * The backend uses `#[serde(tag = "kind")]`. The `kind` tag is at the same level as the selected
 * report's fields.
 */
export type NativeReport =
  | ({ kind: 'elf' } & ElfReport)
  | ({ kind: 'macho' } & MachoReport)
  | ({ kind: 'pe' } & PeReport)
  | ({ kind: 'archive' } & ArchiveReport);

/**
 * Parse the binary structure of a file in the image, dispatching by magic. Unsupported formats
 * reject with an error message suitable for display.
 */
export function fsBinaryPreview(args: { imageId: ImageId; nodeId: NodeId }): Promise<NativeReport> {
  return invokeCmd<NativeReport>('fs_binary_preview', args);
}
