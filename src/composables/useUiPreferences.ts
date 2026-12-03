import { usePersistedRef } from './usePersistedRef';

/**
 * Cross-cutting UI prefs that don't fit any one feature composable.
 * Module-level singletons so every `useUiPreferences()` caller observes the
 * same refs (toggling in settings updates all consumers without a reload).
 */

/**
 * UI animations in Settings, Appearance and the titlebar user menu.
 * - `system` respects the OS reduced-motion setting and is the default.
 * - `on` always animates.
 * - `off` switches views directly while retaining loading spinners.
 * `useUiMotion` resolves the effective `data-motion` state.
 */
export type MotionPreference = 'system' | 'on' | 'off';

export const UI_ANIMATIONS_KEY = 'lovelycarve-ui-animations';

/** Normalizes a stored value, including the boolean the earlier on/off
 *  switch saved (`true` followed the system setting, `false` meant off). */
export function parseMotionPreference(value: unknown): MotionPreference {
  if (value === 'system' || value === 'on' || value === 'off') return value;
  return value === false ? 'off' : 'system';
}

const motionPreference = usePersistedRef<MotionPreference>(UI_ANIMATIONS_KEY, 'system');
motionPreference.value = parseMotionPreference(motionPreference.value);

/**
 * Choose where to project a partition when mounting it.
 * - `drive` assigns a free drive letter from H through Y and preserves Mount Manager and Explorer
 *   integration.
 * - `folder` mounts into an empty NTFS directory chosen by the examiner, useful when drive letters
 *   are scarce or mounts belong under a known case path. Dokan disables the Mount Manager flag for
 *   directories because many systems reject registering those reparse points.
 */
export type MountTarget = 'drive' | 'folder';

const MOUNT_TARGET_KEY = 'lovelycarve-mount-target';
const mountTarget = usePersistedRef<MountTarget>(MOUNT_TARGET_KEY, 'drive');

/**
 * Starting directory for the folder-mount picker in Settings, Appearance, Partition Mount Mode,
 * Folder. An empty value falls back to the case directory, then the OS default. This can pin a
 * shared root or dedicated NTFS scratch volume. For each mount, the examiner still selects the
 * actual empty NTFS subdirectory and can navigate elsewhere.
 */
const MOUNT_FOLDER_ROOT_KEY = 'lovelycarve-mount-folder-root';
const mountFolderRoot = usePersistedRef<string>(MOUNT_FOLDER_ROOT_KEY, '');

/** When `true` (and mount target is `folder`), opening a case auto-loads every
 *  evidence disk and mounts all of its mountable partitions under the default
 *  mount root — one-shot "mount the whole case". Folder mode only (drive letters
 *  H–Y would be exhausted by a multi-disk case); BitLocker / locked partitions
 *  are skipped (they need a key). Default `false` — opt-in, since it loads and
 *  mounts everything on open. See `useAutoMount`. */
const MOUNT_AUTO_CASE_KEY = 'lovelycarve-mount-auto-case';
const autoMountCaseEvidence = usePersistedRef<boolean>(MOUNT_AUTO_CASE_KEY, false);

/**
 * When `true`, skip the confirmation dialog for removing evidence from a case. Set it only when
 * the user confirms removal and checks "Don't ask again"; the Settings switch "Confirm before
 * removing evidence" and "Restore page defaults" turn the confirmation back on.
 */
const SKIP_CASE_EVIDENCE_REMOVE_CONFIRM_KEY = 'lovelycarve-skip-case-evidence-remove-confirm';
const skipCaseEvidenceRemoveConfirm = usePersistedRef<boolean>(SKIP_CASE_EVIDENCE_REMOVE_CONFIRM_KEY, false);

export function useUiPreferences() {
  return {
    motionPreference,
    mountTarget,
    mountFolderRoot,
    autoMountCaseEvidence,
    skipCaseEvidenceRemoveConfirm,
  };
}
