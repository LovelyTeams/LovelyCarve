// SVG documents shown as images: plugin and record-type icons travel as SVG
// text compiled into the plugin library. An <img> from a data URL renders
// them without running scripts or loading anything else, so the markup never
// joins the page. The CSP allows `img-src data:`.

const cache = new Map<string, string>();
/** Icons are small and few; the cache only spares re-encoding on re-render. */
const CACHE_LIMIT = 512;

/** The `data:` URL of an SVG document. */
export function svgImageSource(svg: string): string {
  const cached = cache.get(svg);
  if (cached) return cached;
  const source = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
  if (cache.size >= CACHE_LIMIT) cache.clear();
  cache.set(svg, source);
  return source;
}
