// Synchronize file preview data between windows.
//
// The detached preview and main window are same-origin documents in separate webviews and share
// localStorage. Use the `storage` event to broadcast Magika results and digests from any window to
// the others. A document does not receive its own event, so the embedded viewer still updates the
// file-list cache directly. Tabs, encoding, find text, and scroll stay local to each view. Detached
// previews follow file selection through separate Tauri events in lib/ipc/previewDock.
import { onBeforeUnmount } from 'vue';
import type { FsTypeIdent, StoredDigest } from '../../../lib/ipc/fs/derived';
import type { ImageId, NodeId } from '../../../lib/ipc/ids';

const KEY = 'lovelycarve-preview-sync';

export type PreviewSyncMessage =
  | { kind: 'ident'; imageId: ImageId; nodeId: NodeId; ident: FsTypeIdent }
  | { kind: 'digest'; imageId: ImageId; nodeId: NodeId; digest: StoredDigest };

// Broadcast one preview data update. A nonce ensures identical recomputed values still change the
// stored payload and fire `storage`. Storage failures in private mode or at quota do not interrupt
// the current view.
export function broadcastPreview(msg: PreviewSyncMessage): void {
  try {
    localStorage.setItem(KEY, JSON.stringify({ ...msg, nonce: nextNonce() }));
  } catch {
    /* Synchronization is best effort if localStorage cannot be written. */
  }
}

let nonceCounter = 0;
function nextNonce(): number {
  nonceCounter += 1;
  return nonceCounter;
}

// Receive preview data broadcast by other windows. Unmount automatically calls the returned
// cleanup.
export function onPreviewBroadcast(handler: (msg: PreviewSyncMessage) => void): () => void {
  function onStorage(e: StorageEvent) {
    if (e.key !== KEY || !e.newValue) return;
    try {
      const m = JSON.parse(e.newValue) as Partial<PreviewSyncMessage>;
      if (!m.imageId || !m.nodeId) return;
      if (m.kind === 'ident' && m.ident) {
        handler({ kind: 'ident', imageId: m.imageId, nodeId: m.nodeId, ident: m.ident });
      } else if (m.kind === 'digest' && m.digest) {
        handler({ kind: 'digest', imageId: m.imageId, nodeId: m.nodeId, digest: m.digest });
      }
    } catch {
      /* Discard a malformed broadcast and continue with subsequent events. */
    }
  }
  window.addEventListener('storage', onStorage);
  const cleanup = () => window.removeEventListener('storage', onStorage);
  onBeforeUnmount(cleanup);
  return cleanup;
}
