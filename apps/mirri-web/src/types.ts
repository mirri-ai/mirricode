// apps/mirri-web/src/types.ts

import type { AgentStep, AppApprovalHint, AppSuspendedReason, EchoedFileReference, NarrativeSegment, SearchFilesResult } from './api/types';
import type { SortableSessionRow } from './lib/sessionSorting';

export type { SearchFilesResult };

/** File content loaded for preview (text or base64-encoded binary). */
export interface FileData {
  path: string;
  content: string;
  encoding: 'utf-8' | 'base64';
  mime: string;
  sourceUrl?: string;
  languageId?: string;
  isBinary: boolean;
  size: number;
  lineCount?: number;
}

/** A file entry shown in the composer's @-mention menu. */
export interface FileItem {
  path: string;
  name: string;
}

export interface Session {
  id: string;
  title: string;
  time: string;
  /** True while the session shows a "working" indicator — the unified
      condition shared by the sidebar spinner, the chat moon, and the Stop
      button: a prompt submitted but not yet terminated, or a main turn in
      flight. Background tasks and subagent turns do NOT set it. */
  busy: boolean;
  /** List-level fallback for action-required badges on unopened sessions. */
  pendingInteraction?: 'none' | 'approval' | 'question';
  /** Main agent's latest turn outcome — drives the "aborted" tag when the
      session is quiet and the last turn was cancelled/failed; `stalled`
      (ADR-004) drives the distinct watchdog tag; `interrupted` marks a
      session whose turn was cut off by the app exiting. */
  lastTurnReason?: 'completed' | 'cancelled' | 'failed' | 'stalled' | 'interrupted';
  /** ISO timestamp for recency-based filtering (e.g. default visible sessions). */
  updatedAt?: string;
  /** Text of the most recent user prompt, used by sidebar search. */
  lastPrompt?: string;
  /** Workspace id this session belongs to (resolved from cwd / daemon). */
  workspaceId?: string;
  /** Workspace display name, joined from workspacesView. */
  workspaceName?: string;
  /** The wire log is gzip-compressed on disk (session-retention): the
   *  sidebar row's "已压缩" badge input; copy/fork entries are disabled
   *  until the archive is restored. */
  compressed?: boolean;
  /** SDR-016/017: pin trio — drives the search dialog's quick pin/unpin
   *  toggle (the row's pin button mirrors the sidebar row's semantics). */
  pinned?: boolean;
  pinColor?: 'red' | 'orange' | 'yellow' | 'green' | 'blue' | 'purple' | 'gray';
}

/**
 * SDR-002 position-state decoupling: the sidebar row's live work-facts
 * (badges, spinners), read per-row by SessionRow. Split from the sort
 * projection (`SortableSessionRow` in lib/sessionSorting) so badge churn
 * never invalidates the sort derivation, and vice versa.
 */
export interface SessionWorkFacts {
  /** True while the session shows a "working" indicator — see Session.busy. */
  busy: boolean;
  /** List-level fallback for action-required badges on unopened sessions. */
  pendingInteraction?: 'none' | 'approval' | 'question';
  /** Main agent's latest turn outcome — see Session.lastTurnReason. */
  lastTurnReason?: 'completed' | 'cancelled' | 'failed' | 'stalled' | 'interrupted';
  /** Session-retention: the wire log is gzip-compressed on disk (ADR-007
   *  shape verdict). Live sessions are never compressed (ADR-004). */
  compressed?: boolean;
}

export interface Workspace {
  name: string;
  branch: string;
}

/**
 * Sidebar-facing workspace entry. The active workspace header + the switcher
 * dropdown both render these.
 */
export interface WorkspaceView {
  id: string;
  /** Display name (defaults to basename of root). */
  name: string;
  /** Absolute path to the project root. */
  root: string;
  /** Home-shortened path for dim display, e.g. `~/code/mirri-code-web`. */
  shortPath: string;
  /** Current branch, when known. */
  branch?: string;
  /** Number of sessions in this workspace. */
  sessionCount: number;
  /** Whether the user trusts this workspace (W8): untrusted workspaces are
   *  usable but their project-level config is not in effect — the sidebar
   *  shows the honest untrusted tag. */
  trusted: boolean;
}

/**
 * One workspace group for the "all workspaces" sidebar view: the workspace
 * header plus its sessions.
 */
export interface WorkspaceGroup {
  workspace: WorkspaceView;
  /** The group's session rows as SORT PROJECTIONS (SDR-002): {id, title,
   *  lastUsedAt, updatedAt} — position-relevant fields only. Badges and
   *  relative times are derived per-row by SessionRow via the work-facts
   *  lookup, so badge churn does not invalidate this computed. */
  sessions: SortableSessionRow[];
  /** True when the server has more sessions in this workspace than are loaded. */
  hasMore: boolean;
  /** True while the next page of sessions is being fetched for this workspace. */
  loadingMore: boolean;
  /** First-page capacity for the in-group show-less collapse target: the number
   *  of sessions loaded on first paint, floored at one full page so a workspace
   *  that was empty or sparse does not hide sessions created later. */
  initialCount: number;
}

/** Sidebar session-list scope: only the active workspace, or all workspaces. */
export type WorkspaceScope = 'current' | 'all';

/** SDR-020: one row of the sidebar's global pinned section. The row carries
 *  its sort projection (position fields only) plus the workspace it lives in —
 *  the section is cross-workspace, so the row has to say where it came from
 *  (its hover hint and the active-row highlight read from here). */
export interface PinnedSessionEntry extends SortableSessionRow {
  workspaceId: string;
  /** Display name of the owning workspace (the row's hover hint). */
  workspaceName: string;
}

export type ToolStatus = 'ok' | 'running' | 'error';

export interface ToolCall {
  id: string;
  name: string; // e.g. 'read' | 'bash'
  arg: string; // e.g. '· src/api/client.ts'
  status: ToolStatus;
  /** Display string for the call's elapsed time, e.g. '12ms' — the server's
   *  measured duration once the result carries one, or the span frozen when
   *  an interrupted turn settled the card (ADR-7). */
  timing?: string;
  /** Server-stamped epoch-ms start (ADR-7) — live timer anchor while running. */
  startedAtMs?: number;
  output?: string[]; // shown line by line when expanded
  media?: ToolMedia;
  defaultExpanded?: boolean;
  /** Absolute path of the plan file (ExitPlanMode only) — rendered as a
   *  clickable link that opens the plan in the file preview. */
  planPath?: string;
  /** B7 W6 — the background task id this call was detached into (the
   *  `task.detach` ack). Drives the card's `◐ backgrounded` badge, which
   *  survives the moved-to-background tool result (US12.2). */
  backgroundedTaskId?: string;
}

export interface ToolMedia {
  kind: 'image' | 'video' | 'audio';
  url: string;
  path?: string;
  mimeType?: string;
  bytes?: number;
  dimensions?: string;
  /** File-store id when the media is an uploaded file. The preview fetches its
   *  bytes with the Bearer credential (a bare getFileUrl src 401s in <img>). */
  fileId?: string;
}

// 与应用侧 AppSubagentPhase 同词汇（ADR-008 ①/③）：awaiting 等待用户决策，
// backoff 限流退避挂起（ADR-011），aborted 用户取消终态——与 failed 分档呈现。
export type AgentPhase =
  | 'queued'
  | 'working'
  | 'suspended'
  | 'awaiting'
  | 'backoff'
  | 'completed'
  | 'failed'
  | 'aborted';

export interface AgentMember {
  id: string;
  toolCallId?: string;
  name: string;
  subagentType?: string;
  phase: AgentPhase;
  status: 'running' | 'completed' | 'failed' | 'cancelled';
  /** The prompt/task the subagent was given (from the Agent tool input). */
  prompt?: string;
  summary?: string;
  outputLines?: string[];
  /** The member's arrival-ordered live narrative segments (ADR-011 ①): one per
   *  uninterrupted text/thinking run, so reasoning and output keep their true
   *  interleaving with the tool steps. Absent on legacy-engine /
   *  snapshot-restored rows — the panel degrades to tool cards until settle. */
  segments?: NarrativeSegment[];
  /** The member's structured live tool steps (ADR-009) — rendered as tool
   *  cards in the panel's narrative area. */
  steps?: AgentStep[];
  /** 挂起原因：结构化（ADR-011）或旧引擎遗留字符串；渲染侧经
   *  `suspendedReasonText` 取文本，结构化形态不直接插值。 */
  suspendedReason?: AppSuspendedReason | string;
  swarmIndex?: number;
  /** Resolved model alias the subagent is using. */
  model?: string;
}

export type DiffKind = 'ctx' | 'add' | 'rem';

export interface DiffLine {
  kind: DiffKind;
  gutter: string; // gutter (line-number) column text, e.g. '23' or '   13' or '7   7'
  text: string;
}

/**
 * One row of a parsed UNIFIED diff (from the daemon's `fs:diff` action),
 * rendered line-by-line in the ~/diff tab.
 *
 *   - `add`     — an added line (`+...`); has `newNo`.
 *   - `del`     — a removed line (`-...`); has `oldNo`.
 *   - `context` — an unchanged line; has both `oldNo` + `newNo`.
 *   - `hunk`    — dual-meaning, discriminated by exact `text`: a real
 *                `@@ -a,b +c,d @@` hunk header (no line numbers), OR one of
 *                the Edit card's marker rows from lib/toolDiff.ts —
 *                `__HUNK__` (divider between two hunks of a multi-hunk Edit)
 *                or `__REPLACE_ALL__` (an `all: true` hunk with no
 *                line-level diff). Marker rows never count toward the +/- chip.
 *
 * `text` is the line content WITHOUT the leading +/-/space marker.
 */
export interface DiffViewLine {
  type: 'add' | 'del' | 'context' | 'hunk';
  text: string;
  oldNo?: number;
  newNo?: number;
}

/**
 * Fields shared by every approval card variant (B9). `expiresAt` is the
 * honest engine-carried expiry (D-13): absent means no countdown renders.
 * `approvalRule` is the engine approval-rule facet the call was gated on —
 * present only when the tool reported one. The card no longer offers an
 * always-allow entry (R1); the facet is carried for the settings panel.
 *
 * `hint` is the engine's two-variant, content-carrying fact the user needs
 * to judge the call (SDR-009 / ADR-012) — absent when the gate attached
 * none. Internal policy identifiers (a rule's raw `reason`) never ride the
 * block.
 *
 * `incomplete` marks the honest degradation (SDR-009 decision 6): the
 * request arrived with no display payload at all, so the card shows the
 * tool name and an explicit marker instead of posing as a complete card.
 */
interface ApprovalBlockCommon {
  expiresAt?: string;
  approvalRule?: string;
  hint?: AppApprovalHint;
  incomplete?: true;
}

/**
 * Discriminated ApprovalBlock union.
 *
 * Phase 3 will render each kind differently; for now ApprovalCard.vue handles
 * 'diff' (the original shape) and falls back to 'generic' for everything else.
 */
export type ApprovalBlock = ApprovalBlockCommon &
  (
    | { kind: 'diff'; path: string; diff: DiffLine[] }
    | { kind: 'shell'; command: string; cwd?: string; danger?: string }
    | { kind: 'file'; path: string; content: string; language?: string }
    | { kind: 'fileop'; op: string; path: string; detail?: string }
    | { kind: 'url'; method?: string; url: string }
    | { kind: 'search'; query: string; scope?: string }
    | { kind: 'invocation'; kind2: string; name: string; description?: string }
    | { kind: 'todo'; items: { title: string; status: string }[] }
    | {
        kind: 'plan_review';
        plan: string;
        path?: string;
        options?: { label: string; description?: string }[];
      }
    | { kind: 'goal'; objective: string; completionCriterion?: string }
    | {
        kind: 'scheduled_task';
        cron: string;
        timezone?: string;
        workspaceId: string;
        permissionMode?: string;
        model?: string;
        effort?: string;
        title?: string;
        prompt: string;
        recurring: boolean;
        maxFires?: number;
        reason?: string;
      }
    // generic block carries the tool name and the raw display payload so the
    // approval card is never blank — SDR-008.
    | { kind: 'generic'; summary: string; toolName?: string; raw?: string }
  );

export type TurnRole = 'user' | 'assistant' | 'compaction' | 'cron' | 'swarmEnded' | 'notification' | 'modelSwitch';

export interface FilePreviewRequest {
  path: string;
  line?: number;
  /** When present, the caller already has the file content — skip the server
      `fs:read` and render this directly. Used by the Write tool card. */
  content?: string;
}

/**
 * Payload for opening an Edit/Write tool-call diff in the right-side detail
 * panel. `lines` carries the synthesized from-args diff — per-hunk and
 * divider-separated for a canonical `changes[]` edit, the single pair for a
 * legacy edit. It is null for operations a from-args diff can't represent
 * (legacy replace_all, append, oversized hunks, Write) and on error, in
 * which case `output` (the tool result) is shown instead.
 */
export interface ToolDiffTarget {
  /** Tool-call id; used so clicking the same card again toggles the panel closed. */
  id: string;
  title: string;
  path?: string;
  lines: DiffViewLine[] | null;
  output?: string[];
}

/** Metadata carried by a cron fire — shared by a standalone cron turn and by a
 *  cron notice embedded inside an assistant turn's blocks. Mirrors the TUI's
 *  CronTranscriptData. `missedCount` present means a missed-fire catch-up. */
export interface CronTurnData {
  jobId?: string;
  cron?: string;
  recurring?: boolean;
  coalescedCount?: number;
  stale?: boolean;
  missedCount?: number;
}

/** One ordered piece of an assistant turn: a thinking segment, a text segment,
 * a tool card, or an inline background-task notice. Built in call order so
 * every piece renders inline where it happened (a turn can think → act → think
 * again — nothing is hoisted).
 *
 * Subagents render as the spawning `Agent` tool card here; their live progress
 * streams in the right-side detail panel, sourced from the task rather than a
 * dedicated block. */
export type TurnBlock =
  | { kind: 'text'; text: string }
  | { kind: 'thinking'; thinking: string }
  | { kind: 'tool'; tool: ToolCall }
  | { kind: 'cron'; text: string; cron: CronTurnData }
  | { kind: 'notification'; text: string; notification: NotificationTurnData }
  | { kind: 'userSteer'; text: string; attachments: TurnAttachment[]; createdAt: string; id: string }
  /** A step boundary in a member's flattened narrative (the member panel's
   *  journal path, ADR-009: one instruction → one report with the turn
   *  structure folded away). It renders NOTHING itself — the render plan
   *  flushes the current tool stack at it, so each engine step's tool batch
   *  groups into its own stack instead of one run-long mega-stack. The main
   *  transcript never emits this variant (its turn structure already groups
   *  per step through the message grouping in messagesToTurns). */
  | { kind: 'stepBoundary' };

/** One attachment on a user turn: an uploaded file, image or video. Images
    and pasted media carry no name; the chip falls back to a generic label.
    `url` is browser-loadable (a data URL, or the authed file URL). */
export interface TurnAttachment {
  kind: 'image' | 'video' | 'file';
  url: string;
  fileId?: string;
  name?: string;
  mediaType?: string;
  size?: number;
}

export interface ChatTurn {
  id: string;
  role: TurnRole;
  no: number; // terminal line number
  text: string;
  /** All thinking segments joined — aggregate convenience field; rendering
      uses the ordered `blocks` (a turn can have MULTIPLE thinking blocks). */
  thinking?: string;
  tools?: ToolCall[];
  /** Thinking + text + tool cards in original call order (assistant turns). */
  blocks?: TurnBlock[];
  approval?: ApprovalBlock;
  approvalId?: string; // daemon approval id — present when approval needs a decision
  /** Attachments sent by the user — files, images and videos, rendered as a
      chip row above the text bubble. */
  attachments?: TurnAttachment[];
  /** Compaction divider data (role 'compaction'): the transcript keeps all
      prior turns and renders this as a separator line; `text` holds the
      LLM-generated summary, opened in the right-side panel on click. */
  compaction?: { trigger?: 'manual' | 'auto'; tokensBefore?: number; tokensAfter?: number };
  /** Present on 'modelSwitch' divider turns — the effective model change. */
  modelSwitch?: { from?: string; to: string };
  /** ISO timestamp when the message was created (used for the user bubble timestamp). */
  createdAt?: string;
  /** Client-side measured duration from turn.started to turn.ended (ms). */
  durationMs?: number;
  /** End-of-turn instant (ISO) — the live path's wall-clock stamp on the
   *  run-end message, else the run-end message's createdAt plus the measured
   *  durationMs when known, else the run-end createdAt. The footer renders it
   *  as the local-time "report sent at" stamp with a timezone label.
   *  Reloaded transcripts carry no real per-message wall clock (the wire has
   *  none there), so the stamp intentionally stays absent on that path. */
  endedAt?: string;
  /** The prompt id the daemon attributed this turn's messages to — the
   *  messagesToTurns grouping key. Keyed into the client-side projector's
   *  usage records by the per-turn usage pill. Absent for snapshot-loaded
   *  turns whose messages carried no prompt_id. */
  promptId?: string;
  /** Skill activation metadata: when a user turn was triggered by a slash
      command (/skill), this holds the skill name and args for display. */
  skillActivation?: { name: string; args?: string };
  /** Activated skills carried by the rewritten body message (ADR-006). */
  withSkills?: Array<{ name: string; target: string; trigger: string }>;
  /** E9 file references the user chipped on this message (M5): present only
   *  on the optimistic echo of a live send — the bubble renders chips from
   *  this metadata (hand-typed `@path` stays plain text). Absent on
   *  reloaded history (regex fallback). */
  fileRefs?: EchoedFileReference[];
  /** Plugin command metadata: when a user turn was triggered by a plugin slash
      command (/plugin:command), this holds the command identity and args. */
  pluginCommand?: { pluginId: string; commandName: string; args?: string };
  /** Cron fire metadata (role 'cron'): set when an agent turn was triggered by a
      scheduled reminder rather than a real user. Mirrors the TUI's
      CronTranscriptData. `missedCount` present means a missed-fire catch-up. */
  cron?: CronTurnData;
  /** Background task notification metadata (role 'notification'): set when the
      engine delivered a terminal background-task notice as a user message
      (origin background_task, the `<notification>` envelope). Mirrors the
      TUI's replay route for the same origin. */
  notification?: NotificationTurnData;
}

/** The identity a background-task notification carries — the engine's
 *  `PromptOrigin::BackgroundTask` triple (camelCase wire shape). */
export interface NotificationTurnData {
  taskId: string;
  /** Terminal status word: completed / failed / killed / timed_out (lost after
   *  a restart never arrives live). */
  status: string;
  /** `task:{taskId}:{status}` — the engine's dedup key. */
  notificationId?: string;
}

/**
 * One item of the model-maintained todo list (the TodoList tool). Each write
 * replaces the whole list, so the latest tool call IS the current state.
 */
export interface TodoView {
  title: string;
  status: 'pending' | 'in_progress' | 'done';
}

export type TaskState = 'run' | 'done' | 'fail';

export interface TaskItem {
  id: string;
  name: string;
  kind: string; // 'subagent' | 'task'
  state: TaskState;
  timing: string;
  meta?: string;
  output?: string[];
  /** Background subagents only — the dock lists these; foreground subagents
   *  render inline as the `Agent` tool card instead. */
  runInBackground?: boolean;
  /** The spawning `Agent` tool-call id — used to resolve a subagent task back
   *  to its inline tool card, so the card's "Open detail" button can be hidden
   *  when the task is no longer available. */
  parentToolCallId?: string;
}

export interface ConversationStatus {
  /** Friendly display name of the live model (for the toolbar pill). */
  model: string;
  /** Raw model id — the value selection lists compare against. */
  modelId: string;
  ctxUsed: number;
  ctxMax: number;
  permission: 'manual' | 'auto' | 'yolo';
  branch: string;
  /** Working directory of the active session */
  cwd: string;
  /** True when the active session's cwd is inside a real git repository */
  isGitRepo: boolean;
}

/** Kind of the global right-side detail layer. Only one detail is visible at a
 *  time; opening a new one closes the previous. */
export type DetailTarget = 'file' | 'diff' | 'thinking' | 'compaction' | 'agent' | 'btw';

export interface ActivationBadges {
  plan: boolean;
  goal: { status: string; turnsUsed: number; elapsedMs: number } | null;
  swarm: { done: number; total: number } | null;
}

/** A queued prompt as shown inline at the tail of the transcript. */
export interface QueuedPromptView {
  text: string;
  /**
   * `parked` = a skill activation the daemon accepted (queue shown from the
   * server side, cancellable by aborting its prompt); `local` = a plain
   * message still parked in the browser (edit/reorder apply). Undefined for
   * plain local prompts (legacy shape).
   */
  kind?: 'parked' | 'local';
  /** Present when `kind === 'parked'`: the daemon prompt_id to abort. */
  promptId?: string;
  /** Number of attachments waiting with this prompt. */
  attachmentCount: number;
  /** Attachments waiting with this prompt, with resolved URLs for thumbnails
      (file attachments render an icon chip, no thumbnail). */
  attachments?: { fileId: string; kind: 'image' | 'video' | 'file'; url: string; name?: string }[];
}

/** Horizontal alignment of the conversation reading column within the pane. */

/**
 * UI-facing question type, mapped from AppQuestionRequest in the composable.
 */
export interface UIQuestion {
  questionId: string;
  sessionId: string;
  questions: {
    id: string;
    question: string;
    header?: string;
    body?: string;
    options: { id: string; label: string; description?: string; recommended?: boolean }[];
    multiSelect?: boolean;
    allowOther?: boolean;
    otherLabel?: string;
  }[];
}

/** Activity state for the active session. */
export type ActivityState =
  | 'idle'
  | 'running'
  | 'awaiting-approval'
  | 'awaiting-question';

/** Connection state for the WebSocket. */
export type ConnectionState = 'connecting' | 'connected' | 'disconnected';

/** Permission mode (client-side policy). */
export type PermissionMode = 'manual' | 'auto' | 'yolo';
