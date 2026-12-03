import { joinList, sourceText, type Translator } from '../../../i18n/translate';
// Presentation helpers for global search hits. IPC provides snake_case `GlobalSearchHit` records
// from lib/ipc/search.ts. These helpers format and highlight them without holding state.
import type { GlobalSearchHit } from '../../../lib/ipc/search';

export interface HighlightSegment {
  text: string;
  matched: boolean;
}

/**
 * Split keyword or regex input on newlines and commas, preserve pattern text, drop blank entries
 * after trimming, and deduplicate. The backend performs the same normalization.
 */
export function parseSearchPatterns(input: string): string[] {
  return [...new Set(
    input
      .split(/[\r\n,，]+/)
      .map(pattern => pattern.trim())
      .filter(Boolean),
  )];
}

/**
 * Show byte offsets in hex with an h suffix. Unallocated-space and disk-gap matches use the same
 * format for source-relative offsets.
 */
export function formatHitOffset(hit: GlobalSearchHit): string {
  return `${Math.max(0, hit.file_offset).toString(16).toUpperCase()}h`;
}

export function formatSearchFileSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(1)} GB`;
}

/** Source column distinguishes files, unallocated clusters, and partition gaps. */
export function sourceKindLabel(sourceKind: string, tr: Translator = sourceText): string {
  if (sourceKind === 'unallocated') return tr("未分配");
  if (sourceKind === 'diskgap') return tr("分区间隙");
  return tr("文件");
}

/**
 * Task tree title shows keywords followed by regular expressions. Omit either empty group.
 */
export function taskDisplayTitle(keywords: string[], regexes: string[], tr: Translator = sourceText): string {
  const parts: string[] = [];
  if (keywords.length > 0) parts.push(joinList(keywords, tr));
  if (regexes.length > 0) parts.push(`/${regexes[0]}${regexes.length > 1 ? tr(" 等 {0} 条", { 0: regexes.length }) : ''}`);
  return parts.join(' + ') || tr("（空）");
}

/** A hit's context split around the match the table cell centers. */
export interface CenteredContext {
  /** Text before the centered match, with its own pattern matches highlighted. */
  before: HighlightSegment[];
  /** The centered match; empty when the pattern text does not occur (a regular expression). */
  match: string;
  after: HighlightSegment[];
}

/** Bytes of context the backend keeps before a hit (`CONTEXT_BEFORE` in `global_search_scan/window.rs`). */
const CONTEXT_BYTES_BEFORE = 64;

/**
 * Where a hit begins in its context preview, in characters. The backend cuts the context 64 bytes
 * before the hit (fewer at the start of the source) and decodes it with the hit's encoding, so this
 * is exact for single-byte text; multi-byte characters and line breaks folded into " / " move it a
 * little, which is why the nearest match wins.
 */
export function hitContextAnchor(hit: Pick<GlobalSearchHit, 'file_offset' | 'encoding'>): number {
  const leading = Math.min(Math.max(0, hit.file_offset), CONTEXT_BYTES_BEFORE);
  return Math.floor(leading / (hit.encoding.startsWith('UTF-16') ? 2 : 1));
}

/**
 * Split a context at the pattern match nearest to `anchor` so the cell can center it; other matches
 * stay highlighted on either side. Without a literal match the split falls at `anchor` itself.
 */
export function centerSearchContext(text: string, pattern: string, anchor: number): CenteredContext {
  const normalizedText = text.toLocaleLowerCase();
  const normalizedPattern = pattern.toLocaleLowerCase();
  let start = -1;
  if (normalizedPattern) {
    for (let found = normalizedText.indexOf(normalizedPattern); found >= 0; found = normalizedText.indexOf(normalizedPattern, found + 1)) {
      if (start < 0 || Math.abs(found - anchor) < Math.abs(start - anchor)) start = found;
      if (found > anchor) break;
    }
  }
  if (start < 0) {
    const at = Math.max(0, Math.min(text.length, Math.round(anchor)));
    return { before: highlightSearchPattern(text.slice(0, at), pattern), match: '', after: highlightSearchPattern(text.slice(at), pattern) };
  }
  const end = start + pattern.length;
  return {
    before: highlightSearchPattern(text.slice(0, start), pattern),
    match: text.slice(start, end),
    after: highlightSearchPattern(text.slice(end), pattern),
  };
}

/** Split context into case-insensitive highlighted spans for rendering with `<mark>`. */
export function highlightSearchPattern(text: string, pattern: string): HighlightSegment[] {
  if (!pattern) return [{ text, matched: false }];

  const segments: HighlightSegment[] = [];
  const normalizedText = text.toLocaleLowerCase();
  const normalizedPattern = pattern.toLocaleLowerCase();
  let cursor = 0;

  while (cursor < text.length) {
    const matchIndex = normalizedText.indexOf(normalizedPattern, cursor);
    if (matchIndex < 0) {
      segments.push({ text: text.slice(cursor), matched: false });
      break;
    }
    if (matchIndex > cursor) {
      segments.push({ text: text.slice(cursor, matchIndex), matched: false });
    }
    const matchEnd = matchIndex + pattern.length;
    segments.push({ text: text.slice(matchIndex, matchEnd), matched: true });
    cursor = matchEnd;
  }

  return segments.length > 0 ? segments : [{ text, matched: false }];
}
