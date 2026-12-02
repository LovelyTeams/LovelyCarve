<template>
  <svg
    class="file-node-icon"
    :class="kindClass"
    :width="size"
    :height="size"
    :viewBox="svg.viewBox"
    :fill="svg.fill"
    :data-icon="iconName"
    aria-hidden="true"
    focusable="false"
    v-html="svg.body"
  />
</template>

<script setup lang="ts">
// Shared node icons for the file tree and file list. Resolve the shape from the file name through
// utils/fileIcons and use the extension category's theme color. Inline the bundled SVG with
// currentColor.
import { computed } from 'vue';
import { iconCategoryOf, type IconCategory } from '../../utils/fileCategory';
import { fileIconOf, NODE_ICON, type FileIconName } from '../../utils/fileIcons';
import { fileIconSvg } from './fileIconSvg';

const props = withDefaults(
  defineProps<{
    /**
     * Node ID selects special icon shapes for partitions, logical volumes, and unallocated space.
     */
    id: string;
    /** FsNode.kind：'dir' | 'file' | 'symlink' | 'unallocated'。 */
    kind: string;
    /** File name determines the extension category. */
    name: string;
    size?: number;
    /** Use the open-folder icon for an expanded directory. */
    expanded?: boolean;
  }>(),
  { size: 14, expanded: false },
);

const isPartition = computed(() => /^part:\d+$/.test(props.id) || /^lvm:\d+:\d+$/.test(props.id));

// Use the container icon for group nodes and container roots in the Docker Engine view of a Linux
// image. Inside a container, use the actual file or directory icon.
const isDockerGroup = computed(() => props.id === 'host-docker:');
const isDockerContainerRoot = computed(() => /^host-docker:[^:]+:$/.test(props.id));

// Use the history icon for a ReFS stream snapshot. It contains the old contents before replacement,
// and the colon and snapshot suffix make extension detection unreliable.
const isSnapshot = computed(() => props.id.startsWith('refs-snap:'));

// Use the layered icon for an NTFS named data stream because its contents are attached to the main
// file. Colon and stream suffixes make extension detection unreliable.
const isAds = computed(() => props.id.startsWith('ntfs-ads:'));

// Use dashed boxes for unallocated space and partition gaps, which belong to no file or partition.
const isUnalloc = computed(
  () =>
    props.kind === 'unallocated' ||
    props.id.startsWith('diskgap:') ||
    props.id.startsWith('unalloc:'),
);

const category = computed<IconCategory>(() => {
  if (props.kind === 'dir') return 'other';
  const idx = props.name.lastIndexOf('.');
  const ext = idx <= 0 || idx === props.name.length - 1 ? '' : props.name.slice(idx + 1);
  return iconCategoryOf(ext.toLowerCase());
});

const iconName = computed<FileIconName>(() => {
  if (isDockerGroup.value || isDockerContainerRoot.value) return NODE_ICON.container;
  if (isSnapshot.value) return NODE_ICON.snapshot;
  if (isAds.value) return NODE_ICON.dataStream;
  if (isUnalloc.value) return NODE_ICON.unallocated;
  if (isPartition.value) return NODE_ICON.partition;
  if (props.kind === 'dir') return props.expanded ? NODE_ICON.folderOpen : NODE_ICON.folder;
  if (props.kind === 'symlink') return NODE_ICON.symlink;
  return fileIconOf(props.name, category.value);
});

const svg = computed(() => fileIconSvg(iconName.value));

const kindClass = computed(() => {
  if (isDockerGroup.value || isDockerContainerRoot.value) return 'kind-container';
  if (isSnapshot.value || isAds.value) return 'kind-snapshot';
  if (isPartition.value) return 'kind-dir';
  if (isUnalloc.value || props.kind !== 'file') return `kind-${props.kind}`;
  return `kind-file cat-${category.value}`;
});
</script>

<style scoped>
.file-node-icon {
  flex-shrink: 0;
  color: var(--text-secondary);
}

.file-node-icon.kind-dir {
  color: var(--brand-spark-core, var(--primary-color));
}

.file-node-icon.kind-container {
  color: var(--sev-info-fg);
}

/* Use amber icons for ReFS stream snapshots and NTFS named data streams. */
.file-node-icon.kind-snapshot {
  color: var(--sev-snapshot-tag-fg);
}

/* Use existing theme tokens for all category colors so themes stay in sync. */
.file-node-icon.cat-image { color: var(--sev-success-fg); }
.file-node-icon.cat-video,
.file-node-icon.cat-audio,
.file-node-icon.cat-email { color: var(--sev-info-fg); }
.file-node-icon.cat-archive,
.file-node-icon.cat-database { color: var(--sev-warn-fg); }
.file-node-icon.cat-executable { color: var(--sev-critical-fg); }
.file-node-icon.cat-code { color: var(--accent-color); }
.file-node-icon.cat-pdf,
.file-node-icon.cat-document,
.file-node-icon.cat-spreadsheet { color: var(--primary-color); }
</style>
