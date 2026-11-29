import { onBeforeUnmount, ref, watch, type Ref } from 'vue';
import { analysisRecordBlob } from '../../../lib/ipc/analysisResults';
import { fsSourceLocate } from '../../../lib/ipc/fs/query';
import { fsRead, fsReadRange } from '../../../lib/ipc/fs/read';
import type { NodeId } from '../../../lib/ipc/ids';
import { fsMediaRelease, fsMediaTemp, mediaStreamUrl, newPreviewTaskId } from '../../../lib/ipc/media';
import { mediaExtension, type RecordMediaValue } from '../model/recordMedia';

/** `thumb` loads images only (a sound or video shows as an icon); `full`
 *  also streams sounds and videos of the evidence, seekable. */
export type MediaMode = 'thumb' | 'full';

/** The node of a `file` value: the one it names, else its volume path. */
async function fileNode(media: RecordMediaValue): Promise<NodeId> {
  const source = media.source;
  if (source.type !== 'file') throw new Error('not a file value');
  if (source.node) return source.node;
  const located = await fsSourceLocate({ imageId: source.imageId, rootId: source.root, path: source.path });
  return located.file_id ?? located.node_id;
}

/** A URL for a record's media: an object URL of its bytes (blobs, images of
 *  the evidence), or for a sound or video of the evidence in `full` mode the
 *  asset-protocol URL of a temporary copy, which seeks. Everything is
 *  released when the value changes or the component goes. */
export function useRecordMedia(media: Ref<RecordMediaValue | null>, mode: MediaMode) {
  const url = ref<string | null>(null);
  const loading = ref(false);
  const error = ref<string | null>(null);
  let generation = 0;
  let objectUrl: string | null = null;
  let lease: string | null = null;

  function release() {
    if (objectUrl) URL.revokeObjectURL(objectUrl);
    objectUrl = null;
    if (lease) {
      const taskId = lease;
      lease = null;
      void fsMediaRelease(taskId).catch(() => { /* The lease ends with the session anyway. */ });
    }
    url.value = null;
  }

  async function load(value: RecordMediaValue) {
    const current = ++generation;
    release();
    error.value = null;
    const streams = value.kind === 'audio' || value.kind === 'video';
    if (value.kind === 'other' || (streams && mode === 'thumb')) return;
    loading.value = true;
    try {
      if (value.source.type === 'blob') {
        const bytes = await analysisRecordBlob({ imageId: value.source.imageId, recordId: value.source.recordId, field: value.source.field });
        if (current !== generation) return;
        objectUrl = URL.createObjectURL(new Blob([bytes], { type: value.mime }));
        url.value = objectUrl;
        return;
      }
      const nodeId = await fileNode(value);
      if (current !== generation) return;
      if (streams) {
        const taskId = newPreviewTaskId();
        const path = await fsMediaTemp({ imageId: value.source.imageId, nodeId, ext: mediaExtension(value.mime), taskId });
        if (current !== generation) {
          void fsMediaRelease(taskId).catch(() => { /* Superseded before it was shown. */ });
          return;
        }
        lease = taskId;
        url.value = mediaStreamUrl(path);
        return;
      }
      const source = value.source;
      const bytes = source.offset !== null
        ? await fsReadRange({ imageId: source.imageId, nodeId, offset: source.offset, length: source.length ?? 0 })
        : await fsRead({ imageId: source.imageId, nodeId });
      if (current !== generation) return;
      objectUrl = URL.createObjectURL(new Blob([bytes], { type: value.mime }));
      url.value = objectUrl;
    } catch (cause) {
      if (current === generation) error.value = cause instanceof Error ? cause.message : String(cause);
    } finally {
      if (current === generation) loading.value = false;
    }
  }

  watch(media, value => {
    if (value) void load(value);
    else {
      generation++;
      release();
      loading.value = false;
      error.value = null;
    }
  }, { immediate: true });
  onBeforeUnmount(() => {
    generation++;
    release();
  });
  return { url, loading, error };
}
