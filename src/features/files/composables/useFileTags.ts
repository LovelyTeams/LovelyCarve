
import { FILE_TAGS, type FileTag } from '../model/tags';
// File tags bookmark suspicious or important files for filtering and reporting.
//
// Share state across the module and persist it in two places.
// 1. localStorage maps imageId to nodeId to tag for immediate use, including without a case.
// 2. The case's file tag store moves with the case. Normal edits use incremental
//    fs_tags_apply_changes. fs_tags_save remains for compatible full writes and legacy tags/*.json
//    can still be read. If there is no case, the backend returns false and localStorage suffices.
// Reopened cases reuse image IDs by evidence path. Opening evidence without a case assigns a new
// UUID, so those tags stay local.
import { reactive } from 'vue';

import { fsTagsApplyChanges, fsTagsLoad, fsTagsLoadNodes, fsTagsSave } from '../../../lib/ipc/fs/tags';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';

const STORE_KEY = 'lc.fileTags';

type TagStore = Record<string, Record<string, FileTag>>;

function loadStore(): TagStore {
  try {
    const raw = localStorage.getItem(STORE_KEY);
    if (raw) return JSON.parse(raw) as TagStore;
  } catch {
    // Treat damaged tag storage as empty. The next edit rebuilds it.
  }
  return {};
}

const store = reactive<TagStore>(loadStore());
let saveTimer: number | null = null;
let hydrationGeneration = 0;
const pendingWrites = new Set<Promise<void>>();
function trackWrite(write: Promise<unknown>) {
  const pending = write.then(() => {}, error => console.warn('persist file tags failed', error));
  pendingWrites.add(pending);
  void pending.finally(() => pendingWrites.delete(pending));
}
type PendingTagChanges = {
  upserts: Record<string, FileTag>;
  deletes: Set<string>;
};

/**
 * Pending tag deltas to persist to the case. One debounce window can collect changes to several
 * images.
 */
const pendingCaseChanges = new Map<string, PendingTagChanges>();
/** Images whose tag store has already been hydrated this session. Clear on case switch. */
const hydratedImages = new Set<string>();
/** Tags already hydrated by node set, to avoid rereads on directory switches. */
const hydratedNodeIdsByImage = new Map<string, Set<string>>();

function isFileTag(value: string): value is FileTag {
  return (FILE_TAGS as readonly string[]).includes(value);
}

function pendingFor(imageId: ImageId): PendingTagChanges {
  let pending = pendingCaseChanges.get(imageId);
  if (!pending) {
    pending = { upserts: {}, deletes: new Set() };
    pendingCaseChanges.set(imageId, pending);
  }
  return pending;
}

function queueCaseTagChange(imageId: ImageId, nodeIds: NodeId[], tag: FileTag | null) {
  if (nodeIds.length === 0) return;
  const pending = pendingFor(imageId);
  for (const nodeId of nodeIds) {
    if (tag) {
      pending.upserts[nodeId] = tag;
      pending.deletes.delete(nodeId);
    } else {
      delete pending.upserts[nodeId];
      pending.deletes.add(nodeId);
    }
  }
}

function queueCaseTagUpserts(imageId: ImageId, entries: Record<string, FileTag>) {
  const pairs = Object.entries(entries);
  if (pairs.length === 0) return;
  const pending = pendingFor(imageId);
  for (const [nodeId, tag] of pairs) {
    pending.upserts[nodeId] = tag;
    pending.deletes.delete(nodeId);
  }
}

/**
 * Push a complete image tag map to the case. Without a case the backend returns false and does no
 * work. Log a real write failure as a warning because the localStorage copy is still available.
 */
function pushFullToCase(imageId: ImageId) {
  const entries: Record<string, string> = { ...(store[imageId] ?? {}) };
  trackWrite(fsTagsSave({ imageId, entries }));
}

function pushChangesToCase(imageId: ImageId, changes: PendingTagChanges) {
  const upserts: Record<string, string> = { ...changes.upserts };
  const deleteNodeIds = Array.from(changes.deletes);
  if (Object.keys(upserts).length === 0 && deleteNodeIds.length === 0) return;
  trackWrite(fsTagsApplyChanges({ imageId, upserts, deleteNodeIds }));
}

function drainWrites() {
  if (saveTimer !== null) window.clearTimeout(saveTimer);
  saveTimer = null;
  try { localStorage.setItem(STORE_KEY, JSON.stringify(store)); } catch { /* Memory remains usable if storage is full. */ }
  const pending = Array.from(pendingCaseChanges.entries());
  pendingCaseChanges.clear();
  for (const [imageId, changes] of pending) pushChangesToCase(imageId, changes);
}

function persist() {
  if (saveTimer !== null) window.clearTimeout(saveTimer);
  saveTimer = window.setTimeout(drainWrites, 300);
}

/** Finish writes while the backend still owns the original case. */
export async function flushFileTagWrites(): Promise<void> {
  hydrationGeneration++;
  hydratedImages.clear();
  hydratedNodeIdsByImage.clear();
  drainWrites();
  while (pendingWrites.size) await Promise.all([...pendingWrites]);
}

export function useFileTags() {
  function tagOf(imageId: ImageId, nodeId: NodeId): FileTag | undefined {
    return store[imageId]?.[nodeId];
  }

  /** Apply a tag to multiple nodes, or clear them when tag is null. */
  function setTag(imageId: ImageId, nodeIds: NodeId[], tag: FileTag | null) {
    let bucket = store[imageId];
    if (!bucket) {
      if (!tag) {
        queueCaseTagChange(imageId, nodeIds, null);
        persist();
        return;
      }
      bucket = {};
      store[imageId] = bucket;
    }
    for (const id of nodeIds) {
      if (tag) bucket[id] = tag;
      else delete bucket[id];
    }
    queueCaseTagChange(imageId, nodeIds, tag);
    persist();
  }

  /**
   * Hydrate an image's saved tags and save any changes made earlier in this session. Fill missing
   * local nodes from the case. Prefer local values in conflicts because they represent this
   * session's edits. If the merged map differs, persist it to cover tagging before a case was
   * opened. Use `force` to reload after switching cases.
   */
  async function hydrateTags(imageId: ImageId, force = false) {
    if (!force && hydratedImages.has(imageId)) return;
    const generation = hydrationGeneration;
    let stored: Record<string, string>;
    try {
      stored = await fsTagsLoad({ imageId });
      if (generation !== hydrationGeneration) return;
      hydratedImages.add(imageId);
    } catch (err) {
      // Continue browsing with localStorage if the saved store cannot be read.
      console.warn('hydrate file tags failed', err);
      return;
    }
    let bucket = store[imageId];
    let divergent = Object.keys(bucket ?? {}).length > 0;
    for (const [nodeId, tag] of Object.entries(stored)) {
      if (!isFileTag(tag)) continue; // Ignore unknown tags from manual edits or newer versions without displaying or overwriting them.
      if (!bucket) {
        bucket = {};
        store[imageId] = bucket;
      }
      if (bucket[nodeId] === tag) continue;
      if (bucket[nodeId]) {
        // Prefer this session's local values, which overwrite corresponding saved values when
        // writing the whole table.
        continue;
      }
      bucket[nodeId] = tag;
    }
    // Write back only values that are local-only or differ from the ledger. Values restored solely
    // from the case are already persisted.
    if (divergent) {
      const local = store[imageId] ?? {};
      divergent =
        Object.keys(local).length !== Object.keys(stored).length ||
        Object.entries(local).some(([nodeId, tag]) => stored[nodeId] !== tag);
    }
    persist();
    if (divergent) pushFullToCase(imageId);
  }

  /**
   * Hydrate only the requested node set for the current directory or flat-view batch. Reconcile
   * differences with incremental writes for those nodes, preserving case tags for other nodes.
   */
  async function hydrateTagsForNodes(imageId: ImageId, nodeIds: NodeId[], force = false) {
    const uniqueNodeIds = Array.from(new Set(nodeIds));
    if (uniqueNodeIds.length === 0) return;
    let hydrated = hydratedNodeIdsByImage.get(imageId);
    if (!hydrated) {
      hydrated = new Set();
      hydratedNodeIdsByImage.set(imageId, hydrated);
    }
    const pendingNodeIds = force ? uniqueNodeIds : uniqueNodeIds.filter(id => !hydrated.has(id));
    if (pendingNodeIds.length === 0) return;

    const generation = hydrationGeneration;
    let stored: Record<string, string>;
    try {
      stored = await fsTagsLoadNodes({ imageId, nodeIds: pendingNodeIds });
    } catch (err) {
      // Continue browsing with localStorage if the saved store cannot be read.
      console.warn('hydrate file tags failed', err);
      return;
    }
    if (generation !== hydrationGeneration) return;
    for (const nodeId of pendingNodeIds) hydrated.add(nodeId);

    let bucket = store[imageId];
    const localWins: Record<string, FileTag> = {};
    for (const [nodeId, tag] of Object.entries(stored)) {
      if (!isFileTag(tag)) continue; // Ignore unknown tags from manual edits or newer versions without displaying or overwriting them.
      if (!bucket) {
        bucket = {};
        store[imageId] = bucket;
      }
      if (bucket[nodeId] === tag) continue;
      if (bucket[nodeId]) {
        localWins[nodeId] = bucket[nodeId];
        continue;
      }
      bucket[nodeId] = tag;
    }
    for (const nodeId of pendingNodeIds) {
      const local = bucket?.[nodeId];
      if (local && stored[nodeId] !== local) localWins[nodeId] = local;
    }
    queueCaseTagUpserts(imageId, localWins);
    persist();
  }

  /**
   * Invalidate hydration on case switch so the next file-list visit loads tags from the new case.
   */
  function resetHydration() {
    hydrationGeneration++;
    hydratedImages.clear();
    hydratedNodeIdsByImage.clear();
  }

  return { tagOf, setTag, hydrateTags, hydrateTagsForNodes, resetHydration };
}
