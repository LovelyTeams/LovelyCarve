import { tr } from '../../../composables/useLocale';
import { pluginTextKey } from '../../../lib/models/pluginText';
import type { TimelineRow } from '../../../lib/ipc/timeline';
import { usePluginCatalog } from '../../tasks/api';
import { eventLabel, sourceLabel } from '../model/timelineEvent';

/** Names of timeline events in the interface language. */
export function useEventLabels() {
  const catalog = usePluginCatalog();

  /** The plugin's name; its id once it is no longer installed. */
  function pluginName(id: string): string {
    const installed = catalog.packages.value.find(item => item.id === id);
    return installed ? catalog.text(id, pluginTextKey.plugin(), installed.name) : id;
  }

  return {
    pluginName,
    eventOf: (row: TimelineRow) => eventLabel(row, tr),
    sourceOf: (row: TimelineRow) => sourceLabel(row, pluginName, tr),
  };
}
