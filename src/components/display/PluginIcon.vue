<template>
  <img v-if="source" class="plugin-icon-image" :src="source" :width="size" :height="size" alt="" aria-hidden="true" draggable="false" @error="failed = true" />
  <component :is="fallback" v-else class="plugin-icon-fallback" :size="size" aria-hidden="true" />
</template>

<script setup lang="ts">
/** A plugin-supplied icon: the SVG document compiled into the plugin library
 *  (the plugin's own or a record type's), drawn as an image. Without one, or
 *  when it fails to render, a Lucide glyph stands in. */
import { computed, ref, watch, type Component } from 'vue';
import { Puzzle } from 'lucide-vue-next';
import { svgImageSource } from '../../utils/svgImage';

const props = withDefaults(defineProps<{ svg?: string | null; size?: number; fallback?: Component }>(), {
  svg: null,
  size: 16,
  fallback: () => Puzzle,
});
const failed = ref(false);
watch(() => props.svg, () => { failed.value = false; });
const source = computed(() => (props.svg && !failed.value ? svgImageSource(props.svg) : null));
</script>

<style scoped>
.plugin-icon-image { display: block; flex-shrink: 0; object-fit: contain; user-select: none; }
.plugin-icon-fallback { flex-shrink: 0; }
</style>
