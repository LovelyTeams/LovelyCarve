import type { ImageId, NodeId } from '../../../lib/ipc/ids';
import type { RecordColumn, RecordMediaLayout } from '../../../lib/ipc/analysisResults';

/** How a media value shows: an image, a sound, a video, or bytes the web view
 *  cannot render (AMR, SILK, …), which are only offered for export. */
export type MediaKind = 'image' | 'audio' | 'video' | 'other';

/** Where a media value's bytes are. */
export type MediaSource =
  | { type: 'blob'; imageId: ImageId; recordId: string; field: string; size: number; sha256: string }
  | { type: 'file'; imageId: ImageId; root: string; path: string; node: NodeId | null; offset: number | null; length: number | null };

export interface RecordMediaValue {
  kind: MediaKind;
  mime: string;
  source: MediaSource;
}

/** MIME types the web view plays; anything else of an audio or video type is
 *  export-only. */
const PLAYABLE = new Set([
  'audio/mpeg', 'audio/mp4', 'audio/aac', 'audio/ogg', 'audio/wav', 'audio/x-wav', 'audio/webm', 'audio/flac',
  'video/mp4', 'video/webm', 'video/ogg', 'video/quicktime',
]);
const IMAGES = new Set(['image/jpeg', 'image/png', 'image/gif', 'image/webp', 'image/bmp', 'image/avif']);

/** The display kind of a MIME type. */
export function mediaKind(mime: string): MediaKind {
  const essence = mime.split(';')[0]?.trim().toLowerCase() ?? '';
  if (IMAGES.has(essence)) return 'image';
  if (PLAYABLE.has(essence)) return essence.startsWith('video/') ? 'video' : 'audio';
  return 'other';
}

/** The extension a temporary media file is named with, so the asset protocol
 *  types it. */
export function mediaExtension(mime: string): string | undefined {
  const essence = mime.split(';')[0]?.trim().toLowerCase() ?? '';
  const known: Record<string, string> = {
    'audio/mpeg': 'mp3', 'audio/mp4': 'm4a', 'audio/aac': 'aac', 'audio/ogg': 'ogg', 'audio/wav': 'wav',
    'audio/x-wav': 'wav', 'audio/webm': 'webm', 'audio/flac': 'flac', 'video/mp4': 'mp4', 'video/webm': 'webm',
    'video/ogg': 'ogv', 'video/quicktime': 'mov',
  };
  return known[essence];
}

/** A file name's MIME type, for `file` values that carry none. */
function mimeOfPath(path: string): string {
  const extension = path.split('.').pop()?.toLowerCase() ?? '';
  const known: Record<string, string> = {
    jpg: 'image/jpeg', jpeg: 'image/jpeg', png: 'image/png', gif: 'image/gif', webp: 'image/webp', bmp: 'image/bmp',
    mp3: 'audio/mpeg', m4a: 'audio/mp4', aac: 'audio/aac', ogg: 'audio/ogg', wav: 'audio/wav', amr: 'audio/amr',
    silk: 'audio/silk', mp4: 'video/mp4', mov: 'video/quicktime', webm: 'video/webm',
  };
  return known[extension] ?? 'application/octet-stream';
}

/** A record's media value of `column` (a `file` or `blob` column), or null
 *  when the record carries none. */
export function recordMedia(
  value: unknown,
  column: RecordColumn,
  record: { imageId: ImageId; recordId: string },
): RecordMediaValue | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const map = value as Record<string, unknown>;
  if (column.kind === 'blob') {
    if (typeof map.mime !== 'string') return null;
    return {
      kind: mediaKind(map.mime),
      mime: map.mime,
      source: {
        type: 'blob',
        imageId: record.imageId,
        recordId: record.recordId,
        field: column.id,
        size: typeof map.size === 'number' ? map.size : 0,
        sha256: typeof map.sha256 === 'string' ? map.sha256 : '',
      },
    };
  }
  if (column.kind === 'file') {
    if (typeof map.root !== 'string' || typeof map.path !== 'string') return null;
    const mime = typeof map.mime === 'string' ? map.mime : mimeOfPath(map.path);
    return {
      kind: mediaKind(mime),
      mime,
      source: {
        type: 'file',
        imageId: record.imageId,
        root: map.root,
        path: map.path,
        node: typeof map.node === 'string' ? (map.node as NodeId) : null,
        offset: typeof map.offset === 'number' ? map.offset : null,
        length: typeof map.length === 'number' ? map.length : null,
      },
    };
  }
  return null;
}

/** The media column a record type declares, when the page has it. */
export function mediaColumn(layout: RecordMediaLayout | null | undefined, columns: RecordColumn[]): RecordColumn | null {
  if (!layout) return null;
  const column = columns.find(candidate => candidate.id === layout.field);
  return column && (column.kind === 'file' || column.kind === 'blob') ? column : null;
}

/** A stable key of a media value (for caches and list keys). */
export function mediaKey(media: RecordMediaValue): string {
  const source = media.source;
  return source.type === 'blob'
    ? `blob:${source.imageId}:${source.recordId}:${source.field}`
    : `file:${source.imageId}:${source.root}:${source.path}:${source.offset ?? ''}:${source.length ?? ''}`;
}
