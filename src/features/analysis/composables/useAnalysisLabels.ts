// Get localized names for result nodes, columns, and enum values from the plugin package. If it is
// uninstalled, use the saved labels. Look up names in the caller's computed state or render path so
// locale and plugin catalog changes update them.
import { tr } from '../../../composables/useLocale';
import type { AnalysisResultNode, RecordColumn } from '../../../lib/ipc/analysisResults';
import { categoryLabel, pluginTextKey } from '../../../lib/models/pluginText';
import { usePluginCatalog } from '../../tasks/api';
import type { AnalysisNodeLabels } from '../model/analysisResultView';
import { isEmptyValue, recordValueText } from '../model/analysisValue';

export function useAnalysisLabels() {
  const catalog = usePluginCatalog();

  function nodeLabel(node: AnalysisResultNode): string {
    if (node.pluginId === 'org.lovelycarve.bcp' && (node.kind === 'run' || node.kind === 'result')) {
      return tr(node.label);
    }
    switch (node.kind) {
      case 'run': return catalog.text(node.pluginId, pluginTextKey.analyzer(node.analyzer), node.label);
      case 'result': return catalog.text(node.pluginId, pluginTextKey.record(node.artifactType), node.label);
      case 'class': return categoryLabel(node.typeName, node.pluginId, catalog.text, tr);
      case 'target':
      case 'evidence': return node.label;
    }
  }

  /** A column of a record type of `node`'s plugin. */
  function columnLabel(node: AnalysisResultNode | null, column: RecordColumn): string {
    if (!node) return column.label;
    return catalog.text(node.pluginId, pluginTextKey.field(node.artifactType, column.id), column.label);
  }

  /** The name of an enum value of `column`. */
  function choiceLabel(node: AnalysisResultNode | null, column: RecordColumn, choice: string): string {
    const declared = column.choices.find(item => item.id === choice)?.label ?? choice;
    if (!node) return declared;
    return catalog.text(node.pluginId, pluginTextKey.fieldChoice(node.artifactType, column.id, choice), declared);
  }

  /** The value a record type's sub-item stands for, as its column shows it;
   *  records without a value form their own sub-item. */
  function groupLabel(node: AnalysisResultNode): string {
    const group = node.group;
    if (!group) return '';
    if (isEmptyValue(group.value)) return tr("(空)");
    return recordValueText(group.value, group.column.kind, { choice: id => choiceLabel(node, group.column, id), tr });
  }

  /** The record type's name, followed by the sub-item a group node keeps to. */
  function scopeLabel(node: AnalysisResultNode): string {
    return node.group ? `${nodeLabel(node)} › ${groupLabel(node)}` : nodeLabel(node);
  }

  /** The record type's icon: the stored schema's, else the installed plugin's. */
  function recordIcon(node: AnalysisResultNode): string | null {
    return node.icon ?? catalog.recordIconOf(node.pluginId, node.artifactType);
  }

  const nodeLabels: AnalysisNodeLabels = {
    node: nodeLabel,
    category: node => categoryLabel(node.typeName, node.pluginId, catalog.text, tr),
    group: groupLabel,
  };

  return { nodeLabels, nodeLabel, columnLabel, choiceLabel, groupLabel, scopeLabel, recordIcon, pluginIcon: catalog.iconOf };
}
