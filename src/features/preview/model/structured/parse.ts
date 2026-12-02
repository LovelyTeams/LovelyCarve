import { sourceText, type Translator } from '../../../../i18n/translate';
// Normalize JSON, YAML, and XML into the same ordered PValue tree.
//
// Use one tree shape for graph.ts and layout.ts.
// - For JSON, use JSON.parse. Strip comments and trailing commas for JSONC and JSON5, and try YAML
//   if native parsing fails.
// - Parse YAML and many JSON5 forms with js-yaml.
// - Parse XML with browser DOMParser for namespace, attribute, and CDATA support. Convert elements
//   to objects, prefix attributes with @, group by child tag into arrays where repeated, and store
//   text under #text.
//
// Store ordered entries so graph display preserves key appearance order.
import { load as yamlLoad } from 'js-yaml';

export type PFormat = 'json' | 'yaml' | 'xml';

/**
 * Normalized ordered tree. Primitives hold their values directly and containers retain their entry
 * order.
 */
export type PValue =
  | { t: 'object'; entries: [string, PValue][] }
  | { t: 'array'; items: PValue[] }
  | { t: 'string'; v: string }
  | { t: 'number'; v: number }
  | { t: 'boolean'; v: boolean }
  | { t: 'null' };

export interface ParseResult {
  value: PValue | null;
  format: PFormat;
  /** Readable parse error, or undefined on success. */
  error?: string;
}

/**
 * Guess the format from the first non-whitespace character when no hint is supplied. A leading '<'
 * indicates XML, '{' or '[' indicates JSON, and other input uses YAML.
 */
export function detectFormat(text: string): PFormat {
  const s = text.trimStart();
  if (s.startsWith('<')) return 'xml';
  if (s.startsWith('{') || s.startsWith('[')) return 'json';
  return 'yaml';
}

export function parseStructured(text: string, formatHint?: PFormat, tr: Translator = sourceText): ParseResult {
  const format = formatHint ?? detectFormat(text);
  if (text.trim().length === 0) {
    return { value: null, format, error: 'empty' };
  }
  try {
    switch (format) {
      case 'json':
        return { value: parseJsonLike(text), format };
      case 'yaml':
        return { value: jsToPValue(yamlLoad(text)), format };
      case 'xml':
        return { value: parseXml(text, tr), format };
    }
  } catch (err) {
    return { value: null, format, error: errMessage(err) };
  }
}

// ---- JSON / JSONC / JSON5 ------------------------------------------------

function parseJsonLike(text: string): PValue {
  const stripped = stripJsonComments(text);
  try {
    return jsToPValue(JSON.parse(stripped));
  } catch {
    // If JSON.parse rejects single quotes, bare keys, or other JSON5 syntax, try YAML's more
    // permissive parser.
    return jsToPValue(yamlLoad(stripped));
  }
}

/**
 * Remove line comments, block comments, and trailing commas while preserving those sequences
 * inside strings.
 */
function stripJsonComments(src: string): string {
  let out = '';
  let inStr = false;
  let quote = '';
  let i = 0;
  while (i < src.length) {
    const c = src[i];
    const next = src[i + 1];
    if (inStr) {
      out += c;
      if (c === '\\') {
        out += next ?? '';
        i += 2;
        continue;
      }
      if (c === quote) inStr = false;
      i += 1;
      continue;
    }
    if (c === '"' || c === "'") {
      inStr = true;
      quote = c;
      out += c;
      i += 1;
      continue;
    }
    if (c === '/' && next === '/') {
      i += 2;
      while (i < src.length && src[i] !== '\n') i += 1;
      continue;
    }
    if (c === '/' && next === '*') {
      i += 2;
      while (i < src.length && !(src[i] === '*' && src[i + 1] === '/')) i += 1;
      i += 2;
      continue;
    }
    out += c;
    i += 1;
  }
  return out.replace(/,(\s*[\]}])/g, '$1');
}

// ---- XML -----------------------------------------------------------------

function parseXml(text: string, tr: Translator = sourceText): PValue {
  const doc = new DOMParser().parseFromString(text, 'application/xml');
  const perr = doc.querySelector('parsererror');
  if (perr) throw new Error(perr.textContent?.trim() || tr("XML 解析失败"));
  const root = doc.documentElement;
  if (!root) throw new Error(tr("XML 缺少根元素"));
  return { t: 'object', entries: [[root.nodeName, elementToPValue(root)]] };
}

function elementToPValue(el: Element): PValue {
  const entries: [string, PValue][] = [];

  for (const attr of Array.from(el.attributes)) {
    entries.push([`@${attr.name}`, { t: 'string', v: attr.value }]);
  }

  const textParts: string[] = [];
  for (const node of Array.from(el.childNodes)) {
    if (node.nodeType === 3 /* TEXT_NODE */ || node.nodeType === 4 /* CDATA */) {
      const t = (node.nodeValue ?? '').trim();
      if (t) textParts.push(t);
    }
  }

  const childEls = Array.from(el.children);
  // For an element without attributes or children, return its text directly.
  if (childEls.length === 0 && entries.length === 0) {
    return { t: 'string', v: textParts.join(' ') };
  }

  // Group child elements by tag in first-seen order and use an array for repeated tags.
  const groups = new Map<string, Element[]>();
  for (const child of childEls) {
    const k = child.nodeName;
    const arr = groups.get(k);
    if (arr) arr.push(child);
    else groups.set(k, [child]);
  }
  for (const [tag, els] of groups) {
    entries.push([
      tag,
      els.length === 1 ? elementToPValue(els[0]) : { t: 'array', items: els.map(elementToPValue) },
    ]);
  }
  if (textParts.length) {
    entries.push(['#text', { t: 'string', v: textParts.join(' ') }]);
  }
  return { t: 'object', entries };
}

// ---- Native JavaScript values to PValue ----

function jsToPValue(v: unknown, ancestors: Set<object> = new Set()): PValue {
  if (v === null || v === undefined) return { t: 'null' };
  const ty = typeof v;
  if (ty === 'string') return { t: 'string', v: v as string };
  if (ty === 'number') return { t: 'number', v: v as number };
  if (ty === 'bigint') return { t: 'string', v: `${v as bigint}` };
  if (ty === 'boolean') return { t: 'boolean', v: v as boolean };
  if (Array.isArray(v)) {
    // YAML anchors and aliases can form cycles. Stop only for a repeated ancestor on this path.
    // Shared sibling references still expand independently.
    if (ancestors.has(v)) return { t: 'string', v: '[circular]' };
    ancestors.add(v);
    const items = v.map((x) => jsToPValue(x, ancestors));
    ancestors.delete(v);
    return { t: 'array', items };
  }
  if (ty === 'object') {
    // Convert YAML timestamp Date values to ISO strings for display.
    if (v instanceof Date) return { t: 'string', v: v.toISOString() };
    const obj = v as object;
    if (ancestors.has(obj)) return { t: 'string', v: '[circular]' };
    ancestors.add(obj);
    const entries = Object.entries(v as Record<string, unknown>).map(
      ([k, val]) => [k, jsToPValue(val, ancestors)] as [string, PValue],
    );
    ancestors.delete(obj);
    return { t: 'object', entries };
  }
  return { t: 'string', v: String(v) };
}

function errMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  return String(err);
}
