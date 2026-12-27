<!-- apps/mirri-web/src/components/chat/ConversationPane.vue -->
<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, provide, ref, watch, type ComponentPublicInstance } from 'vue';
import { useI18n } from 'vue-i18n';
import type { ActivationBadges, ApprovalBlock, ChatTurn, ConversationStatus, FilePreviewRequest, PermissionMode, QueuedPromptView, SearchFilesResult, TaskItem, TodoView, ToolCall, ToolMedia, TurnAttachment, UIQuestion, WorkspaceView } from '../../types';
import type {
  AppGoal,
  AppModel,
  AppModelAlias,
  AppProvider,
  AppSessionUsage,
  AppSkill,
  AppTask,
  AppWarning,
  PromptReference,
  QuestionResponse,
  ThinkingLevel,
  TurnUsage,
} from '../../api/types';
import { shouldShowNativeToolSearchFallbackBanner } from '../../lib/nativeToolSearchNotice';
import { useNativeToolSearchBannerDismiss } from '../../composables/useNativeToolSearchBannerDismiss';
import NativeToolSearchBanner from './NativeToolSearchBanner.vue';
import type { PromptAttachment } from '../../composables/useMirriWebClient';
import ChatPane from './ChatPane.vue';
import ChatHeader from './ChatHeader.vue';
import Composer from './Composer.vue';
import ChatDock from './ChatDock.vue';
import ConversationToc, { type ConversationTocItem } from './ConversationToc.vue';
import SurfaceHost from './SurfaceHost.vue';
import SurfaceTabs from './SurfaceTabs.vue';
import AgentSurface from './AgentSurface.vue';
import Icon from '../ui/Icon.vue';
import IconButton from '../ui/IconButton.vue';
import Spinner from '../ui/Spinner.vue';
import { pickGreeting } from './greetings';
import { resolveModelDisplayName } from '../../lib/modelDisplayName';
import { subagentDockGroups } from '../../lib/subagentDockGroups';
import { safeRemove, STORAGE_KEYS } from '../../lib/storage';
import { isDesktop, isMacosDesktop } from '../../lib/desktopFlag';
import { forkAnchorOf } from '../chatTurnRendering';
import { MAIN_SURFACE_ID, useConversationSurfaces } from '../../composables/useConversationSurfaces';
import { useAgentSurfaceData } from '../../composables/useAgentSurfaceData';
import type { SwarmMember } from '../../composables/swarmGroups';

const props = withDefaults(defineProps<{
  turns: ChatTurn[];
  sessionId?: string;
  approvals?: { approvalId: string; block: ApprovalBlock; agentName?: string }[];
  gitInfo?: { branch: string; ahead: number; behind: number } | null;
  tasks: TaskItem[];
  /** The raw task rows behind `tasks` — the ONLY source of a member's
   *  narrative (`segments` / `steps` / `subagentPhase`), which the display
   *  projection drops. Distinct from `tasks` on purpose: one is the dock and
   *  card shape, the other is the surface's data. */
  appTasks?: AppTask[];
  /** Model-maintained todo list (TodoList tool) — shown as a floating card. */
  todos?: TodoView[];
  goal?: AppGoal | null;
  activationBadges?: ActivationBadges;
  status: ConversationStatus;
  thinking?: ThinkingLevel;
  planMode?: boolean;
  swarmMode?: boolean;
  collaborationMode?: boolean;
  /** Whether the current backend has a collaboration engine effect (B10
   *  D-24) — forwarded to the Composer's mode menu/pill. Required so a new
   *  mount point cannot silently drop the collaboration entry on v3. */
  collaborationSupported: boolean;
  /** E9: whether the backend understands structured file references (v3) —
   *  forwarded to both Composer mounts (v2 degrades the @-menu to plain
   *  text and drops the references array). */
  supportsFileReferences?: boolean;
  goalMode?: boolean;
  questions?: UIQuestion[];
  /** Question ids with an in-flight respond/dismiss (drives the card loading
   *  state). Keyed by questionId with the action kind. */
  pendingQuestionActions?: Record<string, 'answer' | 'dismiss'>;
  /** Approval ids with an in-flight respond (drives the card loading state). */
  pendingApprovalActions?: Record<string, true>;
  /** Session busy (any agent, incl. background work) — Stop/Escape affordances. */
  running?: boolean;
  /** MAIN agent turn in flight — the conversation's streaming state (streaming
   *  reveal, turn-end scroll settle). Background-only work does NOT set this. */
  turnActive?: boolean;
  /** Epoch-ms anchor of the active session's RUNNING turn — the streaming
   *  header's live elapsed clock (server snapshot anchor for restored
   *  sessions, client turn.started stamp for live turns). Undefined while
   *  idle or unknown → the bare "Working…" label. Per-session app state, so
   *  it survives ChatPane remounts across session switches. */
  turnStartedAt?: number;
  queued?: QueuedPromptView[];
  searchFiles?: (q: string) => Promise<SearchFilesResult>;
  uploadImage?: (file: Blob, name?: string) => Promise<{ fileId: string; name: string; mediaType: string } | null>;
  /** Git changed files (only used for the header diff counter dot). */
  changes?: { path: string; status: string }[];
  /** Cache-buster that remounts the chat pane when the active session changes. */
  fileReloadKey?: string | number;
  /** The main conversation has an unfinished prompt (submitted or a main turn
   *  in flight) — the working moon. */
  working?: boolean;
  /** True while the empty-composer first prompt is being created + submitted.
   *  Drives the empty-session "starting conversation…" loading state. */
  starting?: boolean;
  fastMoon?: boolean;
  /** Mobile shell: compact chrome. */
  mobile?: boolean;
  /** True while switching sessions and the turns array is not yet loaded. */
  sessionLoading?: boolean;
  /** Live compaction state of the active session (non-null while running). */
  compaction?: { status: 'running' } | null;
  /** Whether there are older messages available to load when scrolling up. */
  hasMoreMessages?: boolean;
  /** True while older messages are being fetched (scroll-up lazy load). */
  loadingMore?: boolean;
  /** True when the last older-message fetch failed; blocks sentinel auto-retry. */
  loadingMoreError?: boolean;
  /** Callback to fetch the next older page of messages. */
  loadOlderMessages?: (sessionId: string) => Promise<void>;
  /** Available models for the quick-switch dropdown in the composer toolbar. */
  models?: AppModel[];
  /** Full config model aliases (`[models.<id>]`) for banner / capability flags. */
  configModels?: Record<string, AppModelAlias>;
  /** Provider list for wire-type resolution. */
  providers?: AppProvider[];
  /** Starred model ids shown at the top of the composer's quick-switch dropdown. */
  starredIds?: string[];
  /** Session skills shown in the composer `/` menu. */
  skills?: AppSkill[];
  /** Workspace name shown in the empty-session hint above the centred composer. */
  workspaceName?: string;
  /** Absolute workspace root path. */
  workspaceRoot?: string;
  /** Git diff line stats for the header diff counter (mirrors kimi-cli/web). */
  gitDiffStats?: { totalAdditions: number; totalDeletions: number } | null;
  /** Workspaces for the empty-composer picker (start a conversation elsewhere). */
  workspaces?: WorkspaceView[];
  /** Active workspace id, to highlight the current entry in the picker. */
  activeWorkspaceId?: string | null;
  /** Active session title, shown in the chat header. */
  sessionTitle?: string;
  /** GitHub PR for the current branch, when known (shown in the chat header). */
  pr?: { number: number; state: string; url: string } | null;
  /** Conversation outline: proportional bubbles, viewport indicator, hover tooltip. */
  conversationToc?: boolean;
  /** True when the sidebar column is collapsed — the chat header shows
   *  show-sidebar + new-chat buttons and macOS traffic-light padding. */
  sidebarCollapsed?: boolean;
  /** Absolute path to the session's physical storage directory. */
  sessionDir?: string;
  /** The active session's wire log is gzip-compressed (session-retention):
   *  the header fork entry and the per-turn fork buttons are disabled until
   *  the archive is restored (SDR-003). */
  sessionCompressed?: boolean;
  /** Desktop-detected apps offered by the header "Open in" dropdown. */
  openInApps?: Array<{ appId: string; name: string; iconDataUrl?: string }>;
  /** Last app the workspace was opened with (null = no last target). */
  openInLastTarget?: string | null;
  /** Per-turn token usage query (usage-visibility Task 6): merges the
   *  client-side projector's usage records for a prompt id. Narrowed to the
   *  active session before being handed to ChatPane. */
  turnUsage?: (sessionId: string, promptId: string) => TurnUsage | undefined;
  /** Session-level usage for the stats bar above the composer
   *  (usage-visibility Task 7). Forwarded to the ChatDock. */
  sessionUsage?: AppSessionUsage | null;
  /** Turn-failure notices for the dock's bottom one-line error bar
   *  (routed away from the corner toast stack by channel). */
  turnFailure?: AppWarning[];
}>(), { appTasks: () => [] });

const { isDismissed: nativeToolSearchBannerDismissed, dismiss: dismissNativeToolSearchBanner } =
  useNativeToolSearchBannerDismiss();

const showNativeToolSearchBanner = computed(() => {
  if (!props.sessionId || nativeToolSearchBannerDismissed(props.sessionId)) return false;
  return shouldShowNativeToolSearchFallbackBanner({
    modelId: props.status.modelId || props.status.model,
    models: props.models,
    configModels: props.configModels,
    providers: props.providers,
  });
});

/** Parse the daemon's durable per-turn key (`turn-<n>`, the usage fold's
 * wire-id key over completed turns) into the numeric turn id
 * `session.fork`'s turnId anchor expects. The live correlation key
 * (`turn-<uuid>`) and aborted-bracket keys never resolve — ChatPane
 * already gates the action on the same parser. */
function forkTurnIdOf(promptId: string): number {
  return forkAnchorOf(promptId) ?? 0;
}

const emit = defineEmits<{
  submit: [payload: { text: string; attachments: PromptAttachment[]; references?: PromptReference[] }];
  steer: [payload: { text: string; attachments: PromptAttachment[] }];
  approval: [approvalId: string, response: { decision: 'approved' | 'rejected' | 'cancelled'; scope?: 'session'; feedback?: string; selectedLabel?: string; alwaysAllowRule?: string }];
  cancelTask: [taskId: string];
  answer: [questionId: string, response: QuestionResponse];
  dismiss: [questionId: string];
  command: [cmd: string];
  interrupt: [];
  unqueue: [index: number];
  editQueued: [index: number];
  reorderQueue: [payload: { from: number; to: number }];
  setPermission: [mode: PermissionMode];
  setThinking: [level: ThinkingLevel];
  togglePlan: [];
  toggleSwarm: [];
  toggleCollaboration: [];
  toggleGoal: [];
  createGoal: [objective: string];
  controlGoal: [action: 'pause' | 'resume' | 'cancel'];
  compact: [];
  pickModel: [];
  selectModel: [modelId: string];
  openFile: [target: FilePreviewRequest];
  openMedia: [media: ToolMedia];
  openThinking: [target: { turnId: string; blockIndex: number }];
  openCompaction: [target: { turnId: string }];
  /** The delegation card asked to open (or focus) an agent surface, keyed by
   *  the spawning `Agent` tool-call id; `memberId` focuses that member. */
  openSurface: [batchKey: string, memberId?: string];
  /** Stop one member of an agent surface (the surface's action band). */
  stopMember: [memberId: string];
  /** B7 W6 — move a running Bash tool call to the background. */
  detach: [toolCallId: string];
  /** Equal in shape to the chat's `openToolDiff`; the cards here are a
   *  member's and live outside the main transcript. */
  openToolDiff: [tool: ToolCall];
  /** Chat header / files pane: focus the diff detail layer and refresh git status. */
  openChanges: [];
  dismissTurnFailure: [index: number];
  /** Chat header: open the terminal panel for the active session. */
  openTerminal: [];
  refreshGitStatus: [];
  /** Edit + resend the last user message (App undoes, then refills composer). */
  editMessage: [payload: { text: string; attachments?: TurnAttachment[] }];
  /** Empty-composer workspace picker: start a new conversation elsewhere. */
  selectWorkspace: [workspaceId: string];
  /** Empty-composer workspace picker: create a new workspace. */
  addWorkspace: [];
  /** Chat header: open the GitHub PR in a new tab. */
  openPr: [url: string];
  /** Chat header / session row: rename current session. */
  renameSession: [id: string, title: string];
  /** Chat header / session row: fork current session. */
  forkSession: [id: string];
  /** Chat transcript: fork the session at a completed turn (fork-at-turn). */
  forkSessionAtTurn: [id: string, turnId: number];
  /** Chat header / session row: archive current session. */
  archiveSession: [id: string];
  /** Chat header: show the sidebar column (when collapsed). */
  showSidebar: [];
  /** Chat header: start a new conversation. */
  newChat: [];
  /** Chat header: open the session workspace in an external app. */
  openInApp: [appId: string];
}>();

// Workspace display names by id — the approval card names the workspace a
// scheduled task will land in (never a bare id).
const workspaceNameById = computed<Record<string, string>>(() =>
  Object.fromEntries((props.workspaces ?? []).map((ws) => [ws.id, ws.name])),
);

const { t, locale } = useI18n();

// The landing greeting is picked ONCE per mount. Re-picking inside the template
// (or in a computed) would hand back a different sentence on every re-render,
// which reads as flicker, not variety. Switching sessions remounts this pane
// (ChatPane's key), so a new empty chat gets a fresh line.
const greeting = ref(pickGreeting(new Date(), locale.value));
watch(locale, () => {
  greeting.value = pickGreeting(new Date(), locale.value);
});

// The align toggle was removed with its UI (6e50cb7) — reading layout is
// always centered now. Drop the old persisted preference so users who once
// picked 'left' aren't frozen on it with no way back.
safeRemove(STORAGE_KEYS.contentAlign);

const chatPaneRef = ref<InstanceType<typeof ChatPane> | null>(null);
const emptyComposerRef = ref<ComposerHandle | null>(null);
const dockedComposerRef = ref<ComposerHandle | null>(null);
const copyConversationCopied = ref(false);
const goalExpandSignal = ref(0);
let copyConversationCopiedTimer: ReturnType<typeof setTimeout> | null = null;

/** Narrow the parent's (sessionId, promptId) usage query to this pane's
 *  session — ChatPane only knows the prompt id. Undefined when the query or
 *  the session id is absent, so no usage pill renders there. */
const chatTurnUsage = computed<((promptId: string) => TurnUsage | undefined) | undefined>(() => {
  const query = props.turnUsage;
  const sid = props.sessionId;
  if (!query || !sid) return undefined;
  return (promptId: string) => query(sid, promptId);
});

/** Load text (and any attachments) into whichever composer is currently mounted
    (docked vs the empty-session composer). Used by App for "edit & resend the
    last message", and by the queue when a pending prompt is loaded for edit.
    Returns false when no composer is actually able to receive the content (e.g.
    the dock is showing a pending question/approval and the composer is hidden),
    so the caller can avoid dropping the prompt. */
function loadComposerForEdit(
  value: string,
  attachments?: TurnAttachment[],
): boolean {
  const composer = dockedComposerRef.value ?? emptyComposerRef.value;
  if (!composer) return false;
  // loadForEdit returns false when the dock's nested Composer is hidden; the
  // empty composer's loadForEdit returns void (treat as success).
  const ok = composer.loadForEdit(value);
  if (ok === false) return false;
  composer.loadAttachmentsForEdit(attachments ?? []);
  return true;
}

function handleCopyConversationCopied(): void {
  copyConversationCopied.value = true;
  if (copyConversationCopiedTimer !== null) clearTimeout(copyConversationCopiedTimer);
  copyConversationCopiedTimer = setTimeout(() => {
    copyConversationCopiedTimer = null;
    copyConversationCopied.value = false;
  }, 2000);
}

function focusGoal(): void {
  goalExpandSignal.value++;
}

const bashTasks = computed(() => props.tasks.filter((t) => t.kind !== 'subagent'));
// The dock lists every subagent — background and foreground alike (ADR-015 ④:
// the list is the full candidate set, the same scope as the delegation card's
// detail entry, so "the card can open it, the list must carry it"). A
// foreground subagent also renders inline as the `Agent` tool card; the card
// is an entry, the dock is the session's full roster, not a duplicate registry.
const subagentTasks = computed(() =>
  props.tasks.filter((t) => t.kind === 'subagent'),
);
const bashRunning = computed(() => bashTasks.value.filter((t) => t.state === 'run').length);
const subagentRunning = computed(() => subagentTasks.value.filter((t) => t.state === 'run').length);
// The dock's batch-grouped list (ADR-015 ④). Derived from the raw task rows, not
// from `tasks`: the display projection has already dropped each member's
// narrative, which the activity line needs. The background predicate inside
// `subagentDockGroups` is the same one `subagentTasks` uses, so the pill count
// and the grouped list can never disagree.
const subagentGroups = computed(() => subagentDockGroups(props.appTasks));

// Let DelegationCard cards know whether their spawning tool-call has a matching
// live or background subagent task, so the "Open detail" button can be hidden
// when the task is gone (e.g. a completed foreground subagent after a page
// refresh).
function resolveAgentTaskId(toolCallId: string): string | undefined {
  const tasks = props.tasks;
  const task =
    tasks.find((tk) => tk.id === toolCallId) ?? tasks.find((tk) => tk.parentToolCallId === toolCallId);
  if (task) return task.id;
  // A subagent task synthesized from a text delta (client subscribed after the
  // spawn, so the lifecycle parentToolCallId was missed) has no parentToolCallId.
  // When exactly one such unmapped subagent task exists, attribute it to this
  // Agent tool call so the Open-detail button stays reachable.
  const unmapped = tasks.filter((tk) => tk.kind === 'subagent' && !tk.parentToolCallId);
  if (unmapped.length === 1) return unmapped[0]!.id;
  return undefined;
}
provide('resolveAgentTaskId', resolveAgentTaskId);
provide('pinScroll', pinScrollFor);
// The session's working directory, read by tool-call rows: a Bash command
// prefixed with `cd <this directory> &&` is displayed as a workspace badge
// instead of repeating the path on every row (lib/bashDisplay.ts). A getter so
// it tracks workspace switches without re-providing.
provide('sessionWorkspaceRoot', () => props.workspaceRoot);
const todoDoneCount = computed(() => (props.todos ?? []).filter((td) => td.status === 'done').length);
const hasDockWork = computed(() =>
  bashTasks.value.length > 0 ||
  subagentTasks.value.length > 0 ||
  (props.todos?.length ?? 0) > 0 ||
  (props.queued?.length ?? 0) > 0,
);
const dockPanel = ref<'bash' | 'subagent' | 'todos' | null>(null);
const changesCount = computed(() => (props.gitInfo ? props.changes?.length ?? 0 : 0));

function toggleDockPanel(panel: 'bash' | 'subagent' | 'todos'): void {
  dockPanel.value = dockPanel.value === panel ? null : panel;
}

function closeDockPanel(): void {
  dockPanel.value = null;
}

watch(hasDockWork, (hasWork) => {
  if (!hasWork) closeDockPanel();
});

function tocTitle(turn: ChatTurn): string {
  if (turn.role === 'compaction') return t('conversation.compactedPlain');
  if (turn.role === 'swarmEnded') return t('conversation.swarmEnded');
  if (turn.role === 'modelSwitch')
    return t('conversation.modelSwitched', {
      from: resolveModelDisplayName(props.models, turn.modelSwitch?.from),
      to: resolveModelDisplayName(props.models, turn.modelSwitch?.to),
    });
  if (turn.role === 'user') {
    if (turn.skillActivation) return `/${turn.skillActivation.name}`;
    if (turn.pluginCommand) return `/${turn.pluginCommand.pluginId}:${turn.pluginCommand.commandName}`;
    const text = turn.text.trim().replaceAll(/\s+/g, ' ');
    return text.length > 0 ? text : 'user';
  }
  const text = (turn.text || turn.thinking || '').trim().replaceAll(/\s+/g, ' ');
  if (text.length > 0) return text;
  if ((turn.tools?.length ?? 0) > 0) return `${turn.tools!.length} tools`;
  return 'mirri';
}

// The TOC is keyed by user query: one entry per user turn, not per turn/block.
const conversationTocItems = computed<ConversationTocItem[]>(() =>
  props.turns
    .filter((turn) => turn.role === 'user')
    .map((turn, index) => ({
      id: turn.id,
      role: turn.role,
      no: index + 1,
      title: tocTitle(turn),
    })),
);

const activeTurnId = ref<string | null>(null);

function updateActiveTocQuery(): void {
  const pane = panesRef.value;
  if (!pane) return;
  const anchors = pane.querySelectorAll<HTMLElement>('.turn-anchor[data-turn-id]');
  if (anchors.length === 0) return;
  const items = conversationTocItems.value;
  if (items.length === 0) return;
  const userIds = new Set(items.map((item) => item.id));

  // When pinned to the bottom (auto-follow / short content), the latest query is
  // the active one even if its message sits below the pane's vertical middle —
  // otherwise the highlight would lag one query behind at the bottom.
  if (distanceFromBottom() <= BOTTOM_THRESHOLD) {
    activeTurnId.value = items.at(-1)!.id;
    return;
  }

  const paneRect = pane.getBoundingClientRect();
  const paneMiddle = paneRect.height / 2;
  // Otherwise the active highlight tracks the query that owns the current
  // viewport: the last user-turn anchor at or above the middle.
  let bestId: string | null = null;
  anchors.forEach((el) => {
    const id = el.dataset.turnId;
    if (!id || !userIds.has(id)) return;
    const top = el.getBoundingClientRect().top - paneRect.top;
    if (top <= paneMiddle) bestId = id;
  });
  activeTurnId.value = bestId ?? items[0]!.id;
}

// --- TOC occlusion by wide tables -------------------------------------------
// Wide markdown tables (up to --p-table-max) can extend past the TOC rail,
// which stays anchored to the reading-column edge. While a table actually
// covers the rail we hide the TOC temporarily so the table stays fully
// interactive (clicks, text selection, horizontal scroll). The user's TOC
// setting is untouched and the rail returns as soon as the table scrolls away.
const tocOccludedByTable = ref(false);
let tocHitTestRaf = 0;

function scheduleTocTableHitTest(): void {
  if (tocHitTestRaf) return;
  tocHitTestRaf = raf(() => {
    tocHitTestRaf = 0;
    updateTocTableOcclusion();
  });
}

function updateTocTableOcclusion(): void {
  const pane = panesRef.value;
  const toc =
    !props.mobile && props.conversationToc && pane
      ? pane.closest('.con')?.querySelector<HTMLElement>('.conversation-toc')
      : null;
  // The hit x is the centre of the fixed rail bar: `.toc-bar` keeps a stable x
  // even when hover expands the labels rightward, so hovering the TOC itself
  // never flips the state (the nav centre would).
  const bar = toc?.querySelector<HTMLElement>('.toc-bar');
  let covered = false;
  if (pane && toc && bar) {
    const barRect = bar.getBoundingClientRect();
    const tocRect = toc.getBoundingClientRect();
    const railX = barRect.left + barRect.width / 2;
    // Plain geometric overlap: the rail paints above the content, so any table
    // wrapper that covers the bar's x AND overlaps the rail vertically would
    // have its pointer events intercepted by the rail — hide the TOC until the
    // table scrolls away. Rect overlap is exact (no sampling gap) and ignores
    // paint-order quirks. Only wrappers inside THIS pane count; other panes
    // (side chat, preview) are outside `pane`.
    covered = Array.from(
      pane.querySelectorAll<HTMLElement>('.table-node-wrapper'),
    ).some((wrapper) => {
      const rect = wrapper.getBoundingClientRect();
      return (
        rect.left <= railX &&
        railX <= rect.right &&
        rect.top < tocRect.bottom &&
        rect.bottom > tocRect.top
      );
    });
  }
  if (tocOccludedByTable.value !== covered) {
    tocOccludedByTable.value = covered;
  }
}

// The first pending question (if any)
const pendingQuestion = computed<UIQuestion | undefined>(() =>
  props.questions && props.questions.length > 0 ? props.questions[0] : undefined,
);

// Action kind currently in flight for the visible question card, if any. Drives
// the submit/dismiss loading state and disables the buttons while the daemon
// processes the response.
const questionBusyKind = computed<'answer' | 'dismiss' | undefined>(() => {
  const q = pendingQuestion.value;
  if (!q) return undefined;
  return props.pendingQuestionActions?.[q.questionId];
});

// The first pending approval (if any). Rendered in the SAME bottom-dock slot as
// the question (replacing the composer) so both "agent is blocked on you"
// prompts live in one consistent place instead of approvals scrolling away at
// the end of the transcript while questions stay pinned.
const pendingApproval = computed(() =>
  props.approvals && props.approvals.length > 0 ? props.approvals[0] : undefined,
);

// True while the visible approval card has a respond in flight. Drives the
// action buttons' loading/disabled state and blocks duplicate decisions.
const approvalBusy = computed<boolean>(() => {
  const a = pendingApproval.value;
  if (!a) return false;
  return !!props.pendingApprovalActions?.[a.approvalId];
});

/** The on-demand strip's height when rendered (0 when nothing is open). The
 *  "new messages" pill anchors above the whole bottom stack — dock + strip
 *  — so the pill never overlaps either (the strip is a sibling between the
 *  host and the dock, ADR-015 ①). */
const stripHeight = ref(0);
const bottomStackHeight = computed(() => dockHeight.value + stripHeight.value);
const chatDockStyle = computed(() => ({
  '--panes-scrollbar-width': `${panesScrollbarWidth.value}px`,
}));

// ---------------------------------------------------------------------------
// Auto-scroll: "following" state machine + "new messages" pill
// ---------------------------------------------------------------------------

const dockRef = ref<HTMLElement | null>(null);
const stripRef = ref<HTMLElement | null>(null);
const panesScrollbarWidth = ref(0);
const dockHeight = ref(0);
const panesRef = ref<HTMLElement | null>(null);

type ComposerHandle = {
  loadForEdit: (value: string) => boolean | void;
  loadAttachmentsForEdit: (atts: { fileId?: string; kind: 'image' | 'video' | 'file'; url: string; name?: string }[]) => void;
  focus: () => void;
  /** E9: surface the stale-reference dialog in whichever composer is mounted. */
  handleStaleFileReferences: (
    invalid: Array<{ path: string; reason: string }>,
    payload: { text: string; attachments: PromptAttachment[]; references?: PromptReference[] },
  ) => void;
};
type RefArg = Element | (ComponentPublicInstance & Partial<ComposerHandle>) | null;

function toHtmlEl(el: RefArg): HTMLElement | null {
  if (el instanceof HTMLElement) return el;
  if (el && '$el' in el && el.$el instanceof HTMLElement) return el.$el;
  return null;
}

function updatePanesScrollbarWidth(): void {
  const el = panesRef.value;
  panesScrollbarWidth.value = el ? Math.max(0, el.offsetWidth - el.clientWidth) : 0;
  dockHeight.value = dockRef.value?.offsetHeight ?? 0;
  stripHeight.value = stripRef.value?.offsetHeight ?? 0;
}

/** Function-ref for the strip: SurfaceTabs is an SFC, so the ref receives
 *  its component instance — `toHtmlEl` unwraps `$el`. */
function bindStripEl(el: Element | ComponentPublicInstance | null): void {
  stripRef.value = toHtmlEl(el as RefArg);
}

function bindChatPane(el: RefArg): void {
  const node = toHtmlEl(el);
  panesRef.value = node;
  if (node) rebindScrollObservers();
}

function bindChatDock(el: RefArg): void {
  const node = toHtmlEl(el);
  dockRef.value = node ?? null;
  if (
    el &&
    'loadForEdit' in el && typeof el.loadForEdit === 'function' &&
    'focus' in el && typeof el.focus === 'function'
  ) {
    dockedComposerRef.value = {
      loadForEdit: el.loadForEdit.bind(el),
      loadAttachmentsForEdit:
        'loadAttachmentsForEdit' in el && typeof el.loadAttachmentsForEdit === 'function'
          ? el.loadAttachmentsForEdit.bind(el)
          : () => {},
      focus: el.focus.bind(el),
      handleStaleFileReferences:
        'handleStaleFileReferences' in el && typeof el.handleStaleFileReferences === 'function'
          ? el.handleStaleFileReferences.bind(el)
          : () => {},
    };
  } else {
    dockedComposerRef.value = null;
  }
  ensureDockObserved();
}

// Silence noUnusedLocals: used as :ref callbacks in the template.
void bindChatPane;
void bindChatDock;
void bindStripEl;

const following = ref(true);
const showPill = ref(false);

/** Within this many pixels from the bottom counts as "at the bottom" —
    scrolling DOWN into this zone re-enables the follow. */
const BOTTOM_THRESHOLD = 80;
const USER_ACTION_FOLLOW_LOCK_MS = 1000;

function distanceFromBottom(): number {
  const el = panesRef.value;
  if (!el) return 0;
  return el.scrollHeight - el.scrollTop - el.clientHeight;
}

let lastScrollTop = 0;
let userActionFollowUntil = 0;
let lastSmoothScroll = 0;
// While a smooth scroll is in flight, instant `scrollToBottom(false)` calls
// (e.g. from the streaming follow) are skipped so they don't cancel the
// animation — see scrollToBottom().
let smoothScrollUntil = 0;
const SMOOTH_SCROLL_GUARD_MS = 420;
let stableFollowRaf = 0;
let stableFollowToken = 0;

function hasUserActionFollowLock(): boolean {
  return Date.now() < userActionFollowUntil;
}

function onPanesScroll(): void {
  scheduleTocTableHitTest();
  const el = panesRef.value;
  if (!el) return;
  const top = el.scrollTop;

  if (isPinned()) {
    lastScrollTop = top;
    return;
  }

  if (performance.now() - lastSmoothScroll < 100) {
    lastScrollTop = top;
    return;
  }

  const dist = distanceFromBottom();
  if (hasUserActionFollowLock()) {
    following.value = true;
    showPill.value = false;
    lastScrollTop = top;
    return;
  }
  if (top < lastScrollTop - 1 && dist > 1) {
    following.value = false;
    showPill.value = true;
  } else if (dist <= BOTTOM_THRESHOLD && top > lastScrollTop + 1) {
    following.value = true;
    showPill.value = false;
  }
  lastScrollTop = top;
  updateActiveTocQuery();
}

function scrollToBottom(smooth = false): void {
  const el = panesRef.value;
  following.value = true;
  showPill.value = false;
  if (!el) return;
  // A smooth scroll (e.g. right after sending a message) needs time to play;
  // skip instant jumps during the guard window so the streaming follow doesn't
  // immediately snap to the bottom and cancel the animation.
  if (!smooth && performance.now() < smoothScrollUntil) return;
  if (smooth && typeof el.scrollTo === 'function') {
    lastSmoothScroll = performance.now();
    smoothScrollUntil = performance.now() + SMOOTH_SCROLL_GUARD_MS;
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
  } else {
    el.scrollTop = el.scrollHeight;
  }
  lastScrollTop = el.scrollTop;
}

type ScrollAnchor = { kind: 'turn' | 'tool'; id: string; top: number };

function scrollAnchorTop(container: HTMLElement, node: HTMLElement): number {
  // Tool calls inside a collapsed group still exist under an inert, clipped
  // body. Anchor them to the visible group row so hidden content cannot create
  // a fake layout delta while the stable tool id remains usable.
  const inert = node.closest<HTMLElement>('[inert]');
  const positionNode = inert?.closest<HTMLElement>('.tool-group') ?? node;
  return (
    positionNode.getBoundingClientRect().top -
    container.getBoundingClientRect().top +
    container.scrollTop
  );
}

function findTopAnchors(
  container: HTMLElement,
  scrollTop: number,
): ScrollAnchor[] {
  const anchors = Array.from(
    container.querySelectorAll<HTMLElement>('.turn-anchor[data-turn-id], [data-scroll-anchor-id]'),
  ).map((node) => ({ node, top: scrollAnchorTop(container, node) }));
  const firstAfterTop = anchors.findIndex((anchor) => anchor.top >= scrollTop);
  const start = firstAfterTop < 0 ? Math.max(0, anchors.length - 1) : firstAfterTop;
  // The first id can be rebuilt when a page boundary splits an assistant turn;
  // a nearby turn or tool call retains a stable fallback.
  return anchors.slice(start, start + 2).flatMap((anchor) => {
    const toolId = anchor.node.dataset.scrollAnchorId;
    const id = toolId ?? anchor.node.dataset.turnId;
    return id ? [{ kind: toolId ? 'tool' : 'turn', id, top: anchor.top }] : [];
  });
}

type HistoryScrollSnapshot = {
  anchors: ScrollAnchor[];
  oldHeight: number;
};

const pendingHistoryRestoreBySession = new Map<string, HistoryScrollSnapshot>();

function historyScrollDelta(container: HTMLElement, snapshot: HistoryScrollSnapshot): number {
  for (const anchor of snapshot.anchors) {
    const attr = anchor.kind === 'tool' ? 'data-scroll-anchor-id' : 'data-turn-id';
    const newAnchor = container.querySelector<HTMLElement>(
      `[${attr}="${attrEscape(anchor.id)}"]`,
    );
    if (newAnchor) return scrollAnchorTop(container, newAnchor) - anchor.top;
  }
  // If the page boundary split an assistant/tool turn, messagesToTurns may
  // rebuild that turn with a new id. Fall back to the overall height delta.
  return container.scrollHeight - snapshot.oldHeight;
}

function restoreHistoryScroll(
  container: HTMLElement,
  snapshot: HistoryScrollSnapshot,
  currentTop = container.scrollTop,
): number {
  container.scrollTop = currentTop + historyScrollDelta(container, snapshot);
  lastScrollTop = container.scrollTop;
  return container.scrollTop;
}

async function handleLoadOlderMessages(): Promise<void> {
  if (
    historyLoadInProgress.value ||
    !props.sessionId ||
    !props.loadOlderMessages ||
    props.loadingMore ||
    !props.hasMoreMessages
  ) {
    return;
  }
  const requestedSessionId = props.sessionId;
  const el = panesRef.value;
  const oldTop = el?.scrollTop ?? 0;
  const snapshot: HistoryScrollSnapshot = {
    anchors: el ? findTopAnchors(el, oldTop) : [],
    oldHeight: el?.scrollHeight ?? 0,
  };

  setHistoryLoadInProgress(requestedSessionId, true);
  cancelScheduledFollow();
  try {
    // Flush the class that disables native scroll anchoring before Vue prepends
    // history. The explicit delta restoration below owns this one mutation;
    // native anchoring resumes afterwards for late Markdown/media layout shifts.
    await nextTick();
    await props.loadOlderMessages(requestedSessionId);
    await nextTick();

    // If the user switched sessions while the request was in flight, do not
    // restore the newly selected pane. Save the original anchor so the deferred
    // per-session scroll state can be adjusted when this session mounts again.
    if (props.sessionId !== requestedSessionId) {
      pendingHistoryRestoreBySession.set(requestedSessionId, snapshot);
      return;
    }

    const el2 = panesRef.value;
    if (!el2) return;

    // Restore scroll position using a stable anchor near the old viewport top.
    // This isolates height inserted above the anchor and ignores any new bottom
    // content (e.g. streaming assistant turns) that arrived during the request.
    // Apply the delta to the CURRENT scrollTop, not the pre-fetch oldTop: the
    // user may have kept scrolling (e.g. trackpad momentum) while the request
    // was in flight, and snapping back to oldTop would yank the viewport down.
    restoreHistoryScroll(el2, snapshot);
    pendingHistoryRestoreBySession.delete(requestedSessionId);
  } finally {
    setHistoryLoadInProgress(requestedSessionId, false);
  }
}

function attrEscape(value: string): string {
  if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') return CSS.escape(value);
  return value.replaceAll(/["\\]/g, '\\$&');
}

function scrollToTurn(turnId: string): void {
  const el = panesRef.value;
  if (!el) return;
  const target = el.querySelector<HTMLElement>(`.turn-anchor[data-turn-id="${attrEscape(turnId)}"]`);
  if (!target) return;
  cancelActiveScrollWrites();
  following.value = false;
  showPill.value = distanceFromBottom() > BOTTOM_THRESHOLD;
  target.scrollIntoView({ behavior: 'smooth', block: 'center' });
}

function currentLayoutKey(): string {
  const el = panesRef.value;
  if (!el) return 'none';
  const content = el.firstElementChild;
  const contentHeight = content instanceof HTMLElement ? content.offsetHeight : 0;
  const dockHeight = dockRef.value?.offsetHeight ?? 0;
  return `${el.scrollHeight}:${el.clientHeight}:${contentHeight}:${dockHeight}`;
}

function raf(cb: () => void): number {
  return (typeof requestAnimationFrame === 'function'
    ? requestAnimationFrame(cb)
    : setTimeout(cb, 16)) as unknown as number;
}

function cancelRaf(id: number): void {
  if (typeof cancelAnimationFrame === 'function') cancelAnimationFrame(id);
  else clearTimeout(id);
}

// --- Scroll anchoring for expand/collapse interactions ----------------------
// Toggling a tool row/group grows or shrinks its body, which would otherwise move
// the viewport: a collapse near the bottom shrinks scrollHeight and lets the
// browser clamp scrollTop, and the auto-follow may snap to the tail. While the
// transition runs we pin the toggled row's viewport position and suppress the
// auto-follow, so the row stays put and only its body opens downward / collapses
// upward.
let pinUntil = 0;
let pinRaf = 0;
let pinEl: HTMLElement | null = null;
let pinTargetTop = 0;

function isPinned(): boolean {
  return performance.now() < pinUntil;
}

function pinScrollFor(el: HTMLElement, ms = 260): void {
  const panes = panesRef.value;
  if (!panes) return;
  pinEl = el;
  pinTargetTop = el.getBoundingClientRect().top;
  pinUntil = performance.now() + ms;
  if (pinRaf) return;
  const tick = () => {
    pinRaf = 0;
    if (performance.now() >= pinUntil || !pinEl) {
      pinEl = null;
      return;
    }
    const delta = pinEl.getBoundingClientRect().top - pinTargetTop;
    if (delta) panes.scrollTop += delta;
    pinRaf = raf(tick);
  };
  pinRaf = raf(tick);
}

function scheduleStableFollow(maxFrames = 36): void {
  if (!following.value && !hasUserActionFollowLock()) return;
  const token = ++stableFollowToken;
  let lastKey = '';
  let stableFrames = 0;
  let frames = 0;
  if (stableFollowRaf) {
    cancelRaf(stableFollowRaf);
    stableFollowRaf = 0;
  }

  const tick = () => {
    stableFollowRaf = 0;
    if (token !== stableFollowToken) return;
    if (!following.value && !hasUserActionFollowLock()) return;
    scrollToBottom(false);
    const key = currentLayoutKey();
    stableFrames = key === lastKey ? stableFrames + 1 : 0;
    lastKey = key;
    frames++;
    if (stableFrames < 3 && frames < maxFrames) {
      stableFollowRaf = raf(tick);
    }
  };

  stableFollowRaf = raf(tick);
}

type ScrollKey = {
  length: number;
  firstId: string;
  lastId: string;
  lastTextLen: number;
  lastThinkingLen: number;
  lastToolsLen: number;
  approvalIds: string;
};

function isHistoryPrependOnly(prev: ScrollKey | undefined, next: ScrollKey): boolean {
  return (
    prev !== undefined &&
    prev.length > 0 &&
    next.length >= prev.length &&
    prev.firstId !== next.firstId &&
    prev.lastId === next.lastId &&
    prev.lastTextLen === next.lastTextLen &&
    prev.lastThinkingLen === next.lastThinkingLen &&
    prev.lastToolsLen === next.lastToolsLen &&
    prev.approvalIds === next.approvalIds
  );
}

const scrollKey = computed<ScrollKey>(() => {
  const approvalIds = (props.approvals ?? []).map((a) => a.approvalId).join(',');
  const t = props.turns;
  const last = t.at(-1);
  const thinkingLen = last?.thinking?.length ?? 0;
  const toolsLen =
    last?.tools?.reduce(
      (n, tool) => n + tool.name.length + (tool.arg?.length ?? 0) + (tool.output?.join('').length ?? 0),
      0,
    ) ?? 0;
  return {
    length: t.length,
    firstId: t[0]?.id ?? '',
    lastId: last?.id ?? '',
    lastTextLen: last?.text.length ?? 0,
    lastThinkingLen: thinkingLen,
    lastToolsLen: toolsLen,
    approvalIds,
  };
});

watch(scrollKey, async (next, prev) => {
  // Prepending older history changes this key; suppress only that exact case so
  // concurrent bottom appends still raise the new-message pill.
  if (historyLoadInProgress.value && isHistoryPrependOnly(prev, next)) {
    updateActiveTocQuery();
    return;
  }
  await nextTick();
  if (following.value || hasUserActionFollowLock()) {
    // A rewind (undo / compaction) shortens the transcript — glide to the new
    // bottom smoothly; growth (new turns / streaming) snaps instantly so the
    // follow keeps up with the tail.
    scrollToBottom(next.length < prev.length);
  } else showPill.value = true;
  updateActiveTocQuery();
});

watch(dockRef, () => {
  ensureDockObserved();
});

watch(
  () => props.mobile,
  async () => {
    await nextTick();
    updatePanesScrollbarWidth();
  },
);

// Per-session scroll state: switching back to a session restores both the scroll
// position and whether the user was following the bottom, instead of always
// jumping to the bottom (which replayed the conversation when the session was
// already there) or getting yanked to the bottom by a new message after
// restoring a scrolled-up position.
const scrollStateBySession = new Map<string, { top: number; following: boolean }>();

watch(
  () => props.fileReloadKey,
  async (newKey, oldKey) => {
    const el = panesRef.value;
    if (oldKey && el) {
      scrollStateBySession.set(String(oldKey), { top: el.scrollTop, following: following.value });
    }
    cancelActiveScrollWrites();
    await nextTick();
    const el2 = panesRef.value;
    const saved = newKey ? scrollStateBySession.get(String(newKey)) : undefined;
    if (saved && el2) {
      const pendingRestore = pendingHistoryRestoreBySession.get(String(newKey));
      const top = pendingRestore
        ? restoreHistoryScroll(el2, pendingRestore, saved.top)
        : saved.top;
      if (pendingRestore) pendingHistoryRestoreBySession.delete(String(newKey));
      following.value = saved.following;
      el2.scrollTop = top;
      lastScrollTop = el2.scrollTop;
      showPill.value = !saved.following && distanceFromBottom() > 1;
      if (saved.following) {
        scheduleStableFollow();
      }
    } else {
      following.value = true;
      lastScrollTop = 0;
      scrollToBottom(false);
      scheduleStableFollow();
    }
    updateActiveTocQuery();
  },
);

watch(
  () => props.sessionLoading,
  async (loading, was) => {
    if (loading || !was) return;
    following.value = true;
    await nextTick();
    scheduleStableFollow();
    updateActiveTocQuery();
  },
);

watch(
  // Settle the scroll-follow when the conversation's turn finishes (not when
  // background-only work ends — the transcript didn't move then).
  () => props.turnActive,
  async (now, was) => {
    if (now || !was) return;
    if (!following.value && !hasUserActionFollowLock()) return;
    await nextTick();
    scheduleStableFollow(48);
    updateActiveTocQuery();
  },
);

function followAfterUserAction(): void {
  following.value = true;
  showPill.value = false;
  userActionFollowUntil = Date.now() + USER_ACTION_FOLLOW_LOCK_MS;
  void nextTick(() => {
    scrollToBottom(true);
    scheduleStableFollow(16);
  });
}

function handleComposerSubmit(payload: { text: string; attachments: PromptAttachment[]; references?: PromptReference[] }): void {
  followAfterUserAction();
  emit('submit', payload);
}

// Undo ("edit & resend") rewinds the transcript asynchronously — the server
// round-trip in App.vue's handleEditMessage truncates the turns after this emit
// returns. Scrolling here would target the pre-rewind bottom and fight the
// bubble-exit animation, so we only arm the follow state; the scrollKey watcher
// smooth-scrolls once the truncated turns actually land.
function handleEditMessage(payload: {
  text: string;
  attachments?: TurnAttachment[];
}): void {
  following.value = true;
  showPill.value = false;
  userActionFollowUntil = Date.now() + USER_ACTION_FOLLOW_LOCK_MS;
  emit('editMessage', payload);
}

// A queued message was clicked for editing: load its text (and any attachments)
// back into the active composer, then let the parent dequeue it (mirrors the old
// dock-queue flow). Only dequeue when the load actually succeeds — if the dock is
// showing a pending question/approval the composer is hidden and the load no-ops,
// so dequeuing would drop the prompt instead of making it editable.
function handleEditQueued(index: number): void {
  const item = props.queued?.[index];
  const text = item?.text ?? '';
  const loaded = loadComposerForEdit(text, item?.attachments);
  if (loaded) emit('editQueued', index);
}

function handleReorderQueue(payload: { from: number; to: number }): void {
  emit('reorderQueue', payload);
}

function handleQuestionAnswer(qid: string, resp: QuestionResponse): void {
  followAfterUserAction();
  emit('answer', qid, resp);
}

function handleApproval(
  id: string | undefined,
  response: {
    decision: 'approved' | 'rejected' | 'cancelled';
    scope?: 'session';
    feedback?: string;
    selectedLabel?: string;
    alwaysAllowRule?: string;
  } | undefined,
): void {
  if (!id || !response) return;
  emit('approval', id, response);
}

let contentObserver: MutationObserver | null = null;
let resizeObserver: ResizeObserver | null = null;
let observedContent: Element | null = null;
let observedDock: HTMLElement | null = null;
let lastObservedScrollHeight = 0;
let lastObservedClientHeight = 0;
let scrollRaf = 0;
const historyLoadingSessions = ref<ReadonlySet<string>>(new Set());
const historyLoadInProgress = computed(
  () => !!props.sessionId && historyLoadingSessions.value.has(props.sessionId),
);

function setHistoryLoadInProgress(sessionId: string, inProgress: boolean): void {
  const next = new Set(historyLoadingSessions.value);
  if (inProgress) next.add(sessionId);
  else next.delete(sessionId);
  historyLoadingSessions.value = next;
}

function scheduleFollow(): void {
  if (historyLoadInProgress.value) return;
  if (scrollRaf) return;
  scrollRaf = raf(() => {
    scrollRaf = 0;
    if (historyLoadInProgress.value) return;
    if (isPinned()) return;
    if (following.value || hasUserActionFollowLock()) scrollToBottom(false);
  });
}

function cancelScheduledFollow(): void {
  stableFollowToken++;
  if (stableFollowRaf) {
    cancelRaf(stableFollowRaf);
    stableFollowRaf = 0;
  }
  if (scrollRaf) {
    cancelRaf(scrollRaf);
    scrollRaf = 0;
  }
}

function cancelActiveScrollWrites(): void {
  const el = panesRef.value;

  userActionFollowUntil = 0;
  cancelScheduledFollow();
  pinUntil = 0;
  pinEl = null;

  if (el) {
    const top = el.scrollTop;
    if (typeof el.scrollTo === 'function') el.scrollTo({ top, behavior: 'auto' });
    else el.scrollTop = top;
  }
  smoothScrollUntil = 0;
  lastSmoothScroll = Number.NEGATIVE_INFINITY;
  if (el) lastScrollTop = el.scrollTop;
}

// Wheel, touch, and scrollbar input arrive before the browser dispatches
// `scroll`. Stop queued writers before they can overwrite the user's movement.
function stopFollowingForUserIntent(): void {
  const el = panesRef.value;
  if (!el || (el.scrollHeight - el.clientHeight <= 1 && !props.hasMoreMessages)) return;

  following.value = false;
  cancelActiveScrollWrites();
  if (el.scrollHeight - el.clientHeight > 1) showPill.value = true;
}

function nestedScrollerCanMoveUp(event: Event): boolean {
  const pane = panesRef.value;
  if (!pane) return false;
  for (const target of event.composedPath()) {
    if (target === pane) return false;
    if (
      target instanceof HTMLElement &&
      target.scrollHeight > target.clientHeight + 1 &&
      target.scrollTop > 1
    ) {
      return true;
    }
  }
  return false;
}

function onPanesWheel(event: WheelEvent): void {
  if (
    event.defaultPrevented ||
    event.ctrlKey ||
    event.shiftKey ||
    event.deltaY >= 0 ||
    nestedScrollerCanMoveUp(event)
  ) {
    return;
  }
  stopFollowingForUserIntent();
}

function onPanesPointerDown(event: PointerEvent): void {
  if (
    event.defaultPrevented ||
    event.button !== 0 ||
    nestedScrollerCanMoveUp(event)
  ) {
    return;
  }
  // Only stop following when the click lands on the scrollbar track: the
  // pointer X is beyond the visible content width (accounting for the
  // overlay-scrollbar inset on macOS).
  const pane = panesRef.value;
  if (!pane) return;
  const inset = pane.offsetWidth - pane.clientWidth;
  if (event.clientX < pane.getBoundingClientRect().right - inset - 2) return;
  stopFollowingForUserIntent();
}

function onPanesTouchStart(event: TouchEvent): void {
  if (event.defaultPrevented || nestedScrollerCanMoveUp(event)) return;
  stopFollowingForUserIntent();
}

function onPanesTouchMove(event: TouchEvent): void {
  if (event.defaultPrevented || nestedScrollerCanMoveUp(event)) return;
  stopFollowingForUserIntent();
}

function ensureContentObserved(): void {
  if (!resizeObserver) return;
  const el = panesRef.value?.firstElementChild ?? null;
  if (el === observedContent) return;
  if (observedContent) resizeObserver.unobserve(observedContent);
  observedContent = el;
  if (el) resizeObserver.observe(el);
}

function ensureDockObserved(): void {
  if (!resizeObserver) return;
  const el = dockRef.value;
  if (el === observedDock) return;
  if (observedDock) resizeObserver.unobserve(observedDock);
  observedDock = el;
  if (el) resizeObserver.observe(el);
}

function rebindScrollObservers(): void {
  const el = panesRef.value;
  updatePanesScrollbarWidth();
  if (contentObserver) {
    contentObserver.disconnect();
    if (el) contentObserver.observe(el, { childList: true, subtree: true, characterData: true });
  }
  if (resizeObserver) {
    resizeObserver.disconnect();
    observedContent = null;
    observedDock = null;
    if (el) resizeObserver.observe(el);
    ensureContentObserved();
    ensureDockObserved();
  }
  lastObservedScrollHeight = el?.scrollHeight ?? 0;
  lastObservedClientHeight = el?.clientHeight ?? 0;
  scheduleTocTableHitTest();
}

function onContentMutated(): void {
  ensureContentObserved();
  scheduleFollow();
  scheduleTocTableHitTest();
}

function onVisibilityChange(): void {
  if (typeof document === 'undefined') return;
  if (document.visibilityState === 'visible' && following.value) {
    scheduleStableFollow();
  }
}

// ---------------------------------------------------------------------------
// Manual-abort toast: shown when the user presses Escape to stop the prompt
// ---------------------------------------------------------------------------
const abortToastVisible = ref(false);
let abortToastTimer: ReturnType<typeof setTimeout> | null = null;
const ABORT_TOAST_DURATION = 3000;

function showAbortToast(): void {
  abortToastVisible.value = true;
  if (abortToastTimer !== null) clearTimeout(abortToastTimer);
  abortToastTimer = setTimeout(() => {
    abortToastVisible.value = false;
  }, ABORT_TOAST_DURATION);
}

function handleInterrupt(): void {
  showAbortToast();
  emit('interrupt');
}

function onKeyDown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && (props.running || props.working)) {
    event.preventDefault();
    handleInterrupt();
  }
  onSurfaceHotkey(event);
}

/** Surface shortcuts. Deliberately narrow:
 *
 *  - Cmd/Ctrl+1 always returns to the main session — the one action that must
 *    never be unavailable.
 *  - Cmd/Ctrl+W closes the visible agent surface on DESKTOP only. A browser
 *    owns that chord (it closes the tab), so installing it there would fight
 *    the host instead of serving the user.
 *
 *  Escape is NOT bound to closing a surface: it already means "dismiss the
 *  transient thing", and losing a work view to a reflex key press costs more
 *  than the convenience is worth (ADR-013 §5.4). */
function onSurfaceHotkey(event: KeyboardEvent): void {
  if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
  if (event.key === '1') {
    if (activeSurfaceId.value === MAIN_SURFACE_ID) return;
    event.preventDefault();
    activateSurface(MAIN_SURFACE_ID);
    return;
  }
  if (event.key === 'w' && isDesktop && activeSurfaceId.value !== MAIN_SURFACE_ID) {
    event.preventDefault();
    closeSurface(activeSurfaceId.value);
  }
}

// When the on-screen keyboard opens, browsers without interactive-widget support
// fire a visualViewport resize instead of shrinking the layout viewport. Re-follow
// the tail so the latest turn stays visible above the keyboard. No-op while the
// user has manually scrolled away (following === false).
function onVisualViewportResize(): void {
  if (following.value) scheduleFollow();
}

onMounted(() => {
  nextTick(() => {
    if (typeof MutationObserver === 'function') {
      contentObserver = new MutationObserver(onContentMutated);
    }
    if (typeof ResizeObserver === 'function') {
      resizeObserver = new ResizeObserver(() => {
        scheduleTocTableHitTest();
        updatePanesScrollbarWidth();
        const el = panesRef.value;
        if (!el) return;
        const { scrollHeight, clientHeight } = el;
        const grew = scrollHeight > lastObservedScrollHeight + 1;
        const viewportShrank = clientHeight < lastObservedClientHeight - 1;
        lastObservedScrollHeight = scrollHeight;
        lastObservedClientHeight = clientHeight;
        // Follow the tail on genuine growth (new turns, streaming, or late-loading
        // media that gain height after scrollKey has already run) or a shrinking
        // viewport (composer dock growing and hiding the last message). While a tool
        // row/group is being toggled (the pinned window) suppress follow entirely,
        // so the row opens downward / collapses upward without moving the viewport.
        if (!isPinned() && (grew || viewportShrank)) scheduleFollow();
      });
    }
    rebindScrollObservers();
    scheduleStableFollow(48);
    updateActiveTocQuery();
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onVisibilityChange);
      document.addEventListener('keydown', onKeyDown);
    }
    window.visualViewport?.addEventListener('resize', onVisualViewportResize);
  });
});

onUnmounted(() => {
  if (contentObserver) contentObserver.disconnect();
  if (resizeObserver) resizeObserver.disconnect();
  if (scrollRaf) cancelRaf(scrollRaf);
  if (stableFollowRaf) cancelRaf(stableFollowRaf);
  if (pinRaf) cancelRaf(pinRaf);
  if (tocHitTestRaf) cancelRaf(tocHitTestRaf);
  if (abortToastTimer !== null) clearTimeout(abortToastTimer);
  if (copyConversationCopiedTimer !== null) {
    clearTimeout(copyConversationCopiedTimer);
    copyConversationCopiedTimer = null;
  }
  if (typeof document !== 'undefined') {
    document.removeEventListener('visibilitychange', onVisibilityChange);
    document.removeEventListener('keydown', onKeyDown);
  }
  window.visualViewport?.removeEventListener('resize', onVisualViewportResize);
});

function focusComposer(): void {
  (dockedComposerRef.value ?? emptyComposerRef.value)?.focus();
}

/**
 * 直达审批卡（US5.4）：审批卡固定在底部 dock——把对话区滚到底部即将其
 * 带入视野（顺滑滚动，让用户看到去向）。
 */
function focusApproval(): void {
  scrollToBottom(true);
}

/** E9: route the stale-reference gate outcome into whichever composer is
 *  currently mounted (docked or empty-state). */
function showStaleFileReferenceDialog(
  invalid: Array<{ path: string; reason: string }>,
  payload: { text: string; attachments: PromptAttachment[]; references?: PromptReference[] },
): void {
  (dockedComposerRef.value ?? emptyComposerRef.value)?.handleStaleFileReferences(invalid, payload);
}

// ---------------------------------------------------------------------------
// Agent surfaces (ADR-013, revised by SDR-012/ADR-014 for the pinned main
// tab): the pane owns surface routing because it only serves this view; App
// reaches it through the expose list below.
// ---------------------------------------------------------------------------
const surfaceTasks = computed(() => props.appTasks);
const surfaceSessionId = computed(() => props.sessionId);

const {
  surfaces: agentSurfaces,
  activeId: activeSurfaceId,
  tabItems: surfaceTabItems,
  activate: activateSurface,
  open: openSurface,
  close: closeSurface,
  hasCandidate: hasSurfaceCandidate,
} = useConversationSurfaces(surfaceTasks, surfaceSessionId);

const surfaceData = useAgentSurfaceData(surfaceTasks, surfaceSessionId);

/** Surfaces the user has visited, in first-visit order. Visited surfaces stay
 *  mounted behind v-show so their scroll and collapse state survive a switch
 *  (ADR-013 ②); a surface whose batch leaves the data is dropped here too, so
 *  a recycled batch key cannot resurrect a stale instance. */
const mountedSurfaceIds = ref<string[]>([]);
watch(
  [activeSurfaceId, agentSurfaces],
  ([active, surfaces]) => {
    const alive = new Set(surfaces.map((s) => s.id));
    const next = mountedSurfaceIds.value.filter((id) => alive.has(id));
    if (active !== MAIN_SURFACE_ID && alive.has(active) && !next.includes(active)) next.push(active);
    if (
      next.length !== mountedSurfaceIds.value.length ||
      next.some((id, i) => id !== mountedSurfaceIds.value[i])
    ) {
      mountedSurfaceIds.value = next;
    }
  },
  { immediate: true },
);

/** A surface's candidate — what its header renders. */
function surfaceOf(surfaceId: string) {
  return agentSurfaces.value.find((s) => s.id === surfaceId);
}

/** The surface's members in swarmIndex order (the same list its rail shows).
 *  Read through the data composable, so the surface never derives its own. */
function surfaceMembers(surfaceId: string): SwarmMember[] {
  return surfaceData.membersBySurface.value.get(surfaceId) ?? [];
}

/** The task record behind the surface's focused member — the only carrier of
 *  the task's original text and the engine's waiting phase (`SwarmMember`
 *  holds neither). */
function focusedTask(surfaceId: string): AppTask | undefined {
  const memberId = surfaceData.focusedMemberId(surfaceId);
  if (!memberId) return undefined;
  return props.appTasks.find((task) => task.id === memberId);
}

/** Once on the main surface, land on the approval card in the bottom dock.
 *  Switching the surface is what retires the member view, so no separate
 *  close call is needed (the approval card lives only on the main surface). */
function focusApprovalFromSurface(): void {
  activateSurface(MAIN_SURFACE_ID);
  void nextTick(() => focusApproval());
}

/** Reserved for US2.8's auto-focus clause (ADR-013 ⑦ / ADR-015 ①):
 *  "a command that directly produces a batch, issued while main is idle,
 *  switches straight to that batch's surface". Currently UNWIRED — no caller
 *  exists (registered gap, agent-supervision-context.md §14 / ROADMAP);
 *  the guarded open semantics here are the intended shape for when it is.
 *  `mainIdle` is read inside so the host does not have to know this pane's
 *  props; the gate stays here and the composable only ever opens on request
 *  (ADR-015 ①). */
function focusSurfaceIfMainIsIdle(batchId: string): void {
  if (props.turnActive || props.working) return;
  openSurface(batchId);
}

function selectSurfaceMember(surfaceId: string, memberId: string): void {
  surfaceData.selectMember(surfaceId, memberId);
}

/** Whether a batch exists in the data (not whether its tab is open). The
 *  host's entry wiring checks this before routing a click: a delegation whose
 *  task is gone (a foreground subagent after a refresh) has no surface, so the
 *  request is dropped instead of faked. A closed batch MUST still resolve —
 *  otherwise the open entry is swallowed (ADR-015 ②). Note this is the caller's
 *  check, not the safety net: `openSurface` guards itself too, since an id with
 *  no candidate would focus a surface nobody can see. */
function hasSurface(surfaceId: string): boolean {
  return hasSurfaceCandidate(surfaceId);
}

// One expose list: a second `defineExpose` would replace this one and silently
// break App.vue's existing calls.
defineExpose({
  loadComposerForEdit,
  focusComposer,
  focusApproval,
  showStaleFileReferenceDialog,
  activateSurface,
  openSurface,
  closeSurface,
  selectSurfaceMember,
  hasSurface,
  focusSurfaceIfMainIsIdle,
});
</script>

<template>
  <section
    class="con"
    :class="{ mobile }"
    :style="chatDockStyle"
  >
    <!-- Empty-state header: when there is no session (new chat), ChatHeader is
         hidden because it has no session context. But the sidebar collapse
         buttons still need to be reachable — especially "show sidebar" when
         the sidebar is collapsed. This bar fills the gap as a drag region
         with the dynamic buttons, matching ChatHeader's left section. -->
    <header
      v-if="!mobile && turns.length === 0 && !sessionLoading"
      class="con-empty-header"
      :class="{ 'macos-desktop': isMacosDesktop, 'sidebar-hidden': sidebarCollapsed }"
    >
      <template v-if="sidebarCollapsed">
        <IconButton
          class="no-drag"
          :label="t('sidebar.expandSidebar')"
          @click="emit('showSidebar')"
        >
          <Icon name="sidebar-open" size="sm" />
        </IconButton>
        <IconButton
          class="no-drag"
          :label="t('sidebar.newChat')"
          @click="emit('newChat')"
        >
          <Icon name="chat-new" size="sm" />
        </IconButton>
      </template>
    </header>
    <!-- Chat context header: workspace/session, git status, three-dots menu,
         PR. Hidden for the empty-composer (no session context yet).
         When the sidebar is collapsed, the header also shows show-sidebar +
         new-chat buttons and macOS traffic-light padding. -->
    <ChatHeader
      v-if="!mobile && !(turns.length === 0 && !sessionLoading)"
      :session-id="sessionId"
      :workspace-name="workspaceName"
      :workspace-root="workspaceRoot"
      :session-title="sessionTitle"
      :branch="gitInfo?.branch"
      :ahead="gitInfo?.ahead"
      :behind="gitInfo?.behind"
      :changes-count="changesCount"
      :git-diff-stats="gitDiffStats"
      :is-git-repo="!!gitInfo"
      :pr="pr"
      :copied="copyConversationCopied"
      :sidebar-collapsed="sidebarCollapsed"
      :session-dir="sessionDir"
      :session-compressed="sessionCompressed"
      :open-in-apps="openInApps"
      :open-in-last-target="openInLastTarget"
      @show-sidebar="emit('showSidebar')"
      @new-chat="emit('newChat')"
      @open-in-app="(appId: string) => emit('openInApp', appId)"
      @open-changes="emit('openChanges')"
      @open-terminal="emit('openTerminal')"
      @copy-all="chatPaneRef?.copyConversation()"
      @copy-final-summary="chatPaneRef?.copyFinalSummary()"
      @open-pr="pr && emit('openPr', pr.url)"
      @rename-session="(id, title) => emit('renameSession', id, title)"
      @fork-session="(id) => emit('forkSession', id)"
      @archive-session="(id) => emit('archiveSession', id)"
    />

    <NativeToolSearchBanner
      v-if="sessionId"
      :visible="showNativeToolSearchBanner"
      @dismiss="dismissNativeToolSearchBanner(sessionId)"
    />

    <!-- Conversation outline: right edge rail of vertical bars (one per user
         query); hover to expand a labeled panel. -->
    <ConversationToc
      v-if="conversationToc"
      :items="conversationTocItems"
      :active-turn-id="activeTurnId"
      :mobile="mobile"
      :session-loading="sessionLoading"
      :occluded="tocOccludedByTable"
      @select="scrollToTurn"
    />

    <SurfaceHost :active-id="activeSurfaceId" :mounted-ids="mountedSurfaceIds">
      <template #main>
        <div class="chat-layout">
          <div
            :ref="bindChatPane"
            class="panes chat-scroll"
            :class="{
              'is-following': following,
              'history-prepending': historyLoadInProgress,
            }"
            @scroll.passive="onPanesScroll"
            @wheel.passive="onPanesWheel"
            @pointerdown.passive="onPanesPointerDown"
            @touchstart.passive="onPanesTouchStart"
            @touchmove.passive="onPanesTouchMove"
          >
            <div class="content-wrap" :class="[mobile ? 'align-mobile' : 'align-center']">
              <template v-if="turns.length === 0 && !sessionLoading">
                <!-- Empty session: Composer rendered in the centre of the pane -->
                <div class="empty-spacer" />
                <div class="empty-hero">
                  <!-- The product mark, large, with the greeting overlapping its
                       lower third. The mark is painted TWICE at the same size — a
                       sharp copy and a blurred copy — and their masks cross over, so
                       it stays crisp on top and dissolves into blur exactly where
                       the greeting covers it. That is what keeps a mark this large
                       from competing with the words: it loses focus, not just
                       contrast.
                       The soft copy fades back out at the bottom; leaving it at full
                       strength would drag a grey smear under the greeting.
                       Inlined rather than <img src>, because an <img> is an isolated
                       document — its currentColor never sees the page's colour, so
                       it would paint black in the dark theme. -->
                  <div v-if="!starting" class="mark-figure" aria-hidden="true">
                    <div class="mk mk-sharp">
                      <svg xmlns="http://www.w3.org/2000/svg" viewBox="471 471 594 578" fill="none">
                        <g stroke="currentColor" stroke-width="9" stroke-linejoin="miter">
                          <polygon points="480,480 480,1040 768,868" />
                          <polygon points="768,700 1056,480 1056,1040 768,868" />
                        </g>
                      </svg>
                    </div>
                    <div class="mk mk-soft">
                      <svg xmlns="http://www.w3.org/2000/svg" viewBox="471 471 594 578" fill="none">
                        <g stroke="currentColor" stroke-width="9" stroke-linejoin="miter">
                          <polygon points="480,480 480,1040 768,868" />
                          <polygon points="768,700 1056,480 1056,1040 768,868" />
                        </g>
                      </svg>
                    </div>
                  </div>
                  <h1 v-if="starting" class="empty-starting">
                    <Spinner size="sm" />
                    <span>{{ t('conversation.starting') }}</span>
                  </h1>
                  <h1 v-else class="greeting">{{ greeting }}</h1>
                </div>
                <Composer
                  ref="emptyComposerRef"
                  class="empty-composer"
                  landing
                  :session-id="sessionId"
                  :running="running"
                  :queued="queued"
                  :search-files="searchFiles"
                  :upload-image="uploadImage"
                  :status="status"
                  :thinking="thinking"
                  :plan-mode="planMode"
                  :swarm-mode="swarmMode"
                  :collaboration-mode="collaborationMode"
                  :collaboration-supported="collaborationSupported"
                  :goal-mode="goalMode"
                  :activation-badges="activationBadges"
                  :models="models"
                  :starred-ids="starredIds"
                  :skills="skills"
                  :starting="starting"
                  :supports-file-references="supportsFileReferences"
                  :workspaces="workspaces ?? []"
                  :active-workspace-id="activeWorkspaceId"
                  :workspace-name="workspaceName"
                  hide-context
                  @submit="handleComposerSubmit"
                  @steer="emit('steer', $event)"
                  @command="emit('command', $event)"
                  @open-file="emit('openFile', $event)"
                  @interrupt="handleInterrupt"
                  @unqueue="emit('unqueue', $event)"
                  @edit-queued="emit('editQueued', $event)"
                  @set-permission="emit('setPermission', $event)"
                  @set-thinking="emit('setThinking', $event)"
                  @toggle-plan="emit('togglePlan')"
                  @toggle-swarm="emit('toggleSwarm')"
                  @toggle-collaboration="emit('toggleCollaboration')"
                  @toggle-goal="emit('toggleGoal')"
                  @open-btw="emit('command', '/btw')"
                  @create-goal="emit('createGoal', $event)"
                  @control-goal="emit('controlGoal', $event)"
                  @focus-goal="focusGoal"
                  @compact="emit('compact')"
                  @pick-model="emit('pickModel')"
                  @select-model="emit('selectModel', $event)"
                  @select-workspace="emit('selectWorkspace', $event)"
                  @add-workspace="emit('addWorkspace')"
                />
                <div class="empty-spacer" />
              </template>
              <template v-else>
                <ChatPane
                  ref="chatPaneRef"
                  :key="fileReloadKey ?? 'no-session'"
                  :turns="turns"
                  :approvals="approvals"
                  :models="models"
                  :turn-active="turnActive"
                  :turn-started-at-ms="turnStartedAt"
                  :working="working"
                  :fast-moon="fastMoon"
                  :session-loading="sessionLoading"
                  :compaction="compaction"
                  :has-more-messages="hasMoreMessages"
                  :loading-more="loadingMore"
                  :loading-more-error="loadingMoreError"
                  :is-following="following"
                  :session-compressed="sessionCompressed === true"
                  :tool-diff-panel="true"
                  :queued="queued"
                  :turn-usage="chatTurnUsage"
                  @open-file="emit('openFile', $event)"
                  @open-media="emit('openMedia', $event)"
                  @copy-conversation-copied="handleCopyConversationCopied"
                  @open-thinking="emit('openThinking', $event)"
                  @open-compaction="emit('openCompaction', $event)"
                  @open-surface="(id: string, mid?: string) => emit('openSurface', id, mid)"
                  @open-tool-diff="emit('openToolDiff', $event)"
                  @detach="emit('detach', $event)"
                  @edit-message="handleEditMessage"
                  @fork-at-turn="(payload: { promptId: string; turnNo: number }) => emit('forkSessionAtTurn', props.sessionId ?? '', forkTurnIdOf(payload.promptId))"
                  @load-older-messages="handleLoadOlderMessages"
                  @unqueue="emit('unqueue', $event)"
                  @edit-queued="handleEditQueued"
                  @reorder-queue="handleReorderQueue"
                />
              </template>
            </div>
          </div>
        </div>

      </template>

      <template #agent="{ surfaceId, visible }">
        <AgentSurface
          :surface="surfaceOf(surfaceId)"
          :members="surfaceMembers(surfaceId)"
          :focused-member-id="surfaceData.focusedMemberId(surfaceId)"
          :blocks="surfaceData.blocksFor(surfaceId)"
          :is-streaming="surfaceData.isStreamingFor(surfaceId)"
          :history-loading="surfaceData.historyLoadingFor(surfaceId)"
          :history-failed="surfaceData.historyFailedFor(surfaceId)"
          :task-text="focusedTask(surfaceId)?.description"
          :awaits-approval="focusedTask(surfaceId)?.subagentPhase === 'awaiting'"
          :visible="visible"
          @close="closeSurface(surfaceId)"
          @locate-main="activateSurface(MAIN_SURFACE_ID)"
          @focus-approval="focusApprovalFromSurface"
          @retry-history="surfaceData.retryJournal(surfaceId)"
          @select-member="selectSurfaceMember(surfaceId, $event)"
          @open-file="emit('openFile', $event)"
          @open-media="emit('openMedia', $event)"
          @open-tool-diff="emit('openToolDiff', $event)"
          @stop-member="emit('cancelTask', $event)"
        />
      </template>
    </SurfaceHost>

    <!-- Surface tab strip (ADR-013 ⑧, revised by ADR-015 ①): the strip is the
         top edge of the bottom operation area, at COLUMN level — below the
         surface host, above the dock — so it stays visible while an agent
         surface is active (US2.8 first acceptance: switching tabs must work
         from the batch's workbench; SDR-012: the way home must not disappear
         when the user is away). It renders only when at least one batch tab
         is OPEN because the opened set is a whitelist; a batch merely
         existing never grows the strip. -->
    <SurfaceTabs
      v-if="surfaceTabItems.length > 0"
      :ref="bindStripEl"
      :items="surfaceTabItems"
      :active-id="activeSurfaceId"
      @activate="activateSurface"
      @close="closeSurface"
    />

    <!-- The main conversation's dock (composer, pills, panels). Hoisted to
         column level and gated on `main` being the active surface: an agent
         surface fills the whole column instead, and the strip above remains
         the way back (SDR-012). Empty-session render condition preserved. -->
    <div v-show="activeSurfaceId === MAIN_SURFACE_ID" class="dock-wrap">
      <ChatDock
        v-if="!(turns.length === 0 && !sessionLoading)"
        :ref="bindChatDock"
        :workspace-names="workspaceNameById"
        :session-id="sessionId"
        :usage="sessionUsage"
        :turn-failure="turnFailure ?? []"
        :running="running"
        :starting="starting"
        :queued="queued"
        :search-files="searchFiles"
        :upload-image="uploadImage"
        :status="status"
        :supports-file-references="supportsFileReferences"
        :thinking="thinking"
        :plan-mode="planMode"
        :swarm-mode="swarmMode"
        :collaboration-mode="collaborationMode"
        :collaboration-supported="collaborationSupported"
        :goal-mode="goalMode"
        :activation-badges="activationBadges"
        :models="models"
        :starred-ids="starredIds"
        :skills="skills"
        :goal="goal"
        :goal-expand-signal="goalExpandSignal"
        :dock-panel="dockPanel"
        :bash-tasks="bashTasks"
        :subagent-tasks="subagentTasks"
        :subagent-groups="subagentGroups"
        :bash-running="bashRunning"
        :subagent-running="subagentRunning"
        :todo-done-count="todoDoneCount"
        :has-dock-work="hasDockWork"
        :todos="todos"
        :pending-question="pendingQuestion"
        :question-busy-kind="questionBusyKind"
        :pending-approval="pendingApproval"
        :approval-busy="approvalBusy"
        :mobile="mobile"
        @dismiss-turn-failure="(index: number) => emit('dismissTurnFailure', index)"
        @toggle-dock-panel="toggleDockPanel($event)"
        @close-dock-panel="closeDockPanel()"
        @open-surface="(id: string, mid?: string) => emit('openSurface', id, mid)"
        @answer="handleQuestionAnswer"
        @dismiss="emit('dismiss', $event)"
        @approval="handleApproval"
        @cancel-task="emit('cancelTask', $event)"
        @control-goal="emit('controlGoal', $event)"
        @submit="handleComposerSubmit"
        @steer="emit('steer', $event)"
        @command="emit('command', $event)"
        @interrupt="handleInterrupt"
        @set-permission="emit('setPermission', $event)"
        @set-thinking="emit('setThinking', $event)"
        @toggle-plan="emit('togglePlan')"
        @toggle-swarm="emit('toggleSwarm')"
        @toggle-collaboration="emit('toggleCollaboration')"
        @toggle-goal="emit('toggleGoal')"
          @open-btw="emit('command', '/btw')"
          @create-goal="emit('createGoal', $event)"
          @focus-goal="focusGoal"
          @compact="emit('compact')"
          @pick-model="emit('pickModel')"
          @select-model="emit('selectModel', $event)"
          @open-file="emit('openFile', $event)"
      />
    </div>

    <!-- "New messages" pill — only visible when scrolled up and new content
         arrives. Anchors above the whole bottom operation area: the dock plus
         the on-demand strip (a sibling between the transcript and the dock),
         so the pill never overlaps either. -->
    <Transition name="pill">
      <button
        v-if="showPill"
        class="newmsg-pill"
        :style="{ bottom: `${bottomStackHeight + 12}px` }"
        :aria-label="t('conversation.jumpToLatestAria')"
        @click="scrollToBottom(true)"
      >
        <Icon class="pill-chevron" name="chevron-down" size="md" />
        {{ t('conversation.newMessages') }}
      </button>
    </Transition>

    <!-- Manual-abort toast: shown when the user presses Escape to stop a prompt -->
    <Transition name="abort-toast">
      <div
        v-if="abortToastVisible"
        class="abort-toast"
        role="status"
        aria-live="polite"
      >
        <span class="abort-toast-text">{{ t('conversation.manuallyAborted') }}</span>
      </div>
    </Transition>
  </section>
</template>

<style scoped>
.con {
  --read-max: 760px;
  display: flex;
  flex-direction: column;
  min-width: 0;
  height: 100%;
  position: relative;
  container-type: inline-size;
}
/* Empty-state header: shown when ChatHeader is hidden (no session). Matches
   ChatHeader's height and serves as a drag region on macOS. When the sidebar
   is collapsed, show-sidebar + new-chat buttons appear, with traffic-light
   padding on macOS. */
.con-empty-header {
  flex: none;
  display: flex;
  align-items: center;
  gap: 14px;
  height: 48px;
  padding: 0 16px;
  border-bottom: 1px solid var(--color-line);
  background: var(--color-bg);
  min-width: 0;
}
.con-empty-header.macos-desktop {
  -webkit-app-region: drag;
}
.con-empty-header.macos-desktop.sidebar-hidden {
  /* Same inset as the expanded sidebar header so the toggle stays under the
     cursor when switching. */
  padding-left: var(--macos-traffic-inset);
}
.con-empty-header .no-drag {
  -webkit-app-region: no-drag;
}

/* 响应式阅读列宽度：基于窗口视口大小，1K ~ 4K 区间 6 档自适应。
   断点略低于标称分辨率，为浏览器边缘/DPI 缩放留出余量。
   各档位留足 ToC 展开空间（≥240px），避免大屏档位把阅读列推得太靠右。 */
@media (min-width: 1000px) { .con { --read-max: 780px; } }
@media (min-width: 1500px) { .con { --read-max: 880px; } }
@media (min-width: 1800px) { .con { --read-max: 1480px; } }
@media (min-width: 2000px) { .con { --read-max: 1600px; } }
@media (min-width: 2500px) { .con { --read-max: 1780px; } }
@media (min-width: 3000px) { .con { --read-max: 2400px; } }
@media (min-width: 3700px) { .con { --read-max: 2600px; } }

.panes {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  /* Keep the visible message stable while the user browses history. Bottom
     following and history prepend use explicit scroll writes, so they opt out. */
  overflow-anchor: auto;
  scrollbar-gutter: stable;
}

.panes.is-following,
.panes.history-prepending {
  overflow-anchor: none;
}

/* Chat tab layout: the message list scrolls, while the dock stays as the
   bottom sibling inside the same chat pane. */
.chat-layout {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  position: relative;
}
/* The hoisted dock wrapper (ADR-015 ①): holds the main surface's dock at
   column level, below the on-demand strip. `v-show` gates it on main being
   active so an agent surface fills the whole column instead. Column rhythm
   is the ChatDock's own (it centers itself and reads --panes-scrollbar-
   width from the .con root); the wrapper only stacks. */
.dock-wrap {
  flex: none;
  min-height: 0;
}
/* The on-demand strip at column level (ADR-015 ①): it is the top edge of the
   bottom operation area — the separator on its top is where the conversation
   ends and the operation area begins. Inline padding + safe-area inset match
   the workbar's gutter (--dock-inline-* on .chat-dock), so the tabs and the
   pills below share one left edge; the read column keeps it coaxial with the
   dock (--panes-scrollbar-width is inherited from the .con root). The 38px
   height and the background are the strip's own. */
.con :deep(.surface-tabs) {
  box-sizing: border-box;
  width: 100%;
  max-width: calc(var(--read-max) + var(--panes-scrollbar-width, 0px));
  margin-left: auto;
  margin-right: auto;
  padding-left: var(--strip-inline);
  padding-right: calc(var(--strip-inline) + var(--panes-scrollbar-width, 0px));
  border-top: 1px solid var(--color-line);
  border-bottom: none;
  --strip-inline: 16px;
}
.con.mobile :deep(.surface-tabs) {
  max-width: none;
  --strip-inline-left: max(12px, var(--safe-left));
  --strip-inline-right: max(12px, var(--safe-right));
  padding-left: var(--strip-inline-left);
  padding-right: calc(var(--strip-inline-right) + var(--panes-scrollbar-width, 0px));
}
.chat-scroll {
  flex: 1;
  min-height: 0;
  position: relative;
}

/* Chat reading column max-width + alignment. */
.content-wrap {
  width: 100%;
  max-width: var(--read-max);
  min-height: 100%;
  display: flex;
  flex-direction: column;
  flex-shrink: 0;
}
.content-wrap.align-center { margin-left: auto; margin-right: auto; }
.content-wrap.align-left { margin-left: 0; margin-right: auto; }
/* Mobile: bubbles span the full pane width; no reading-column constraint. */
.content-wrap.align-mobile { max-width: none; }
@media (max-width: 640px) {
  .con.mobile {
    min-width: 0;
    overflow: hidden;
  }
  .con.mobile .panes {
    scrollbar-gutter: auto;
    -webkit-overflow-scrolling: touch;
  }
  .content-wrap.align-mobile {
    width: 100%;
    min-width: 0;
  }
}

/* Empty-workspace spacers: push the centred Composer to the vertical middle. */
.empty-spacer { flex: 1; }

/* ---------------- Empty-session hero ---------------- */

/* The landing stage above the composer: the product mark, with the greeting
   overlapping its lower third. */
.empty-hero {
  flex: none;
  display: flex;
  flex-direction: column;
  align-items: center;
  padding: 0 16px 26px;
}

/* The mark is drawn TWICE at the same size — a sharp copy and a blurred copy —
   and their masks cross over, so it reads crisp at the top and dissolves into
   blur toward the bottom, exactly where the greeting sits on top of it. The blur
   is not what fades the mark; the masks are. Between the two, a mark this large
   can sit behind the words without competing with them: it loses focus, not
   just contrast.
   Painted in `currentColor` inline (not <img src>): an <img> is an isolated
   document, so its currentColor never sees the page's colour and it would render
   black in the dark theme. */
.mark-figure {
  --mark-w: 300px;
  --mark-blur: 11px;
  /* Line art at a solid mark's opacity reads far heavier — thin strokes
     concentrate the eye — so the outline gets its own, much lower ceiling. */
  --mark-opacity: 0.07;
  position: relative;
  flex: none;
  width: min(var(--mark-w), 72vw);
  opacity: var(--mark-opacity);
  pointer-events: none;
  user-select: none;
  color: var(--color-text);
  /* Pull the greeting up into the dissolving band: the words overlap the mark's
     lower third, and that overlap is the effect. */
  margin-bottom: calc(min(var(--mark-w), 72vw) * -0.30);
}
html[data-color-scheme="dark"] .mark-figure { --mark-opacity: 0.11; }
@media (prefers-color-scheme: dark) {
  html[data-color-scheme="system"] .mark-figure { --mark-opacity: 0.11; }
}

.mk {
  display: block;
  width: 100%;
}
.mk svg {
  display: block;
  width: 100%;
  height: auto;
}
/* Sharp copy: full strength down to 40% of the mark, gone by 68%. */
.mk-sharp {
  -webkit-mask-image: linear-gradient(to bottom, #000 40%, transparent 68%);
  mask-image: linear-gradient(to bottom, #000 40%, transparent 68%);
}
/* Blurred copy: the mirror image, peaking at 58% and returning to transparent by
   84%. Fading it back out at the bottom is load-bearing — a full-strength
   blurred slab under the greeting reads as a stain, not a watermark. */
.mk-soft {
  position: absolute;
  inset: 0;
  filter: blur(var(--mark-blur));
  -webkit-mask-image: linear-gradient(to bottom, transparent 40%, #000 58%, transparent 84%);
  mask-image: linear-gradient(to bottom, transparent 40%, #000 58%, transparent 84%);
}

.greeting {
  position: relative;
  z-index: 1;
  text-align: center;
  font-family: var(--sans);
  font-size: clamp(26px, 2.9vw, 36px);
  font-weight: 700;
  line-height: 1.3;
  letter-spacing: -0.02em;
  color: var(--color-text);
  /* Gap to the composer = one line of the greeting's own type, so the air under
     the headline scales with it instead of staying pinned at a pixel value. */
  margin: 0 0 1em;
  animation: greet-in 0.42s cubic-bezier(0.16, 1, 0.3, 1) both;
}

/* Creating the first session: the greeting steps aside for the wait state. */
.empty-starting {
  position: relative;
  z-index: 1;
  display: inline-flex;
  align-items: center;
  gap: 9px;
  margin: 0 0 1em;
  font-family: var(--sans);
  font-size: calc(var(--ui-font-size) + 16px);
  font-weight: 400;
  color: var(--dim);
}

@keyframes greet-in {
  from { opacity: 0; transform: translateY(6px); }
  to { opacity: 1; transform: none; }
}
@media (prefers-reduced-motion: reduce) {
  .greeting { animation: none; }
}

/* Chat scroll area: owns only messages; the dock is the bottom sibling. */
.chat-scroll {
  display: flex;
  flex-direction: column;
}

/* Mobile shell: the outer .panes is just a flex host; the actual chat scroll is
   .chat-scroll inside it. Avoid a double scrollbar gutter on the chat tab. */
.mobile .panes:has(> .chat-layout) {
  overflow: hidden;
  scrollbar-gutter: auto;
}

.newmsg-pill {
  position: absolute;
  left: 50%;
  bottom: 12px;
  transform: translateX(-50%);
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 12px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: var(--panel);
  color: var(--color-text);
  font-size: var(--ui-font-size-sm);
  cursor: pointer;
  box-shadow: var(--shadow-sm);
  z-index: var(--z-sticky);
}
.newmsg-pill:hover { background: var(--panel2); }
.pill-chevron {
  width: 12px;
  height: 12px;
}
.pill-enter-active,
.pill-leave-active {
  transition: opacity 0.2s ease, transform 0.2s ease;
}
.pill-enter-from,
.pill-leave-to {
  opacity: 0;
  transform: translateX(-50%) translateY(8px);
}

.abort-toast {
  position: absolute;
  left: 50%;
  top: 60px;
  transform: translateX(-50%);
  padding: 8px 14px;
  border-radius: var(--radius-sm);
  background: var(--color-text);
  color: var(--bg);
  font-size: var(--ui-font-size-sm);
  z-index: var(--z-sticky);
  box-shadow: var(--shadow-sm);
}
.abort-toast-text {
  display: flex;
  align-items: center;
  gap: 8px;
}
.abort-toast-enter-active,
.abort-toast-leave-active {
  transition: opacity 0.15s ease, transform 0.15s ease;
}
.abort-toast-enter-from,
.abort-toast-leave-to {
  opacity: 0;
  transform: translateX(-50%) translateY(-6px);
}

.con { background: var(--bg); }
.newmsg-pill { font-family: var(--sans); }
</style>
