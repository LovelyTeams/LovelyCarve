// What a plugin package (.lcpkg) needs to be listed by the plugin market:
// the platform its library is built for, read the way the market reads it
// (src-tauri/src/core/extensions/plugin/package_platforms.rs), and the ZIP
// archive that holds the package. scripts/pack-plugins.ts uses both.

export type Bytes = Uint8Array<ArrayBuffer>;

/** Bytes of a library the market reads to tell its architecture (`HEADER_BYTES`). */
const HEADER_BYTES = 4096;
/** Largest archive the market accepts (`MAX_PACKAGE_BYTES`). */
const MAX_PACKAGE_BYTES = 2 * 1024 * 1024 * 1024;
/** Most entries an archive the market accepts holds (`MAX_ENTRIES`). */
const MAX_ENTRIES = 4096;
/** Library suffix → the OS the market names for it, and the format its header must have. */
const OPERATING_SYSTEMS: [suffix: string, os: string, format: string][] = [
  ['.dll', 'windows', 'PE'],
  ['.so', 'linux', 'ELF'],
  ['.dylib', 'macos', 'Mach-O'],
];
// Architectures under Rust's names, as package_platforms.rs maps them.
const PE_MACHINES = new Map([[0x8664, 'x86_64'], [0xaa64, 'aarch64'], [0x014c, 'x86']]);
const ELF_MACHINES = new Map([[0x3e, 'x86_64'], [0xb7, 'aarch64'], [0x03, 'x86']]);
const MACH_CPUS = new Map([[0x0100_0007, 'x86_64'], [0x0100_000c, 'aarch64']]);

/** The header format and architectures of a library, read like the market reads them. */
function libraryHeader(library: Bytes): { format: string; architectures: string[] } | undefined {
  const header = library.subarray(0, HEADER_BYTES);
  const view = new DataView(header.buffer, header.byteOffset, header.byteLength);
  const fits = (offset: number, length: number) => offset + length <= header.byteLength;
  const named = (names: Map<number, string>, value: number | undefined) => {
    const name = value === undefined ? undefined : names.get(value);
    return name === undefined ? [] : [name];
  };
  // PE: "MZ", e_lfanew, "PE\0\0", Machine.
  if (header[0] === 0x4d && header[1] === 0x5a) {
    const offset = fits(0x3c, 4) ? view.getUint32(0x3c, true) : header.byteLength;
    const machine = fits(offset, 6) && view.getUint32(offset) === 0x5045_0000 ? view.getUint16(offset + 4, true) : undefined;
    return { format: 'PE', architectures: named(PE_MACHINES, machine) };
  }
  // ELF: e_machine at 18, in the byte order EI_DATA names.
  if (header[0] === 0x7f && header[1] === 0x45 && header[2] === 0x4c && header[3] === 0x46) {
    const machine = fits(18, 2) ? view.getUint16(18, header[5] !== 2) : undefined;
    return { format: 'ELF', architectures: named(ELF_MACHINES, machine) };
  }
  const magic = fits(0, 4) ? view.getUint32(0, true) : undefined;
  // 64-bit Mach-O, little endian: cputype follows the magic.
  if (magic === 0xfeed_facf) {
    return { format: 'Mach-O', architectures: named(MACH_CPUS, fits(4, 4) ? view.getUint32(4, true) : undefined) };
  }
  // Universal binary: big-endian count, then 20-byte records whose first field is the cputype.
  if (magic === 0xbeba_feca) {
    const count = Math.min(fits(4, 4) ? view.getUint32(4) : 0, 16);
    const architectures = [];
    for (let index = 0; index < count; index += 1) {
      const at = 8 + index * 20;
      architectures.push(...named(MACH_CPUS, fits(at, 4) ? view.getUint32(at) : undefined));
    }
    return { format: 'Mach-O', architectures };
  }
  return undefined;
}

/**
 * `<os>-<arch>` of the library `fileName`, as the market lists its package: the OS from the file
 * name, the architecture from the PE, ELF or Mach-O header. The header decides, not the
 * architecture the caller runs on. Throws unless the library is for exactly one known platform.
 */
export function platformOf(fileName: string, library: Bytes): string {
  const system = OPERATING_SYSTEMS.find(([suffix]) => fileName.endsWith(suffix));
  if (system === undefined) throw new Error(`${fileName} is not a .dll, .so or .dylib library`);
  const [, os, format] = system;
  const header = libraryHeader(library);
  if (header === undefined || header.format !== format) throw new Error(`${fileName} is not a ${format} library`);
  const [architecture, ...others] = header.architectures;
  if (architecture === undefined) throw new Error(`${fileName} is built for an architecture the market does not name`);
  if (others.length > 0) {
    throw new Error(`${fileName} holds ${header.architectures.join(', ')}; pack one architecture per package`);
  }
  return `${os}-${architecture}`;
}

/** A ZIP of `entries` in their order: DEFLATE where it saves bytes, UTF-8 names, regular files with mode 644. */
export function zipArchive(entries: [path: string, bytes: Bytes][], modified: Date): Blob {
  if (entries.length > MAX_ENTRIES) throw new Error(`a package holds at most ${MAX_ENTRIES} entries`);
  const time = (modified.getHours() << 11) | (modified.getMinutes() << 5) | (modified.getSeconds() >> 1);
  const date = ((modified.getFullYear() - 1980) << 9) | ((modified.getMonth() + 1) << 5) | modified.getDate();
  const encoder = new TextEncoder();
  const records: Bytes[] = [];
  const directory: Bytes[] = [];
  let offset = 0;
  for (const [path, bytes] of entries) {
    const name = encoder.encode(path);
    const deflated = Bun.deflateSync(bytes, { level: 9, windowBits: -15 });
    const [method, data]: [number, Bytes] = deflated.byteLength < bytes.byteLength ? [8, deflated] : [0, bytes];
    const crc = Bun.hash.crc32(bytes);
    // The fields from "version needed" to the name length, shared by both headers.
    const fields = (view: DataView, at: number) => {
      view.setUint16(at, 20, true); // version needed: 2.0
      view.setUint16(at + 2, 0x0800, true); // UTF-8 names
      view.setUint16(at + 4, method, true);
      view.setUint16(at + 6, time, true);
      view.setUint16(at + 8, date, true);
      view.setUint32(at + 10, crc, true);
      view.setUint32(at + 14, data.byteLength, true);
      view.setUint32(at + 18, bytes.byteLength, true);
      view.setUint16(at + 22, name.byteLength, true);
    };
    const local = new Uint8Array(30 + name.byteLength);
    const localView = new DataView(local.buffer);
    localView.setUint32(0, 0x0403_4b50, true);
    fields(localView, 4);
    local.set(name, 30);
    const central = new Uint8Array(46 + name.byteLength);
    const centralView = new DataView(central.buffer);
    centralView.setUint32(0, 0x0201_4b50, true);
    centralView.setUint16(4, 0x0314, true); // made by: Unix, 2.0
    fields(centralView, 6);
    centralView.setUint32(38, 0o100644 * 0x1_0000, true); // regular file, rw-r--r--
    centralView.setUint32(42, offset, true);
    central.set(name, 46);
    records.push(local, data);
    directory.push(central);
    offset += local.byteLength + data.byteLength;
  }
  const directorySize = directory.reduce((total, header) => total + header.byteLength, 0);
  if (offset + directorySize + 22 > MAX_PACKAGE_BYTES) throw new Error('a package may be at most 2 GiB');
  const end = new Uint8Array(22);
  const endView = new DataView(end.buffer);
  endView.setUint32(0, 0x0605_4b50, true);
  endView.setUint16(8, entries.length, true);
  endView.setUint16(10, entries.length, true);
  endView.setUint32(12, directorySize, true);
  endView.setUint32(16, offset, true);
  return new Blob([...records, ...directory, end]);
}
