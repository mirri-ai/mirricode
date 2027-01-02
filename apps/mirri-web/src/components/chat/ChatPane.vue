<!-- apps/mirri-web/src/components/chat/ChatPane.vue -->
<script setup lang="ts">
import { computed, inject, nextTick, onMounted, onUnmounted, provide, ref, watch } from 'vue';
import type { Ref } from 'vue';
import { useI18n } from 'vue-i18n';
import type { ChatTurn, ApprovalBlock, FilePreviewRequest, ToolCall, ToolMedia, QueuedPromptView, TurnAttachment } from '../../types';
import type { AppModel, TurnUsage } from '../../api/types';
import Markdown from './Markdown.vue';
import BlockStream from './BlockStream.vue';
import ActivityNotice from './ActivityNotice.vue';
import CronNotice from './CronNotice.vue';
import NotificationNotice from './NotificationNotice.vue';
import UserSteerBubble from './UserSteerBubble.vue';
import MessageTime from './MessageTime.vue';
import AuthMedia from './AuthMedia.vue';
import AttachmentChip from './AttachmentChip.vue';
import MoonSpinner from '../ui/MoonSpinner.vue';
import Spinner from '../ui/Spinner.vue';
import Icon from '../ui/Icon.vue';
import TurnUsagePill from './TurnUsagePill.vue';
import { useConfirmDialog } from '../../composables/useConfirmDialog';
import { resolveModelDisplayName } from '../../lib/modelDisplayName';
import { copyTextToClipboard } from '../../lib/clipboard';
import { splitMessageInlineReferences, type InlineSegment } from '../../lib/inlineReferences';
import ReferenceChip from './ReferenceChip.vue';
import { openFileAttachment } from '../../lib/openFileAttachment';
import { formatMessageTime } from '../../lib/formatMessageTime';
import { useLiveElapsedMs } from '../../lib/workedMs';
import {
  assistantRenderBlocks,
  assistantRunAtIndex,
  assistantTurnRenderPlan,
  forkAnchorOf,
  formatDuration,
  formatTokens,
  runFinalMarkdown,
  turnBlocks,
  turnFinalText,
  turnToMarkdown,
  userSteersOf,
  type AssistantRenderBlock,
  type AssistantTurnRenderPlan,
} from '../chatTurnRendering';

const { t } = useI18n();
const { confirm } = useConfirmDialog();

// Pin-scroll injection from ConversationPane (owner of the transcript scroll
// container): keeps a toggled run header's viewport position while its work
// log expands/collapses. Contexts without the provider (e.g. the side chat's
// own ChatPane mount) fall back to a no-op.
const pinScroll = inject<(el: HTMLElement, ms?: number) => void>('pinScroll', () => {});

/**
 * Label for one end of the model-switch divider: the configured model's
 * display name when the models list resolves the alias, the alias
 * verbatim otherwise (a divider must never blank out).
 */
function modelDisplayName(alias: string | null | undefined): string {
  return resolveModelDisplayName(props.models, alias);
}

onUnmounted(() => {
  if (copiedTimer !== null) {
    clearTimeout(copiedTimer);
    copiedTimer = null;
  }
  if (copiedConversationTimer !== null) {
    clearTimeout(copiedConversationTimer);
    copiedConversationTimer = null;
  }
  if (undoFallbackTimer !== null) {
    clearTimeout(undoFallbackTimer);
    undoFallbackTimer = null;
  }
  if (unsupportedOpenTimer !== null) {
    clearTimeout(unsupportedOpenTimer);
    unsupportedOpenTimer = null;
  }
});

const props = withDefaults(
  defineProps<{
    turns: ChatTurn[];
    approvals?: { approvalId: string; block: ApprovalBlock; agentName?: string }[];
    /**
     * Available models for display-name resolution on the model-switch
     * divider (T11 review item C): when absent (e.g. the side chat), the
     * divider falls back to the raw aliases.
     */
    models?: AppModel[];
    /**
     * True while the MAIN agent has a turn in flight (not merely "session
     * busy" — background subagents and BTW side chats don't set this). Marks
     * the last assistant turn as actively streaming so its Markdown animates
     * the smooth typewriter/fade reveal; all other turns render statically.
     */
    turnActive?: boolean;
    /**
     * Epoch-ms anchor of the active session's RUNNING turn — the streaming
     * header's live elapsed clock ("Working for 12s", 1s tick). Server
     * snapshot anchor (`current_turn_started_at`) for restored sessions,
     * client turn.started stamp for live turns; absent in contexts without
     * the main session's wiring (e.g. the side chat) → the header falls back
     * to the bare "Working…" label. Completed turns never read it (the
     * server-stamped durationMs wins there).
     */
    turnStartedAtMs?: number;
    /**
     * The main conversation has an unfinished prompt (submitted, or a main
     * turn in flight). Renders the moon-spinner placeholder at the end of the
     * transcript and gates "edit & resend" on the last user message.
     */
    working?: boolean;
    /** Switches the CSS-only working moon to the faster visual cadence. */
    fastMoon?: boolean;
    /**
     * True while the session turns are being fetched (e.g. after switching to
     * a historical session). Shows a lightweight loading placeholder instead of
     * the empty-conversation state.
     */
    sessionLoading?: boolean;
    /**
     * Live compaction state of the session: non-null while the daemon rewrites
     * history, rendered as a body-sized "Compacting context…" activity notice.
     * Completion is a persistent divider turn (role 'compaction') in `turns`.
     */
    compaction?: { status: 'running' } | null;
    /**
     * True when there are older messages available above the current viewport.
     */
    hasMoreMessages?: boolean;
    /**
     * True while older messages are being fetched (rendered at the top of the pane).
     */
    loadingMore?: boolean;
    /**
     * True when the last older-message fetch failed; blocks automatic sentinel retries.
     */
    loadingMoreError?: boolean;
    /**
     * True when the conversation pane is currently following the bottom (auto-scroll).
     * Used to prevent the top sentinel from eagerly loading older messages on open.
     */
    isFollowing?: boolean;
    /**
     * When true, clicking an Edit/Write tool card opens the right-side diff
     * panel. Off in contexts that don't wire the panel (e.g. the side chat), so
     * cards there expand inline instead.
     */
    toolDiffPanel?: boolean;
    /**
     * Pending user messages queued while the session is busy. Rendered inline
     * at the tail of the transcript (after the running turn) — click to edit,
     * × to remove, drag the grip to reorder.
     */
    queued?: QueuedPromptView[];
    /**
     * Per-prompt token usage query (usage-visibility Task 6): looks up the
     * client-side projector's usage records for the turn's prompt id.
     * Absent in contexts without the main session's projector wiring
     * (e.g. the BTW side chat) — the usage pill simply doesn't render.
     */
    turnUsage?: (promptId: string) => TurnUsage | undefined;
    /**
     * The active session's wire log is gzip-compressed (session-retention):
     * the per-turn fork buttons are hidden until the archive is restored
     * (SDR-003 — a compressed session has no fork reality). Off in
     * contexts without the main session's wiring (e.g. the side chat).
     */
    sessionCompressed?: boolean;
  }>(),
  {
    approvals: () => [],
    running: false,
    sending: false,
    fastMoon: false,
    compaction: null,
    hasMoreMessages: false,
    loadingMore: false,
    loadingMoreError: false,
    isFollowing: false,
    toolDiffPanel: false,
    queued: () => [],
    sessionCompressed: false,
  },
);

// Top sentinel for lazy-loading older messages. Visible when there are older
// messages or while a page is loading; the IntersectionObserver fires as soon
// as the user scrolls (or pans) near the top of the transcript.
const topSentinelRef = ref<HTMLElement | null>(null);
let topSentinelObserver: IntersectionObserver | null = null;

function observeTopSentinel(): void {
  if (!topSentinelRef.value || typeof IntersectionObserver === 'undefined') return;
  topSentinelObserver?.disconnect();
  topSentinelObserver = new IntersectionObserver(
    (entries) => {
      const entry = entries[0];
      // Only trigger when the user has intentionally scrolled away from the
      // bottom (isFollowing=false) and the initial snapshot is no longer loading.
      if (
        entry?.isIntersecting &&
        props.hasMoreMessages &&
        !props.loadingMore &&
        !props.loadingMoreError &&
        !props.sessionLoading &&
        !props.isFollowing
      ) {
        emit('loadOlderMessages');
      }
    },
    { root: null, rootMargin: '200px 0px 0px 0px', threshold: 0 },
  );
  topSentinelObserver.observe(topSentinelRef.value);
}

onMounted(observeTopSentinel);
onUnmounted(() => {
  topSentinelObserver?.disconnect();
  topSentinelObserver = null;
});
watch(
  () => [props.hasMoreMessages, props.loadingMore, props.loadingMoreError],
  () => {
    // Re-attach the observer after a load so that a still-visible sentinel
    // (e.g. the page was not tall enough to scroll) triggers another page.
    // Wait for the next render tick because the sentinel is rendered by v-if
    // and may not exist when this watcher first fires.
    void nextTick().then(observeTopSentinel);
  },
);

// The id of the turn that is actively streaming: the last assistant turn while
// the session is running. Its Markdown renders with `streaming` (final=false);
// every other turn renders statically.
const streamingTurnId = computed<string | null>(() => {
  if (!props.turnActive || props.turns.length === 0) return null;
  const last = props.turns.at(-1)!;
  return last.role === 'assistant' ? last.id : null;
});

// Trailing "working" moon. `sending` is an optimistic flag set on submit and
// kept until the session goes idle, so during a normal turn the moon shows the
// whole time. After a page refresh that in-memory flag is gone, so fall back to
// `running` (restored from the session's live status) — otherwise a refresh mid
// stream froze the transcript with no "still working" indicator. Either flag
// shows the same moon footer.
const showWorking = computed(() => props.working);

// ---- Auto-collapse of completed assistant runs (lynx TurnView pattern) -----
// A completed run renders as a compact header (robot icon + "Worked for
// <duration> · <time>" + chevron) with its final text outside the fold; the
// thinking blocks / tool cards / intermediate text stay hidden until the run
// is expanded. The ACTIVE streaming run always renders fully expanded, live,
// and its header toggle is disabled. Expansion state is local UI state keyed
// by the run's first turn id; a newly completed run simply isn't in the set,
// so it folds automatically.
const expandedRuns = ref<Set<string>>(new Set());

function toggleRunExpanded(runKey: string): void {
  const next = new Set(expandedRuns.value);
  if (next.has(runKey)) next.delete(runKey);
  else next.add(runKey);
  expandedRuns.value = next;
}

// Per-turn fold decisions, recomputed once per reactive change (turns,
// streaming id, expanded set). Pure logic lives in chatTurnRendering.
const turnPlans = computed<Map<number, AssistantTurnRenderPlan>>(() => {
  const plans = new Map<number, AssistantTurnRenderPlan>();
  const turns = props.turns;
  const streamingId = streamingTurnId.value;
  const expanded = expandedRuns.value;
  for (let i = 0; i < turns.length; i += 1) {
    if (turns[i]?.role !== 'assistant') continue;
    const plan = assistantTurnRenderPlan(turns, i, streamingId, expanded);
    if (plan) plans.set(i, plan);
  }
  return plans;
});

function turnPlan(ti: number): AssistantTurnRenderPlan | null {
  return turnPlans.value.get(ti) ?? null;
}

// Live elapsed clock for the streaming run header: "Working for 12s" ticking
// every second while a turn streams. The 1s interval exists ONLY while
// streaming (the composable tears it down when the turn ends); a completed
// turn never re-renders on a timer — the server-stamped durationMs path in
// runHeaderLabel owns it. The anchor (`props.turnStartedAtMs`) is the
// server snapshot's `current_turn_started_at` for restored sessions and the
// client's turn.started stamp for live turns, both per-session app state, so
// a refresh or a session switch keeps ticking from the real start instead of
// resetting to zero.
const liveElapsed = useLiveElapsedMs(
  computed(() => props.turnStartedAtMs),
  computed(() => streamingTurnId.value !== null),
);

// US3.8 (ADR-7): shared 1s tick for running tool cards + the moon-side
// timer — one interval, many consumers (useLiveElapsedMs is single-anchor;
// the turn-level liveElapsed keeps its own primitive). Stops with the turn
// so interrupted cards freeze at their last tick frame.
const runningTick = ref(Date.now());
let runningTimer: ReturnType<typeof setInterval> | null = null;
watch(
  () => props.turnActive,
  (active) => {
    if (runningTimer) { clearInterval(runningTimer); runningTimer = null; }
    runningTick.value = Date.now();
    if (active) runningTimer = setInterval(() => { runningTick.value = Date.now(); }, 1_000);
  },
  { immediate: true },
);
onUnmounted(() => { if (runningTimer) clearInterval(runningTimer); });
// Known boundary: a member log (MemberWorklog, on the agent surface) mounts
// OUTSIDE this subtree, so it injects no tick and its tool cards fall back to
// the frozen `timing` — safe. Covering it would mean lifting this provide up
// to ConversationPane, which every surface instance shares.
// Readonly at the consume side: a tool card only reads the clock, so the
// provided type narrows consumers instead of exposing a writable ref.
provide<Readonly<Ref<number>>>('runningToolTick', runningTick);

// US3.8: latest running tool call beside the working moon — max
// startedAtMs wins among parallel siblings (batch-blocking means a newer
// call only exists while older batchmates still run).
const activeTool = computed(() => {
  if (!props.turnActive) return null;
  const last = props.turns.at(-1);
  if (!last) return null;
  const running = (last.tools ?? []).filter((t) => t.status === 'running' && t.startedAtMs !== undefined);
  if (running.length === 0) return null;
  const latest = running.reduce((a, b) => (a.startedAtMs! >= b.startedAtMs! ? a : b));
  return { name: latest.name, startedAtMs: latest.startedAtMs! };
});
// A tick that predates the just-stamped anchor yields a negative span — clamp
// to 0 so the card never flashes "-1ms" before the next tick.
const toolElapsedMs = computed(() =>
  activeTool.value !== null ? Math.max(0, runningTick.value - activeTool.value.startedAtMs) : null,
);

/** Run-header label: "Worked for 12.3s · 14:32" once a run completes, while
 *  the streaming run shows "Working for 12s · 14:32" (live-ticking) or the
 *  bare "Working… · 14:32" when no start anchor is known — an unanchorable
 *  stream must never be labelled with a fabricated elapsed. Duration reuses
 *  the run-end turn's durationMs semantics (the a-msg-ft footer keys off the
 *  same field) and falls back gracefully when absent. */
/** The run-end completion stamp for the footer, carried on the turn (see
 *  messagesToTurns): the engine-authoritative end instant from the wire —
 *  empty when the engine reported none, so no timestamp renders. Rendered in
 *  the reader's local timezone, the way the reader's own system spells dates
 *  and times. The zone is deliberately left off: this line sits at the right
 *  edge of the footer, where a zone label would cost width without telling the
 *  reader anything they can act on (it is always their own local zone). */
function turnEndedAtLabel(turn: ChatTurn): string {
  return turn.endedAt ? formatMessageTime(turn.endedAt, t('conversation.yesterday')) : '';
}

function runHeaderLabel(ti: number): string {
  const plan = turnPlan(ti);
  if (!plan) return '';
  const workLabel = plan.streaming
    ? liveElapsed.value !== null
      ? t('conversation.workingFor', { duration: formatDuration(liveElapsed.value) })
      : t('conversation.working')
    : plan.durationMs !== undefined && plan.durationMs > 0
      ? t('conversation.workedFor', { duration: formatDuration(plan.durationMs) })
      : t('conversation.worked');
  // Show the run's END time (footer-stamp semantics) — the header must not
  // disagree with the footer's "sent at" moment.
  const timeIso = plan.endedAt ?? plan.createdAt;
  const timeLabel = timeIso
    ? formatMessageTime(timeIso, t('conversation.yesterday'))
    : '';
  return timeLabel ? `${workLabel} · ${timeLabel}` : workLabel;
}

function onRunHeaderClick(ti: number, event: MouseEvent): void {
  const plan = turnPlan(ti);
  if (!plan || plan.streaming) return;
  toggleRunExpanded(plan.runKey);
  // Pin the header's viewport position while the work log unfolds/folds (same
  // machinery the tool rows use); the side chat (no provider) falls back to a
  // no-op.
  const el = event.currentTarget as HTMLElement | null;
  if (el) void nextTick(() => pinScroll(el));
}

const emit = defineEmits<{
  openFile: [target: FilePreviewRequest];
  openMedia: [media: ToolMedia];
  copyConversationCopied: [];
  /** Show a thinking block's full text in the right-side panel. */
  openThinking: [target: { turnId: string; blockIndex: number }];
  /** Show a compaction divider's summary text in the right-side panel. */
  openCompaction: [target: { turnId: string }];
  /** Ask the host to open (or focus) the agent surface of a delegation batch,
   *  keyed by the spawning `Agent` tool-call id; `memberId` focuses one member. */
  openSurface: [batchKey: string, memberId?: string];
  /** B7 W6 — move a running Bash tool call to the background (task.detach
   *  by tool call id; App.vue owns the RPC + ack stamping). */
  detach: [toolCallId: string];
  /** Show a tool call's diff in the right-side panel. Payload is the tool
   *  ENTITY, not its id: the panel never resolves it against a transcript
   *  (a member's cards are not in the main one). */
  openToolDiff: [tool: ToolCall];
  /** Edit + resend the last user message (parent undoes, then refills composer). */
  editMessage: [payload: { text: string; attachments?: TurnAttachment[] }];
  /** Fork the conversation at a completed turn's end (fork-at-turn): anchored
   *  on the assistant run's final turn — the history after it never carries
   *  into the new session. */
  forkAtTurn: [payload: { promptId: string; turnNo: number }];
  /** Fetch the next older page of messages (triggered by top sentinel visibility or click). */
  loadOlderMessages: [];
  /** Remove a queued message by index. */
  unqueue: [index: number];
  /** Load a queued message back into the composer for editing (and dequeue it). */
  editQueued: [index: number];
  /** Drag-to-reorder a queued message within the active session's queue. */
  reorderQueue: [payload: { from: number; to: number }];
}>();

// ---- Inline queue (pending messages while running) ------------------------
// Edit/remove are one-click; reorder is HTML5 drag-and-drop initiated from the
// grip handle (the body stays a click-to-edit button).
const dragFrom = ref<number | null>(null);
const dragOver = ref<{ index: number; position: 'before' | 'after' } | null>(null);

function hasAttachments(item: QueuedPromptView): boolean {
  return (item.attachments?.length ?? 0) > 0;
}

function onQueueEdit(index: number): void {
  // Image/video attachments round-trip through the composer now (the composer
  // can hold fileIds), so a queued prompt can be loaded back for edit whether or
  // not it carries media.
  emit('editQueued', index);
}

function onQueueDragStart(index: number, event: DragEvent): void {
  dragFrom.value = index;
  if (!event.dataTransfer) return;
  event.dataTransfer.effectAllowed = 'move';
  event.dataTransfer.setData('text/plain', String(index));
  // Use the whole row as the drag image instead of just the grip handle.
  const row = (event.currentTarget as HTMLElement | null)?.closest<HTMLElement>('.q-turn');
  if (row) event.dataTransfer.setDragImage(row, 24, 24);
}

function onQueueDragOver(index: number, event: DragEvent): void {
  if (dragFrom.value === null) return;
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
  const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
  const position = event.clientY < rect.top + rect.height / 2 ? 'before' : 'after';
  dragOver.value = { index, position };
}

function onQueueDrop(index: number, event: DragEvent): void {
  event.preventDefault();
  const from = dragFrom.value;
  const position = dragOver.value?.position ?? 'before';
  dragFrom.value = null;
  dragOver.value = null;
  if (from === null) return;
  // Convert the "before/after target row" into a final insertion index,
  // adjusting for the source row being removed first on downward moves.
  let to = position === 'before' ? index : index + 1;
  if (from < to) to -= 1;
  if (from === to) return;
  emit('reorderQueue', { from, to });
}

function onQueueDragEnd(): void {
  dragFrom.value = null;
  dragOver.value = null;
}

// Id of the most recent user turn — the only one offered an "edit & resend"
// affordance (undo only rewinds the latest exchange).
const lastUserTurnId = computed<string | null>(() => {
  for (let i = props.turns.length - 1; i >= 0; i--) {
    if (props.turns[i]!.role === 'user') return props.turns[i]!.id;
  }
  return null;
});

/** Whether to offer "edit & resend" on this turn: the latest user message, only
    while the session is idle (not mid-reply) and it isn't a slash activation. */
function canEditTurn(turn: ChatTurn): boolean {
  return (
    turn.role === 'user' &&
    turn.id === lastUserTurnId.value &&
    !props.working &&
    !turn.skillActivation &&
    !turn.pluginCommand
  );
}

/** Divider label: "Context compacted"/"auto-compacted" + optional token stats. */
function compactionDividerLabel(turn: ChatTurn): string {
  const c = turn.compaction;
  const base =
    c?.trigger === 'auto' ? t('conversation.compactedAuto') : t('conversation.compactedPlain');
  if (typeof c?.tokensBefore === 'number' && typeof c?.tokensAfter === 'number') {
    return (
      base +
      t('conversation.compactedTokens', {
        before: formatTokens(c.tokensBefore),
        after: formatTokens(c.tokensAfter),
      })
    );
  }
  return base;
}

// Per-turn copy button state (keyed by turn id)
const copiedTurn = ref<string | null>(null);

// Undo in-flight guard (keyed by turn id) — set while the server rewinds the
// turn so a second undo can't fire until the first one settles.
const undoingTurnId = ref<string | null>(null);
// Fallback that releases the undoing state if the server rewind never removes
// the turn (e.g. the undo failed). Without it the guard in confirmEditMessage
// would block any further undo.
let undoFallbackTimer: ReturnType<typeof setTimeout> | null = null;
const UNDO_FALLBACK_MS = 2500;

async function onUndo(turn: ChatTurn): Promise<void> {
  if (
    await confirm({
      title: t('conversation.undo'),
      message: t('conversation.undoConfirm'),
      variant: 'primary',
    })
  ) {
    confirmEditMessage(turn);
  }
}

/** Fork the conversation at a completed turn's end, after a confirm dialog.
 * Anchored on the assistant run's final turn — the turn's `promptId` carries
 * the daemon's durable per-turn key (`turn-<n>`); turns keyed by the live
 * correlation id or aborted brackets never resolve an anchor and are
 * skipped. */
async function onForkAtTurn(turn: ChatTurn): Promise<void> {
  const { promptId } = turn;
  // A compressed session has no fork reality (SDR-003) — restore first. The
  // button is hidden too; this is the belt under that suspender.
  if (props.sessionCompressed) return;
  if (promptId === undefined || forkAnchorOf(promptId) === undefined) return;
  if (
    await confirm({
      title: t('conversation.forkAtTurn'),
      message: t('conversation.forkAtTurnConfirm', { no: turn.no }),
      variant: 'primary',
    })
  ) {
    emit('forkAtTurn', { promptId, turnNo: turn.no });
  }
}

function confirmEditMessage(turn: ChatTurn): void {
  if (undoingTurnId.value !== null) return;
  undoingTurnId.value = turn.id;
  emit('editMessage', { text: turn.text, attachments: turn.attachments });
  // Fallback: if the server rewind never removes the turn (e.g. it failed),
  // release the guard so the user can retry.
  undoFallbackTimer = setTimeout(() => {
    undoFallbackTimer = null;
    undoingTurnId.value = null;
  }, UNDO_FALLBACK_MS);
}

// Release the undoing guard once the server rewind has actually removed the turn
// from the list (post-render, so the element is already gone).
watch(
  () => props.turns,
  (turns) => {
    if (undoingTurnId.value === null) return;
    if (turns.some((t) => t.id === undoingTurnId.value)) return;
    undoingTurnId.value = null;
    if (undoFallbackTimer !== null) {
      clearTimeout(undoFallbackTimer);
      undoFallbackTimer = null;
    }
  },
  { flush: 'post' },
);

// Copy-whole-conversation state
const copiedConversation = ref(false);
let copiedConversationTimer: ReturnType<typeof setTimeout> | null = null;

/** Convert the entire conversation to Markdown and copy to clipboard. */
function copyConversation(): void {
  if (props.turns.length === 0) return;
  const lines: string[] = [];
  for (const turn of props.turns) {
    if (
      turn.role === 'compaction' ||
      turn.role === 'cron' ||
      turn.role === 'swarmEnded' ||
      turn.role === 'modelSwitch' ||
      turn.role === 'notification'
    ) continue; // dividers / cron and task notices don't copy
    const roleLabel = turn.role === 'user' ? 'User' : 'Assistant';
    const content = turnToMarkdown(turn);
    if (content.trim()) {
      lines.push(`**${roleLabel}**\n\n${content}`);
    }
  }
  const markdown = lines.join('\n\n---\n\n');
  void copyTextToClipboard(markdown).then((ok) => {
    if (!ok) return;
    copiedConversation.value = true;
    emit('copyConversationCopied');
    if (copiedConversationTimer !== null) clearTimeout(copiedConversationTimer);
    copiedConversationTimer = setTimeout(() => {
      copiedConversationTimer = null;
      copiedConversation.value = false;
    }, 2000);
  }).catch(() => {/* ignore */});
}

function assistantRunEndingAt(index: number): ChatTurn[] {
  const run: ChatTurn[] = [];
  for (let i = index; i >= 0; i--) {
    const turn = props.turns[i];
    if (!turn || turn.role !== 'assistant') break;
    run.unshift(turn);
  }
  return run;
}

function assistantRunFinalText(index: number): string {
  return assistantRunEndingAt(index)
    .map((t) => turnFinalText(t))
    .filter(Boolean)
    .join('\n\n');
}

function finalSummaryText(): string {
  for (let i = props.turns.length - 1; i >= 0; i -= 1) {
    if (props.turns[i]?.role === 'assistant') return assistantRunFinalText(i);
  }
  return '';
}

function copyFinalSummary(): void {
  const text = finalSummaryText();
  if (!text.trim()) return;
  void copyTextToClipboard(text).then((ok) => {
    if (!ok) return;
    copiedConversation.value = true;
    emit('copyConversationCopied');
    if (copiedConversationTimer !== null) clearTimeout(copiedConversationTimer);
    copiedConversationTimer = setTimeout(() => {
      copiedConversationTimer = null;
      copiedConversation.value = false;
    }, 2000);
  }).catch(() => {/* ignore */});
}

defineExpose({ copyConversation, copyFinalSummary });

function isAssistantRunEnd(index: number): boolean {
  const turn = props.turns[index];
  if (!turn || turn.role !== 'assistant') return false;
  const next = props.turns[index + 1];
  return !next || next.role !== 'assistant';
}

// One shared timer: copying B within 1.4s of copying A must not let A's stale
// timer hide B's checkmark early. Cleared on unmount.
let copiedTimer: ReturnType<typeof setTimeout> | null = null;
function assistantRunMarkdownAt(index: number): string {
  return runFinalMarkdown(assistantRunAtIndex(props.turns, index));
}

function copyAssistantRun(index: number): void {
  const turn = props.turns[index];
  if (!turn) return;
  const markdown = assistantRunMarkdownAt(index);
  if (!markdown.trim()) return;
  void copyTextToClipboard(markdown).then((ok) => {
    if (!ok) return;
    copiedTurn.value = turn.id;
    if (copiedTimer !== null) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      copiedTimer = null;
      copiedTurn.value = null;
    }, 1400);
  }).catch(() => {/* ignore */});
}

function copyUserMessage(turn: ChatTurn): void {
  const text = turn.text;
  if (!text.trim()) return;
  void copyTextToClipboard(text).then((ok) => {
    if (!ok) return;
    copiedTurn.value = turn.id;
    if (copiedTimer !== null) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      copiedTimer = null;
      copiedTurn.value = null;
    }, 1400);
  }).catch(() => {/* ignore */});
}

function userAttachmentMedia(att: TurnAttachment): ToolMedia {
  // User-uploaded media carries no path/mime metadata; the preview panel falls
  // back to a generic label and sniffs the mime from the URL when needed. When
  // a fileId is present the preview fetches the bytes with auth (a bare
  // getFileUrl src 401s under daemon auth).
  return { kind: att.kind === 'video' ? 'video' : 'image', url: att.url, path: att.name, fileId: att.fileId };
}

// Transient "can't open this type" hint after clicking a file chip of a
// non-previewable type. Mirrors the copiedTurn timer pattern; cleared on unmount.
const unsupportedOpenName = ref<string | null>(null);
let unsupportedOpenTimer: ReturnType<typeof setTimeout> | null = null;

function onAttachmentClick(att: TurnAttachment): void {
  if (att.kind === 'image' || att.kind === 'video') {
    emit('openMedia', userAttachmentMedia(att));
    return;
  }
  // Generic files open in a new tab, but only whitelisted inert types —
  // anything else gets the unsupported hint instead of an active-document
  // preview (see openFileAttachment).
  if (att.fileId === undefined) return;
  void openFileAttachment(att.fileId, att.name, att.mediaType).then((result) => {
    if (result !== 'unsupported') return;
    unsupportedOpenName.value = att.name ?? att.fileId ?? '';
    if (unsupportedOpenTimer !== null) clearTimeout(unsupportedOpenTimer);
    unsupportedOpenTimer = setTimeout(() => {
      unsupportedOpenTimer = null;
      unsupportedOpenName.value = null;
    }, 2400);
  });
}

function isStreamingRenderBlock(turn: ChatTurn, block: AssistantRenderBlock): boolean {
  // A tool stack carries no source index of its own — it never carries the
  // terminal block either (its tools each do), so it reads as settled.
  if (block.kind === 'tool-stack') return false;
  if (turn.id !== streamingTurnId.value) return false;
  return block.sourceIndex === turnBlocks(turn).length - 1;
}

/**
 * Split a user message for chip rendering (M3): plain segments stay verbatim
 * (pre-wrap, never Markdown); activatable reference links become chips. A
 * message without references collapses to one plain segment, so the render
 * path is the same either way.
 */
function userInlineSegments(
  text: string,
  withSkills?: ChatTurn['withSkills'],
  fileRefs?: ChatTurn['fileRefs'],
): InlineSegment[] {
  return splitMessageInlineReferences(text, withSkills, fileRefs);
}

// ---- Per-turn usage pill (usage-visibility Task 6) --------------------------
// SDR-001/SDR-003 state (see TurnUsagePill.vue): the pill's hit-rate
// denominator always includes the cache-write bucket, and the write row is
// gated on a non-zero write bucket as a stopgap until a model→capability map
// is wired (usage-visibility ROADMAP).

/** Look up this turn's token usage through the parent-provided query. Only
 *  assistant-run-end turns ask, and only when the projector has a bound
 *  prompt with recorded usage — otherwise undefined and no pill renders. */
function turnUsageFor(turn: ChatTurn): TurnUsage | undefined {
  if (!props.turnUsage || !turn.promptId) return undefined;
  return props.turnUsage(turn.promptId);
}

// NOTE: the turn-summary line ("已调用 N 个工具…") was removed in f9417af. If it
// comes back, rebuild it from turnBlocks() with i18n strings — the old
// implementation lives in git history at f9417af^.
</script>

<template>
  <!-- Chat bubbles: user turns are right-aligned soft-blue bubbles; assistant
       turns are left-aligned plain text with no role/name label, in order:
       thinking → message text → tool cards. -->
  <div class="chat">
    <div v-if="sessionLoading" class="chat-loading">
      <Spinner size="sm" />
      <span class="chat-loading-text">{{ t('conversation.loading') }}</span>
    </div>
    <div v-else-if="turns.length === 0 && (!approvals || approvals.length === 0)" class="chat-empty" />

    <div
      v-if="hasMoreMessages || loadingMore"
      ref="topSentinelRef"
      class="top-sentinel"
      :class="{ 'top-sentinel-loading': loadingMore }"
    >
      <button
        v-if="!loadingMore"
        type="button"
        class="top-sentinel-btn"
        @click="emit('loadOlderMessages')"
      >
        {{ t('conversation.loadOlder') }}
      </button>
      <span v-else class="top-sentinel-text">
        <Spinner size="sm" />
        {{ t('conversation.loadingOlder') }}
      </span>
    </div>

    <template v-for="(turn, ti) in turns" :key="turn.id">
      <!-- User turn → right-aligned soft-blue bubble (undo affordance lives
           outside the bubble with an inline confirm step). -->
      <template v-if="turn.role === 'user'">
        <div class="u-turn">
          <div class="u-bub turn-anchor" :class="{ undoing: undoingTurnId === turn.id }" :data-turn-id="turn.id">
            <!-- Unified attachment chips: files, images and videos -->
            <div v-if="turn.attachments && turn.attachments.length > 0" class="u-atts">
              <AttachmentChip
                v-for="(att, ai) in turn.attachments"
                :key="ai"
                :kind="att.kind"
                :name="att.name"
                :url="att.url"
                :file-id="att.fileId"
                :media-type="att.mediaType"
                :size="att.size"
                @activate="onAttachmentClick(att)"
              />
            </div>
            <!-- Skill activation card (replaces raw XML) — a distinct status
                 block: the user must see at a glance that the engine actually
                 loaded the referenced skill(s), so it carries the accent
                 identity (skill glyph + left rule), not the bubble's plain text. -->
            <div v-if="turn.skillActivation" class="skill-act">
              <div class="skill-act-head">
                <Icon name="skill" size="sm" />
                <span class="skill-act-name">{{ turn.skillActivation.name }}</span>
                <span class="skill-act-state">{{ t('conversation.activatedSkillState') }}</span>
              </div>
              <div v-if="turn.skillActivation.args" class="skill-act-args">{{ turn.skillActivation.args }}</div>
            </div>
            <!-- Plugin command card (replaces expanded body) -->
            <div v-else-if="turn.pluginCommand" class="skill-act">
              <div class="skill-act-head">
                <span class="skill-act-arrow">▶</span>
                <span>/{{ turn.pluginCommand.pluginId }}:{{ turn.pluginCommand.commandName }}</span>
              </div>
              <div v-if="turn.pluginCommand.args" class="skill-act-args">{{ turn.pluginCommand.args }}</div>
            </div>
            <!-- User input renders verbatim (pre-wrap), never through Markdown.
                 Inline skill/command references render as chips (M3, US3.6):
                 the text is split into plain segments (verbatim) and reference
                 spans (chip); no Markdown involved. Serialized file references
                 (`@path`, E9 US9.10) render as file chips — a file chip opens
                 the preview, a folder chip is inert. -->
            <div v-else class="u-text"><template v-for="(seg, si) in userInlineSegments(turn.text, turn.withSkills, turn.fileRefs)" :key="si"><span v-if="seg.kind === 'plain'">{{ seg.text }}</span><ReferenceChip v-else-if="seg.kind === 'fileRef'" :kind="seg.refKind" :display="seg.display" :target="seg.target" :truncated="seg.truncated" @activate="emit('openFile', { path: seg.target })" /><ReferenceChip v-else :kind="seg.kind" :display="seg.display" :target="seg.target" /></template></div>
          </div>
          <div v-if="turn.createdAt || canEditTurn(turn)" class="u-meta">
            <div v-if="canEditTurn(turn)" class="u-edit-wrap" :class="{ undoing: undoingTurnId === turn.id }">
              <button
                type="button"
                class="u-edit"
                :aria-label="t('conversation.undoTooltip')"
                @click="onUndo(turn)"
              >
                <Icon name="undo" size="sm" />
              </button>
            </div>
            <button
              v-if="turn.text.trim().length > 0"
              type="button"
              class="u-copy"
              :aria-label="t('filePreview.copy')"
              @click.stop="copyUserMessage(turn)"
            >
              <Icon v-if="copiedTurn !== turn.id" name="copy" size="sm" />
              <Icon v-else name="check" size="sm" />
            </button>
            <MessageTime v-if="turn.createdAt" :time="turn.createdAt" />
          </div>
        </div>
      </template>

      <!-- Compaction divider — prior turns stay untouched; summary opens in
           the right-side panel on click. -->
      <div v-else-if="turn.role === 'compaction'" class="compact-divider turn-anchor" :data-turn-id="turn.id" role="separator">
        <span class="cd-line" aria-hidden="true" />
        <button
          v-if="turn.text"
          type="button"
          class="cd-label cd-btn"
          @click="emit('openCompaction', { turnId: turn.id })"
        >
          <span>{{ compactionDividerLabel(turn) }}</span>
          <span class="cd-view">{{ t('conversation.viewSummary') }}</span>
        </button>
        <span v-else class="cd-label">{{ compactionDividerLabel(turn) }}</span>
        <span class="cd-line" aria-hidden="true" />
      </div>

      <!-- Swarm-ended divider — a `/swarm <task>` whose main turn finished with
           no running swarm subagents (B10 D-25③). -->
      <div v-else-if="turn.role === 'swarmEnded'" class="compact-divider turn-anchor" :data-turn-id="turn.id" role="separator">
        <span class="cd-line" aria-hidden="true" />
        <span class="cd-label">{{ t('conversation.swarmEnded') }}</span>
        <span class="cd-line" aria-hidden="true" />
      </div>

      <!-- Model-switch divider — the model changed mid-turn (Task 9/11), shown
           as a non-interactive separator between the surrounding content. -->
      <div
        v-else-if="turn.role === 'modelSwitch'"
        class="compact-divider turn-anchor"
        :data-turn-id="turn.id"
        role="separator"
      >
        <span class="cd-line" aria-hidden="true" />
        <span class="cd-label">
          {{ t('conversation.modelSwitched', { from: modelDisplayName(turn.modelSwitch?.from), to: modelDisplayName(turn.modelSwitch?.to) }) }}
        </span>
        <span class="cd-line" aria-hidden="true" />
      </div>

      <!-- Cron notice — a turn triggered by a scheduled reminder, rendered as
           a lightweight in-transcript notice rather than a user bubble. -->
      <CronNotice v-else-if="turn.role === 'cron'" :text="turn.text" :cron="turn.cron" :turn-id="turn.id" :created-at="turn.createdAt" />

      <!-- Background task notification — a terminal background-task notice the
           engine delivered (origin background_task), rendered as its own
           card instead of a user bubble (B2 T11 / B7 W2). -->
      <NotificationNotice
        v-else-if="turn.role === 'notification'"
        :text="turn.text"
        :notification="turn.notification!"
        :created-at="turn.createdAt"
      />

      <!-- Assistant turn → left-aligned, no name/role label. Completed runs
           auto-collapse to a header row + the run's final text (lynx TurnView
           pattern); the active streaming run always renders fully expanded. -->
      <div
        v-else-if="turnPlan(ti)?.visible"
        class="a-msg turn-anchor"
        :data-turn-id="turn.id"
      >
        <button
          v-if="turnPlan(ti)?.isRunStart"
          type="button"
          class="a-run-hd"
          :aria-expanded="turnPlan(ti)?.folded ? 'false' : 'true'"
          @click="onRunHeaderClick(ti, $event)"
        >
          <Icon name="robot" size="sm" />
          <span class="a-run-hd-label">{{ runHeaderLabel(ti) }}</span>
          <Icon v-if="!turnPlan(ti)?.streaming" :name="turnPlan(ti)?.folded ? 'chevron-down' : 'chevron-up'" size="sm" />
        </button>
        <template v-if="turnPlan(ti)?.renderBlocks">
          <!-- The block chain renders through the shared BlockStream (the same
               component a member's narrative uses) — one render point, no UI
               drift. The steer attachment click routes back to
               onAttachmentClick: media → viewer, inert files → whitelist. -->
          <BlockStream
            :blocks="assistantRenderBlocks(turn)"
            :is-streaming="(blk) => isStreamingRenderBlock(turn, blk)"
            :thinking-duration-ms="turn.durationMs"
            :mobile="true"
            :tool-diff-panel="toolDiffPanel"
            open-file-enabled
            open-surface-enabled
            detach-enabled
            @open-thinking="(sourceIndex) => emit('openThinking', { turnId: turn.id, blockIndex: sourceIndex })"
            @open-file="emit('openFile', $event)"
            @open-media="emit('openMedia', $event)"
            @activate-attachment="onAttachmentClick"
            @open-tool-diff="emit('openToolDiff', $event)"
            @open-surface="(id: string, mid?: string) => emit('openSurface', id, mid)"
            @detach="emit('detach', $event)"
          />
        </template>
        <!-- Steered user bubbles render OUTSIDE the fold (ADR-010: the steer
             must stay visible when the run collapses) — in folded state only,
             since an expanded/streaming run already renders them in the block
             chain above. -->
        <UserSteerBubble
          v-for="steer of turnPlan(ti)?.folded ? userSteersOf(turn) : []"
          :key="`steer-${steer.id}`"
          class="steer-outside-fold"
          :text="steer.text"
          :attachments="steer.attachments"
          :created-at="steer.createdAt"
          @activate-attachment="onAttachmentClick"
        />
        <!-- Final text OUTSIDE the fold, on the run's end turn — only the
             terminal block, per the lynx terminal-text rule. A run ending on
             a tool call shows just the expand hint here instead. -->
        <div v-if="turnPlan(ti)?.folded && turnPlan(ti)?.isRunEnd && turnPlan(ti)?.finalText" class="msg">
          <Markdown :text="turnPlan(ti)!.finalText" :open-file="(target) => emit('openFile', target)" />
        </div>
        <div v-else-if="turnPlan(ti)?.folded && turnPlan(ti)?.isRunEnd" class="a-run-empty">
          {{ t('conversation.noTextOutput') }}
        </div>
        <div
          v-if="turn.id !== streamingTurnId && isAssistantRunEnd(ti) && (assistantRunMarkdownAt(ti).trim().length > 0 || turn.durationMs !== undefined || turnUsageFor(turn) !== undefined || turn.promptId !== undefined)"
          class="a-msg-ft"
        >
          <button
            v-if="assistantRunMarkdownAt(ti).trim().length > 0"
            class="a-cpbtn"
            :aria-label="t('filePreview.copy')"
            @click="copyAssistantRun(ti)"
          >
            <Icon v-if="copiedTurn !== turn.id" name="copy" size="sm" />
            <Icon v-else name="check" size="sm" />
          </button>
          <button
            v-if="!sessionCompressed && forkAnchorOf(turn.promptId) !== undefined"
            type="button"
            class="a-cpbtn"
            :aria-label="t('conversation.forkAtTurnTooltip')"
            @click.stop="onForkAtTurn(turn)"
          >
            <Icon name="git-branch" size="sm" />
          </button>
          <TurnUsagePill v-if="turnUsageFor(turn)" :usage="turnUsageFor(turn)" />
          <!-- The wall-clock stamp closes the left-anchored metadata group.
               It carries no affordance, so it renders quieter than the
               actionable buttons to its left. -->
          <span v-if="turnEndedAtLabel(turn)" class="a-ended-at">{{ turnEndedAtLabel(turn) }}</span>
        </div>
      </div>
    </template>

    <!-- Pending approvals are rendered in the bottom dock (ConversationPane),
         alongside questions, so both blocking prompts share one position. -->

    <!-- Compaction in progress — body-sized moon activity notice -->
    <ActivityNotice v-if="compaction" :label="t('conversation.compacting')" />

    <!-- Working placeholder — moon spinner while the turn is in flight (covers
         a page refresh mid-stream, where `sending` was lost but the session is
         still running). -->
    <div v-if="showWorking" class="sending-placeholder">
      <MoonSpinner :fast="fastMoon" />
      <span v-if="activeTool && toolElapsedMs !== null" class="working-tool">
        {{ t('conversation.workingTool', { name: activeTool.name, duration: formatDuration(toolElapsedMs) }) }}
      </span>
    </div>

    <!-- Inline queue — pending user messages shown after the running turn.
         Click to edit, × to remove, drag the grip to reorder. -->
    <div v-if="queued.length > 0" class="q-stack">
      <div class="q-head">
        <span class="q-title">
          <Icon name="mail" size="sm" />
          {{ t('composer.queueLabel') }} · <b>{{ queued.length }}</b>
        </span>
        <span class="q-hint">{{ t('composer.queueAutoDrain') }}</span>
      </div>
      <div
        v-for="(item, qi) in queued"
        :key="qi"
        class="u-turn q-turn"
        :class="{
          'q-dragging': dragFrom === qi,
          'drop-before': dragOver?.index === qi && dragOver.position === 'before',
          'drop-after': dragOver?.index === qi && dragOver.position === 'after',
        }"
        @dragover="onQueueDragOver(qi, $event)"
        @drop="onQueueDrop(qi, $event)"
      >
        <div class="u-bub q-bub">
          <span
            class="q-grip"
            :title="t('composer.queueDragTitle')"
            draggable="true"
            @dragstart="onQueueDragStart(qi, $event)"
            @dragend="onQueueDragEnd"
          >
            <Icon name="grip" size="sm" />
          </span>
          <button
            type="button"
            class="q-body"
            :title="t('composer.editQueued')"
            @click="onQueueEdit(qi)"
          >
            <!-- Queued text is the wire form (full reference links — what
                 submit, edit-back, and server validation consume); the chip
                 rendering is the same overlay the user bubble applies (M3):
                 split into plain/reference segments, references as chips. File
                 references (E9) get the same file-chip treatment. -->
            <span v-if="item.text" class="u-text q-text"><template v-for="(seg, si) in userInlineSegments(item.text)" :key="si"><span v-if="seg.kind === 'plain'">{{ seg.text }}</span><ReferenceChip v-else-if="seg.kind === 'fileRef'" :kind="seg.refKind" :display="seg.display" :target="seg.target" @activate="emit('openFile', { path: seg.target })" /><ReferenceChip v-else :kind="seg.kind" :display="seg.display" :target="seg.target" /></template></span>
            <span v-else class="q-text q-text-placeholder">
              <Icon name="file" size="sm" />
              {{ t('composer.queuedAttachments', { n: item.attachments?.length ?? 0 }) }}
            </span>
          </button>
          <div v-if="hasAttachments(item)" class="q-imgs">
            <template v-for="(att, ai) in item.attachments" :key="ai">
              <span v-if="att.kind === 'file'" class="q-file">
                <Icon name="file" size="sm" />
                {{ att.name ?? att.fileId }}
              </span>
              <AuthMedia
                v-else
                :url="att.url"
                :kind="att.kind"
                :file-id="att.fileId"
                media-class="q-img"
                :controls="false"
                muted
              />
            </template>
          </div>
          <span v-if="qi === 0" class="q-tag q-tag-next">{{ t('composer.queueNext') }}</span>
          <span v-else class="q-tag q-tag-idx">#{{ qi + 1 }}</span>
          <button
            type="button"
            class="q-rm"
            :aria-label="t('composer.remove')"
            @click.stop="emit('unqueue', qi)"
          >
            <Icon name="close" size="sm" />
          </button>
        </div>
      </div>
    </div>

  <!-- Transient hint after clicking a file chip whose type can't be opened. -->
  <div v-if="unsupportedOpenName !== null" class="open-unsupported" role="status">
    {{ t('composer.attachmentOpenUnsupported', { name: unsupportedOpenName }) }}
  </div>
  </div>

</template>

<style scoped>
.chat-empty {
  /* Fills the chat area and centers the hint vertically (parent grows via flex). */
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 24px 16px;
  color: var(--faint);
  text-align: center;
}
.chat-empty-text { font-size: var(--ui-font-size-sm); }

.chat-loading {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 24px 16px;
  color: var(--muted);
}
.chat-loading-text { font-size: var(--ui-font-size-sm); }

/* ===================== Bubble layout ===================== */
.chat {
  --chat-turn-gap: 16px;
  --chat-block-gap: 10px;
  --chat-section-gap: 18px;
  display: flex;
  flex-direction: column;
  gap: 0;
  padding: 16px 14px 20px;
  flex: 1;
  min-height: 0;
}
.chat .chat-empty { align-self: stretch; }

/* Bottom-center pill for the "can't open this file type" hint. */
.open-unsupported {
  position: absolute;
  bottom: 16px;
  left: 50%;
  transform: translateX(-50%);
  max-width: min(90%, 480px);
  padding: 6px 12px;
  border-radius: var(--radius-md);
  border: 1px solid var(--color-line);
  background: var(--color-surface-raised);
  color: var(--color-text-muted);
  font-size: var(--ui-font-size-sm);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  pointer-events: none;
  z-index: 2;
}
.chat > .u-turn,
.chat > .a-msg,
.chat > .compact-divider,
.chat > .cron-notice,
.chat > .sending-placeholder,
.chat > :deep(.activity-notice) {
  margin-top: var(--chat-turn-gap);
}
.chat > .a-msg {
  margin-top: 10px;
}
.chat > .u-turn:first-child,
.chat > .a-msg:first-child,
.chat > .compact-divider:first-child,
.chat > .cron-notice:first-child,
.chat > .sending-placeholder:first-child,
.chat > :deep(.activity-notice:first-child) {
  margin-top: 0;
}

/* User turn — wraps the bubble + meta row so they lay out as one right-aligned group. */
.u-turn {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  align-self: flex-start;
  width: 100%;
}

/* User message → right-aligned soft-blue bubble (redesign .p-bubble-user). */
.u-bub {
  align-self: flex-end;
  max-width: 78%;
  background: var(--color-accent-soft);
  border: 1px solid var(--color-accent-bd);
  color: var(--color-text);
  border-radius: var(--radius-xl) var(--radius-xl) var(--radius-sm) var(--radius-xl);
  padding: 11px 15px;
  font-size: var(--content-font-size);
  line-height: var(--leading-normal);
  box-shadow: var(--shadow-xs);
}
.u-meta {
  align-self: flex-end;
  display: flex;
  justify-content: flex-end;
  align-items: center;
  max-width: 78%;
  margin-top: 2px;
  margin-right: 4px;
}
.u-meta .u-edit {
  min-height: 22px;
  box-sizing: border-box;
}
/* User input is shown verbatim — preserve newlines, break long tokens. */
.u-text {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

/* Undo/edit-and-resend affordance on the most recent user message. The trigger
   button sits outside the user bubble; clicking it swaps in an inline confirm
   row with Confirm/Cancel actions. */
.u-edit {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 2px 5px;
  background: none;
  border: none;
  border-radius: var(--radius-sm);
  color: var(--muted);
  font: inherit;
  font-size: var(--text-base);
  line-height: 1;
  cursor: pointer;
  opacity: 0.7;
  transition: opacity 0.12s, color 0.12s, background-color 0.12s;
}
.u-edit svg {
  display: block;
  flex: none;
}
.u-edit:hover { opacity: 1; color: var(--color-accent); background: var(--hover); }
/* Copy button — icon-only, shares the undo button's muted→hover style. */
.u-copy {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 2px 5px;
  background: none;
  border: none;
  border-radius: var(--radius-sm);
  color: var(--muted);
  font: inherit;
  font-size: var(--text-base);
  line-height: 1;
  cursor: pointer;
  opacity: 0.7;
  transition: opacity 0.12s, color 0.12s, background-color 0.12s;
  min-height: 22px;
  box-sizing: border-box;
}
.u-copy svg { display: block; flex: none; }
.u-copy:hover { opacity: 1; color: var(--color-accent); background: var(--hover); }
/* Mobile bubble layout: right-align the undo button below the bubble. */
.u-edit-wrap { display: flex; justify-content: flex-end; }
.chat > .u-edit-wrap { margin-top: 4px; }
.chat > .u-edit-wrap + .a-msg { margin-top: 8px; }

/* Compaction divider — a full-width separator marking where the daemon
   compacted the context. Prior turns above it are untouched; clicking the
   label opens the summary in the right-side panel. */
.compact-divider {
  display: flex;
  align-items: center;
  gap: 10px;
  align-self: stretch;
  width: 100%;
  margin: var(--chat-section-gap) 0 0;
}
.chat > .compact-divider:first-child {
  margin-top: 0;
}
.cd-line {
  flex: 1;
  height: 1px;
  background: var(--line);
}
.cd-label {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  max-width: 80%;
  font-size: var(--text-base);
  color: var(--muted);
  white-space: nowrap;
}
.cd-btn {
  background: none;
  border: none;
  padding: 0;
  cursor: pointer;
  font: inherit;
  font-size: var(--text-base);
  color: var(--muted);
}
.cd-view { color: var(--color-accent); }
.cd-btn:hover .cd-view { text-decoration: underline; }

/* Assistant message → left-aligned plain column, no role label */
.a-msg {
  align-self: flex-start;
  max-width: 94%;
  width: 94%;
}
.a-msg-ft {
  display: flex;
  justify-content: flex-start;
  align-items: center;
  gap: 8px;
  height: auto;
  margin-top: var(--chat-block-gap);
  overflow: visible;
}
/* End-of-turn wall-clock stamp: the last item of the left-anchored footer
   group, so it trails the usage pill and the buttons without detaching from
   them toward the right edge of the message column. Quietest readable step —
   it is metadata, not content. */
.a-ended-at {
  display: inline-flex;
  align-items: center;
  font-size: var(--text-base);
  color: var(--color-foreground-subtlest);
  line-height: 1;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

/* Collapse header for an assistant run — robot icon + "Worked for
   <duration> · <time>" + chevron. Clicking toggles the work log; while the
   run is streaming there is no chevron and the toggle is disabled. */
.a-run-hd {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  padding: 2px 4px;
  background: none;
  border: none;
  border-radius: var(--radius-sm);
  color: var(--color-text-muted);
  font: inherit;
  font-size: var(--ui-font-size-sm);
  line-height: 1.2;
  cursor: pointer;
  text-align: left;
}
.a-run-hd:hover,
.a-run-hd:focus-visible {
  color: var(--color-accent);
  background: var(--hover);
}
.a-run-hd-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
/* Folded run without a terminal text block: a gentle hint that the work log
   is one click away (lynx TurnSummary empty state). */
.a-run-empty {
  margin-top: var(--chat-block-gap);
  font-size: var(--ui-font-size-sm);
  color: var(--color-text-faint);
  font-style: italic;
}
/* A steer bubble pulled out of the fold sits inside the left-aligned
   assistant column but right-aligns itself; keep the chat block gap. The
   class lands on UserSteerBubble's ROOT node, so a plain (non-deep) scoped
   selector matches it. */
.a-msg > .steer-outside-fold {
  margin-top: var(--chat-block-gap);
}

/* Copy button — icon-only, shares the undo button's muted→hover style so the
   message-stream action buttons (copy / undo) all read as one family. */
.a-cpbtn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 2px 5px;
  background: none;
  border: none;
  border-radius: var(--radius-sm);
  color: var(--color-foreground-muted);
  font: inherit;
  font-size: var(--text-base);
  line-height: 1;
  cursor: pointer;
  /* Actionable: stays a step stronger than the non-interactive stamp beside
     it, so the row reads "buttons here, timestamp after". */
  transition: color 0.12s, background-color 0.12s;
  min-height: 22px;
  box-sizing: border-box;
}
.a-cpbtn:hover {
  color: var(--color-accent);
  background: var(--hover);
}
.a-cpbtn svg {
  display: block;
  flex: none;
}
/* Touch devices: always show the copy buttons (no hover to reveal them) and
   give the bubble-layout button a comfortable tap size. */
@media (hover: none) {
  .a-msg-ft {
    height: auto;
    margin-top: var(--chat-block-gap);
    opacity: 1;
    pointer-events: auto;
  }
  .a-cpbtn {
    font-size: var(--ui-font-size-sm);
    padding: 8px 10px;
    margin: -4px -6px;
  }
}
/* ChatPane owns block spacing; child components own only their internal
   layout. BlockStream renders a fragment, so its roots are still DIRECT
   children of `.a-msg` — `:deep()` reaches through the component boundary
   without changing the combinator. These two blocks deliberately differ:
   the text rule is a DESCENDANT selector (it must also style the folded
   run's final-text sibling), the spacing rules are CHILD selectors (only
   the streamed chain gets block gaps and the first-child reset). */
.a-msg :deep(.msg) {
  font-size: var(--ui-font-size);
  line-height: 1.6;
  color: var(--color-text);
  font-weight: 500;
}
.a-msg :deep(.msg p) { margin: 0; }
.a-msg :deep(.msg p + p) { margin-top: 8px; }
.a-msg > :deep(.msg),
.a-msg > :deep(.think),
.a-msg > :deep(.tool-group),
.a-msg > :deep(.agent-card),
.a-msg > :deep(.agent-group),
.a-msg > :deep(.box),
.a-msg > :deep(.swarm-card),
.a-msg > :deep(.media-tool) {
  margin-top: var(--chat-block-gap);
}
.a-msg > :deep(.msg:first-child),
.a-msg > :deep(.think:first-child),
.a-msg > :deep(.tool-group:first-child),
.a-msg > :deep(.agent-card:first-child),
.a-msg > :deep(.agent-group:first-child),
.a-msg > :deep(.box:first-child),
.a-msg > :deep(.swarm-card:first-child),
.a-msg > :deep(.media-tool:first-child) {
  margin-top: 0;
}
/* Inline code only — block `pre code` (Shiki/markstream) must keep token colours. */
.a-msg :deep(:not(pre) > code) {
  font: .9em var(--font-mono);
  background: var(--color-surface-sunken);
  border: 1px solid var(--color-line);
  border-radius: var(--radius-sm);
  padding: 1px 6px;
  color: var(--color-accent-hover);
}

/* ===================== Wide tables (desktop) ===================== */
/* 760px corresponds to --p-content-max. Container-query conditions cannot
   reference CSS custom properties directly. */
@container (min-width: 760px) {
  /* markstream's content-visibility:auto implies paint containment, which can
     clip a table that breaks out of the normal Markdown width. Disable it only
     for renderers that actually contain a table. Keep contain:layout intact. */
  .a-msg :deep(.msg .markstream-vue.markdown-renderer:has(.table-node-wrapper)) {
    content-visibility: visible;
  }

  /* Let a table grow naturally beyond the reading column, centred within the
     conversation pane. The first-stage overflow-x:auto continues to handle
     content wider than this wrapper. */
  .a-msg :deep(.msg .table-node-wrapper) {
    position: relative;
    left: 50%;
    width: max-content;
    min-width: 100%;
    max-width: min(
      var(--p-table-max),
      calc(100cqi - var(--space-5) - var(--space-5))
    ) !important;
    transform: translateX(-50%);
  }
}

/* Unified attachment chips (files / images / videos) above the bubble text —
   the chip itself is AttachmentChip; this is only the row layout. */
.u-atts {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 8px;
}

/* NOTE: Chat/bubble styles live in src/style.css (global). Scoped `.u-bub`
   rules here did NOT win the cascade, so they were moved to the global sheet. */

/* Sending placeholder */
.sending-placeholder {
  align-self: flex-start;
  padding: 10px 0;
  /* The live tool timer sits inline beside the moon (US3.8). */
  display: flex;
  align-items: center;
}
/* Latest running tool call + its live elapsed, beside the working moon —
   the same faint weight ToolRow's `.tm` uses for per-card timings. */
.working-tool {
  color: var(--color-text-faint);
  font-size: 12px;
  margin-left: 8px;
  font-variant-numeric: tabular-nums;
}

/* Skill activation card (replaces raw <mirri-skill-loaded> XML) */
.skill-act {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin: 2px 0;
  padding: 5px 10px 5px 8px;
  border-left: 2px solid var(--color-accent);
  border-radius: var(--radius-xs);
  background: var(--color-accent-soft);
  align-self: flex-start;
}
.skill-act-head {
  font-size: var(--ui-font-size-sm);
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.skill-act-name {
  font-family: var(--font-mono);
  font-weight: 500;
  color: var(--color-accent-hover);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 260px;
}
.skill-act-state {
  color: var(--color-text-muted);
  white-space: nowrap;
}
.skill-act-arrow {
  color: var(--color-accent);
  font-size: var(--text-base);
}
.skill-act-args {
  font-size: var(--text-base);
  color: var(--muted);
  padding-left: 17px;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

/* Mobile font bump (+2px) */
@media (max-width: 640px) {
  .chat {
    box-sizing: border-box;
    width: 100%;
    padding: 14px max(12px, var(--safe-right)) 18px max(12px, var(--safe-left));
  }
  .u-bub {
    max-width: min(88%, calc(100vw - 52px));
  }
  .a-msg {
    width: 100%;
    max-width: 100%;
  }
  .u-bub .u-text,
  .a-msg :deep(.msg) {
    font-size: var(--ui-font-size-xl);
  }
  .a-msg :deep(.md),
  .a-msg :deep(.markdown-renderer),
  .a-msg :deep(.code-block-container),
  .a-msg :deep(.diff-wrap),
  .a-msg :deep(pre) {
    max-width: 100%;
  }
  .a-msg :deep(.code-block-container pre),
  .a-msg :deep(.diff-pre) {
    overflow-x: auto;
    -webkit-overflow-scrolling: touch;
  }
  .a-msg :deep(.media-tool.mob) {
    width: min(44vw, 160px);
  }
  .cd-label {
    min-width: 0;
    max-width: calc(100% - 48px);
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .u-edit-confirm {
    flex-wrap: wrap;
    justify-content: flex-end;
    max-width: calc(100vw - 28px);
  }
  .ts {
    font-size: var(--ui-font-size-sm);
  }
  .chat-empty-text,
  .chat-loading-text {
    font-size: var(--ui-font-size-lg);
  }
  .cd-label,
  .cd-btn {
    font-size: var(--ui-font-size);
  }
}

/* Top sentinel for lazy-loading older messages */
.top-sentinel {
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 12px 0;
  min-height: 28px;
}
.top-sentinel-loading {
  opacity: 0.8;
}
.top-sentinel-btn {
  appearance: none;
  border: 1px solid var(--border);
  background: transparent;
  color: var(--muted);
  font-size: var(--ui-font-size-sm);
  padding: 4px 12px;
  border-radius: 999px;
  cursor: pointer;
  transition: color 0.15s ease, border-color 0.15s ease;
}
.top-sentinel-btn:hover {
  color: var(--fg);
  border-color: var(--fg);
}
.top-sentinel-text {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--muted);
  font-size: var(--ui-font-size-sm);
}

.chat { background: transparent; }
.chat {
  gap: 0;
  padding: 22px 20px 26px;
}
.u-bub {
  background: var(--color-accent-soft);
  border-color: var(--color-accent-bd);
  border-radius: var(--radius-xl) var(--radius-xl) var(--radius-sm) var(--radius-xl);
  padding: 11px 15px;
  box-shadow: var(--shc);
}
.a-msg {
  max-width: 100%;
  width: 100%;
}

/* ---- Inline queue: pending user messages at the tail of the transcript ----
   Reuses .u-turn / .u-bub so the pending bubbles sit in the same right-aligned
   column as real user turns; the .q-bub modifier swaps in a lower-emphasis
   "not yet sent" treatment (surface fill + dashed border). */
.chat > .q-stack {
  margin-top: var(--chat-turn-gap);
}
.chat > .q-stack:first-child {
  margin-top: 0;
}
.q-stack {
  align-self: flex-end;
  width: 100%;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.q-head {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  padding: 0 6px;
  color: var(--color-text-faint);
  font-size: var(--ui-font-size-xs);
}
.q-title {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.q-title b {
  color: var(--color-accent-hover);
  font-weight: var(--weight-medium);
}
.q-hint {
  color: var(--color-text-faint);
}
.q-turn {
  position: relative;
}
.q-bub {
  display: flex;
  align-items: center;
  gap: 8px;
  width: fit-content;
  background: var(--color-surface-raised);
  border: 1px dashed var(--color-accent-bd);
  padding: 8px 8px 8px 6px;
  transition: border-color 0.12s ease, background 0.12s ease;
}
.q-bub:hover {
  border-color: var(--color-accent);
  background: var(--color-accent-soft);
}
.q-grip {
  flex: none;
  display: inline-flex;
  align-items: center;
  padding: 2px;
  color: var(--color-text-faint);
  cursor: grab;
  opacity: 0.7;
}
.q-grip:hover {
  opacity: 1;
}
.q-grip:active {
  cursor: grabbing;
}
.q-body {
  flex: 1;
  min-width: 0;
  background: none;
  border: none;
  padding: 0;
  margin: 0;
  font: inherit;
  color: var(--color-text);
  text-align: left;
  cursor: pointer;
  opacity: 0.82;
}
.q-bub:hover .q-body {
  opacity: 1;
}
.q-body:disabled {
  cursor: default;
}
.q-text {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.q-text-placeholder {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: var(--color-text-muted);
}
.q-imgs {
  display: flex;
  gap: 4px;
  flex: none;
}
.q-img {
  width: 28px;
  height: 28px;
  object-fit: cover;
  border-radius: var(--radius-sm);
  border: 1px solid var(--color-line);
}
.q-file {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 28px;
  padding: 0 6px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--color-line);
  color: var(--color-text-muted);
  font-size: calc(var(--ui-font-size) - 3px);
  max-width: 160px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.q-tag {
  flex: none;
  padding: 1px 6px;
  border-radius: var(--radius-full);
  font-size: var(--ui-font-size-xs);
  font-weight: var(--weight-medium);
  line-height: 1.4;
  white-space: nowrap;
}
.q-tag-next {
  color: var(--color-accent-hover);
  background: var(--color-accent-soft);
  border: 1px solid var(--color-accent-bd);
}
.q-tag-idx {
  color: var(--color-text-faint);
  background: var(--color-surface-sunken);
  border: 1px solid var(--color-line);
}
.q-rm {
  flex: none;
  width: 22px;
  height: 22px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: none;
  border: none;
  border-radius: var(--radius-sm);
  color: var(--color-text-faint);
  cursor: pointer;
  opacity: 0;
  transition: opacity 0.12s ease, background 0.12s ease, color 0.12s ease;
}
.q-bub:hover .q-rm,
.q-bub:focus-within .q-rm,
.q-rm:focus-visible {
  opacity: 1;
}
.q-rm:hover {
  background: var(--color-danger-soft);
  color: var(--color-danger);
}
/* Drag reorder: dim the row being dragged, show an insertion line on the target. */
.q-turn.q-dragging .q-bub {
  opacity: 0.45;
}
.q-turn.drop-before::before,
.q-turn.drop-after::after {
  content: "";
  position: absolute;
  left: 0;
  right: 0;
  height: 2px;
  background: var(--color-accent);
  border-radius: var(--radius-full);
  z-index: 1;
}
.q-turn.drop-before::before {
  top: -5px;
}
.q-turn.drop-after::after {
  bottom: -5px;
}

</style>
