// The live directories a result lacks because they could not be read, as the interface names them.
import { sourceText, type Translator } from '../../i18n/translate';
import type { UnreadableDirectories, UnreadableDirectory } from '../ipc/fs/types';

/**
 * A directory's path in its volume. One whose own MFT record could not be read has no path and
 * goes by the record's number.
 */
export function unreadableDirectoryName(directory: UnreadableDirectory, tr: Translator = sourceText): string {
  if (directory.path) return directory.path;
  const record = directory.node_id === directory.volume_key ? undefined : /:(\d+)$/.exec(directory.node_id)?.[1];
  return record === undefined ? tr("根目录") : tr("MFT 记录 {0}", { 0: record });
}

/** The directories a result names, one a line, with what the reader reported. */
export function unreadableDirectoryLines(unreadable: UnreadableDirectories, tr: Translator = sourceText): string {
  const lines = unreadable.directories.map(directory => {
    const name = unreadableDirectoryName(directory, tr);
    return tr("{0}：{1}", { 0: directory.volume_key ? `${directory.volume_key} ${name}` : name, 1: directory.error });
  });
  const unnamed = unreadable.count - unreadable.directories.length;
  if (unnamed > 0) lines.push(tr("另有 {0} 个", { 0: unnamed.toLocaleString() }));
  return lines.join('\n');
}
