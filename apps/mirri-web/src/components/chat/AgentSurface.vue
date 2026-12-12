<!-- apps/mirri-web/src/components/chat/AgentSurface.vue -->
<!-- The agent surface (ADR-013 ②⑥): one delegation batch as its own screen —
     header identity, member rail, the focused member's work log, and an action
     band.

     The narrative is the only part that follows the bottom of the scroller
     (lib/scrollFollow); the header, rail and band stay fixed. `visible=false`
     keeps the frame (a switch back is then instant and the scroll position
     survives) but not the narrative — a hidden surface holds state, it does
     not keep a render loop (§5.3).

     No composer in the band: a member cannot be talked to (ADR-007), and a
     disabled input would advertise a capability that does not exist. -->
<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import MemberRail from './MemberRail.vue';
import MemberWorklog from './MemberWorklog.vue';
import type { AgentSurfaceCandidate } from '../../lib/agentSurfaces';
import type { SwarmMember } from '../../composables/swarmGroups';
import type { AssistantRenderBlock } from '../chatTurnRendering';
import type { FilePreviewRequest, ToolCall, ToolMedia, TurnAttachment } from '../../types';
import { createScrollFollow } from '../../lib/scrollFollow';

const props = withDefaults(
  defineProps<{
    surface?: AgentSurfaceCandidate;
    members: SwarmMember[];
    focusedMemberId?: string;
    blocks: AssistantRenderBlock[];
    isStreaming: (blk: AssistantRenderBlock) => boolean;
    historyLoading?: boolean;
    /** The member's record failed to read — offer a retry, never a silent
     *  permanent blank. */
    historyFailed?: boolean;
    /** The focused member's task, original text (US2.2 ①) — from the task
     *  record, since `SwarmMember` carries no prompt. */
    taskText?: string;
    /** The focused member is blocked on a user decision (approval/question). */
    awaitsApproval?: boolean;
    /** False while another surface is on screen: keep the shell (header, rail,
     *  action band) so switching back is instant, but do not render the
     *  narrative stream (§5.3 — a hidden surface holds state, not a render
     *  loop). */
    visible?: boolean;
  }>(),
  { historyLoading: false, awaitsApproval: false, visible: true },
);

const emit = defineEmits<{
  close: [];
  locateMain: [];
  retryHistory: [];
  focusApproval: [];
  selectMember: [id: string];
  openFile: [target: FilePreviewRequest];
  openMedia: [media: ToolMedia];
  activateAttachment: [att: TurnAttachment];
  /** Every card on the surface belongs to a member's narrative — outside the
   *  main transcript the panel used to resolve ids against. */
  openToolDiff: [tool: ToolCall];
  stopMember: [memberId: string];
}>();

const { t } = useI18n();

const focusedMember = computed(() => props.members.find((m) => m.id === props.focusedMemberId));
const multi = computed(() => props.members.length > 1);

/** Terminal member phases — a member in one of these has stopped for good.
 *  `SwarmMember` carries no task `status`, so `isMemberLive` (which reads one)
 *  cannot be applied to it directly; the phase it was derived from is the
 *  equivalent signal. */
const TERMINAL_MEMBER_PHASES: ReadonlySet<SwarmMember['phase']> = new Set([
  'completed',
  'failed',
  'aborted',
]);

/** Stop is offered whenever the focused member can actually be stopped —
 *  `awaiting` is NOT excluded: a member parked on an approval is still a live
 *  process. */
/** Nothing to read and nothing on the way: no narrative blocks, no result, no
 *  read in flight. The surface says so instead of rendering blank — a tab the
 *  user opened must explain itself (US2.8). */
const unreadable = computed(() => {
  if (props.historyLoading || props.blocks.length > 0) return false;
  // A member's result lives on the member row, which the worklog renders; the
  // surface only knows whether there is anything left to show.
  return props.members.find((m) => m.id === props.focusedMemberId)?.summary === undefined;
});

const stoppable = computed(
  () => focusedMember.value !== undefined && !TERMINAL_MEMBER_PHASES.has(focusedMember.value.phase),
);

const phaseLabel = computed(() => {
  const phase = props.surface?.phase;
  if (phase === 'attention') return t('surface.phaseAttention');
  if (phase === 'ok') return t('surface.phaseDone');
  if (phase === 'error') return t('surface.phaseFailed');
  if (phase === 'idle') return t('surface.phaseIdle');
  return t('surface.phaseRunning');
});

// ---- following scroll -----------------------------------------------------
const scrollerEl = ref<HTMLElement | null>(null);

/** Reading position, kept as plain data because the scroller is unmounted
 *  while another surface is on screen (ADR-013 §5.3: a hidden surface holds
 *  its state, not a render loop). Restoring it is what makes switching away
 *  and back non-destructive. */
let savedScrollTop: number | null = null;
const follow = createScrollFollow(() => scrollerEl.value);

// Content growth = new blocks, plus the open block's text still growing.
// Counting the trailing text length is what makes the follow track a
// streaming member instead of only jumping when a whole block lands.
const contentSize = computed(() => {
  const last = props.blocks.at(-1);
  return props.blocks.length + (last?.kind === 'text' ? last.text.length : 0);
});

/** Pin after the layout settles (twice: the scroller mounts in the same tick
 *  the follow is re-enabled, so once may land before the DOM exists). */
async function pinToBottom(): Promise<void> {
  follow.scrollToBottom();
  await nextTick();
  follow.scrollToBottom();
}

watch(() => contentSize.value, () => void follow.onContentGrow(), { immediate: true });

// A new member's narrative starts at the bottom as well — the previous
// member's scroll position carries no meaning for it.
watch(() => props.focusedMemberId, () => void pinToBottom());

/** Switching away keeps the reading position; switching back restores it
 *  (US2.1: a surface switch must not lose where I was reading).
 *
 *  Capture happens BEFORE the DOM goes away, so it must be synchronous on the
 *  transition to hidden. Restore happens after the scroller is back in the DOM
 *  and the narrative has rendered, otherwise the position clamps to a shorter
 *  scrollHeight. Re-following is decided from the restored position: a reader
 *  who was at the bottom still follows the stream, one who had scrolled up
 *  stays where they were. */
watch(
  () => props.visible,
  (visible, wasVisible) => {
    if (!visible && wasVisible !== false) {
      savedScrollTop = scrollerEl.value?.scrollTop ?? null;
      return;
    }
    if (!visible) return;
    const restore = savedScrollTop;
    savedScrollTop = null;
    void (async () => {
      await nextTick();
      const el = scrollerEl.value;
      if (!el) return;
      if (restore === null) {
        follow.following.value = true;
        await pinToBottom();
        return;
      }
      el.scrollTop = restore;
      // At the bottom means "keep watching what arrives"; scrolled up means
      // the reader chose a position and must not be yanked back down.
      const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
      follow.following.value = dist <= 4;
    })();
  },
  // Pre-flush so the capture still sees the live DOM.
  { flush: 'pre' },
);

// Wheel/touch arrive BEFORE the browser dispatches `scroll` — stopping the
// follow here is what keeps an in-flight streaming delta from yanking the
// view back down after the user flicked up. Only upward motion counts.
function onWheel(event: WheelEvent): void {
  if (event.defaultPrevented || event.deltaY >= 0) return;
  follow.onUserIntent('up');
}

function onTouch(event: TouchEvent): void {
  const el = scrollerEl.value;
  const touch = event.touches[0];
  if (!el || !touch) return;
  // At the bottom of a growing narrative, a downward drag is the user reading
  // the live edge — they are not navigating away from it.
  if (el.scrollHeight - el.scrollTop - el.clientHeight <= 1) return;
  follow.onUserIntent('up');
}
</script>

<template>
  <div class="agent-surface">
    <header class="as-hd">
      <span class="dot" :class="`dot--${surface?.phase ?? 'idle'}`" aria-hidden="true" />
      <h2 class="as-title">{{ surface?.unclassified ? t('surface.unclassified') : surface?.label }}</h2>
      <span class="badge">{{ phaseLabel }}</span>
      <!-- A synthetic bucket is not a batch: a done/total count there would
           read as progress of something never dispatched. -->
      <span v-if="surface && !surface.unclassified && surface.total > 1" class="count">
        {{ surface.done }}/{{ surface.total }}
      </span>
      <span class="grow" />
      <button
        type="button"
        class="as-close"
        :aria-label="t('surface.closeTab', { label: surface?.unclassified || !surface ? t('surface.unclassified') : surface.label })"
        @click="emit('close')"
      >
        <svg width="9" height="9" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
          <path
            d="M6.4 5 12 10.6 17.6 5 19 6.4 13.4 12 19 17.6 17.6 19 12 13.4 6.4 19 5 17.6 10.6 12 5 6.4z"
          />
        </svg>
      </button>
    </header>

    <MemberRail
      v-if="multi && visible"
      :members="members"
      :selected-id="focusedMemberId"
      @select="emit('selectMember', $event)"
      @focus-approval="emit('focusApproval')"
    />

    <div
      v-if="visible"
      ref="scrollerEl"
      class="as-scroller"
      @scroll.passive="follow.onScroll"
      @wheel.passive="onWheel"
      @touchstart.passive="onTouch"
      @touchmove.passive="onTouch"
    >
      <div class="as-col">
        <MemberWorklog
          :member="focusedMember"
          :blocks="blocks"
          :is-streaming="isStreaming"
          :history-loading="historyLoading"
          :task-text="taskText"
          :awaits-approval="awaitsApproval"
          @open-file="emit('openFile', $event)"
          @open-media="emit('openMedia', $event)"
          @activate-attachment="emit('activateAttachment', $event)"
          @open-tool-diff="emit('openToolDiff', $event)"
          @focus-approval="emit('focusApproval')"
        />

        <!-- The member's record is empty and nothing is loading: say why and
             offer the way back, rather than a blank pane. -->
        <div v-if="unreadable" class="as-empty" role="status">
          <h3 class="as-empty-title">{{ t('surface.unreadableTitle') }}</h3>
          <p class="as-empty-body">{{ t('surface.unreadableBody') }}</p>
          <button v-if="props.historyFailed" type="button" class="btn" @click="emit('retryHistory')">
            {{ t('surface.retryHistory') }}
          </button>
          <button v-else type="button" class="btn ghost" @click="emit('locateMain')">
            {{ t('surface.locateInMain') }}
          </button>
        </div>
      </div>
    </div>

    <!-- No composer here on purpose: a member cannot be talked to (ADR-007). -->
    <footer class="as-bar">
      <span class="badge" :class="{ warn: surface?.phase === 'attention' }">{{ phaseLabel }}</span>
      <span class="hint">{{ t('surface.runtimeHint') }}</span>
      <span class="grow" />
      <button
        type="button"
        class="btn"
        :class="{ ghost: surface?.phase !== 'attention' }"
        @click="surface?.phase === 'attention' ? emit('focusApproval') : emit('locateMain')"
      >
        {{ surface?.phase === 'attention' ? t('surface.goHandleApproval') : t('surface.locateInMain') }}
      </button>
      <button
        v-if="stoppable"
        type="button"
        class="btn danger"
        @click="emit('stopMember', focusedMemberId ?? '')"
      >
        {{ t('surface.stopMember') }}
      </button>
    </footer>
  </div>
</template>

<style scoped>
.agent-surface {
  display: flex;
  flex-direction: column;
  min-height: 0;
  flex: 1;
}
.as-hd {
  flex: none;
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 10px 16px;
  border-bottom: 1px solid var(--color-line);
}
.as-title {
  margin: 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--text-base);
  font-weight: var(--weight-medium);
}
.badge {
  flex: none;
  padding: 0 6px;
  border: 1px solid var(--color-line);
  border-radius: var(--radius-full);
  color: var(--color-text-muted);
  font-size: var(--text-xs);
  line-height: 16px;
  white-space: nowrap;
}
.badge.warn {
  border-color: var(--color-warning-bd);
  color: var(--color-warning);
}
.count {
  flex: none;
  color: var(--color-text-faint);
  font-size: var(--text-xs);
  font-variant-numeric: tabular-nums;
}
.grow {
  flex: 1;
  min-width: 0;
}
.as-close {
  flex: none;
  width: 22px;
  height: 22px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: none;
  border: none;
  border-radius: var(--radius-xs);
  color: var(--color-text-faint);
  cursor: pointer;
}
.as-close:hover {
  background: var(--color-hover);
  color: var(--color-text);
}
.as-close:focus-visible {
  outline: none;
  box-shadow: var(--p-focus-ring);
}
.as-scroller {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  scrollbar-gutter: stable;
}
.as-col {
  max-width: var(--read-max, 780px);
  margin: 0 auto;
  padding: 18px 16px 24px;
}
.as-empty {
  margin-top: 4px;
  padding: 16px;
  border: 1px dashed var(--color-line);
  border-radius: var(--radius-sm);
  display: flex;
  flex-direction: column;
  gap: 8px;
  align-items: flex-start;
}
.as-empty-title { margin: 0; font-size: var(--text-sm); font-weight: var(--weight-medium); color: var(--color-text); }
.as-empty-body { margin: 0; font-size: var(--text-sm); color: var(--color-text-muted); }
.as-bar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px 16px;
  border-top: 1px solid var(--color-line);
  background: var(--color-surface);
}
.as-bar .hint {
  font-size: var(--text-xs);
  color: var(--color-text-faint);
}
.btn {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 10px;
  border: 1px solid var(--color-line-strong);
  border-radius: var(--radius-xs);
  background: var(--color-surface);
  color: var(--color-text);
  font: var(--text-xs) var(--font-ui);
  cursor: pointer;
  white-space: nowrap;
}
.btn:hover {
  background: var(--color-hover);
}
.btn.ghost {
  border-color: var(--color-line);
  color: var(--color-text-muted);
}
.btn.danger {
  border-color: var(--color-line);
  color: var(--color-danger);
}
.btn.danger:hover {
  background: color-mix(in srgb, var(--color-danger) 8%, transparent);
}
.btn:focus-visible {
  outline: none;
  box-shadow: var(--p-focus-ring);
}
/* Status dot — the same palette as MemberRail / MemberWorklog. */
.dot {
  flex: none;
  width: 7px;
  height: 7px;
  border-radius: var(--radius-full);
  background: var(--color-text-faint);
}
.dot--running,
.dot--attention {
  background: var(--color-accent);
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
@media (max-width: 900px) {
  .as-bar .hint {
    display: none;
  }
}
</style>
