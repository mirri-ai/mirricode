<!-- apps/mirri-web/src/components/chat/MemberWorklog.vue -->
<!-- One member's work log on the agent surface (ADR-013 ⑥ / ADR-009): the
     member's identity, the task it was given, its narrative stream and its
     result. This is the single member view — the retired member focus panel's
     narrative content moved here when the member panel became a first-class
     surface.

     Content only: the scrolling container (and the follow-along behaviour that
     goes with it) is owned by AgentSurface, and the stop action / surface
     footer belong to its action band. Keeping a second scroller here would
     split that responsibility.

     The narrative renders through the SAME BlockStream as the main transcript
     (ADR-009), with the member-safe entries only: file references (ADR-013 ⑥)
     and the diff panel. Agent drill-down and detach stay off — a member cannot
     be talked to, delegate further, or be backgrounded.

     `taskText` / `awaitsApproval` are supplied by the parent because
     `SwarmMember` carries neither: the task's original text lives on the
     task record (AppTask.description) and the waiting state is the parent's
     derived projection. -->
<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import Markdown from './Markdown.vue';
import BlockStream from './BlockStream.vue';
import type { SwarmMember } from '../../composables/swarmGroups';
import { suspendedReasonText } from '../../lib/suspendedReason';
import type { AssistantRenderBlock } from '../chatTurnRendering';
import type { FilePreviewRequest, ToolCall, ToolMedia, TurnAttachment } from '../../types';

const props = withDefaults(
  defineProps<{
    member?: SwarmMember;
    blocks: AssistantRenderBlock[];
    isStreaming: (blk: AssistantRenderBlock) => boolean;
    historyLoading?: boolean;
    /** The task's original text (US2.2 ①) — from the task record, since the
     *  member shape carries no prompt. */
    taskText?: string;
    /** The member is blocked on a user decision (approval / question). */
    awaitsApproval?: boolean;
  }>(),
  { historyLoading: false, awaitsApproval: false },
);

const emit = defineEmits<{
  openFile: [target: FilePreviewRequest];
  /** Media a member produced. Without this the card renders a preview the
   *  user can click and nothing happens — a dead entry (US2.6). */
  openMedia: [media: ToolMedia];
  /** A steer attachment from the member's narrative, forwarded raw: the
   *  media-vs-file decision (and the previewable-type whitelist) belongs to
   *  the pane that owns that policy, not here. */
  activateAttachment: [att: TurnAttachment];
  openToolDiff: [tool: ToolCall];
  /** Jump to the approval card that is holding this member (US5.4). */
  focusApproval: [];
}>();

const { t } = useI18n();

/** The engine's prose reason for a suspended member (ADR-011 two shapes: a
 *  structured reason is a marker, not prose, so it yields nothing here). */
const suspendedReason = computed(() => suspendedReasonText(props.member?.suspendedReason));
</script>

<template>
  <div class="worklog">
    <div v-if="member" class="wl-head">
      <span class="dot" :class="`dot--${member.phase}`" aria-hidden="true" />
      <span class="wl-name">{{ member.name }}</span>
      <span v-if="member.subagentType" class="badge">{{ member.subagentType }}</span>
      <span v-if="member.model" class="badge">{{ member.model }}</span>
    </div>

    <!-- Waiting on the user (ADR-008 ①/④): warning, low emphasis, static —
         visually distinct from failure. The button is the way back to the
         approval card, which lives in the main conversation. -->
    <div v-if="suspendedReason" class="wl-reason">{{ suspendedReason }}</div>

    <div v-if="awaitsApproval" class="wl-await" role="status">
      <span class="wl-await-label">{{ t('surface.memberAwaiting') }}</span>
      <button type="button" class="wl-jump" @click="emit('focusApproval')">
        {{ t('surface.goHandleApproval') }}
      </button>
    </div>

    <div v-if="taskText" class="wl-field">
      <span class="wl-label">{{ t('surface.taskLabel') }}</span>
      <p class="wl-task">{{ taskText }}</p>
    </div>

    <div v-if="historyLoading" class="wl-field">
      <span class="wl-label">{{ t('surface.historyLoading') }}</span>
    </div>

    <div v-if="blocks.length > 0" class="wl-narrative">
      <BlockStream
        :blocks="blocks"
        :is-streaming="isStreaming"
        :mobile="true"
        tool-diff-panel
        open-file-enabled
        @open-file="emit('openFile', $event)"
        @open-media="emit('openMedia', $event)"
        @activate-attachment="emit('activateAttachment', $event)"
        @open-tool-diff="emit('openToolDiff', $event)"
      />
    </div>

    <div v-if="member?.summary" class="wl-field">
      <span class="wl-label">{{ t('surface.resultLabel') }}</span>
      <Markdown :text="member.summary" />
    </div>
  </div>
</template>

<style scoped>
/* No overflow here — AgentSurface owns the scroller and the follow-along. */
.worklog {
  display: flex;
  flex-direction: column;
  gap: 16px;
  min-width: 0;
}
.wl-reason { color: var(--color-warning); }
.wl-head {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.wl-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: var(--weight-medium);
  color: var(--color-text);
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
/* Awaiting banner — the same visual language as the retired member focus view
   (warning border + soft fill, static, no animation). */
.wl-await {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  border: 1px solid var(--color-warning-bd);
  border-radius: var(--radius-md);
  background: var(--color-warning-soft);
}
.wl-await-label {
  flex: 1;
  min-width: 0;
  color: var(--color-warning);
  font-size: var(--text-sm);
  font-weight: var(--weight-medium);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.wl-jump {
  flex: none;
  background: none;
  border: 1px solid var(--color-warning-bd);
  border-radius: var(--radius-xs);
  color: var(--color-warning);
  font-size: var(--text-xs);
  padding: 1px 7px;
  cursor: pointer;
  white-space: nowrap;
}
.wl-jump:hover {
  background: color-mix(in srgb, var(--color-warning) 8%, transparent);
}
.wl-jump:focus-visible {
  outline: 2px solid var(--color-accent-soft);
  outline-offset: 1px;
}
.wl-narrative {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: 0;
}
.wl-narrative :deep(.tool-group) {
  min-width: 0;
}
/* The narrative keeps the member panel's compact type scale (the main
   transcript's `.msg` size would read as a user message here). */
.wl-narrative :deep(.msg) {
  font-size: var(--text-sm);
}
.wl-field {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}
.wl-label {
  color: var(--color-text-muted);
  font-family: var(--font-mono);
  font-size: var(--text-xs);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}
.wl-task {
  margin: 0;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  color: var(--color-text);
  font-size: var(--text-sm);
}
/* Status dot — the same palette as MemberRail / SurfaceTabs / StatusDot. */
.dot {
  flex: none;
  width: 7px;
  height: 7px;
  border-radius: var(--radius-full);
  background: var(--color-text-faint);
}
.dot--working {
  background: var(--color-accent);
  animation: dot-pulse 1.6s var(--ease-out) infinite;
}
.dot--awaiting,
.dot--suspended,
.dot--backoff {
  background: var(--color-warning);
}
.dot--completed {
  background: var(--color-success);
}
.dot--failed {
  background: var(--color-danger);
}
.dot--aborted {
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
@media (prefers-reduced-motion: reduce) {
  .dot {
    animation: none !important;
  }
}
</style>
