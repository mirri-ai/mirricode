<!-- ChatDock.vue -->
<!-- Bottom dock that belongs to the chat tab: goal strip, running-task chips, -->
<!-- pending question/approval cards, and the composer. Only rendered inside a -->
<!-- chat-pane group so it never leaks into files/tasks/preview/btw panes. -->
<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import type {
  ActivationBadges,
  ApprovalBlock,
  ConversationStatus,
  FilePreviewRequest,
  PermissionMode,
  QueuedPromptView,
  SearchFilesResult,
  TaskItem,
  TodoView,
  UIQuestion,
} from '../../types';
import type {
  AppGoal,
  AppModel,
  AppSessionUsage,
  AppSkill,
  AppWarning,
  PromptReference,
  QuestionResponse,
  ThinkingLevel,
} from '../../api/types';
import type { PromptAttachment } from '../../composables/useMirriWebClient';
import type { DockGroup } from '../../lib/subagentDockGroups';
import Composer from './Composer.vue';
import UsageStatsBar from './UsageStatsBar.vue';
import TurnFailureBar from './TurnFailureBar.vue';
import GoalStrip from './GoalStrip.vue';
import QuestionCard from './QuestionCard.vue';
import ApprovalCard from './ApprovalCard.vue';
import TasksPane from './TasksPane.vue';
import SubagentDockPanel from './SubagentDockPanel.vue';
import TodoCard from './TodoCard.vue';
import Icon from '../ui/Icon.vue';
import Pill from '../ui/Pill.vue';

const props = defineProps<{
  /** Workspace display names by id (the scheduled-task approval card). */
  workspaceNames?: Record<string, string>;
  sessionId?: string;
  /** Session-level usage for the stats bar above the composer
   *  (usage-visibility Task 7). Null when no session is active; the bar
   *  itself additionally hides when there is nothing honest to show. */
  usage?: AppSessionUsage | null;
  /** Turn-failure notices for the bottom one-line error bar above the
   *  composer (routed away from the corner toast stack by channel). */
  turnFailure?: AppWarning[];
  running?: boolean;
  /** True while the empty-composer first prompt is being created + submitted.
   *  Covers the gap where draft-session creation already selected the new
   *  session (empty state → dock) before the first prompt is submitted. */
  starting?: boolean;
  queued?: QueuedPromptView[];
  searchFiles?: (q: string) => Promise<SearchFilesResult>;
  /** E9: whether the backend understands structured file references (v3). */
  supportsFileReferences?: boolean;
  uploadImage?: (file: Blob, name?: string) => Promise<{ fileId: string; name: string; mediaType: string } | null>;
  status: ConversationStatus;
  thinking?: ThinkingLevel;
  planMode?: boolean;
  swarmMode?: boolean;
  collaborationMode?: boolean;
  /** Whether the current backend has a collaboration engine effect (B10
   *  D-24) — forwarded to the docked Composer's mode menu/pill. */
  collaborationSupported?: boolean;
  goalMode?: boolean;
  activationBadges?: ActivationBadges;
  models?: AppModel[];
  starredIds?: string[];
  skills?: AppSkill[];
  goal?: AppGoal | null;
  goalExpandSignal?: number;
  dockPanel: 'bash' | 'subagent' | 'todos' | null;
  bashTasks: TaskItem[];
  /** The background subagent rows — the pill's COUNT source, so the count and
   *  the dock's batch list can never disagree on how many subagents exist. */
  subagentTasks: TaskItem[];
  /** The same subagents grouped by delegation batch (ADR-015 ④), the dock
   *  panel's data source: every batch, settled ones included, so a finished
   *  batch's surface stays reopenable from here. */
  subagentGroups: DockGroup[];
  bashRunning: number;
  subagentRunning: number;
  todoDoneCount: number;
  hasDockWork: boolean;
  todos?: TodoView[];
  pendingQuestion?: UIQuestion;
  /** Action kind in flight for the visible question (drives loading state). */
  questionBusyKind?: 'answer' | 'dismiss';
  pendingApproval?: { approvalId: string; block: ApprovalBlock; agentName?: string };
  /** True while the visible approval has a respond in flight. */
  approvalBusy?: boolean;
  mobile?: boolean;
}>();

const emit = defineEmits<{
  submit: [payload: { text: string; attachments: PromptAttachment[]; references?: PromptReference[] }];
  steer: [payload: { text: string; attachments: PromptAttachment[] }];
  command: [cmd: string];
  interrupt: [];
  setPermission: [mode: PermissionMode];
  setThinking: [level: ThinkingLevel];
  togglePlan: [];
  toggleSwarm: [];
  toggleCollaboration: [];
  toggleGoal: [];
  openBtw: [];
  createGoal: [objective: string];
  controlGoal: [action: 'pause' | 'resume' | 'cancel'];
  focusGoal: [];
  focusSwarm: [];
  compact: [];
  pickModel: [];
  selectModel: [modelId: string];
  answer: [questionId: string, response: QuestionResponse];
  dismiss: [questionId: string];
  approval: [approvalId: string, response: { decision: 'approved' | 'rejected' | 'cancelled'; scope?: 'session'; feedback?: string; selectedLabel?: string; alwaysAllowRule?: string }];
  cancelTask: [taskId: string];
  'toggle-dock-panel': [panel: 'bash' | 'subagent' | 'todos'];
  'close-dock-panel': [];
  dismissTurnFailure: [index: number];
  /** An agent surface should open: `keyOrTaskId` is a delegation batch key (a
   *  dock batch head, a card's detail entry) or a task id (a member row), and
   *  `memberId` preselects that member. The host resolves a task id to its
   *  batch (ADR-015 ②), so no entry here can silently do nothing. */
  openSurface: [keyOrTaskId: string, memberId?: string];
  /** E9: a file chip in the composer was clicked — open its preview. */
  openFile: [target: FilePreviewRequest];
}>();

const { t } = useI18n();
const composerRef = ref<{
  loadForEdit: (value: string) => boolean;
  loadAttachmentsForEdit: (atts: { fileId?: string; kind: 'image' | 'video' | 'file'; url: string; name?: string }[]) => void;
  focus: () => void;
  handleStaleFileReferences: (
    invalid: Array<{ path: string; reason: string }>,
    payload: { text: string; attachments: PromptAttachment[]; references?: PromptReference[] },
  ) => void;
} | null>(null);
/** Any batch waiting on the user — the pill badge's condition. Reads the same
 *  per-batch aggregate phase the dock rows and the tab strip show (ADR-015 ③:
 *  three signals, one source). A batch that is BOTH failed and waiting
 *  aggregates to `error` (`aggregatePhase` lets a real failure win over a park),
 *  so its badge stays dark — the same reading its tab takes. */
const hasAttentionBatch = computed(() => props.subagentGroups.some((g) => g.phase === 'attention'));

const workPanelRef = ref<HTMLElement | null>(null);
const workbarRef = ref<HTMLElement | null>(null);
const dockRef = ref<HTMLElement | null>(null);

function loadForEdit(value: string): boolean {
  // The nested Composer is only rendered in ChatDock's v-else — when a pending
  // question or approval is shown it is unmounted, so report unavailability so
  // the caller doesn't dequeue a prompt it can't actually load.
  if (!composerRef.value) return false;
  composerRef.value.loadForEdit(value);
  return true;
}

function loadAttachmentsForEdit(atts: { fileId?: string; kind: 'image' | 'video' | 'file'; url: string; name?: string }[]): void {
  composerRef.value?.loadAttachmentsForEdit(atts);
}

function focus(): void {
  composerRef.value?.focus();
}

/** E9: forward the stale-reference gate outcome into the nested composer. */
function handleStaleFileReferences(
  invalid: Array<{ path: string; reason: string }>,
  payload: { text: string; attachments: PromptAttachment[]; references?: PromptReference[] },
): void {
  composerRef.value?.handleStaleFileReferences(invalid, payload);
}

function onDocumentMouseDown(event: MouseEvent): void {
  if (!props.dockPanel) return;
  const target = event.target as Node | null;
  if (!target) return;
  if (workPanelRef.value?.contains(target)) return;
  if (workbarRef.value?.contains(target)) return;
  emit('close-dock-panel');
}

watch(
  () => props.dockPanel,
  (panel) => {
    if (typeof document === 'undefined') return;
    document.removeEventListener('mousedown', onDocumentMouseDown, true);
    if (panel) document.addEventListener('mousedown', onDocumentMouseDown, true);
  },
  { immediate: true },
);

let dockResizeObserver: ResizeObserver | null = null;

function publishDockHeight(): void {
  // Border-box height of the dock, exposed so fixed overlays (e.g. toasts) can
  // anchor just above the composer. offsetHeight includes the dock's own
  // safe-area padding, so consumers don't need to add safe-bottom again.
  const height = dockRef.value?.offsetHeight ?? 0;
  document.documentElement.style.setProperty('--dock-h', `${height}px`);
}

onMounted(() => {
  if (typeof ResizeObserver !== 'function' || !dockRef.value) return;
  dockResizeObserver = new ResizeObserver(publishDockHeight);
  dockResizeObserver.observe(dockRef.value);
  publishDockHeight();
});

onUnmounted(() => {
  if (typeof document !== 'undefined') {
    document.removeEventListener('mousedown', onDocumentMouseDown, true);
  }
  dockResizeObserver?.disconnect();
  dockResizeObserver = null;
});

defineExpose({ loadForEdit, loadAttachmentsForEdit, focus, handleStaleFileReferences });
</script>

<template>
  <div ref="dockRef" class="chat-dock" :class="[mobile ? 'align-mobile' : 'align-center']" @click.stop>
    <Transition name="dock-panel">
      <div
        ref="workPanelRef"
        v-if="dockPanel"
        class="dock-work-panel"
        @click.stop
      >
        <div class="dock-work-head">
          <span
            v-if="dockPanel === 'bash'"
            class="dock-work-tab static"
          >
            {{ t('tasks.dockBash') }} · {{ bashRunning }} {{ t('tasks.running') }}
          </span>
          <span
            v-else-if="dockPanel === 'subagent'"
            class="dock-work-tab static"
          >
            {{ t('tasks.dockSubagent') }} · {{ subagentRunning }} {{ t('tasks.running') }}
          </span>
          <span
            v-else-if="dockPanel === 'todos'"
            class="dock-work-tab static"
          >
            {{ t('tasks.dockTodos') }} · {{ todoDoneCount }}/{{ todos?.length ?? 0 }}
          </span>
        </div>
        <div class="dock-work-body">
          <TasksPane
            v-if="dockPanel === 'bash'"
            :tasks="bashTasks"
            @cancel="emit('cancelTask', $event)"
          />
          <SubagentDockPanel
            v-else-if="dockPanel === 'subagent'"
            :groups="subagentGroups"
            @cancel="emit('cancelTask', $event)"
            @open="emit('openSurface', $event)"
            @open-member="(batchKey: string, memberId: string) => emit('openSurface', batchKey, memberId)"
          />
          <TodoCard
            v-else-if="dockPanel === 'todos'"
            :todos="todos ?? []"
          />
        </div>
      </div>
    </Transition>

    <GoalStrip
      v-if="goal"
      :goal="goal"
      :force-expanded="goalExpandSignal"
      @control-goal="emit('controlGoal', $event)"
    />

    <div v-if="hasDockWork" ref="workbarRef" class="dock-workbar">
      <Pill
        v-if="bashTasks.length > 0"
        :active="dockPanel === 'bash'"
        :aria-pressed="dockPanel === 'bash'"
        @click="emit('toggle-dock-panel', 'bash')"
      >
        <Icon name="clock" size="md" />
        <span>{{ t('tasks.dockBash') }}</span>
        <span class="dw-count">(<b>{{ bashTasks.length }}</b>)</span>
      </Pill>
      <Pill
        v-if="subagentTasks.length > 0"
        :active="dockPanel === 'subagent'"
        :aria-pressed="dockPanel === 'subagent'"
        @click="emit('toggle-dock-panel', 'subagent')"
      >
        <Icon name="sparkles" size="md" />
        <span>{{ t('tasks.dockSubagent') }}</span>
        <span class="dw-count">(<b>{{ subagentTasks.length }}</b>)</span>
        <!-- The waiting signal (ADR-015 ③ / US2.9): a batch is parked on the
             user. It lives here because a closed tab must NOT pop back open on
             a wait — the dock entry is what tells the user to look. -->
        <span v-if="hasAttentionBatch" class="dw-badge">{{ t('surface.needsYou') }}</span>
      </Pill>
      <Pill
        v-if="(todos?.length ?? 0) > 0"
        :active="dockPanel === 'todos'"
        :aria-pressed="dockPanel === 'todos'"
        @click="emit('toggle-dock-panel', 'todos')"
      >
        <Icon name="check-list" size="md" />
        <span>{{ t('tasks.dockTodos') }}</span>
        <span class="dw-count">(<b>{{ todoDoneCount }}/{{ todos?.length ?? 0 }}</b>)</span>
      </Pill>
    </div>

    <!-- Session usage stats (usage-visibility Task 7): sits above the
         composer. Kept outside the question/approval/composer alternation so
         it stays visible while an answer/approval card replaces the
         composer. Renders nothing when there is no honest usage to show. -->
    <UsageStatsBar :usage="usage" />
    <TurnFailureBar
      v-if="(turnFailure?.length ?? 0) > 0"
      :warnings="turnFailure ?? []"
      @dismiss="(index: number) => emit('dismissTurnFailure', index)"
    />
    <QuestionCard
      v-if="pendingQuestion"
      :key="pendingQuestion.questionId"
      :question="pendingQuestion"
      :busy-kind="questionBusyKind"
      @answer="(qid, resp) => emit('answer', qid, resp)"
      @dismiss="emit('dismiss', $event)"
    />
    <ApprovalCard
      v-else-if="pendingApproval"
      :key="pendingApproval.approvalId"
      class="dock-approval"
      :block="pendingApproval.block"
      :agent-name="pendingApproval.agentName"
      :workspace-names="workspaceNames"
      :busy="approvalBusy"
      @decide="emit('approval', pendingApproval!.approvalId, $event)"
    />
    <Composer
      v-else
      ref="composerRef"
      :session-id="sessionId"
      :running="running"
      :queued="queued"
      :search-files="searchFiles"
      :upload-image="uploadImage"
      :status="status"
      :supports-file-references="supportsFileReferences ?? false"
      :thinking="thinking"
      :plan-mode="planMode"
      :swarm-mode="swarmMode"
      :collaboration-mode="collaborationMode"
      :collaboration-supported="collaborationSupported ?? false"
      :goal-mode="goalMode"
      :activation-badges="activationBadges"
      :models="models"
      :starred-ids="starredIds"
      :skills="skills"
      :starting="starting"
      @open-file="emit('openFile', $event)"
      @submit="emit('submit', $event)"
      @steer="emit('steer', $event)"
      @command="emit('command', $event)"
      @interrupt="emit('interrupt')"
      @set-permission="emit('setPermission', $event)"
      @set-thinking="emit('setThinking', $event)"
      @toggle-plan="emit('togglePlan')"
      @toggle-swarm="emit('toggleSwarm')"
      @toggle-collaboration="emit('toggleCollaboration')"
      @toggle-goal="emit('toggleGoal')"
      @open-btw="emit('openBtw')"
      @create-goal="emit('createGoal', $event)"
      @control-goal="emit('controlGoal', $event)"
      @focus-goal="emit('focusGoal')"
      @focus-swarm="emit('focusSwarm')"
      @compact="emit('compact')"
      @pick-model="emit('pickModel')"
      @select-model="emit('selectModel', $event)"
    />
  </div>
</template>

<style scoped>
.chat-dock {
  --dock-inline-left: 16px;
  --dock-inline-right: 16px;
  box-sizing: border-box;
  width: 100%;
  max-width: calc(var(--read-max) + var(--panes-scrollbar-width, 0px));
  padding-right: var(--panes-scrollbar-width, 0px);
  flex: none;
  position: relative;
  background: var(--color-bg);
  z-index: var(--z-sticky);
}
.chat-dock.align-center { margin-left: auto; margin-right: auto; }
.chat-dock.align-left { margin-left: 0; margin-right: auto; }
.chat-dock.align-mobile { max-width: none; }

.dock-work-panel {
  position: absolute;
  left: 16px;
  right: calc(16px + var(--panes-scrollbar-width, 0px));
  bottom: 100%;
  background: var(--color-surface);
  border: 1px solid var(--color-line);
  border-radius: var(--radius-md);
  margin-bottom: 7px;
  max-height: min(360px, 50vh);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}
.dock-work-head {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--color-line);
}
.dock-work-tab {
  font-size: var(--text-base);
  font-weight: 500;
  color: var(--color-text);
  padding: 3px 8px;
  border-radius: var(--radius-sm);
  background: var(--color-surface-sunken);
  border: 1px solid var(--color-line);
}
.dock-work-tab.static {
  background: transparent;
  border-color: transparent;
  padding-left: 2px;
}
.dock-work-body {
  padding: 8px 10px;
  overflow-y: auto;
  min-height: 0;
}
.dock-work-body :deep(.taskspane) {
  border: none;
  background: transparent;
  padding: 0;
}
.dock-work-body :deep(.taskspane .tp-head) {
  display: none;
}

.dock-workbar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px var(--dock-inline-right) 2px var(--dock-inline-left);
}

.dock-workbar .dw-count { margin-left: 1px; }
.dock-workbar .dw-count b { font-weight: 500; }
/* The pill's waiting badge — the tab strip's `.badge` in the workbar's rhythm
   (warning-soft ground, warning ink) so a wait reads the same in both places. */
.dock-workbar .dw-badge {
  flex: none;
  margin-left: 2px;
  padding: 0 5px;
  border-radius: var(--radius-full);
  background: var(--color-warning-soft);
  color: var(--color-warning);
  font: var(--text-xs) var(--font-ui);
  font-weight: var(--weight-medium);
  line-height: 16px;
}

.dock-approval {
  margin-top: 8px;
  /* A tall approval (long diff / plan / instruction) must never push its own
     action row past the bottom of the window. `.chat-layout` is a column of
     [scrolling messages][dock], so the dock gets the leftover space; capping
     itself at 80% of the viewport and giving the card `flex: 0 1 auto` +
     `min-height: 0` lets the card shrink, its body scroll, and its footer stay
     on screen. `--app-height` is the visual viewport maintained by App.vue, so
     this also holds when the iOS keyboard shrinks the screen. The 20% headroom
     keeps the message list above the dock readable. */
  flex: 0 1 auto;
  min-height: 0;
  max-height: calc(var(--app-height, 100dvh) * 0.8);
  display: flex;
  flex-direction: column;
}

@media (max-width: 640px) {
  .chat-dock {
    /* Inline (landscape) safe-area lives here only; the inner composer /
       workbar read --dock-inline-* so the inset is applied exactly once. */
    --dock-inline-left: max(12px, var(--safe-left));
    --dock-inline-right: max(12px, var(--safe-right));
  }
  .dock-work-panel {
    left: 10px;
    right: calc(10px + var(--panes-scrollbar-width, 0px));
  }
}

.chat-dock:not(.align-mobile) :deep(.composer) {
  padding-bottom: 14px;
}

.dock-panel-enter-active,
.dock-panel-leave-active {
  transition: opacity 0.16s ease, transform 0.16s ease;
}
.dock-panel-enter-from,
.dock-panel-leave-to {
  opacity: 0;
  transform: translateY(8px);
}
</style>
