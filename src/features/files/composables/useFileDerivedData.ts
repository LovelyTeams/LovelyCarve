
import { tr } from '../../../composables/useLocale';
import { onScopeDispose, reactive } from 'vue';
import { fsDigestLoadNodes, fsDigestPersist, fsFtypeLoadNodes, fsFtypePersist, type FsTypeIdent, type HashAlgo, type StoredDigest } from '../../../lib/ipc/fs/derived';
import { notifyError } from '../../../composables/useToast';
import type { DiskFsNode as FsNode } from '../model/model';
import { ALL_HASH_ALGOS, chunkNodeIds, fileNodeIdsForDerivedHydration } from '../model/derivedData';
import type { ImageId } from '../../../lib/ipc/ids';

const pendingWrites = new Set<Promise<void>>();
function trackWrite(write: Promise<unknown>, title: string) {
  const pending = write.then(() => {}, error => { notifyError(title, String(error)); });
  pendingWrites.add(pending);
  void pending.finally(() => pendingWrites.delete(pending));
}
export async function flushFileDerivedWrites(): Promise<void> {
  while (pendingWrites.size) await Promise.all([...pendingWrites]);
}

/** Per-evidence derived columns; directory pages share one cache owner. */
export function useFileDerivedData(options: {
  imageId: () => ImageId;
  queryGeneration: () => number;
  revealTypeColumn: () => void;
}) {
  const digestCache = reactive(new Map<string, StoredDigest>());
  const ftypeCache = reactive(new Map<string, FsTypeIdent>());
  const digestHydratedNodeIds = new Set<string>();
  const ftypeHydratedNodeIds = new Set<string>();
  let hashGeneration = 0;
  let hydrationGeneration = 0;
  let disposed = false;
  onScopeDispose(() => { disposed = true; hashGeneration++; });

  function clearHydration() {
    hydrationGeneration++;
    digestHydratedNodeIds.clear();
    ftypeHydratedNodeIds.clear();
  }

  function reset() {
    hashGeneration++;
    digestCache.clear();
    ftypeCache.clear();
    clearHydration();
  }

  /** Read saved digests again on the next hydration: another page may have saved some since. */
  function forgetDigestHydration() {
    digestHydratedNodeIds.clear();
  }

  /** Load saved digests for `nodes`; `onFilled` hears which algorithms gained values the cache lacked. */
  async function hydrateDigests(nodes: FsNode[], loadGen: number, onFilled?: (algos: HashAlgo[]) => void) {
    const hashGen = hashGeneration;
    const hydrationGen = hydrationGeneration;
    const imageId = options.imageId();
    const nodeIds = fileNodeIdsForDerivedHydration(nodes, digestHydratedNodeIds);
    if (nodeIds.length === 0) return;
    try {
      for (const chunk of chunkNodeIds(nodeIds)) {
        const stored = await fsDigestLoadNodes({ imageId, nodeIds: chunk });
        if (disposed || hashGen !== hashGeneration || hydrationGen !== hydrationGeneration || loadGen !== options.queryGeneration()) return;
        for (const nodeId of chunk) digestHydratedNodeIds.add(nodeId);
        const gained = new Set<HashAlgo>();
        for (const [nodeId, digest] of Object.entries(stored)) {
          // Fill missing algorithms from saved digests without replacing values freshly calculated
          // this session. Previously saved SHA-256 can still be restored after calculating MD5.
          const cached = digestCache.get(nodeId);
          const merged: StoredDigest = { ...cached };
          for (const a of ALL_HASH_ALGOS) {
            if (!merged[a] && digest[a]) {
              merged[a] = digest[a];
              gained.add(a);
            }
          }
          if (!cached) digestCache.set(nodeId, digest);
          else if (ALL_HASH_ALGOS.some(a => merged[a] !== cached[a])) digestCache.set(nodeId, merged);
        }
        if (gained.size) onFilled?.([...gained]);
      }
    } catch (err) {
      // If the saved digest store cannot be read, browsing continues with empty cells and the user
      // can hash again.
      console.warn('hydrate digests failed', err);
    }
  }

  function persistDigests(imageId: ImageId, entries: Record<string, StoredDigest>) {
    if (Object.keys(entries).length === 0) return;
    trackWrite(fsDigestPersist({ imageId, entries }), tr("保存哈希结果失败"));
  }

  async function hydrateFtypes(nodes: FsNode[], loadGen: number) {
    const hashGen = hashGeneration;
    const hydrationGen = hydrationGeneration;
    const imageId = options.imageId();
    const nodeIds = fileNodeIdsForDerivedHydration(nodes, ftypeHydratedNodeIds);
    if (nodeIds.length === 0) return;
    try {
      for (const chunk of chunkNodeIds(nodeIds)) {
        const stored = await fsFtypeLoadNodes({ imageId, nodeIds: chunk });
        if (disposed || hashGen !== hashGeneration || hydrationGen !== hydrationGeneration || loadGen !== options.queryGeneration()) return;
        for (const nodeId of chunk) ftypeHydratedNodeIds.add(nodeId);
        let any = false;
        for (const [nodeId, ident] of Object.entries(stored)) {
          if (!ftypeCache.has(nodeId)) {
            ftypeCache.set(nodeId, ident);
            any = true;
          }
        }
        if (any) options.revealTypeColumn();
      }
    } catch (err) {
      // If saved identifications cannot be read, browsing continues with empty cells and the user
      // can rerun detection.
      console.warn('hydrate ftypes failed', err);
    }
  }

  function persistFtypes(imageId: ImageId, entries: Record<string, FsTypeIdent>) {
    if (Object.keys(entries).length === 0) return;
    trackWrite(fsFtypePersist({ imageId, entries }), tr("保存类型识别结果失败"));
  }

  return { digestCache, ftypeCache, hydrateDigests, hydrateFtypes, persistDigests, persistFtypes, clearHydration, forgetDigestHydration, reset, generation: () => hashGeneration };
}
