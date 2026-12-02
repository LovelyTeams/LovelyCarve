/**
 * Convert bundled monochrome SVG icons into a `viewBox`, root fill, and contents for inline
 * `<svg>`.
 * These icons use an opacity mask with a uniform color. Paint values such as black, #DCE0E5,
 * #C6CAD0, and white identify painted areas. Replace them with `currentColor` so CSS `color` sets
 * the icon color. Preserve colors within `<mask>` and `<clipPath>` because they determine
 * geometry, including luminance masking. Derive a missing `viewBox` from width and height. Prefix
 * IDs and their `url(#…)` and `href="#…"` references so separate inline icons do not reference
 * each other.
 * This handles trusted, bundled `?raw` assets only and does not sanitize arbitrary SVG input.
 */

export interface InlineSvgIcon {
  viewBox: string;
  /**
   * Root fill value. Most icons use `none`. If it is undeclared, replace the SVG default of black
   * with `currentColor`.
   */
  fill: string;
  /** Root element's children with colors replaced and IDs prefixed. */
  body: string;
}

const ROOT = /^\s*(?:<\?xml[^>]*>\s*)?<svg\b([^>]*)>([\s\S]*)<\/svg>\s*$/;
const ATTRIBUTE = /([\w:.-]+)\s*=\s*"([^"]*)"/g;
/** Root attributes unrelated to painting or set separately by `InlineSvgIcon`. */
const ROOT_ONLY = new Set(['xmlns', 'xmlns:xlink', 'xml:space', 'version', 'width', 'height', 'viewBox', 'fill']);
/**
 * Blocks whose colors define geometry: luminance masks and clipping paths. Bundled assets do not
 * nest blocks of the same kind.
 */
const GEOMETRY_BLOCK = /<(mask|clipPath)\b[\s\S]*?<\/\1>/g;
const PAINT = /(\s)(fill|stroke)="([^"]*)"/g;
const STYLE = /(\s)style="([^"]*)"/g;
const STYLE_PAINT = /(^|;)(\s*)(fill|stroke)(\s*):([^;]*)/g;

function paint(value: string): string {
  const trimmed = value.trim();
  return trimmed === 'none' || trimmed === 'transparent' || trimmed.startsWith('url(') ? trimmed : 'currentColor';
}

function recolor(markup: string): string {
  return markup
    .replace(PAINT, (_, space: string, name: string, value: string) => `${space}${name}="${paint(value)}"`)
    .replace(STYLE, (_, space: string, style: string) => {
      const painted = style.replace(STYLE_PAINT, (_match, lead: string, gap: string, name: string, colon: string, value: string) =>
        `${lead}${gap}${name}${colon}:${paint(value)}`);
      return `${space}style="${painted}"`;
    });
}

function recolorOutsideGeometry(markup: string): string {
  let out = '';
  let last = 0;
  for (const block of markup.matchAll(GEOMETRY_BLOCK)) {
    const start = block.index ?? 0;
    out += recolor(markup.slice(last, start)) + block[0];
    last = start + block[0].length;
  }
  return out + recolor(markup.slice(last));
}

function prefixIds(markup: string, prefix: string): string {
  return markup
    .replace(/(\s)id="([^"]+)"/g, (_, space: string, id: string) => `${space}id="${prefix}${id}"`)
    .replace(/url\(#([^)\s]+)\)/g, (_, id: string) => `url(#${prefix}${id})`)
    .replace(/(\s)((?:xlink:)?href)="#([^"]+)"/g, (_, space: string, name: string, id: string) => `${space}${name}="#${prefix}${id}"`);
}

/**
 * Convert an icon source to content suitable for inlining. Throw unless it has exactly one `<svg>`
 * root element.
 */
export function inlineSvgIcon(source: string, idPrefix: string): InlineSvgIcon {
  const root = ROOT.exec(source);
  if (!root) throw new Error('SVG icon source must be a single <svg> element');
  const attributes = new Map<string, string>();
  for (const [, name, value] of root[1].matchAll(ATTRIBUTE)) attributes.set(name, value);

  const width = Number.parseFloat(attributes.get('width') ?? '16');
  const height = Number.parseFloat(attributes.get('height') ?? '16');
  const viewBox = attributes.get('viewBox') ?? `0 0 ${width} ${height}`;
  const fill = paint(attributes.get('fill') ?? 'black');

  let body = recolorOutsideGeometry(prefixIds(root[2].trim(), idPrefix));
  // Move additional root paint attributes such as `stroke` and `stroke-width` onto a `<g>` so the
  // children still inherit them.
  const inherited = [...attributes].filter(([name]) => !ROOT_ONLY.has(name));
  if (inherited.length > 0) {
    const group = inherited.map(([name, value]) => ` ${name}="${value}"`).join('');
    body = `${recolor(`<g${group}>`)}${body}</g>`;
  }
  return { viewBox, fill, body };
}
