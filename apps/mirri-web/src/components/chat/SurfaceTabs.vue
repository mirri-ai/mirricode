<!-- apps/mirri-web/src/components/chat/SurfaceTabs.vue -->
<!-- Surface tab strip (ADR-013): one tab per visible agent surface. Controlled
     — it owns no selection state, so `activate` / `close` go to the parent and
     the strip re-renders from props. -->
<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';

import type { SurfaceTabItem } from '../../composables/useConversationSurfaces';

const props = defineProps<{ items: SurfaceTabItem[]; activeId: string }>();

const emit = defineEmits<{
  activate: [id: string];
  close: [id: string];
}>();

const { t } = useI18n();

// The pinned navigation tab's id (SDR-012). Compared as a module constant so
// the component renders by identity without hardcoding the string at each
// binding site.
const MAIN_TAB_ID = 'main';

const stripEl = ref<HTMLElement | null>(null);
// A Map, not an array: a function ref fires on every patch, so pushing into an
// array would leave stale detached nodes behind and focus restoration could
// silently land on one of them.
const tabEls = new Map<string, HTMLElement>();

/** No overflow menu: every tab is rendered and the strip scrolls
 *  horizontally. An "+N" menu would need a popover, a second focus trap and
 *  its own keyboard model — and a button that opens nothing is exactly the
 *  false affordance US2.6 forbids. Horizontal scroll keeps every surface one
 *  click away with no extra machinery. */
const tabs = computed(() => props.items);

function setTabEl(id: string, el: Element | null): void {
  if (el instanceof HTMLElement) tabEls.set(id, el);
  else tabEls.delete(id);
}

function focusById(id: string): void {
  tabEls.get(id)?.focus();
}

/** Under overflow the active tab can sit outside the visible window. The
 *  scroll is done by hand rather than via `scrollIntoView` because that call
 *  also scrolls the page ancestors, which would drag the whole chat upward. */
function revealActive(): void {
  const strip = stripEl.value;
  const el = tabEls.get(props.activeId);
  if (!strip || !el) return;
  const stripRect = strip.getBoundingClientRect();
  const elRect = el.getBoundingClientRect();
  const pad = 24;
  if (elRect.left < stripRect.left) {
    strip.scrollLeft -= stripRect.left - elRect.left + pad;
  } else if (elRect.right > stripRect.right) {
    strip.scrollLeft += elRect.right - stripRect.right + pad;
  }
}

/** Activating rebuilds the strip; without this the element that just received
 *  focus is destroyed and focus falls to the document body. */
async function activateAndRestoreFocus(id: string): Promise<void> {
  emit('activate', id);
  await nextTick();
  revealActive();
  focusById(id);
}

/** Closing the active tab destroys the element that had focus. Move focus to
 *  the neighbour (left first, then right) so a keyboard user is not dropped
 *  to the document body (§5.4 focus restoration). */
function neighbourOf(id: string): string | undefined {
  const ids = props.items.map((i) => i.id);
  const at = ids.indexOf(id);
  if (at < 0) return undefined;
  return ids[at - 1] ?? ids[at + 1];
}

function onClose(id: string): void {
  const next = neighbourOf(id);
  emit('close', id);
  if (next === undefined) return;
  void nextTick(() => focusById(next));
}

function onKeydown(event: KeyboardEvent, id: string): void {
  const ids = tabs.value.map((i) => i.id);
  const at = ids.indexOf(id);
  if (at < 0) return;
  let target: string | undefined;
  if (event.key === 'ArrowRight') target = ids[(at + 1) % ids.length];
  else if (event.key === 'ArrowLeft') target = ids[(at - 1 + ids.length) % ids.length];
  else if (event.key === 'Home') target = ids[0];
  else if (event.key === 'End') target = ids.at(-1);
  if (!target) return;
  event.preventDefault();
  void activateAndRestoreFocus(target);
}

// Activation from outside the strip (a click, a shortcut, a parent re-render)
// rebuilds the strip too, so focus follows the new active tab and the active
// tab is scrolled into view before it is focused.
watch(
  () => props.activeId,
  async (id) => {
    await nextTick();
    revealActive();
    focusById(id);
  },
);
</script>

<template>
  <div
    v-if="tabs.length > 0"
    ref="stripEl"
    class="surface-tabs"
    role="tablist"
    :aria-label="t('surface.tabsLabel')"
  >
    <template v-for="item in tabs" :key="item.id">
      <div
        :ref="(el) => setTabEl(item.id, el as Element | null)"
        class="stab"
        :class="{ 'is-on': item.id === activeId, 'is-awaiting': item.attention }"
        role="tab"
        :aria-selected="item.id === activeId"
        :aria-controls="`surface-panel-${item.id}`"
        :data-surface-id="item.id"
        :tabindex="item.id === activeId ? 0 : -1"
        @click="emit('activate', item.id)"
        @keydown="onKeydown($event, item.id)"
      >
        <span
          v-if="item.id !== MAIN_TAB_ID"
          class="dot"
          :class="`dot--${item.phase}`"
          aria-hidden="true"
        />
        <span class="label">{{
          item.id === MAIN_TAB_ID
            ? item.label || t('surface.mainTab')
            : item.label || t('surface.unclassified')
        }}</span>
        <span v-if="item.id !== MAIN_TAB_ID && item.count" class="count">{{ item.count }}</span>
        <span v-if="item.id !== MAIN_TAB_ID && item.attention" class="badge">{{
          t('surface.needsYou')
        }}</span>
      </div>
      <!-- Sibling, not child: a focusable control inside role="tab" would put a
           nested tab stop in the strip. -->
      <button
        v-if="item.closable"
        type="button"
        class="stab-close"
        :class="{ 'is-on': item.id === activeId }"
        :aria-label="t('surface.closeTab', { label: item.label || t('surface.unclassified') })"
        :data-close-id="item.id"
        @click="onClose(item.id)"
      >
        <svg width="9" height="9" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
          <path
            d="M6.4 5 12 10.6 17.6 5 19 6.4 13.4 12 19 17.6 17.6 19 12 13.4 6.4 19 5 17.6 10.6 12 5 6.4z"
          />
        </svg>
      </button>
    </template>
  </div>
</template>

<style scoped>
.surface-tabs {
  flex: none;
  display: flex;
  align-items: stretch;
  gap: 2px;
  height: 38px;
  min-width: 0;
  padding: 0 10px;
  border-bottom: 1px solid var(--color-line);
  background: var(--color-bg);
  overflow-x: auto;
  overflow-y: hidden;
  scrollbar-width: none;
  scroll-behavior: smooth;
}
.surface-tabs::-webkit-scrollbar {
  display: none;
}
.stab {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  flex: none;
  min-width: 0;
  max-width: 200px;
  padding: 0 4px;
  border-bottom: 2px solid transparent;
  color: var(--color-text-muted);
  font: var(--text-sm) var(--font-ui);
  font-weight: var(--weight-medium);
  cursor: pointer;
  white-space: nowrap;
  user-select: none;
  transition:
    color var(--duration-base) var(--ease-out),
    background var(--duration-base) var(--ease-out),
    border-color var(--duration-base) var(--ease-out);
}
.stab:hover:not(.is-on) {
  color: var(--color-text);
  background: var(--color-surface-sunken);
}
.stab.is-on {
  color: var(--color-text);
  border-bottom-color: var(--color-accent);
}
.stab:focus-visible {
  outline: none;
  box-shadow: inset var(--p-focus-ring);
  border-radius: var(--radius-xs) var(--radius-xs) 0 0;
}
.stab .label {
  overflow: hidden;
  text-overflow: ellipsis;
}
.stab .count {
  font: 11px var(--font-mono);
  color: var(--color-text-faint);
}
.stab .badge {
  flex: none;
  padding: 0 5px;
  border-radius: var(--radius-full);
  background: var(--color-warning-soft);
  color: var(--color-warning);
  font: var(--text-xs) var(--font-ui);
  font-weight: var(--weight-medium);
  line-height: 16px;
}
.dot {
  flex: none;
  width: 6px;
  height: 6px;
  border-radius: var(--radius-full);
  background: var(--color-text-faint);
}
.dot--running {
  background: var(--color-accent);
  animation: dot-pulse 1.6s var(--ease-out) infinite;
}
.dot--attention {
  background: var(--color-warning);
}
.dot--ok {
  background: var(--color-success);
}
.dot--error {
  background: var(--color-danger);
}
.dot--idle {
  background: var(--color-text-faint);
}
@keyframes dot-pulse {
  0%,
  100% {
    opacity: 1;
  }
  50% {
    opacity: 0.35;
  }
}
.stab-close {
  flex: none;
  align-self: center;
  width: 17px;
  height: 17px;
  margin-left: -5px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 0;
  border-radius: var(--radius-xs);
  background: transparent;
  color: var(--color-text-faint);
  cursor: pointer;
  transition:
    background var(--duration-base) var(--ease-out),
    color var(--duration-base) var(--ease-out);
}
.stab-close:hover {
  background: var(--color-line);
  color: var(--color-text);
}
.stab-close:focus-visible {
  outline: none;
  box-shadow: var(--p-focus-ring);
}
@media (prefers-reduced-motion: reduce) {
  .surface-tabs {
    scroll-behavior: auto;
  }
  .dot {
    animation: none !important;
  }
}
</style>
