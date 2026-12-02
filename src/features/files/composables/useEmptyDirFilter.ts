import type { Ref } from 'vue';
import { usePersistedRef } from '../../../composables/usePersistedRef';

/**
 * Share one module-level Hide Empty Folders ref between `DiskFileTree` and `DiskFileList` so a
 * toggle affects both immediately. Hide directories with no files anywhere beneath them, including
 * directories containing only empty descendants. Persist the setting through localStorage.
 */
const hideEmptyDirs = usePersistedRef('lovelycarve-tree-hide-empty-dirs', false);

export function useEmptyDirFilter(): { hideEmptyDirs: Ref<boolean> } {
  return { hideEmptyDirs };
}
