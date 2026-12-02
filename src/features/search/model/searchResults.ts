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

/**
 * Trim the context preview around the first pattern. Leave the full context in the tooltip.
 */
export function buildSearchContextPreview(
  text: string,
  pattern: string,
  maxCharacters = 96,
): string {
  const limit = Math.max(16, Math.floor(maxCharacters));
  if (text.length <= limit) return text;

  const matchIndex = pattern
    ? text.toLocaleLowerCase().indexOf(pattern.toLocaleLowerCase())
    : -1;
  if (matchIndex < 0) return `${text.slice(0, limit - 1)}…`;

  const matchLength = Math.max(1, pattern.length);
  const contentBudget = Math.max(matchLength, limit - 2);
  let start = Math.max(0, matchIndex - Math.floor((contentBudget - matchLength) / 2));
  const end = Math.min(text.length, start + contentBudget);
  start = Math.max(0, end - contentBudget);

  return `${start > 0 ? '…' : ''}${text.slice(start, end)}${end < text.length ? '…' : ''}`;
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
