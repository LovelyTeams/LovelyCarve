import { describe, expect, it } from 'vitest';
import type { RecordColumn } from '../../../lib/ipc/analysisResults';
import { mediaColumn, mediaKind, recordMedia } from './recordMedia';

function column(id: string, kind: RecordColumn['kind']): RecordColumn {
  return { id, label: id, kind, key: false, hidden: false, timeline: null, choices: [] };
}

const record = { imageId: 'image-1', recordId: '42' };

describe('recordMedia', () => {
  it('tells images, playable sounds and videos from export-only formats', () => {
    expect(mediaKind('image/jpeg')).toBe('image');
    expect(mediaKind('audio/mpeg')).toBe('audio');
    expect(mediaKind('video/mp4; codecs=avc1')).toBe('video');
    expect(mediaKind('audio/amr')).toBe('other');
  });

  it('reads blob and file values', () => {
    expect(recordMedia({ mime: 'image/png', size: 9, sha256: 'ab' }, column('image', 'blob'), record)).toEqual({
      kind: 'image',
      mime: 'image/png',
      source: { type: 'blob', imageId: 'image-1', recordId: '42', field: 'image', size: 9, sha256: 'ab' },
    });
    expect(recordMedia({ root: 'part:2', path: 'DCIM/a.MOV' }, column('clip', 'file'), record)).toEqual({
      kind: 'video',
      mime: 'video/quicktime',
      source: { type: 'file', imageId: 'image-1', root: 'part:2', path: 'DCIM/a.MOV', node: null, offset: null, length: null },
    });
    expect(recordMedia(null, column('image', 'blob'), record)).toBeNull();
    expect(recordMedia({ root: 'part:2' }, column('clip', 'file'), record)).toBeNull();
  });

  it('accepts only a file or blob column as the media column', () => {
    const columns = [column('name', 'text'), column('image', 'blob')];
    expect(mediaColumn({ field: 'image' }, columns)?.id).toBe('image');
    expect(mediaColumn({ field: 'name' }, columns)).toBeNull();
    expect(mediaColumn(null, columns)).toBeNull();
  });
});
