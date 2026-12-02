// Bundle the SVGs from src/assets/file-icons as raw text. On first use, adapt the selected icon to
// currentColor, add a viewBox if needed, prefix IDs, and cache it by name.
import type { FileIconName } from '../../utils/fileIcons';
import { markSafeFromTrustedSource, type SafeHtmlString } from '../../utils/safeHtml';
import { inlineSvgIcon } from '../../utils/svgIcon';

const SOURCES = import.meta.glob<string>('../../assets/file-icons/**/*.svg', {
  eager: true,
  query: '?raw',
  import: 'default',
});

/**
 * Index bundled icons by base filename without extension. Use subdirectories only to record their
 * origin.
 */
export const BUNDLED_FILE_ICONS: ReadonlyMap<FileIconName, string> = new Map(
  Object.entries(SOURCES).map(([path, source]) => [path.slice(path.lastIndexOf('/') + 1, -'.svg'.length), source]),
);

export interface FileIconSvg {
  viewBox: string;
  fill: string;
  body: SafeHtmlString;
}

const FALLBACK: FileIconName = 'file';
const EMPTY: FileIconSvg = { viewBox: '0 0 16 16', fill: 'none', body: markSafeFromTrustedSource('') };
const converted = new Map<FileIconName, FileIconSvg>();

export function fileIconSvg(name: FileIconName): FileIconSvg {
  const cached = converted.get(name);
  if (cached) return cached;
  const resolved = BUNDLED_FILE_ICONS.has(name) ? name : FALLBACK;
  const source = BUNDLED_FILE_ICONS.get(resolved);
  if (source === undefined) return EMPTY;
  const icon = inlineSvgIcon(source, `lc-file-icon-${resolved}-`);
  // The SVG files are bundled static assets with no evidence input.
  const svg = { viewBox: icon.viewBox, fill: icon.fill, body: markSafeFromTrustedSource(icon.body) };
  converted.set(name, svg);
  return svg;
}
