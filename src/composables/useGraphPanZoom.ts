// Pan and zoom a graph canvas with a CSS viewport transform. Screen position is pan plus world
// position scaled by zoom. Anchor wheel zoom at the pointer, drag to pan, and fit the graph into
// the centered viewport. All calculations use DOM and pointer coordinates.
import { ref } from 'vue';

export interface Size {
  width: number;
  height: number;
}

const MIN_ZOOM = 0.1;
const MAX_ZOOM = 3;

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v));
}

export function useGraphPanZoom() {
  const panX = ref(0);
  const panY = ref(0);
  const zoom = ref(1);
  const isPanning = ref(false);

  let dragging = false;
  let lastX = 0;
  let lastY = 0;

  // Set zoom to newZoom around a screen point while keeping the world position beneath it fixed.
  function zoomAround(sx: number, sy: number, newZoom: number): void {
    const nz = clamp(newZoom, MIN_ZOOM, MAX_ZOOM);
    const worldX = (sx - panX.value) / zoom.value;
    const worldY = (sy - panY.value) / zoom.value;
    panX.value = sx - worldX * nz;
    panY.value = sy - worldY * nz;
    zoom.value = nz;
  }

  function onWheel(e: WheelEvent): void {
    e.preventDefault();
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const factor = e.deltaY < 0 ? 1.1 : 1 / 1.1;
    zoomAround(e.clientX - rect.left, e.clientY - rect.top, zoom.value * factor);
  }

  function onPointerDown(e: PointerEvent): void {
    if (e.button !== 0) return;
    dragging = true;
    isPanning.value = true;
    lastX = e.clientX;
    lastY = e.clientY;
    (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
  }

  function onPointerMove(e: PointerEvent): void {
    if (!dragging) return;
    panX.value += e.clientX - lastX;
    panY.value += e.clientY - lastY;
    lastX = e.clientX;
    lastY = e.clientY;
  }

  function onPointerUp(e: PointerEvent): void {
    if (!dragging) return;
    dragging = false;
    isPanning.value = false;
    (e.currentTarget as HTMLElement).releasePointerCapture?.(e.pointerId);
  }

  // Center the graph and fit it in the viewport with a small margin.
  function fit(content: Size, viewport: Size): void {
    if (content.width <= 0 || content.height <= 0 || viewport.width <= 0 || viewport.height <= 0) {
      return;
    }
    const z = clamp(
      Math.min(viewport.width / content.width, viewport.height / content.height) * 0.94,
      MIN_ZOOM,
      MAX_ZOOM,
    );
    zoom.value = z;
    panX.value = (viewport.width - content.width * z) / 2;
    panY.value = (viewport.height - content.height * z) / 2;
  }

  // Toolbar zoom uses the viewport center as its anchor.
  function zoomByButton(factor: number, viewport: Size): void {
    zoomAround(viewport.width / 2, viewport.height / 2, zoom.value * factor);
  }

  function reset(): void {
    zoom.value = 1;
    panX.value = 0;
    panY.value = 0;
  }

  return {
    panX,
    panY,
    zoom,
    isPanning,
    onWheel,
    onPointerDown,
    onPointerMove,
    onPointerUp,
    fit,
    zoomByButton,
    reset,
  };
}
