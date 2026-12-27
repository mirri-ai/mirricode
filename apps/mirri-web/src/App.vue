<!-- apps/mirri-web/src/App.vue -->
<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, provide, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';

import { getMirriWebApi, initMirriWebApi } from './api';
import { initServerAuth, onAuthRequired } from './api/daemon/serverAuth';
import type {
  AppConfig,
  AppAgentProfile,
  AppAgentProfileInput,
  AppAgentProfileList,
  AppAgentProfileUpdate,
  AppAgentSkippedFile,
  AppNotice,
  AppWarning,
  PromptReference,
  ThinkingLevel,
} from './api/types';
import ConversationPane from './components/chat/ConversationPane.vue';
import { resolveSurfaceKey } from './lib/agentSurfaces';
import DiffView from './components/chat/DiffView.vue';
import SideChatPanel from './components/chat/SideChatPanel.vue';
import StatusPanel from './components/chat/StatusPanel.vue';
import ThinkingPanel from './components/chat/ThinkingPanel.vue';
import ToolDiffPanel from './components/chat/ToolDiffPanel.vue';
import AddWorkspaceDialog from './components/dialogs/AddWorkspaceDialog.vue';
import ConfirmDialogHost from './components/dialogs/ConfirmDialogHost.vue';
import DeleteWorkspaceDialogHost from './components/dialogs/DeleteWorkspaceDialogHost.vue';
import TrustWorkspaceDialogHost from './components/dialogs/TrustWorkspaceDialogHost.vue';
import FilePreview from './components/FilePreview.vue';
import GlobalLoading from './components/GlobalLoading.vue';
import DebugPanel from './debug/DebugPanel.vue';
import { isTraceEnabled } from './debug/trace';
import MobileSettingsSheet from './components/mobile/MobileSettingsSheet.vue';
import MobileSwitcherSheet from './components/mobile/MobileSwitcherSheet.vue';
import MobileTopBar from './components/mobile/MobileTopBar.vue';
import ResizeHandle from './components/ResizeHandle.vue';
import { useMirriWebClient } from './composables/useMirriWebClient';
import type { PromptAttachment } from './composables/useMirriWebClient';
import type { TurnAttachment, FilePreviewRequest, FileData, SessionWorkFacts } from './types';
import { useSetupGate } from './composables/useSetupGate';
import { usePageTitle } from './composables/usePageTitle';
import { useSidebarLayout } from './composables/useSidebarLayout';
import { useFilePreview, type DetailTarget } from './composables/useFilePreview';
import { useDetailPanel } from './composables/useDetailPanel';
import { useIsMobile } from './composables/useIsMobile';
import { isMacosDesktop } from './lib/desktopFlag';
import { openCronRunSession } from './lib/cronManagement';
import { interruptionCountsByWorkspace } from './lib/sessionRowRecovery';
import { draftStorageKey, safeSetString } from './lib/storage';
import { openDialogCount } from './composables/dialogStack';
import type { SwarmMember } from './composables/swarmGroups';
import { commitLevel, effectiveThinkingLevel, segmentsFor } from './lib/modelThinking';
import { stripSkillPrefix } from './lib/slashCommands';
import { parseSwarmCommand } from './lib/swarmCommand';
import { modelPickerUnavailable } from './lib/modelPickerRefresh';
import ServerAuthDialog from './components/ServerAuthDialog.vue';
import ModelPicker from './components/settings/ModelPicker.vue';
import Onboarding from './components/settings/Onboarding.vue';
import SettingsView from './components/settings/SettingsView.vue';
import RecoveryNoticeCard from './components/RecoveryNoticeCard.vue';
import Sidebar from './components/Sidebar.vue';
import { useConfirmDialog } from './composables/useConfirmDialog';
import Terminal from './components/Terminal.vue';
import Button from './components/ui/Button.vue';
import Icon from './components/ui/Icon.vue';
import WarningToasts from './components/WarningToasts.vue';

// Hydrate the server-transport credential (fragment token or localStorage)
// BEFORE the client connects, so the first REST/WS calls already carry it.
initServerAuth();
// Stays false until the server actually rejects us with 401/40101. Starting
// from "no credential ⇒ prompt" flashed the token dialog for a frame in
// `--dangerous-bypass-auth` mode, before /meta had advertised the bypass.
const authRequired = ref(false);
let offAuthRequired: (() => void) | null = null;

const client = useMirriWebClient();
// When the server runs with `--dangerous-bypass-auth`, `/meta` advertises it
// and we skip the token prompt entirely — there is no credential to enter.
const showServerAuth = computed(() => !client.dangerousBypassAuth.value && authRequired.value);
provide('resolveImage', client.resolveImageUrl);
// Engine generation, injected by tool-call cards (B7 W6): the
// run-in-background entry rides the v3 rust engine's task.detach.
provide('mirriBackend', () => client.backend.value);
// SDR-002: per-session work-facts lookup for the sidebar's SessionRow —
// badges/spinner/outcome read per-row so the sort projection stays
// position-only (badge churn never re-sorts the list).
provide('resolveSessionWorkFacts', (sessionId: string): SessionWorkFacts =>
  client.workFactsBySession.value.get(sessionId) ?? { busy: false },
);
// The shared 30s relative-time tick SessionRow's time computed reads — the
// clock stays a single timer owned by the client; each row voids this ref
// inside its own computed (no per-row timers).
provide('sessionTimeClockTick', () => client.sessionTimeClockTick.value);

// Interrupted-task recovery (Epic D, finding 10): the session-tree in-place
// actions, injected the same way as resolveSessionWorkFacts — App.vue owns
// the background-hint confirm (E.3/D.2: the tree row and the notice card are
// two views of the same single-item resume, so both channels route through
// the same gate), then routes to the client's actions.
async function resumeWithHintGate(sessionId: string): Promise<void> {
  const entry = client.recoveryInterruptions.value.find((e) => e.sessionId === sessionId);
  // A pending background task may have finished since the app exited —
  // re-running blind could duplicate work, so the resume needs an explicit
  // confirm before firing the cut-off turn again.
  if (entry?.pendingBackgroundHint) {
    const ok = await confirm({
      title: t('recovery.checkBackgroundHint'),
      confirmLabel: t('recovery.resumeOne'),
      cancelLabel: t('common.cancel'),
      variant: 'primary',
    });
    if (!ok) return;
  }
  await client.resumeInterrupted(sessionId);
}

provide('dismissInterruptedSession', (sessionId: string): void => {
  void client.dismissInterrupted(sessionId);
});
provide('resumeInterruptedSession', (sessionId: string): void => {
  void resumeWithHintGate(sessionId);
});

// The session's working directory, for tool-call rows that fold a redundant
// `cd <workspace> &&` prefix into a badge (lib/bashDisplay.ts). ConversationPane
// provides the precise per-session value; this one covers the surfaces without
// it (the side-chat panel, which mounts ChatPane outside a conversation pane).
provide('sessionWorkspaceRoot', (): string | undefined =>
  client.visibleWorkspace.value?.root ?? client.status.value.cwd,
);
/** B7 W6 — move a running model Bash tool call to the background:
 *  `task.detach` addressed by toolCallId. On ack, stamp the card (the
 *  `◐ backgrounded` badge then survives the moved-to-background tool
 *  result, US12.2); on failure surface the honest operation-failure toast. */
async function detachToolCall(toolCallId: string): Promise<void> {
  const sid = client.activeSessionId.value;
  if (!sid) return;
  try {
    const task = await getMirriWebApi().detachTask(sid, { toolCallId });
    if (task !== null) {
      client.markToolCallBackgrounded(sid, toolCallId, task.id);
    }
    // A null answer (unknown or already-settled call) is a no-op: the run
    // may have finished between the click and the RPC — the card has
    // already settled on its own.
  } catch (e) {
    client.pushOperationFailure('detachTask', e);
  }
}
/** The scheduled-task history's 打开 entry: the run's execution session opens
 *  the way any sidebar session does — the settings overlay goes away and the
 *  session is selected (a failure surfaces as a toast in the app view, never
 *  as a click that does nothing). */
async function openScheduledRun(sessionId: string): Promise<void> {
  await openCronRunSession(
    { closeSettings, openSession: (id) => client.openSessionById(id) },
    sessionId,
  );
}
function closeSettings(): void {
  showSettings.value = false;
  gateSettingsOpen.value = false;
}
// Live swarm member roster for the inline AgentSwarm tool card. Sourced from the
// AppTask store so the card shows each subagent's live phase; on refresh the
// tasks are gone and the card falls back to the parsed tool result. Includes
// single-member "swarms" (e.g. AgentSwarm with one resume_agent_ids entry),
// which buildSwarmGroups filters out for the badge counter.
provide(
  'resolveSwarmMembers',
  (toolCallId: string): SwarmMember[] =>
    client.swarmMembersByToolCallId.value.get(toolCallId) ?? [],
);
// Resolve the resolved model alias for a subagent by its spawning tool-call id,
// so the inline Agent tool card can display which model the subagent is using.
// Mirrors resolveAgentTaskId's lookup logic (checks both id and parentToolCallId).
provide(
  'resolveAgentModel',
  (toolCallId: string): string | undefined =>
    client.activeAppTasks.value.find(
      (t) => t.kind === 'subagent' && (t.id === toolCallId || t.parentToolCallId === toolCallId),
    )?.model,
);
const { t } = useI18n();
// Promise-based modal confirm (the ConfirmDialogHost below renders it) —
// used by the session-tree resume path's background-hint gate.
const { confirm } = useConfirmDialog();

// Interrupted-task recovery (D.3): the per-workspace interruption counts —
// the recovery list's workspaceKey IS the engine workspace registry id,
// the same identity the workspace groups' `workspace.id` carries.
const interruptedCountByWorkspace = computed<Record<string, number>>(() => {
  const counts = interruptionCountsByWorkspace(client.recoveryInterruptions.value);
  return Object.fromEntries(counts);
});

// KAP/daemon debug panel — opt-in via ?debug=1 or localStorage mirri-web.debug=1.
const debugEnabled = isTraceEnabled();

// Narrow viewports (≤640px) render the single-column mobile shell; desktop is
// unchanged. Falls back to desktop when matchMedia is unavailable.
const isMobile = useIsMobile();

// Mobile sheet visibility
const showMobileSwitcher = ref(false);
const showMobileSettings = ref(false);

// Active session title for the mobile top bar.
const activeSessionTitle = computed<string>(() => {
  const id = client.activeSessionId.value;
  return client.sessions.value.find((s) => s.id === id)?.title ?? '';
});

// Number of sessions in the active workspace (mobile top-bar sub-line).
const activeWorkspaceSessionCount = computed<number>(
  () => client.visibleWorkspace.value?.sessionCount ?? 0,
);

// running: true when activity is not idle
const running = computed(() => client.activity.value !== 'idle');

// Turn-failure notices: routed to the chat dock's bottom one-line bar
// (channel 'turn-failure') instead of the corner toast stack.
const turnFailureWarnings = computed<AppWarning[]>(() =>
  client.warnings.value.filter(
    (w): w is AppNotice => typeof w === 'object' && w !== null && w.channel === 'turn-failure',
  ),
);

function handleDismissTurnFailure(): void {
  const warnings = client.warnings.value;
  const globalIndex = warnings.findIndex(
    (w) => typeof w === 'object' && w !== null && w.channel === 'turn-failure',
  );
  if (globalIndex !== -1) client.dismissWarning(globalIndex);
}

// Model-setup readiness gates the main app. Once the first load finishes and
// no model is configured, show a full-page setup guide instead of an in-app
// banner. The gate re-polls auth while visible and lifts itself once the
// daemon reports ready.
const authLogoRef = ref<SVGSVGElement | null>(null);
const { showSetupGate, blinkAuthLogo } = useSetupGate({ client, authLogoRef });

// Static page title (app name only). The session title and workspace name are
// intentionally excluded so the tab title stays stable. Prefixes an animated
// spinner while the agent is running so activity is visible at a glance.
usePageTitle({ running, showSetupGate });

// The /thinking slash command has no popover anchor, so it steps to the next
// segment for the active model (effort models cycle through their declared
// levels; boolean models flip on/off; unsupported stays off).
function nextThinkingLevel(current: ThinkingLevel | undefined): ThinkingLevel {
  // Identity is the model id — display/model names can collide across providers.
  const model = client.models.value.find((m) => m.id === client.status.value.modelId);
  const segs = segmentsFor(model);
  // No stored preference means the model default is in effect — cycle from
  // there; a level the model doesn't declare (indexOf → -1) starts the cycle
  // at the first segment.
  const idx = segs.indexOf(effectiveThinkingLevel(model, current));
  const next = segs[(idx + 1) % segs.length] ?? segs[0] ?? 'off';
  return commitLevel(model, next);
}

// Status panel (/status) renders current client state only — show the
// effective thinking level so "no preference" reads as the model default that
// will actually run, not a blank.
const statusPanelThinking = computed<ThinkingLevel>(() => {
  const model = client.models.value.find((m) => m.id === client.status.value.modelId);
  return effectiveThinkingLevel(model, client.thinking.value);
});

// First-run onboarding (language + welcome greeting). Shown until the user
// finishes it once; re-openable from the settings popover.
const showOnboarding = ref(!client.onboarded.value);
function completeOnboarding(): void {
  client.setOnboarded(true);
  showOnboarding.value = false;
}
function openOnboarding(): void {
  showOnboarding.value = true;
}

// iOS Safari does not shrink `dvh` for the on-screen keyboard. Instead it pans
// the visual viewport (offsetTop > 0) to reveal the focused field, which a
// 100dvh in-flow shell cannot follow: the dock ends up behind the keyboard, or
// the page shows a blank band past the shell's bottom edge. Pin the shell to
// the VISUAL viewport instead: position:fixed + top/height mirrored from
// visualViewport (height shrinks with the keyboard, offsetTop tracks the pan).
// No-ops on desktop, where offsetTop is 0 and height equals innerHeight.
let appHeightRaf = 0;
function setAppHeight(): void {
  const vv = window.visualViewport;
  const root = document.documentElement.style;
  root.setProperty('--app-height', `${vv?.height ?? window.innerHeight}px`);
  root.setProperty('--app-top', `${vv?.offsetTop ?? 0}px`);
}
function syncAppHeight(): void {
  if (appHeightRaf) return;
  appHeightRaf = requestAnimationFrame(() => {
    appHeightRaf = 0;
    setAppHeight();
  });
}

onMounted(() => {
  // Register the 401 listener before the first requests go out, so a token
  // rejection during the initial load() can never be missed.
  offAuthRequired = onAuthRequired(() => {
    authRequired.value = true;
    // The server now demands a token, so any cached "bypass" state from a
    // previous mode is stale — drop it so the token prompt can show.
    client.clearDangerousBypassAuth();
  });
  // Detect the backend (Rust vs TS) before the first API call. Falls back to
  // the legacy transport on any failure — the app still loads.
  void initMirriWebApi()
    .catch(() => undefined)
    .finally(() => void client.load());
  loadSidebarCollapsed();
  setAppHeight();
  window.visualViewport?.addEventListener('resize', syncAppHeight);
  window.visualViewport?.addEventListener('scroll', syncAppHeight);
  window.addEventListener('resize', syncAppHeight);
  // Capture-phase so Escape closes the side detail layer BEFORE the
  // conversation pane's bubble-phase handler interrupts a running prompt.
  document.addEventListener('keydown', onGlobalKeydown, true);
});

onUnmounted(() => {
  window.visualViewport?.removeEventListener('resize', syncAppHeight);
  window.visualViewport?.removeEventListener('scroll', syncAppHeight);
  window.removeEventListener('resize', syncAppHeight);
  if (appHeightRaf) {
    cancelAnimationFrame(appHeightRaf);
    appHeightRaf = 0;
  }
  document.documentElement.style.removeProperty('--app-height');
  document.documentElement.style.removeProperty('--app-top');
  document.removeEventListener('keydown', onGlobalKeydown, true);
  if (offAuthRequired !== null) {
    offAuthRequired();
    offAuthRequired = null;
  }
});

function onGlobalKeydown(e: KeyboardEvent): void {
  // Cmd/Ctrl+B — toggle the sidebar (matches VS Code's default binding).
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'b') {
    e.preventDefault();
    toggleSidebarCollapse();
    return;
  }
  // Cmd/Ctrl+Shift+E — collapse/expand the whole left sidebar panel
  // (VS Code's Explorer toggle key, mapped to the panel rail).
  if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === 'e') {
    e.preventDefault();
    toggleSidebarCollapse();
    return;
  }
  // Cmd/Ctrl+, — open/close the settings overlay (VS Code's settings key).
  if ((e.metaKey || e.ctrlKey) && e.key === ',') {
    e.preventDefault();
    if (isMobile.value) showMobileSettings.value = !showMobileSettings.value;
    else showSettings.value = !showSettings.value;
    return;
  }
  if (e.key !== 'Escape') return;
  // A modal dialog open on top of the side panel owns Escape — leave the event
  // alone so the dialog can close itself instead of the panel behind it.
  if (anyOverlayOpen.value) return;
  // A focused xterm surface owns Escape: the key must reach the shell as the
  // ESC byte (leave insert mode in vim, quit less, …), not collapse the panel
  // — the same rule VS Code's integrated terminal follows. Scoped to the
  // xterm host so the toolbar (fit/new/kill/X) keeps Escape-to-dismiss. The
  // panel is dismissed via the header toggle or its own toolbar instead.
  if (
    detailTarget.value === 'terminal' &&
    e.target instanceof Element &&
    e.target.closest('.terminal-host') !== null
  ) {
    return;
  }
  if (closeOpenSidePanel()) {
    e.stopPropagation();
    e.preventDefault();
  }
}

// ---------------------------------------------------------------------------
// Unified right-side detail layer. Only one detail is open at a time. The
// shared `detailTarget` ref lives here so the file-preview and detail-panel
// composables can both claim the single right-side slot.
// ---------------------------------------------------------------------------
const detailTarget = ref<DetailTarget | null>(null);

// True for one frame while the active session changes: suppresses the right
// panel's width transition so a restored panel snaps to its width instead of
// animating open from zero.
const panelSwitching = ref(false);
watch(client.activeSessionId, () => {
  panelSwitching.value = true;
  void nextTick(() => {
    panelSwitching.value = false;
  });
});

// Session-conflict composer refill (session-consistency batch 2, US C2.1/
// C2.3): a send the fence rejected left its text in the client's signal —
// restore it into the input box so the user never loses the message (it was
// never written to disk; this client held the only copy). For the ACTIVE
// session the composer is loaded imperatively (focus + caret at end); for a
// background session the per-session draft is persisted instead, so the
// text is there when the user switches back.
watch(client.composerRefill, (refill) => {
  if (refill === null) return;
  const isActive = refill.sessionId === client.activeSessionId.value;
  if (isActive) {
    const loaded = conversationPaneRef.value?.loadComposerForEdit(refill.text);
    if (loaded === false) {
      // The composer is momentarily hidden (a pending dock card) — persist
      // the draft so the text survives until it can be typed back.
      safeSetString(draftStorageKey(refill.sessionId), refill.text);
    }
  } else {
    safeSetString(draftStorageKey(refill.sessionId), refill.text);
  }
  // Consume the signal — the text now lives in the composer / draft.
  client.clearComposerRefill();
});

const {
  previewTarget,
  previewFile,
  previewLoading,
  previewError,
  previewDownloadUrl,
  previewExternalActions,
  openFilePreview,
  openFilePreviewWithData,
  openMediaPreview,
  closeFilePreview,
  openPreviewInEditor,
  revealPreviewFile,
} = useFilePreview({ client, detailTarget });

// True while the right-side slot is actually occupied, so the sidebar reserves
// room for it and the conversation can never be squeezed. Keyed off detailTarget
// (the real occupant) rather than previewTarget, which can stay set after the
// panel is hidden.
const previewOpen = computed(() => detailTarget.value !== null);

// ---------------------------------------------------------------------------
// File preview routing: when the caller already has the content (Write tool),
// inject it directly; otherwise fall through to the server fs:read path.
// ---------------------------------------------------------------------------
const EXT_LANG_MAP: Record<string, string> = {
  ts: 'typescript',
  tsx: 'typescript',
  js: 'javascript',
  jsx: 'javascript',
  vue: 'vue',
  py: 'python',
  go: 'go',
  rs: 'rust',
  java: 'java',
  kt: 'kotlin',
  rb: 'ruby',
  php: 'php',
  swift: 'swift',
  c: 'c',
  h: 'c',
  cpp: 'cpp',
  hpp: 'cpp',
  cc: 'cpp',
  cs: 'csharp',
  scss: 'scss',
  css: 'css',
  html: 'html',
  htm: 'html',
  json: 'json',
  yaml: 'yaml',
  yml: 'yaml',
  toml: 'toml',
  xml: 'xml',
  sh: 'bash',
  bash: 'bash',
  md: 'markdown',
  sql: 'sql',
  dockerfile: 'dockerfile',
};

const EXT_MIME_MAP: Record<string, string> = {
  md: 'text/markdown',
  json: 'application/json',
  html: 'text/html',
  htm: 'text/html',
  csv: 'text/csv',
  pdf: 'application/pdf',
};

function guessLanguageFromPath(path: string): string {
  const base = path.split('/').pop() ?? '';
  const lower = base.toLowerCase();
  if (lower === 'dockerfile') return 'dockerfile';
  const ext = lower.split('.').pop() ?? '';
  return EXT_LANG_MAP[ext] ?? '';
}

function guessMimeFromPath(path: string): string {
  const ext = (path.split('.').pop() ?? '').toLowerCase();
  return EXT_MIME_MAP[ext] ?? 'text/plain';
}

function handleOpenFile(target: FilePreviewRequest): void {
  if (target.content !== undefined) {
    const content = target.content;
    const fileData: FileData = {
      path: target.path,
      content,
      encoding: 'utf-8',
      mime: guessMimeFromPath(target.path),
      languageId: guessLanguageFromPath(target.path),
      isBinary: false,
      size: new Blob([content]).size,
      lineCount: content.split('\n').length,
    };
    openFilePreviewWithData(target, fileData);
  } else {
    void openFilePreview(target);
  }
}

// ---------------------------------------------------------------------------
// Layout: resizable session column. ResizeHandle owns the column width (with
// localStorage persistence); we mirror it here to drive the App grid.
// ---------------------------------------------------------------------------
const {
  SIDEBAR_WIDTH_KEY,
  SIDEBAR_DEFAULT,
  SIDEBAR_MIN,
  sidebarMax,
  sessionColWidth,
  sidebarCollapsed,
  sideWidth,
  loadSidebarCollapsed,
  toggleSidebarCollapse,
} = useSidebarLayout({ previewOpen });

// ---------------------------------------------------------------------------
// Unified right-side detail layer (thinking / compaction / agent / diff / side
// chat) plus the preview-panel width. Only one detail is open at a time.
// ---------------------------------------------------------------------------
const {
  PREVIEW_WIDTH_KEY,
  PREVIEW_MIN,
  previewDefaultWidth,
  previewMax,
  previewWidth,
  previewPanelWidth,
  thinkingPanelText,
  thinkingVisible,
  openThinkingPanel,
  closeThinkingPanel,
  compactionPanelText,
  compactionPanelVisible,
  openCompactionPanel,
  closeCompactionPanel,
  toolDiffTarget,
  openToolDiff,
  closeToolDiff,
  detailDiffMode,
  detailDiffPath,
  openDiffDetail,
  closeDiffDetail,
  selectDiffFile,
  openTerminalPanel,
  closeTerminalPanel,
  btwVisible,
  openSideChatTab,
  closeSideChat,
  sidePanelVisible,
  panelDragging,
  closeOpenSidePanel,
} = useDetailPanel({ client, sideWidth, detailTarget, closeFilePreview });

// Reference to ConversationPane so we can imperatively switch tabs
const conversationPaneRef = ref<InstanceType<typeof ConversationPane> | null>(null);

// Dialog visibility refs
const showModelPicker = ref(false);
const showAddWorkspace = ref(false);
const showStatusPanel = ref(false);
const showSettings = ref(false);
/** Settings opened from the setup-gate page (outside `.app`, where the login
 *  dialog used to mount). */
const gateSettingsOpen = ref(false);
/** Once the daemon reports ready and the setup gate lifts, drop the gate-mode
 *  Settings overlay too (mirrors the old login-success close) so the in-app
 *  instance is the only one left. */
watch(showSetupGate, (show) => {
  if (!show) gateSettingsOpen.value = false;
});
/** Initial tab when Settings opens (set by openProviders → 'models',
 *  /cron → 'scheduledTasks'). */
const initialSettingsTab = ref<
  | 'general'
  | 'models'
  | 'agent'
  | 'skills'
  | 'scheduledTasks'
  | 'tasks'
  | 'profiles'
  | 'mcp'
  | 'account'
  | 'advanced'
  | 'archived'
>('general');


type SubmitPayload = {
  text: string;
  attachments: PromptAttachment[];
  /** E9 structured file references (v3; collected from the composer's
   *  fileMention chips — empty/absent when none or on v2). */
  references?: PromptReference[];
};
const pendingWorkspaceSubmit = ref<SubmitPayload | null>(null);
// Inline error shown inside the add-workspace picker after the daemon rejects
// a path. Kept separate from the global toast so the feedback is visible above
// the picker's backdrop and persists until the user retries or closes.
const addWorkspaceError = ref<string | null>(null);

// Any of these modal/overlay layers, when open, owns Escape. The global
// capture-phase handler must NOT close a background side panel out from under an
// open dialog — otherwise Escape dismisses the panel behind the dialog and the
// dialog's own Escape handler never fires. New top-level dialogs go here too.
const anyOverlayOpen = computed<boolean>(
  () =>
    openDialogCount.value > 0 ||
    showModelPicker.value ||
    showAddWorkspace.value ||
    showStatusPanel.value ||
    showSettings.value ||
    gateSettingsOpen.value ||
    showOnboarding.value ||
    showMobileSwitcher.value ||
    showMobileSettings.value,
);

// Loading state for model fetches
const modelsLoading = ref(false);
const modelsUnavailable = ref(false);
const agentProfiles = ref<AppAgentProfile[]>([]);
const agentProfilesLoading = ref(false);
const skippedAgentFiles = ref<AppAgentSkippedFile[]>([]);
const configSaving = ref(false);

async function openModelPicker(): Promise<void> {
  modelsUnavailable.value = false;
  showModelPicker.value = true;
  // The picker's data source is the local cache (boot already ran
  // loadModels); the loading state reflects ONLY that local load — never
  // the network refresh below (#183: a dead network used to keep the
  // picker spinning for the full refresh timeout with the cached list
  // sitting ready underneath).
  if (client.models.value.length === 0) {
    modelsLoading.value = true;
    try {
      // The local load's own outcome (not the cached list's emptiness):
      // unavailable is exactly "the load failed AND nothing is cached"
      // — a healthy load answering an honestly-empty list is not a
      // failure state (the background refresh never sets this).
      const localLoadSucceeded = await client.loadModels();
      modelsUnavailable.value = modelPickerUnavailable(
        !localLoadSucceeded,
        client.models.value.length,
      );
    } finally {
      modelsLoading.value = false;
    }
  }
  // Full refresh (every refreshable provider, not just OAuth) in the
  // background so the list reflects the live catalog — a success silently
  // folds the refreshed rows in on the composable's own loadModels, a
  // failure surfaces through useModelProviderState's pushOperationFailure
  // (#185: the old `.catch(() => {})` here swallowed exactly that
  // visibility). Nothing here blocks or closes the picker.
  void client.refreshAllProviders();
}

async function handleSelectModel(modelId: string): Promise<void> {
  showModelPicker.value = false;
  // Same semantics as the composer dropdown rows: the overlay is just the
  // "more models" continuation of the same flow, so it must also bump the
  // global default (see handleComposerSelectModel).
  await handleComposerSelectModel(modelId);
}

async function handleComposerSelectModel(modelId: string): Promise<void> {
  // Primary action: switch the active session's model via POST /sessions/{id}/profile
  // (same as the model picker overlay). Awaited so the model pill reflects the
  // result and failures surface. In the onboarding draft this just stores the
  // pick for the first session.
  const switched = await client.setModel(modelId);

  // Side effect: also bump the daemon-wide default model via POST /config so
  // new sessions inherit the choice. Fire-and-forget — it must not block the UI
  // or mask the session switch. Only after a confirmed switch (a stale/invalid
  // alias must not become the global default), and skip when it already
  // matches the default.
  if (switched && modelId !== client.defaultModel.value) {
    void client.updateConfig({ defaultModel: modelId });
  }
}

// -------------------------------------------------------------------------
// Agent profiles — loaded when settings opens
// -------------------------------------------------------------------------

async function loadAgentProfiles(): Promise<void> {
  agentProfilesLoading.value = true;
  try {
    const result = await getMirriWebApi().listAgents();
    agentProfiles.value = result.profiles;
    skippedAgentFiles.value = result.skippedAgentFiles;
  } catch {
    agentProfiles.value = [];
    skippedAgentFiles.value = [];
  } finally {
    agentProfilesLoading.value = false;
  }
}

/** Apply a polled list refresh without toggling the loading state (silent). */
function handleRefreshAgentProfiles(result: AppAgentProfileList): void {
  agentProfiles.value = result.profiles;
  skippedAgentFiles.value = result.skippedAgentFiles;
}

async function refreshAgentProfiles(): Promise<void> {
  const result = await getMirriWebApi().listAgents();
  agentProfiles.value = result.profiles;
  skippedAgentFiles.value = result.skippedAgentFiles;
}

async function handleCreateAgent(input: AppAgentProfileInput): Promise<void> {
  try {
    await getMirriWebApi().createAgent(input);
    await refreshAgentProfiles();
  } catch (e) {
    client.pushOperationFailure('createAgent', e);
  }
}

async function handleUpdateAgent(name: string, data: AppAgentProfileUpdate): Promise<void> {
  try {
    await getMirriWebApi().updateAgent(name, data);
    await refreshAgentProfiles();
  } catch (e) {
    client.pushOperationFailure('updateAgent', e);
  }
}

async function handleDeleteAgent(name: string): Promise<void> {
  try {
    await getMirriWebApi().deleteAgent(name);
    await refreshAgentProfiles();
  } catch (e) {
    client.pushOperationFailure('deleteAgent', e);
  }
}

async function handleEnableAgent(name: string): Promise<void> {
  try {
    await getMirriWebApi().enableAgent(name);
    await refreshAgentProfiles();
  } catch (e) {
    client.pushOperationFailure('enableAgent', e);
  }
}

async function handleDisableAgent(name: string): Promise<void> {
  try {
    await getMirriWebApi().disableAgent(name);
    await refreshAgentProfiles();
  } catch (e) {
    client.pushOperationFailure('disableAgent', e);
  }
}

async function handleResetAgent(name: string): Promise<void> {
  try {
    await getMirriWebApi().resetAgent(name);
    await refreshAgentProfiles();
  } catch (e) {
    client.pushOperationFailure('resetAgent', e);
  }
}

async function handleUpdateConfig(patch: Partial<AppConfig>): Promise<void> {
  configSaving.value = true;
  try {
    const saved = await client.updateConfig(patch);
    if (saved) {
      await client.checkAuth();
    }
  } finally {
    configSaving.value = false;
  }
}

// Edit + resend the last user message: undo the latest exchange on the daemon,
// then drop that message's text back into the composer for editing.
async function handleEditMessage(payload: {
  text: string;
  attachments?: TurnAttachment[];
}): Promise<void> {
  await client.undo(1);
  await nextTick();
  conversationPaneRef.value?.loadComposerForEdit(payload.text, payload.attachments);
}

// Handler for slash commands emitted by Composer (via ConversationPane)
function handleCommand(cmd: string): void {
  // `/compact <text>` carries an optional free-text instruction steering what
  // the summary should focus on (TUI parity).
  if (cmd === '/compact' || cmd.startsWith('/compact ')) {
    client.compact(cmd.slice('/compact'.length).trim() || undefined);
    return;
  }
  // `/swarm` toggles swarm mode; `/swarm on|off` sets it; `/swarm <task>` enables
  // swarm and runs the task right away (TUI parity). EVERY enable path goes
  // through the manual-permission confirmation (B10 D-25 统一语义).
  if (cmd === '/swarm' || cmd.startsWith('/swarm ')) {
    const parsed = parseSwarmCommand(cmd.slice('/swarm'.length));
    if (parsed.kind === 'on') void client.enableSwarmMode();
    else if (parsed.kind === 'off') void client.setSwarmMode(false);
    else if (parsed.kind === 'task') void client.runSwarmTask(parsed.task);
    else void client.toggleSwarmMode();
    return;
  }
  // `/goal <objective>` creates a goal (and submits it); `/goal pause|resume|cancel`
  // controls the active one; bare `/goal` toggles goal mode for the next message.
  if (cmd === '/goal' || cmd.startsWith('/goal ')) {
    const arg = cmd.slice('/goal'.length).trim();
    if (arg === 'pause' || arg === 'resume' || arg === 'cancel') client.controlGoal(arg);
    else if (arg) void client.createGoal(arg);
    else client.toggleGoalMode();
    return;
  }
  // `/btw <question>` opens (creating if needed) the side chat and asks it; bare
  // `/btw` toggles the side-chat tab for the active session.
  if (cmd === '/btw' || cmd.startsWith('/btw ')) {
    const arg = cmd.slice('/btw'.length).trim();
    if (!arg && client.sideChatVisible.value) {
      // Use the detail-layer close so detailTarget is cleared too; the bare
      // client.closeSideChat() only hides the panel and leaves detailTarget set.
      closeSideChat();
    } else {
      void openSideChatTab(arg || undefined);
    }
    return;
  }
  switch (cmd) {
    // `/new` and `/clear` are aliases: both open the onboarding composer. The
    // session is only created when the user sends the first message.
    case '/new':
    case '/clear':
      handleCreateSession();
      break;
    case '/fork':
      // Same gate as the header menu's fork entry (SDR-003): a compressed
      // session must be restored from the archive before it can be forked.
      if (client.activeSessionCompressed.value) {
        client.pushOperationFailure('fork', new Error(t('header.forkDisabledCompressed')), {
          message: t('header.forkDisabledCompressed'),
        });
        break;
      }
      void client.forkSession();
      break;
    case '/undo':
      void client.undo();
      break;
    case '/plan':
      client.togglePlanMode();
      break;
    case '/auto':
      client.setPermission('auto');
      break;
    case '/yolo':
      client.setPermission('yolo');
      break;
    case '/thinking':
      // No popover anchor from a slash command — step to the next level.
      client.setThinking(nextThinkingLevel(client.thinking.value));
      break;
    case '/status':
      showStatusPanel.value = true;
      break;
    case '/cron':
      // Open the settings overlay directly on the scheduled-task page
      // (the openProviders → 'models' posture).
      initialSettingsTab.value = 'scheduledTasks';
      showSettings.value = true;
      break;
    case '/tasks':
      // Open the settings overlay directly on the workspace task overview
      // (same posture as /cron). The overview rides the v3 rust engine's
      // task.listWorkspace — on the v1/v2 REST backends SettingsView clamps
      // the hidden tab back to 'general' (the tab button stays hidden).
      initialSettingsTab.value = 'tasks';
      showSettings.value = true;
      break;
    default: {
      // Not a built-in command → treat it as a session skill activation
      // (the user picked `/skill:<skill>` from the menu, or typed
      // `/<skill> args`). Strip the `skill:` display prefix — the REST API
      // takes the bare skill name. The daemon answers an unknown name with
      // skill.not_found, surfaced as a warning, so a stray slash is harmless.
      // With no active session, create one first (same path as the first
      // prompt) so the activation isn't silently dropped on the new-session
      // screen.
      const space = cmd.indexOf(' ');
      const name = stripSkillPrefix((space === -1 ? cmd : cmd.slice(0, space)).slice(1));
      const args = space === -1 ? undefined : cmd.slice(space + 1).trim() || undefined;
      if (!name) break;
      if (!client.activeSessionId.value && client.activeWorkspaceId.value) {
        void client.startSessionAndActivateSkill(client.activeWorkspaceId.value, name, args);
      } else {
        void client.activateSkill(name, args);
      }
      break;
    }
  }
}

function handleUnqueue(index: number): void {
  client.unqueue(index);
}

// Editing a queued message: the Composer already loaded the text into its
// textarea; here we just remove it from the queue so it isn't sent twice.
function handleEditQueued(index: number): void {
  client.unqueue(index);
}

function handleReorderQueue(payload: { from: number; to: number }): void {
  client.reorderQueue(payload.from, payload.to);
}

async function handleSubmit(payload: SubmitPayload): Promise<void> {
  const wsId = client.activeWorkspaceId.value;
  if (!client.activeSessionId.value && wsId) {
    await client.startSessionAndSendPrompt(wsId, payload.text, payload.attachments, payload.references);
    return;
  }
  if (!client.activeSessionId.value && !wsId) {
    pendingWorkspaceSubmit.value = payload;
    showAddWorkspace.value = true;
    return;
  }
  const outcome = await client.sendPrompt(payload.text, payload.attachments, payload.references);
  // E9 reference gate: the send was blocked with the stale-reference list —
  // the composer was already cleared, so refill it and open the removal
  // dialog inside the composer (the re-submit keeps the plain-text @path
  // spellings and drops the structured references).
  if (!outcome.ok && outcome.error?.code === 'invalid_file_references') {
    conversationPaneRef.value?.showStaleFileReferenceDialog(outcome.error.references, payload);
  }
}

async function handleAddWorkspace(root: string): Promise<void> {
  addWorkspaceError.value = null;
  const added = await client.addWorkspaceByPath(root);
  // Keep the picker open (and the pending submission intact) when the daemon
  // rejects the path so the user can retry with a valid one. The error is shown
  // inline in the picker. Closing via Escape goes through handleCloseAddWorkspace,
  // which drops the pending prompt.
  if (!added) {
    addWorkspaceError.value = t('workspace.addFailed');
    return;
  }
  showAddWorkspace.value = false;
  const pending = pendingWorkspaceSubmit.value;
  pendingWorkspaceSubmit.value = null;
  const wsId = client.activeWorkspaceId.value;
  if (pending && wsId) {
    await client.startSessionAndSendPrompt(wsId, pending.text, pending.attachments);
  }
}

function handleCloseAddWorkspace(): void {
  pendingWorkspaceSubmit.value = null;
  addWorkspaceError.value = null;
  showAddWorkspace.value = false;
}

function focusComposerAfterDraft(): void {
  void nextTick(() => {
    conversationPaneRef.value?.focusComposer();
  });
}

/** Every "open the subagent" entry funnels here: the delegation card (it already
 *  holds the batch key — the spawning tool call id), the dock's batch header and
 *  member rows, and a member name in a card's expanded state (both hold a TASK
 *  id). Resolve a task id to its batch here rather than at each call site, so no
 *  entry can silently do nothing. A member with no parent tool call belongs to
 *  the synthetic unclassified surface (ADR-013 ④) — it has a home, so the entry
 *  still works.
 *
 *  A batch key with no candidate behind it (the delegation's task is gone: a
 *  foreground subagent after a refresh) has nothing to show, so the request is
 *  dropped rather than faked — the same silence the old member panel had when it
 *  could not find the task. `memberId` comes from a member row: focus it first. */
function handleOpenSurface(keyOrTaskId: string, memberId?: string): void {
  const pane = conversationPaneRef.value;
  const batchKey = pane
    ? resolveSurfaceKey(keyOrTaskId, client.activeAppTasks.value, pane.hasSurface)
    : undefined;
  if (batchKey === undefined || !pane) return;
  // A dock row names a member; a card header does not. Only override when the
  // caller actually named one.
  const focusMember = memberId ?? (batchKey === keyOrTaskId ? undefined : keyOrTaskId);
  if (focusMember !== undefined) pane.selectSurfaceMember(batchKey, focusMember);
  // Open, not activate (ADR-015 ①): the target may be a batch the user closed,
  // and opening is what brings it back. Activating alone would only move focus
  // to a surface that is not there.
  pane.openSurface(batchKey);
}

// Primary "+ New": enter the draft state in the current workspace so the
// right pane shows the onboarding composer. The session is only created when
// the user sends the first message.
function handleCreateSession(): void {
  const wsId = client.activeWorkspaceId.value;
  if (wsId) {
    client.openWorkspaceDraft(wsId);
  } else {
    client.clearActiveSession();
  }
  focusComposerAfterDraft();
}

// Workspace-level "+ New" (sidebar group or mobile switcher): enter the draft
// state in the chosen workspace. No backend session is created until the user
// actually sends a message.
function handleCreateSessionInWorkspace(workspaceId: string): void {
  client.openWorkspaceDraft(workspaceId);
  focusComposerAfterDraft();
}

// Chat header: open a GitHub PR in a new tab.
function openPr(url: string): void {
  if (url) window.open(url, '_blank', 'noopener');
}
</script>

<template>
  <div class="app-shell">
    <ServerAuthDialog v-if="showServerAuth" />
    <section v-if="showSetupGate" class="auth-page">
      <div class="auth-page-inner">
        <svg
          ref="authLogoRef"
          class="auth-page-logo ch-logo"
          viewBox="0 0 32 22"
          fill="none"
          xmlns="http://www.w3.org/2000/svg"
          role="img"
          aria-label="Mirri Code"
          @mousedown.prevent
          @click="blinkAuthLogo"
        >
          <defs>
            <mask id="authMirriEyes" maskUnits="userSpaceOnUse">
              <rect x="0" y="0" width="32" height="22" fill="#fff" />
              <g class="ch-eyes" fill="#000">
                <rect class="ch-eye" x="11.8" y="7" width="2.8" height="8" rx="1.4" />
                <rect class="ch-eye" x="17.4" y="7" width="2.8" height="8" rx="1.4" />
              </g>
            </mask>
          </defs>
          <rect
            x="1"
            y="1"
            width="30"
            height="20"
            rx="6"
            fill="var(--logo)"
            mask="url(#authMirriEyes)"
          />
        </svg>
        <div class="auth-page-copy">
          <h1>{{ t('app.setupPageTitle') }}</h1>
          <p>{{ t('app.setupPageMessage') }}</p>
        </div>
        <Button class="auth-page-btn" variant="primary" @click="gateSettingsOpen = true">
          <Icon name="settings" size="md" />
          <span>{{ t('app.setupPageButton') }}</span>
        </Button>
      </div>
    </section>
    <div
      v-else
      class="app"
      :class="{
        mobile: isMobile,
        'sidebar-collapsed': sidebarCollapsed && !isMobile,
        'macos-desktop': isMacosDesktop,
      }"
      :style="{ '--side-w': sideWidth + 'px', '--preview-w': previewPanelWidth + 'px' }"
    >
      <!-- Desktop navigation: resizable session column. The sidebar and chat column each have their own 48px title bar at the
         same height (Sidebar.vue `.ch` and ChatHeader.vue). On macOS, traffic-
         light padding shifts to whichever header is leftmost. -->
      <template v-if="!isMobile">
        <Sidebar
          v-show="!sidebarCollapsed"
          :col-width="sideWidth"
          :active-workspace="client.visibleWorkspace.value"
          :active-workspace-id="client.activeWorkspaceId.value"
          :sessions="client.sessionsForView.value"
          :groups="client.workspaceGroups.value"
          :pinned-sessions="client.pinnedSessions.value"
          :active-id="client.activeSessionId.value"
          :attention-by-session="client.attentionBySession.value"
          :pending-by-session="client.pendingBySession.value"
          :unread-by-session="client.unreadBySession.value"
          :workspace-sort-mode="client.workspaceSortMode.value"
          :refreshing-ids="client.refreshingWorkspaceIds.value"
          :interrupted-count-by-workspace="interruptedCountByWorkspace"
          :backend="client.backend.value"
          @select="client.selectSession($event)"
          @create="handleCreateSession"
          @create-in-workspace="handleCreateSessionInWorkspace($event)"
          @select-workspace="client.openWorkspace($event)"
          @add-workspace="showAddWorkspace = true"
          @rename="(id, title) => client.renameSession(id, title)"
          @archive="(id) => client.archiveSession(id)"
          @pin="(id: string, color?: 'red' | 'orange' | 'yellow' | 'green' | 'blue' | 'purple' | 'gray') => client.pinSession(id, color)"
          @unpin="(id: string) => client.unpinSession(id)"
          @delete-workspace="(id, mode) => client.deleteWorkspace(id, mode)"
          @reorder-workspaces="client.reorderWorkspaces($event)"
          @set-workspace-sort-mode="client.setWorkspaceSortMode($event)"
          @load-more-sessions="(id) => void client.loadMoreSessions(id)"
          @load-all-sessions="void client.loadAllSessions()"
          @refresh-workspace="(id) => void client.refreshWorkspaceSessions(id)"
          @open-settings="showSettings = true"
          @open-tasks="
            () => {
              initialSettingsTab = 'tasks';
              showSettings = true;
            }
          "
          @collapse="toggleSidebarCollapse"
        />
        <ResizeHandle
          v-show="!sidebarCollapsed"
          :storage-key="SIDEBAR_WIDTH_KEY"
          :default-width="SIDEBAR_DEFAULT"
          :min="SIDEBAR_MIN"
          :max="sidebarMax"
          @update:width="sessionColWidth = $event"
        />
      </template>

      <!-- Mobile navigation: slim top bar (switcher + settings sheets). -->
      <MobileTopBar
        v-else
        :workspace="client.visibleWorkspace.value"
        :session-title="activeSessionTitle"
        :running="running"
        :branch="client.status.value.branch"
        :session-count="activeWorkspaceSessionCount"
        :terminal-available="!!client.activeSessionId.value"
        @open-switcher="showMobileSwitcher = true"
        @open-terminal="openTerminalPanel()"
        @open-settings="showMobileSettings = true"
      />

      <ConversationPane
        ref="conversationPaneRef"
        :mobile="isMobile"
        :turns="client.turns.value"
        :session-id="client.activeSessionId.value"
        :approvals="client.pendingApprovals.value"
        :changes="client.changes.value"
        :git-info="client.gitInfo.value"
        :tasks="client.tasks.value"
        :app-tasks="client.activeAppTasks.value"
        :todos="client.todos.value"
        :goal="client.goal.value"
        :activation-badges="client.activationBadges.value"
        :status="client.status.value"
        :thinking="client.thinking.value"
        :plan-mode="client.planMode.value"
        :swarm-mode="client.swarmMode.value"
        :collaboration-mode="client.collaborationMode.value"
        :collaboration-supported="client.collaborationSupported.value"
        :goal-mode="client.goalMode.value"
        :models="client.models.value"
        :config-models="client.config.value?.models"
        :providers="client.providers.value"
        :starred-ids="client.starredModelIds.value"
        :skills="client.skills.value"
        :questions="client.questions.value"
        :pending-question-actions="client.pendingQuestionActions"
        :pending-approval-actions="client.pendingApprovalActions"
        :turn-active="client.turnActive.value"
        :turn-started-at="client.turnStartAt.value"
        :running="running"
        :queued="client.queued.value"
        :search-files="client.searchFiles"
        :supports-file-references="client.supportsFileReferences()"
        :upload-image="client.uploadImage"
        :working="client.working.value"
        :starting="client.isStartingFirstPrompt.value"
        :fast-moon="client.fastMoon.value"
        :file-reload-key="client.activeSessionId.value"
        :session-loading="client.sessionLoading.value"
        :compaction="client.compaction.value"
        :has-more-messages="client.hasMoreMessages.value"
        :loading-more="client.loadingMoreMessages.value"
        :loading-more-error="client.loadMoreMessagesError.value"
        :load-older-messages="client.loadOlderMessages"
        :turn-usage="client.turnUsage"
        :session-usage="client.sessionUsage.value"
        :turn-failure="turnFailureWarnings"
        @dismiss-turn-failure="handleDismissTurnFailure"
        :workspace-name="client.visibleWorkspace.value?.name"
        :workspace-root="client.visibleWorkspace.value?.root ?? client.status.value.cwd"
        :git-diff-stats="client.gitDiffStats.value"
        :workspaces="client.workspacesView.value"
        :active-workspace-id="client.activeWorkspaceId.value"
        :session-title="activeSessionTitle"
        :pr="client.activePullRequest.value"
        :conversation-toc="client.conversationToc.value"
        :sidebar-collapsed="sidebarCollapsed && !isMobile"
        :session-dir="client.activeSessionDir.value"
        :session-compressed="client.activeSessionCompressed.value"
        :open-in-apps="client.detectedOpenInApps.value"
        :open-in-last-target="client.openInLastTarget.value"
        @show-sidebar="toggleSidebarCollapse"
        @new-chat="handleCreateSession"
        @open-in-app="(appId: string) => client.openInApp(appId)"
        @open-changes="openDiffDetail()"
        @open-terminal="openTerminalPanel()"
        @select-workspace="handleCreateSessionInWorkspace($event)"
        @add-workspace="showAddWorkspace = true"
        @open-pr="openPr"
        @submit="handleSubmit($event)"
        @steer="client.steerPrompt($event.text, $event.attachments)"
        @approval="(approvalId, response) => client.respondApproval(approvalId, response)"
        @cancel-task="client.cancelTask($event)"
        @stop-member="client.cancelTask($event)"
        @answer="(questionId, response) => client.respondQuestion(questionId, response)"
        @dismiss="(questionId) => client.dismissQuestion(questionId)"
        @command="handleCommand"
        @interrupt="client.abortCurrentPrompt()"
        @unqueue="handleUnqueue"
        @edit-queued="handleEditQueued"
        @reorder-queue="handleReorderQueue"
        @set-permission="client.setPermission($event)"
        @set-thinking="client.setThinking($event)"
        @toggle-plan="client.togglePlanMode()"
        @toggle-swarm="client.toggleSwarmMode()"
        @toggle-collaboration="client.toggleCollaborationMode()"
        @toggle-goal="client.toggleGoalMode()"
        @create-goal="client.createGoal($event)"
        @control-goal="client.controlGoal($event)"
        @refresh-git-status="
          client.activeSessionId.value && client.loadGitStatus(client.activeSessionId.value)
        "
        @rename-session="(id, title) => client.renameSession(id, title)"
        @fork-session="(id) => client.forkSession(id)"
        @fork-session-at-turn="(id: string, turnId: number) => client.forkSession(id, { turnId })"
        @archive-session="(id) => client.archiveSession(id)"
        @pin-session="(id: string, color?: 'red' | 'orange' | 'yellow' | 'green' | 'blue' | 'purple' | 'gray') => client.pinSession(id, color)"
        @unpin-session="(id: string) => client.unpinSession(id)"
        @compact="client.compact()"
        @pick-model="openModelPicker()"
        @select-model="handleComposerSelectModel($event)"
        @open-file="handleOpenFile($event)"
        @open-media="openMediaPreview($event)"
        @open-thinking="openThinkingPanel($event)"
        @open-compaction="openCompactionPanel($event)"
        @open-surface="handleOpenSurface"
        @open-tool-diff="openToolDiff($event)"
        @detach="detachToolCall($event)"
        @edit-message="handleEditMessage"
      />

      <ResizeHandle
        v-if="sidePanelVisible && !isMobile"
        :storage-key="PREVIEW_WIDTH_KEY"
        :default-width="previewDefaultWidth"
        :min="PREVIEW_MIN"
        :max="previewMax"
        reverse
        :aria-label="t('layout.resizePreviewAria')"
        @update:width="previewWidth = $event"
        @update:dragging="panelDragging = $event"
      />

      <!-- Desktop: the aside is a PERMANENT grid column whose width transitions
         0 ↔ var(--preview-w) — opening genuinely squeezes the chat column over
         (one animation, no slide-over hacks). Mobile mounts only when open
         (full-screen overlay). Content stays v-if'd, so a closed panel is a
         zero-width empty shell. -->
      <aside
        v-if="!isMobile || sidePanelVisible"
        class="global-preview"
        :class="{
          open: sidePanelVisible,
          mobile: isMobile,
          'no-anim': panelDragging || panelSwitching,
        }"
        role="complementary"
        :aria-label="t('layout.detailPanelAria')"
        :aria-hidden="!sidePanelVisible"
      >
        <ThinkingPanel
          v-if="detailTarget === 'thinking' && thinkingVisible"
          :text="thinkingPanelText ?? ''"
          @close="closeThinkingPanel"
        />
        <ThinkingPanel
          v-else-if="detailTarget === 'compaction' && compactionPanelVisible"
          :text="compactionPanelText ?? ''"
          :subtitle="t('conversation.summaryTitle')"
          @close="closeCompactionPanel"
        />
        <SideChatPanel
          v-else-if="detailTarget === 'btw' && btwVisible"
          :turns="client.sideChatTurns.value"
          :running="client.sideChatRunning.value"
          :sending="client.sideChatSending.value"
          @send="client.sendSideChatPrompt($event)"
          @close="closeSideChat"
        />
        <DiffView
          v-else-if="detailTarget === 'diff'"
          :mode="detailDiffMode"
          :changes="client.changes.value"
          :git-info="client.gitInfo.value"
          :file-diff="client.fileDiff.value"
          :selected-diff-path="client.selectedDiffPath.value"
          :file-diff-loading="client.fileDiffLoading.value"
          closable
          @open="selectDiffFile"
          @back="
            detailDiffMode = 'list';
            detailDiffPath = null;
            client.clearFileDiff();
          "
          @close="closeDiffDetail"
        />
        <ToolDiffPanel
          v-else-if="detailTarget === 'toolDiff' && toolDiffTarget"
          :target="toolDiffTarget"
          @close="closeToolDiff"
        />
        <Terminal
          v-else-if="detailTarget === 'terminal' && client.activeSessionId.value"
          :session-id="client.activeSessionId.value"
          @close="closeTerminalPanel"
        />
        <FilePreview
          v-else-if="detailTarget === 'file'"
          :file="previewFile"
          :loading="previewLoading"
          :error="previewError"
          :line="previewTarget?.line"
          :download-url="previewDownloadUrl"
          closable
          :external-actions="previewExternalActions"
          :open-file="handleOpenFile"
          @close="closeFilePreview"
          @open-external="openPreviewInEditor"
          @reveal="revealPreviewFile"
        />
      </aside>

      <!-- Model Picker overlay -->
      <ModelPicker
        v-if="showModelPicker"
        :models="client.models.value"
        :current="client.status.value.modelId"
        :starred-ids="client.starredModelIds.value"
        :loading="modelsLoading"
        :unavailable="modelsUnavailable"
        @select="handleSelectModel($event)"
        @toggle-star="client.toggleStarModel($event)"
        @close="showModelPicker = false"
      />

      <!-- Settings page (modal) -->
      <SettingsView
        v-if="showSettings"
        :initial-tab="initialSettingsTab"
        :color-scheme="client.colorScheme.value"
        :accent="client.accent.value"
        :ui-font-size="client.uiFontSize.value"
        :notify="client.notifyOnComplete.value"
        :notify-question="client.notifyOnQuestion.value"
        :notify-approval="client.notifyOnApproval.value"
        :notify-permission="client.notifyPermission.value"
        :sound="client.soundOnComplete.value"
        :conversation-toc="client.conversationToc.value"
        :config="client.config.value"
        :models="client.models.value"
        :config-saving="configSaving"
        :server-version="client.serverVersion.value"
        :backend="client.backend.value"
        :agent-profiles="agentProfiles"
        :agent-profiles-loading="agentProfilesLoading"
        :agent-skipped-files="skippedAgentFiles"
        @set-color-scheme="client.setColorScheme($event)"
        @set-accent="client.setAccent($event)"
        @set-ui-font-size="client.setUiFontSize($event)"
        @set-notify="client.setNotifyOnComplete($event)"
        @set-notify-question="client.setNotifyOnQuestion($event)"
        @set-notify-approval="client.setNotifyOnApproval($event)"
        @set-sound="client.setSoundOnComplete($event)"
        @set-conversation-toc="client.setConversationToc($event)"
        @update-config="handleUpdateConfig($event)"
        @open-onboarding="
          () => {
            showSettings = false;
            openOnboarding();
          }
        "
        @open-providers="
          () => {
            initialSettingsTab = 'models';
          }
        "
        @create-agent="handleCreateAgent($event)"
        @update-agent="handleUpdateAgent"
        @delete-agent="handleDeleteAgent($event)"
        @enable-agent="handleEnableAgent($event)"
        @disable-agent="handleDisableAgent($event)"
        @reset-agent="handleResetAgent"
        @refresh-agent="handleRefreshAgentProfiles"
        @open-run="openScheduledRun"
        @close="showSettings = false"
        @vue:mounted="loadAgentProfiles"
      />

      <!-- Status panel overlay (/status) — renders current client state, no daemon call -->
      <StatusPanel
        v-if="showStatusPanel"
        :status="client.status.value"
        :thinking="statusPanelThinking"
        :plan-mode="client.planMode.value"
        :swarm-mode="client.swarmMode.value"
        :collaboration-mode="client.collaborationMode.value"
        :collaboration-supported="client.collaborationSupported.value"
        :cost-usd="client.sessionCost.value"
        @close="showStatusPanel = false"
      />

      <!-- Add Workspace overlay (daemon folder browser + paste-path fallback) -->
      <AddWorkspaceDialog
        v-if="showAddWorkspace"
        :browse-fs="client.browseFs"
        :get-fs-home="client.getFsHome"
        :default-path="client.visibleWorkspace.value?.root ?? client.status.value.cwd"
        :error="addWorkspaceError"
        @add="handleAddWorkspace($event)"
        @close="handleCloseAddWorkspace"
      />

      <!-- Global connecting splash on first load (until the daemon round-trips) -->
      <Transition name="gload-fade">
        <GlobalLoading v-if="!client.initialized.value" :issue="client.connectIssue.value" />
      </Transition>

      <!-- First-run onboarding overlay (language + welcome greeting). Held back
         until the first load settled so it can't cover the connecting splash
         (it teleports to <body> and would float above the retry error). -->
      <Onboarding
        v-if="client.initialized.value && showOnboarding && !showSetupGate"
        @complete="completeOnboarding"
        @skip="completeOnboarding"
      />

      <!-- Floating warnings / agent errors (e.g. a 403 from the model provider).
         Turn-failure notices are routed to the chat dock's bottom bar. -->
      <WarningToasts
        :warnings="
          client.warnings.value.filter(
            (w) => !(typeof w === 'object' && w !== null && w.channel === 'turn-failure'),
          )
        "
        @dismiss="client.dismissWarning"
        @action="client.runNoticeAction"
      />

      <!-- Interrupted-task recovery notice (Epic C): non-modal, shown while
         the pulled list is non-empty and the user has not closed it for this
         frontend run (C.6 — close hides the card only; the badges stay). -->
      <RecoveryNoticeCard
        v-if="client.recoveryInterruptions.value.length > 0 && !client.recoveryNoticeDismissed.value"
        :interruptions="client.recoveryInterruptions.value"
        :now-tick="client.sessionTimeClockTick.value"
        @resume="(entry) => void resumeWithHintGate(entry.sessionId)"
        @dismiss="(entry) => client.dismissInterrupted(entry.sessionId)"
        @open-session="(entry) => void client.selectSession(entry.sessionId)"
        @resume-all="client.resumeAllInterrupted"
        @dismiss-all="client.dismissAllInterrupted"
        @close="client.recoveryNoticeDismissed.value = true"
      />

      <!-- KAP/daemon debug panel (opt-in, ?debug=1) -->
      <DebugPanel v-if="debugEnabled" />

      <!-- Global modal-confirmation host (driven by useConfirmDialog) -->
      <ConfirmDialogHost />

      <!-- Global three-choice workspace-delete host (driven by
         useDeleteWorkspaceChoice) -->
      <DeleteWorkspaceDialogHost />

      <!-- Global workspace-trust confirmation host (W8, driven by
         useWorkspaceTrustPrompt — the SDR-007 select-an-untrusted-workspace
         trigger) -->
      <TrustWorkspaceDialogHost />

      <!-- Mobile switcher bottom-sheet: workspace groups + sessions (mirrors the
         desktop sidebar) -->
      <MobileSwitcherSheet
        v-if="isMobile"
        v-model="showMobileSwitcher"
        :groups="client.workspaceGroups.value"
        :active-workspace-id="client.activeWorkspaceId.value"
        :active-id="client.activeSessionId.value"
        :attention-by-session="client.attentionBySession.value"
        :attention-by-workspace="client.attentionByWorkspace.value"
        @select="client.selectSession($event)"
        @create="handleCreateSession"
        @create-in-workspace="handleCreateSessionInWorkspace($event)"
        @add-workspace="showAddWorkspace = true"
        @rename="(id, title) => client.renameSession(id, title)"
        @archive="(id) => client.archiveSession(id)"
          @pin="(id: string, color?: 'red' | 'orange' | 'yellow' | 'green' | 'blue' | 'purple' | 'gray') => client.pinSession(id, color)"
          @unpin="(id: string) => client.unpinSession(id)"
        @delete-workspace="(id, mode) => client.deleteWorkspace(id, mode)"
        @load-more="(id) => void client.loadMoreSessions(id)"
      />

      <!-- Mobile settings bottom-sheet: session controls + app prefs -->
      <MobileSettingsSheet
        v-if="isMobile"
        v-model="showMobileSettings"
        :status="client.status.value"
        :thinking="client.thinking.value"
        :models="client.models.value"
        :plan-mode="client.planMode.value"
        :swarm-mode="client.swarmMode.value"
        :collaboration-mode="client.collaborationMode.value"
        :collaboration-supported="client.collaborationSupported.value"
        :color-scheme="client.colorScheme.value"
        :ui-font-size="client.uiFontSize.value"
        :conversation-toc="client.conversationToc.value"
        :server-version="client.serverVersion.value"
        @pick-model="openModelPicker()"
        @set-thinking="client.setThinking($event)"
        @toggle-plan="client.togglePlanMode()"
        @toggle-swarm="client.toggleSwarmMode()"
        @toggle-collaboration="client.toggleCollaborationMode()"
        @set-permission="client.setPermission($event)"
        @set-color-scheme="client.setColorScheme($event)"
        @set-ui-font-size="client.setUiFontSize($event)"
        @set-conversation-toc="client.setConversationToc($event)"
      />
    </div>
    <!-- Settings from the setup-gate page. Outside `.app` so the setup page can
         open it as an overlay. -->
    <SettingsView
      v-if="gateSettingsOpen"
      initial-tab="models"
      :color-scheme="client.colorScheme.value"
      :accent="client.accent.value"
      :ui-font-size="client.uiFontSize.value"
      :notify="client.notifyOnComplete.value"
      :notify-question="client.notifyOnQuestion.value"
      :notify-approval="client.notifyOnApproval.value"
      :notify-permission="client.notifyPermission.value"
      :sound="client.soundOnComplete.value"
      :conversation-toc="client.conversationToc.value"
      :config="client.config.value"
      :models="client.models.value"
      :config-saving="configSaving"
      :server-version="client.serverVersion.value"
      :backend="client.backend.value"
      :agent-profiles="agentProfiles"
      :agent-profiles-loading="agentProfilesLoading"
      :agent-skipped-files="skippedAgentFiles"
      @set-color-scheme="client.setColorScheme($event)"
      @set-accent="client.setAccent($event)"
      @set-ui-font-size="client.setUiFontSize($event)"
      @set-notify="client.setNotifyOnComplete($event)"
      @set-notify-question="client.setNotifyOnQuestion($event)"
      @set-notify-approval="client.setNotifyOnApproval($event)"
      @set-sound="client.setSoundOnComplete($event)"
      @set-conversation-toc="client.setConversationToc($event)"
      @update-config="handleUpdateConfig($event)"
      @open-onboarding="
        () => {
          gateSettingsOpen = false;
          openOnboarding();
        }
      "
      @open-providers="
        () => {
          initialSettingsTab = 'models';
        }
      "
      @create-agent="handleCreateAgent($event)"
      @update-agent="handleUpdateAgent"
      @delete-agent="handleDeleteAgent($event)"
      @enable-agent="handleEnableAgent($event)"
      @disable-agent="handleDisableAgent($event)"
      @reset-agent="handleResetAgent"
      @refresh-agent="handleRefreshAgentProfiles"
      @open-run="openScheduledRun"
      @close="gateSettingsOpen = false"
      @vue:mounted="loadAgentProfiles"
    />
  </div>
</template>

<style scoped>
/* Global connecting splash fade-out (only the leave matters; it mounts instantly). */
.gload-fade-leave-active {
  transition: opacity 0.28s ease;
}
.gload-fade-leave-to {
  opacity: 0;
}

.app-shell {
  /* Pinned to the visual viewport (see setAppHeight): --app-top tracks iOS's
     keyboard pan and --app-height shrinks with the keyboard, so the shell
     always covers exactly the visible area. Fixed positioning keeps it out of
     the document flow that iOS pans. */
  position: fixed;
  top: var(--app-top, 0px);
  left: 0;
  right: 0;
  height: 100vh;
  height: 100dvh;
  height: var(--app-height, 100dvh);
  display: flex;
  flex-direction: column;
  overflow: hidden;
  box-sizing: border-box;
}
.auth-page {
  flex: 1;
  min-height: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 32px;
  background: var(--bg);
  color: var(--color-text);
  box-sizing: border-box;
}
.auth-page-inner {
  width: min(420px, 100%);
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 18px;
}
.auth-page-logo {
  width: 64px;
  height: 44px;
  flex: none;
  cursor: pointer;
  user-select: none;
  -webkit-user-select: none;
  transition: transform 0.18s ease;
}
.auth-page-logo:hover {
  transform: scale(1.06);
}
.auth-page-copy {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.auth-page-copy h1 {
  margin: 0;
  font-family: var(--sans);
  font-size: 30px;
  line-height: 1.15;
  font-weight: 500;
  letter-spacing: 0;
  color: var(--color-text);
}
.auth-page-copy p {
  margin: 0;
  font-family: var(--sans);
  font-size: var(--ui-font-size-lg);
  line-height: 1.55;
  color: var(--dim);
}
.app {
  --side-w: 248px;
  --preview-w: 460px;
  flex: 1;
  min-height: 0;
  display: grid;
  /* sidebar (resizable session column) | 0-width handle | conversation.
     The 4px ResizeHandle overflows its zero-width track via negative margins so
     the whole strip is grabbable without consuming layout space. */
  /* The right-panel track is PERMANENT (auto = follows the aside's width, 0
     when closed) — opening animates the aside's width, so the conversation
     column is squeezed over smoothly instead of snapping to a new template. */
  grid-template-columns: var(--side-w) 0 minmax(0, 1fr) 0 auto;
  background: var(--bg);
  color: var(--color-text);
  overflow: hidden;
  box-sizing: border-box;
}
/* macOS desktop: the sidebar and chat headers each serve as their own
   titlebar (drag region with traffic-light padding). No separate full-width
   titlebar row is needed — the grid is single-row like non-macOS. */
/* Grid children must be allowed to shrink below content height so that only
   the inner scroll containers (.panes / .sessions) scroll — otherwise the
   whole .app overflows and the page (incl. sidebar) scrolls together. */
.app > * {
  min-height: 0;
  min-width: 0;
}

/* When collapsed, the sidebar/handle are display:none and track 1 collapses
   to zero width; keep the main pane pinned to the conversation track. */
.app.sidebar-collapsed > .con {
  grid-column: 3;
}

/* Mobile single-column shell: slim top bar (auto) over the full-width
   conversation pane (1fr). No rail, no session column, no resize handle. */
.app.mobile {
  grid-template-columns: 1fr;
  grid-template-rows: auto 1fr;
}

/* The right-side panel column: a permanent grid item whose width animates
   0 ↔ var(--preview-w). The CONTENT keeps a fixed width (and carries the
   left hairline) so it clips during the transition instead of reflowing. */
.global-preview {
  grid-column: 5;
  min-width: 0;
  min-height: 0;
  width: 0;
  background: var(--bg);
  overflow: hidden;
  transition: width 0.28s cubic-bezier(0.4, 0, 0.2, 1);
}
.global-preview.open {
  width: var(--preview-w);
}
/* While dragging the resize handle, follow the pointer 1:1. */
.global-preview.no-anim {
  transition: none;
}
.global-preview:not(.mobile) > * {
  width: var(--preview-w);
  height: 100%;
  box-sizing: border-box;
  border-left: 1px solid var(--line);
}
.global-preview.mobile {
  position: fixed;
  inset: 0;
  z-index: var(--z-sticky);
  width: auto;
  transition: none;
  border-top: 2px solid var(--color-text);
}

@media (max-width: 640px) {
  .auth-page {
    align-items: flex-start;
    padding: max(48px, var(--safe-top)) max(20px, var(--safe-right)) max(24px, var(--safe-bottom))
      max(20px, var(--safe-left));
  }
  .auth-page-copy h1 {
    font-size: 26px;
  }
  .auth-page-btn {
    width: 100%;
  }
}
</style>

<style>
:root {
  /* Right-side panel headers (ThinkingPanel / FilePreview / DiffView / SideChatPanel)
     share the same 48px height as the conversation header so the hairline reads as
     one continuous line across the layout. */
  --panel-head-h: 48px;
}
</style>
