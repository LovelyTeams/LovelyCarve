/**
 * Map file extensions to categories.
 * - DiskFileDetail uses preview categories (Markdown, image, PDF, audio, video, and code) to
 *   choose a native-format renderer.
 * - DiskFileList calls `iconCategoryOf` to pick the icon and color shown before the name,
 *   including forensic categories without previewers such as archives, executables, databases, and
 *   email.
 * Both use the same extension tables. Classification uses extensions alone so listing hundreds of
 * thousands of files does not require reading each header.
 */

export const MD_EXT = new Set(['md', 'markdown', 'mdown', 'mkd']);
export const IMAGE_EXT = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'ico', 'avif', 'svg']);
export const PDF_EXT = new Set(['pdf']);
export const AUDIO_EXT = new Set(['mp3', 'wav', 'ogg', 'flac', 'm4a', 'aac']);
export const VIDEO_EXT = new Set(['mp4', 'webm', 'mov', 'mkv']);
export const CODE_EXT = new Set([
  'txt', 'text', 'log', 'conf', 'cfg', 'ini', 'env', 'properties', 'csv', 'tsv',
  'json', 'json5', 'jsonc', 'xml', 'yaml', 'yml', 'toml', 'plist',
  'js', 'mjs', 'cjs', 'jsx', 'ts', 'mts', 'cts', 'tsx', 'vue', 'svelte',
  'py', 'pyi', 'rb', 'php', 'pl', 'lua', 'r',
  'rs', 'go', 'c', 'h', 'cc', 'cpp', 'cxx', 'hpp', 'hxx', 'cs', 'java', 'kt', 'kts',
  'swift', 'm', 'mm', 'scala', 'clj', 'ex', 'exs', 'erl', 'hs', 'dart',
  'sh', 'bash', 'zsh', 'fish', 'ps1', 'psm1', 'bat', 'cmd',
  'sql', 'graphql', 'gql', 'proto',
  'html', 'htm', 'css', 'scss', 'sass', 'less', 'styl',
  'dockerfile', 'makefile', 'cmake', 'gradle', 'gitignore', 'gitattributes', 'editorconfig',
]);

/**
 * JSON, YAML, and XML use a JSON Crack-style graph or tree. These extensions also appear in
 * `CODE_EXT`, but structured rendering takes precedence. TOML and plist stay in the code text view
 * here. For CSV and TSV, see the table view in `CSV_EXT`.
 */
export const STRUCTURED_EXT = new Set(['json', 'json5', 'jsonc', 'yaml', 'yml', 'xml']);

/**
 * CSV and TSV use `CsvViewer`. These extensions also appear in `CODE_EXT`, but the table view
 * takes precedence over text rendering.
 */
export const CSV_EXT = new Set(['csv', 'tsv']);

export const ARCHIVE_EXT = new Set([
  'zip', 'rar', '7z', 'gz', 'bz2', 'xz', 'zst', 'lz4', 'tar', 'tgz', 'tbz2', 'txz',
  'cab', 'iso', 'wim', 'arj', 'jar', 'war', 'apk', 'ipa',
]);
/**
 * Windows PE files (MZ/PE headers) use the binary structure view. This is a subset of
 * `EXECUTABLE_EXT`. ELF, .so, and .dylib also use the binary view through their own format
 * detection.
 */
export const PE_EXT = new Set(['exe', 'dll', 'sys', 'scr', 'ocx', 'cpl', 'drv', 'efi', 'mui']);
/**
 * Unix ar archives (.a static libraries, MSVC import libraries, and .deb control archives) use the
 * binary structure view to list members. Magika has no ar label, so detection uses the extension
 * and the `!<arch>\n` byte signature.
 */
export const AR_EXT = new Set(['a', 'ar', 'lib']);
/**
 * GGUF files, the llama.cpp/ggml model weights containers, use a structured preview for headers,
 * metadata, tensor layout, quantization, and parameter count.
 */
export const GGUF_EXT = new Set(['gguf']);
/**
 * KeePass KDBX files use the KDBX view. The outer header is visible without a key. After
 * decryption the view browses groups, entries, history, and attachments. The header signature
 * identifies databases with changed extensions.
 */
export const KDBX_EXT = new Set(['kdbx']);
/**
 * Windows event logs use a list view with filters for level, event ID, source, and keyword.
 * Registry hives such as SYSTEM, NTUSER.DAT, and Amcache.hve have no fixed extension and are
 * recognized by their header.
 */
export const EVTX_EXT = new Set(['evtx']);
/**
 * Apple property lists in binary or XML use a key, type, and value tree. Their extensions are also
 * in `CODE_EXT`, but plist classification takes precedence.
 */
export const PLIST_EXT = new Set(['plist']);
/**
 * ZIP files use `ZipViewer` for the directory tree and member previews. `fs_zip_preview` parses
 * the central directory and `fs_zip_member_read` decompresses one member. This extension set
 * includes only `.zip`. Other ZIP containers such as jar, apk, war, and ipa reach the view through
 * Magika or PK magic detection and may use unsupported compression. Office ZIP formats such as
 * docx, xlsx, and pptx match `RICH_EXT` first and use the Flyfish viewer.
 */
export const ZIP_EXT = new Set(['zip']);
export const EXECUTABLE_EXT = new Set([
  'exe', 'dll', 'sys', 'com', 'scr', 'msi', 'drv', 'ocx', 'cpl', 'efi', 'mui',
  'elf', 'so', 'dylib', 'bin', 'o', 'ko',
]);
export const DOCUMENT_EXT = new Set([
  'doc', 'docx', 'odt', 'rtf', 'ppt', 'pptx', 'odp', 'pages', 'key', 'wps',
]);
export const SPREADSHEET_EXT = new Set(['xls', 'xlsx', 'xlsm', 'xlsb', 'ods', 'et']);
export const DATABASE_EXT = new Set([
  'db', 'db3', 'sqlite', 'sqlite3', 'mdb', 'accdb', 'edb', 'frm', 'ibd', 'realm', 'kdbx', 'kdb',
]);
/**
 * SQLite databases use the SQLite table browser. The set is a subset of `DATABASE_EXT` and
 * excludes non-SQLite formats such as mdb, edb, and frm. An extension of `.db` can indicate
 * another format. The preview checks the header magic and reports an error for non-SQLite files.
 */
export const SQLITE_EXT = new Set(['db', 'db3', 'sqlite', 'sqlite3']);
/**
 * Realm mobile object databases use the Realm table browser. The vendored realm-db-reader reads in
 * memory without writing temporary files.
 */
export const REALM_EXT = new Set(['realm']);
export const EMAIL_EXT = new Set(['eml', 'msg', 'pst', 'ost', 'mbox']);

/**
 * Rich preview uses Flyfish File Viewer (`@file-viewer/vue3-full`) through `RichPreviewViewer` for
 * documents, office files, email, non-ZIP archives, CAD, 3D, diagrams, and other formats this
 * repository lacks native parsers for. The set is checked against `DEFAULT_RENDERER_DEFINITIONS`
 * and excludes formats handled by native views (ZIP, CSV and TSV, Markdown, code, text, structured
 * text, media, PE, ELF, ar, SQLite, Realm, and GGUF) and formats the library does not support
 * (pst, ost, wim, arj, ipa, lz4, vsdx, wps, wpt, et, dps, and plain text diagram sources such as
 * mmd, puml, and plantuml).
 */
export const RICH_EXT = new Set([
  // Word and office documents, including legacy binary formats and ODF
  'doc', 'docx', 'docm', 'dot', 'dotx', 'dotm', 'rtf', 'odt', 'odp', 'pages',
  // Excel. CSV and TSV still use `CsvViewer`. The library lacks support for the proprietary WPS
  // `.et` format.
  'xls', 'xlsx', 'xlsm', 'xlsb', 'xlt', 'xltx', 'xltm', 'ods', 'fods', 'numbers',
  // PowerPoint
  'ppt', 'pptx', 'pptm', 'pot', 'potx', 'potm', 'pps', 'ppsx', 'ppsm',
  // Hangul, WordPerfect, and dBASE. Keep `.key` in the text view because it usually contains a PEM
  // private key.
  'hwp', 'hwpx', 'wpd', 'dbf',
  // Fixed-layout documents and ebooks
  'pdf', 'ofd', 'epub', 'fb2', 'umd', 'chm',
  // Images the WebView cannot decode directly
  'heic', 'heif', 'tif', 'tiff', 'jxl',
  // Email, excluding unsupported PST and OST files
  'eml', 'msg', 'mbox',
  // Non-ZIP archives. ZIP, JAR, WAR, APK, and EAR still use `ZipViewer`. Excludes WIM, ARJ, IPA,
  // LZ4, and ar.
  '7z', 'rar', 'tar', 'gz', 'gzip', 'tgz', 'bz2', 'bzip2', 'tbz', 'tbz2',
  'xz', 'txz', 'lzma', 'zst', 'tzst', 'cab', 'cpio', 'iso', 'xar', 'lha',
  'lzh', 'cbz', 'cbr', 'zipx',
  // CAD, excluding unsupported VSD and VSDX files
  'dwg', 'dxf', 'dwf', 'dwfx', 'xps',
  // 3D and models
  'stl', 'obj', 'gltf', 'glb', 'fbx', 'dae', '3ds', '3mf', 'amf', 'ply',
  'pcd', 'vrml', 'wrl', 'vtk', 'vtp', 'xyz', 'usd', 'usda', 'usdc', 'usdz',
  'kmz', 'step', 'stp', 'iges', 'igs', 'ifc', '3dm', 'brep',
  // Diagrams and mind maps. Plain text diagram sources such as mmd, mermaid, and puml still use the
  // text view.
  'drawio', 'dio', 'excalidraw', 'xmind',
  // Typst
  'typ', 'typst',
  // Data, geography, and EDA formats. GeoJSON, KML, and GPX remain in structured or code views.
  'shp', 'psd', 'ai', 'eps', 'webarchive', 'parquet', 'avro', 'gds', 'oas',
  'oasis', 'olb', 'dra', 'dsn',
]);

export type IconCategory =
  | 'image'
  | 'video'
  | 'audio'
  | 'pdf'
  | 'document'
  | 'spreadsheet'
  | 'code'
  | 'archive'
  | 'executable'
  | 'database'
  | 'email'
  | 'other';

/**
 * Metadata for the file category bar. Array order sets display order and `label` contains the
 * short Chinese name. `'other'` is last as the fallback. Both category filtering and list icon
 * colors (`FileNodeIcon`'s `cat-*` classes) use the same `IconCategory` values as
 * `iconCategoryOf`.
 */
export const CATEGORY_META: { key: IconCategory; label: string }[] = [
  { key: 'image', label: '图片' },
  { key: 'video', label: '视频' },
  { key: 'audio', label: '音频' },
  { key: 'pdf', label: 'PDF' },
  { key: 'document', label: '文档' },
  { key: 'spreadsheet', label: '表格' },
  { key: 'code', label: '代码/文本' },
  { key: 'archive', label: '压缩包' },
  { key: 'executable', label: '可执行' },
  { key: 'database', label: '数据库' },
  { key: 'email', label: '邮件' },
  { key: 'other', label: '其他' },
];

/**
 * Categorize a filename by lowercasing its final extension and passing it to `iconCategoryOf`.
 * Files without an extension fall under `'other'`. This follows `FileNodeIcon`'s category
 * calculation. Callers handle directories separately.
 */
export function categoryOfName(name: string): IconCategory {
  const idx = name.lastIndexOf('.');
  const ext = idx <= 0 || idx === name.length - 1 ? '' : name.slice(idx + 1);
  return iconCategoryOf(ext.toLowerCase());
}

/**
 * File list icon category. Treat CSV and TSV as spreadsheets before checking `CODE_EXT`, matching
 * their table preview. Pass an extension already lowercased.
 */
export function iconCategoryOf(extLower: string): IconCategory {
  if (!extLower) return 'other';
  if (IMAGE_EXT.has(extLower)) return 'image';
  if (VIDEO_EXT.has(extLower)) return 'video';
  if (AUDIO_EXT.has(extLower)) return 'audio';
  if (PDF_EXT.has(extLower)) return 'pdf';
  if (MD_EXT.has(extLower) || DOCUMENT_EXT.has(extLower)) return 'document';
  if (SPREADSHEET_EXT.has(extLower) || CSV_EXT.has(extLower)) return 'spreadsheet';
  if (ARCHIVE_EXT.has(extLower) || AR_EXT.has(extLower)) return 'archive';
  if (EXECUTABLE_EXT.has(extLower)) return 'executable';
  if (DATABASE_EXT.has(extLower)) return 'database';
  if (EMAIL_EXT.has(extLower)) return 'email';
  if (CODE_EXT.has(extLower)) return 'code';
  return 'other';
}
