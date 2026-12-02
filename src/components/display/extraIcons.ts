// Icons missing from Lucide use its 24px grid, 2px stroke, rounded ends, and `createLucideIcon`.
// They accept the same size and class props as lucide-vue-next.
import { createLucideIcon } from 'lucide-vue-next';

/**
 * Use a simplified Android robot head for Android systems. CC BY 3.0 attribution is in
 * THIRD_PARTY_NOTICES.md.
 */
export const AndroidHead = createLucideIcon('android-head', [
  ['path', { d: 'M2 18a10 10 0 0 1 20 0Z', key: 'head' }],
  ['path', { d: 'm7.5 10-2-3.5', key: 'antenna-left' }],
  ['path', { d: 'm16.5 10 2-3.5', key: 'antenna-right' }],
  ['path', { d: 'M8 14h.01', key: 'eye-left' }],
  ['path', { d: 'M16 14h.01', key: 'eye-right' }],
]);
