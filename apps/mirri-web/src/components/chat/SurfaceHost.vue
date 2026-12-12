<!-- apps/mirri-web/src/components/chat/SurfaceHost.vue -->
<!-- The conversation surface host (ADR-013 ②, §5.3).
     Every visited surface stays mounted and is shown/hidden with v-show, so a
     switch keeps scroll position and collapse state. `<KeepAlive>` is NOT the
     tool here — it caches component vnodes, and a <section> wrapper would
     still unmount the whole subtree on switch.

     The main surface is always present (it is the conversation); agent
     surfaces are one instance per visited tab, and the `agent` slot's
     `visible` scope tells the surface to render its shell without the
     narrative stream while it is off screen. -->
<script setup lang="ts">
import { MAIN_SURFACE_ID } from '../../composables/useConversationSurfaces';

defineProps<{
  activeId: string;
  /** Every surface the user has opened in this session, in tab order. */
  mountedIds: string[];
}>();
</script>

<template>
  <div class="surface-viewport">
    <section
      :id="`surface-panel-${MAIN_SURFACE_ID}`"
      class="surface"
      role="tabpanel"
      :hidden="activeId !== MAIN_SURFACE_ID"
    >
      <slot name="main" />
    </section>

    <section
      v-for="id in mountedIds"
      v-show="activeId === id"
      :id="`surface-panel-${id}`"
      :key="id"
      class="surface"
      role="tabpanel"
    >
      <slot name="agent" :surface-id="id" :visible="activeId === id" />
    </section>
  </div>
</template>

<style scoped>
.surface-viewport {
  flex: 1;
  min-height: 0;
  position: relative;
  display: flex;
  flex-direction: column;
}
.surface {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
/* v-show sets an inline display:none on the agent panels; the main panel is
   toggled with `hidden`, which a scoped display rule would otherwise beat. */
.surface[hidden] {
  display: none;
}
</style>
