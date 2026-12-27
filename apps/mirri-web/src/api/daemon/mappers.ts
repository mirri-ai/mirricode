// apps/mirri-web/src/api/daemon/mappers.ts
// wire→app and app→wire mapper functions.
// All snake_case ↔ camelCase conversion happens ONLY here.

import type {
  AppApprovalHint,
  AppApprovalRequest,
  AppAddProviderInput,
  AppCatalogModel,
  AppCatalogProvider,
  AppConfig,
  AppConfigProvider,
  AppEvent,
  AppGoal,
  AppModel,
  AppModelAlias,
  AppProvider,
  FsEntry,
  AppMessage,
  AppMessageContent,
  AppQuestionRequest,
  AppSession,
  AppSessionUsage,
  AppTask,
  AppTaskStatus,
  AppAgentProfile,
  AppAgentProfileList,
  AppWorkspace,
  ApprovalDecision,
  ApprovalResponse,
  ImageSource,
  PromptSubmission,
  QuestionAnswer,
  QuestionItem,
  QuestionOption,
  QuestionResponse,
} from '../types';

import type {
  WireApprovalRequest,
  WireApprovalResponse,
  WireBackgroundTask,
  WireCatalogModel,
  WireCatalogProvider,
  WireFsEntry,
  WireImageSource,
  WireMessage,
  WireMessageContent,
  WireModel,
  WireModelAlias,
  WirePromptSubmission,
  WireProvider,
  WireQuestionAnswer,
  WireQuestionItem,
  WireQuestionOption,
  WireQuestionRequest,
  WireQuestionResponse,
  WireSession,
  WireSessionUsage,
  WireWorkspace,
  WireRustWorkspace,
  WireEvent,
  WireConfig,
  WireAgentProfile,
  WireAgentProfileList,
} from './wire';

// ---------------------------------------------------------------------------
// Session mappers
// ---------------------------------------------------------------------------

export function toAppSessionUsage(wire: WireSessionUsage): AppSessionUsage {
  return {
    inputTokens: wire.input_tokens,
    outputTokens: wire.output_tokens,
    cacheReadTokens: wire.cache_read_tokens,
    cacheCreationTokens: wire.cache_creation_tokens,
    totalCostUsd: wire.total_cost_usd,
    contextTokens: wire.context_tokens,
    contextLimit: wire.context_limit,
    turnCount: wire.turn_count,
    firstCall: wire.first_call
      ? {
          inputTokens: wire.first_call.input_tokens,
          outputTokens: wire.first_call.output_tokens,
          cacheReadTokens: wire.first_call.cache_read_tokens,
          cacheCreationTokens: wire.first_call.cache_creation_tokens,
        }
      : undefined,
    toolContextBytes: wire.toolContextBytes ?? wire.tool_context_bytes,
  };
}

/**
 * True when a session usage object is the daemon's all-zero placeholder.
 * Both engines return placeholders for the heavy session fields on the
 * list/snapshot read paths; the live values arrive via GET /status and the
 * WS `agent.status.updated` stream. Callers replacing a cached session with
 * a wire record must keep the live usage when the incoming one is this
 * placeholder, or the context ring drops to 0 until the next refresh.
 */
export function isPlaceholderSessionUsage(usage: AppSessionUsage): boolean {
  return (
    usage.contextTokens === 0 &&
    usage.contextLimit === 0 &&
    usage.inputTokens === 0 &&
    usage.outputTokens === 0 &&
    usage.turnCount === 0
  );
}

/**
 * Merge a `session.snapshot` view onto an existing session record (the
 * snapshot-sync path's `updateSession` reducer). The snapshot view models
 * only the run-state + message facts, so the record's richer fields the
 * snapshot does not authoritatively carry must survive the merge:
 *
 * - `cwd` — the engine's snapshot view carries it (the same derivation the
 *   `session.list` rows use), but older builds omit it and the mapping layer
 *   degrades an omitted cwd to `''`. An empty snapshot cwd must not wipe the
 *   record's cwd — that is what drops a session out of its sidebar workspace
 *   group until a manual per-group refresh. A non-empty snapshot cwd stays
 *   authoritative, so a session whose root genuinely changed still reports
 *   its fresh root.
 * - `model` — the snapshot reports `null` until the session's first agent
 *   exists; the record keeps its last known model.
 * - `usage` — a placeholder snapshot usage must not zero the live usage
 *   folded in from /status and the WS status stream.
 * - `title` / `createdAt` / `updatedAt` — the engine's snapshot session view
 *   does not carry them (title is always `null`, the timestamps are absent),
 *   and the mapping layer degrades the absent values to `''`. An empty
 *   snapshot value must not wipe the record's — that is what blanked a fresh
 *   session's sidebar title and rendered its row time as "NaNy"
 *   (`formatTime('')` → Invalid Date → NaN). A non-empty snapshot value stays
 *   authoritative.
 * - the pin trio (`pinned` / `pinnedAt` / `pinColor`) — the snapshot view does
 *   not carry them at all, so the mapper degrades them to `pinned: false` with
 *   an absent stamp and color. Spreading the snapshot therefore UNPINS the
 *   record locally the moment the session is opened, while the engine row still
 *   says pinned: the row leaves the sidebar's pinned section until the next
 *   full list load brings the truth back. The record's trio wins here; when the
 *   engine starts sending the trio on the snapshot, give it the same
 *   "authoritative when present" treatment the fields above use.
 */
export function mergeSnapshotSession(
  existing: AppSession,
  snapshot: AppSession,
  snapshotUsageIsPlaceholder: boolean,
): AppSession {
  return {
    ...snapshot,
    title: snapshot.title.length > 0 ? snapshot.title : existing.title,
    createdAt: snapshot.createdAt.length > 0 ? snapshot.createdAt : existing.createdAt,
    updatedAt: snapshot.updatedAt.length > 0 ? snapshot.updatedAt : existing.updatedAt,
    cwd: snapshot.cwd.length > 0 ? snapshot.cwd : existing.cwd,
    model:
      snapshot.model && snapshot.model.length > 0
        ? snapshot.model
        : existing.model,
    usage: snapshotUsageIsPlaceholder ? existing.usage : snapshot.usage,
    // SDR-014 (M4 preserve-white): a snapshot view that does not carry
    // lastUsedAt (older engines omit the field) must not wipe the record's
    // value — same contract as cwd above.
    lastUsedAt: snapshot.lastUsedAt ?? existing.lastUsedAt,
    // SDR-016/017: the snapshot carries no pin, so the record keeps its trio.
    pinned: existing.pinned,
    pinnedAt: existing.pinnedAt,
    pinColor: existing.pinColor,
    // The snapshot view carries no halt flag either — same preserve rule.
    halted: existing.halted,
  };
}

/**
 * The engine's `SessionView` row as it arrives on the wire — the camelCase
 * shape `session.list` items carry, and the shape an `event.session.created`
 * announcement carries verbatim (the engine re-exports its own listing row).
 *
 * Structural (not the transport's `RpcSessionView` type) so the mapper lives
 * here, next to the REST row mapper, without the transport importing back
 * into this module. Every optional field is optional for the same reason it
 * is on the wire: an older engine omits what it does not know.
 */
export interface EngineSessionView {
  id: string;
  title?: string | null;
  createdAt?: string;
  updatedAt?: string;
  lastUsedAt?: string | null;
  busy?: boolean;
  mainTurnActive?: boolean;
  pendingInteraction?: 'none' | 'approval' | 'question';
  lastTurnReason?: 'completed' | 'cancelled' | 'failed' | 'stalled' | 'interrupted';
  archived?: boolean;
  pinned?: boolean;
  pinnedAt?: string | null;
  pinColor?: 'red' | 'orange' | 'yellow' | 'green' | 'blue' | 'purple' | 'gray' | null;
  /** The halt flag (turn-cancellation-and-halt) — optional for older engines. */
  halted?: boolean;
  compressed?: boolean;
  lastPrompt?: string | null;
  cwd?: string | null;
  model?: string | null;
  usage?: {
    inputTokens?: number;
    outputTokens?: number;
    cacheReadTokens?: number;
    cacheCreationTokens?: number;
    firstCall?: {
      inputTokens: number;
      outputTokens: number;
      cacheReadTokens: number;
      cacheCreationTokens: number;
    };
    toolContextBytes?: number;
  } | null;
  messageCount?: number;
  lastSeq?: number;
}

/**
 * Map the engine's `SessionView` onto the app session — **the** row mapper for
 * every engine-sourced session row: `session.list` items and the
 * `event.session.created` announcement both go through it, so a row a client
 * adopts live renders exactly like the row a refresh would have produced.
 *
 * Fields the engine's view does not carry get honest defaults (the sidebar's
 * documented fallbacks), never fabricated values: no cost/turn counters (the
 * view has none), and `workspaceId` stays absent — the engine's rows identify
 * their workspace by `cwd`, which is the same key the refreshed row uses.
 */
export function toAppSessionFromEngineView(view: EngineSessionView): AppSession {
  const usage = view.usage ?? {};
  const firstCall = usage.firstCall;
  return {
    id: view.id,
    title: view.title ?? '',
    createdAt: view.createdAt ?? '',
    updatedAt: view.updatedAt ?? '',
    // SDR-014: the wire null (legacy/closed rows) degrades to undefined so
    // the reader's `lastUsedAt ?? updatedAt` fallback applies.
    lastUsedAt: view.lastUsedAt ?? undefined,
    busy: view.busy === true,
    mainTurnActive: view.mainTurnActive === true,
    pendingInteraction: view.pendingInteraction,
    lastTurnReason: view.lastTurnReason,
    archived: view.archived === true,
    pinned: view.pinned === true,
    pinnedAt: view.pinnedAt ?? undefined,
    pinColor: view.pinColor ?? undefined,
    halted: view.halted === true,
    compressed: view.compressed === true,
    lastPrompt: view.lastPrompt ?? undefined,
    cwd: view.cwd ?? '',
    model: view.model ?? '',
    usage: {
      inputTokens: usage.inputTokens ?? 0,
      outputTokens: usage.outputTokens ?? 0,
      cacheReadTokens: usage.cacheReadTokens ?? 0,
      cacheCreationTokens: usage.cacheCreationTokens ?? 0,
      totalCostUsd: 0,
      contextTokens: 0,
      contextLimit: 0,
      turnCount: 0,
      firstCall: firstCall
        ? {
            inputTokens: firstCall.inputTokens,
            outputTokens: firstCall.outputTokens,
            cacheReadTokens: firstCall.cacheReadTokens,
            cacheCreationTokens: firstCall.cacheCreationTokens,
          }
        : undefined,
      toolContextBytes: usage.toolContextBytes,
    },
    messageCount: view.messageCount ?? 0,
    lastSeq: view.lastSeq ?? 0,
  };
}

/**
 * Map `event.session.created`'s payload session onto the app row.
 *
 * Two dialects reach this path: the engine's camelCase `SessionView` (a live
 * announcement from the rust core — the SDR-127 surface) and the REST
 * daemon's snake_case `WireSession` (the older v1/v2 backend). Discriminating
 * on the REST-only `metadata` object is unambiguous: the engine's view never
 * carries it, and every REST row does. Picking the wrong mapper is not a
 * cosmetic difference — the REST mapper throws on a camelCase row, and the
 * event bridge drops the whole frame, so the session would silently never
 * appear in the tree.
 */
export function toAppSessionFromEvent(payload: unknown): AppSession {
  const session = (payload ?? {}) as Record<string, unknown>;
  const engineShaped =
    typeof session['id'] === 'string' &&
    (session['metadata'] === undefined || typeof session['metadata'] !== 'object');
  if (engineShaped) {
    return toAppSessionFromEngineView(session as unknown as EngineSessionView);
  }
  return toAppSession(session as unknown as WireSession);
}

export function toAppSession(wire: WireSession): AppSession {
  return {
    id: wire.id,
    title: wire.title,
    createdAt: wire.created_at,
    updatedAt: wire.updated_at,
    // SDR-014: the recency sort key. The v1 wire spells it snake_case; the
    // rust bridge's session rows carry the camelCase spelling, so accept
    // both (same dual-dialect read the workspace mapper uses).
    lastUsedAt:
      wire.last_used_at ??
      (wire as { lastUsedAt?: string }).lastUsedAt,
    busy: wire.busy,
    mainTurnActive: wire.main_turn_active,
    pendingInteraction: wire.pending_interaction,
    lastTurnReason: wire.last_turn_reason,
    archived: wire.archived ?? false,
    // SDR-016/017 pin trio — defensive against older servers.
    pinned: wire.pinned === true,
    pinnedAt: wire.pinned_at,
    pinColor: wire.pin_color,
    halted: wire.halted === true,
    compressed: wire.compressed === true,
    currentPromptId: wire.current_prompt_id,
    lastPrompt: wire.last_prompt,
    cwd: wire.metadata.cwd,
    model: wire.agent_config.model,
    usage: toAppSessionUsage(wire.usage),
    messageCount: wire.message_count,
    lastSeq: wire.last_seq,
    workspaceId: wire.workspace_id,
    parentSessionId:
      typeof wire.metadata['parent_session_id'] === 'string'
        ? wire.metadata['parent_session_id']
        : undefined,
    sessionDir: wire.session_dir,
  };
}

/**
 * Map a workspace wire object to the app shape. The wire carries either
 * dialect: the TS daemon's snake_case (`is_git_repo`, `last_opened_at`,
 * `session_count` — the presumed v1 spelling) or the rust engine's
 * camelCase (`isGitRepo`, `lastOpenedAt`, `sessionCount` — the same
 * spelling `workspace.list` / `createOrTouch` results carry). Missing git
 * facts degrade to the honest defaults (`isGitRepo: false`, no branch), and
 * a missing count degrades to `0` so the sidebar's recency merge never sees
 * `NaN`.
 */
export function toAppWorkspace(wire: WireWorkspace | WireRustWorkspace): AppWorkspace {
  const rust = wire as Partial<WireRustWorkspace>;
  return {
    id: wire.id,
    root: wire.root,
    name: wire.name,
    isGitRepo: rust.isGitRepo ?? (wire as Partial<WireWorkspace>).is_git_repo ?? false,
    branch: rust.branch ?? (wire as Partial<WireWorkspace>).branch ?? undefined,
    lastOpenedAt: rust.lastOpenedAt ?? (wire as Partial<WireWorkspace>).last_opened_at,
    sessionCount: rust.sessionCount ?? (wire as Partial<WireWorkspace>).session_count ?? 0,
    // W8: the rust engine's workspace rows carry the live trust verdict;
    // the TS REST daemon's list has no trust column, so its rows map
    // `true` (that backend has no per-workspace web trust entry — the
    // rust backend is the reference surface, the gap is a W9 parity
    // account).
    trusted: rust.trusted ?? true,
  };
}

// ---------------------------------------------------------------------------
// Message mappers
// ---------------------------------------------------------------------------

function toAppImageSource(src: WireImageSource): ImageSource {
  if (src.kind === 'base64') {
    return { kind: 'base64', mediaType: src.media_type, data: src.data };
  }
  if (src.kind === 'file') {
    return { kind: 'file', fileId: src.file_id };
  }
  return { kind: 'url', url: src.url };
}

export function toAppMessageContent(wire: WireMessageContent): AppMessageContent {
  switch (wire.type) {
    case 'text':
      return { type: 'text', text: wire.text };
    case 'tool_use':
      return {
        type: 'toolUse',
        toolCallId: wire.tool_call_id,
        toolName: wire.tool_name,
        input: wire.input,
      };
    case 'tool_result':
      return {
        type: 'toolResult',
        toolCallId: wire.tool_call_id,
        output: wire.output,
        isError: wire.is_error,
      };
    case 'image':
      return {
        type: 'image',
        source: toAppImageSource(wire.source),
      };
    case 'video':
      return {
        type: 'video',
        source: toAppImageSource(wire.source),
      };
    case 'file':
      return {
        type: 'file',
        fileId: wire.file_id,
        name: wire.name,
        mediaType: wire.media_type,
        size: wire.size,
      };
    case 'thinking':
      return {
        type: 'thinking',
        thinking: wire.thinking,
        signature: wire.signature,
      };
    default: {
      // Unknown content type — pass raw through
      return { type: 'unknown', raw: wire };
    }
  }
}

export function toAppMessage(wire: WireMessage): AppMessage {
  return {
    id: wire.id,
    sessionId: wire.session_id,
    role: wire.role,
    content: wire.content.map(toAppMessageContent),
    createdAt: wire.created_at,
    promptId: wire.prompt_id,
    parentMessageId: wire.parent_message_id,
    metadata: wire.metadata,
    withSkills: wire.with_skills,
  };
}

// ---------------------------------------------------------------------------
// Prompt mappers
// ---------------------------------------------------------------------------

function toWireMessageContent(app: AppMessageContent): WireMessageContent {
  switch (app.type) {
    case 'text':
      return { type: 'text', text: app.text };
    case 'toolUse':
      return {
        type: 'tool_use',
        tool_call_id: app.toolCallId,
        tool_name: app.toolName,
        input: app.input,
      };
    case 'toolResult':
      return {
        type: 'tool_result',
        tool_call_id: app.toolCallId,
        output: app.output,
        is_error: app.isError,
      };
    case 'image':
    case 'video': {
      const src = app.source;
      let wireSrc: WireImageSource;
      if (src.kind === 'base64') {
        wireSrc = { kind: 'base64', media_type: src.mediaType, data: src.data };
      } else if (src.kind === 'file') {
        wireSrc = { kind: 'file', file_id: src.fileId };
      } else {
        wireSrc = { kind: 'url', url: src.url };
      }
      return { type: app.type, source: wireSrc };
    }
    case 'file':
      return {
        type: 'file',
        file_id: app.fileId,
        name: app.name,
        media_type: app.mediaType,
        size: app.size,
      };
    case 'thinking':
      return { type: 'thinking', thinking: app.thinking, signature: app.signature };
    case 'unknown':
      // Best-effort: pass raw back. May not be a valid WireMessageContent.
      return app.raw as WireMessageContent;
  }
}

export function toWirePromptSubmission(input: PromptSubmission): WirePromptSubmission {
  // E9: `references` is INTENTIONALLY dropped — the v1/v2 TS daemon has no
  // file-reference wire (the pre-send gate in useWorkspaceState already
  // degrades to the plain-text path on v2, so this strip is defense in depth
  // for any other PromptSubmission caller). The `@path` spelling in the
  // content text survives verbatim.
  void input.references;
  return {
    content: input.content.map(toWireMessageContent),
    metadata: input.metadata,
    agent_id: input.agentId,
    model: input.model,
    thinking: input.thinking,
    permission_mode: input.permissionMode,
    plan_mode: input.planMode,
    swarm_mode: input.swarmMode,
    collaboration_mode: input.collaborationMode,
    goal_objective: input.goalObjective,
    goal_control: input.goalControl,
  };
}

// ---------------------------------------------------------------------------
// Approval mappers
// ---------------------------------------------------------------------------

export function toWireApprovalResponse(input: ApprovalResponse): WireApprovalResponse {
  return {
    decision: input.decision,
    scope: input.scope,
    feedback: input.feedback,
    selected_label: input.selectedLabel,
  };
}

export function toAppApprovalRequest(wire: WireApprovalRequest): AppApprovalRequest {
  // Dual-shape read: the TS daemon wire is snake_case; the rust engine's
  // `event.approval.requested` projection carries the same facts in
  // camelCase (`requestId`, `toolName`). Either spelling wins when present.
  const w = wire as unknown as Record<string, unknown>;
  const str = (v: unknown): string | undefined => (typeof v === 'string' ? v : undefined);
  const num = (v: unknown): number | undefined => (typeof v === 'number' ? v : undefined);
  // ADR-012: the two-variant hint rides the payload — only a known kind
  // with text survives (a half-formed hint is dropped, not rendered).
  const hintRecord =
    w['hint'] !== null && typeof w['hint'] === 'object' && !Array.isArray(w['hint'])
      ? (w['hint'] as Record<string, unknown>)
      : null;
  const hintKind = hintRecord !== null ? str(hintRecord['kind']) : undefined;
  const hintText = hintRecord !== null ? str(hintRecord['text']) : undefined;
  const hint: AppApprovalHint | undefined =
    (hintKind === 'resolved_fact' || hintKind === 'protected_area') &&
    hintText !== undefined &&
    hintText.length > 0
      ? { kind: hintKind, text: hintText }
      : undefined;
  return {
    approvalId: str(w['approval_id']) ?? str(w['requestId']) ?? '',
    sessionId: str(w['session_id']) ?? '',
    turnId: num(w['turn_id']) ?? num(w['turnId']),
    toolCallId: str(w['tool_call_id']) ?? str(w['toolCallId']) ?? '',
    toolName: str(w['tool_name']) ?? str(w['toolName']) ?? '',
    action: str(w['action']) ?? '',
    // The real daemon sends `tool_input_display`; the stub sends `display`.
    display: w['tool_input_display'] ?? w['display'],
    // The requesting member's identity (supervision B1) — snake_case only:
    // the full agent id form (`agent-<uuid>`) the ask payload and snapshot
    // rows carry. The klient camelCase `agentId` (a bare uuid on the
    // event rows) is deliberately NOT adopted — it cannot correlate with the
    // roster's full ids.
    agentId: str(w['agent_id']),
    // Honest expiry (D-13): pass through only what the wire carried — no
    // fabricated `now`/empty-string default.
    expiresAt: str(w['expires_at']),
    // The engine approval-rule facet (B9) — klient camelCase on the event
    // rows, snake_case tolerated for symmetry with the other dual reads.
    approvalRule: str(w['approvalRule']) ?? str(w['approval_rule']),
    ...(hint !== undefined ? { hint } : {}),
    createdAt: str(w['created_at']) ?? '',
  };
}

// ---------------------------------------------------------------------------
// Question mappers
// ---------------------------------------------------------------------------

function toAppQuestionOption(wire: WireQuestionOption): QuestionOption {
  return {
    id: wire.id,
    label: wire.label,
    description: wire.description,
    recommended: wire.recommended === true || wire.is_recommended === true,
  };
}

function toAppQuestionItem(wire: WireQuestionItem): QuestionItem {
  return {
    id: wire.id,
    question: wire.question,
    header: wire.header,
    body: wire.body,
    options: wire.options.map(toAppQuestionOption),
    // Dual-spelling read: the TS daemon wire spells these snake_case, but
    // the rust engine's klient rows spell them camelCase — both map onto
    // the app spelling (AskUserQuestion 'Other' parity).
    multiSelect: wire.multiSelect ?? wire.multi_select,
    allowOther: wire.allowOther ?? wire.allow_other,
    otherLabel: wire.otherLabel ?? wire.other_label,
    otherDescription: wire.otherDescription ?? wire.other_description,
  };
}

export function toAppQuestionRequest(wire: WireQuestionRequest): AppQuestionRequest {
  return {
    questionId: wire.question_id,
    sessionId: wire.session_id,
    turnId: wire.turn_id,
    toolCallId: wire.tool_call_id,
    questions: wire.questions.map(toAppQuestionItem),
    createdAt: wire.created_at,
  };
}

function toWireQuestionAnswer(app: QuestionAnswer): WireQuestionAnswer {
  switch (app.kind) {
    case 'single':
      return { kind: 'single', option_id: app.optionId };
    case 'multi':
      return { kind: 'multi', option_ids: app.optionIds };
    case 'other':
      return { kind: 'other', text: app.text };
    case 'multiWithOther':
      return { kind: 'multi_with_other', option_ids: app.optionIds, other_text: app.otherText };
    case 'skipped':
      return { kind: 'skipped' };
  }
}

export function toWireQuestionResponse(input: QuestionResponse): WireQuestionResponse {
  const wireAnswers: Record<string, WireQuestionAnswer> = {};
  for (const [questionId, answer] of Object.entries(input.answers)) {
    wireAnswers[questionId] = toWireQuestionAnswer(answer);
  }
  return {
    answers: wireAnswers,
    method: input.method,
    note: input.note,
  };
}

// ---------------------------------------------------------------------------
// Task mapper
// ---------------------------------------------------------------------------

export function toAppTask(wire: WireBackgroundTask): AppTask {
  return {
    id: wire.id,
    sessionId: wire.session_id,
    kind: wire.kind,
    description: wire.description,
    status: wire.status,
    command: wire.command,
    createdAt: wire.created_at,
    startedAt: wire.started_at,
    completedAt: wire.completed_at,
    outputPreview: wire.output_preview,
    outputBytes: wire.output_bytes,
    subagentPhase: wire.subagent_phase,
    subagentType: wire.subagent_type,
    parentToolCallId: wire.parent_tool_call_id,
    suspendedReason: wire.suspended_reason,
    swarmIndex: wire.swarm_index,
    // The snapshot's subagent roster carries the explicit flag. REST `/tasks`
    // under the rust engine lists foreground running sub-agents too, so the
    // kind alone does not imply background; the `?? true` fallback now only
    // covers REST-only rows the event stream never saw (detached persistence
    // semantics — keepLiveSubagents folds foreground copies away before the
    // flag can mislead).
    runInBackground: wire.run_in_background ?? (wire.kind === 'subagent' ? true : undefined),
    model: wire.model,
    // Join key back to the WS `subagent.*` row (same agent id) so a WS
    // completion event can also terminate this REST row in the dock.
    agentId: wire.agent_id,
    // outputLines starts undefined; populated by eventReducer via task.progress events
  };
}

// ---------------------------------------------------------------------------
// FsEntry mapper
// ---------------------------------------------------------------------------

export function toAppFsEntry(wire: WireFsEntry): FsEntry {
  return {
    path: wire.path,
    name: wire.name,
    kind: wire.kind,
    size: wire.size,
    modifiedAt: wire.modified_at,
    etag: wire.etag,
    mime: wire.mime,
    languageId: wire.language_id,
    isBinary: wire.is_binary,
    isSymlinkTo: wire.is_symlink_to,
    gitStatus: wire.git_status,
    childCount: wire.child_count,
  };
}

// ---------------------------------------------------------------------------
// WireEvent → AppEvent
// ---------------------------------------------------------------------------

function recordString(source: Record<string, unknown>, key: string): string | undefined {
  const value = source[key];
  return typeof value === 'string' ? value : undefined;
}

function recordNumber(source: Record<string, unknown>, key: string): number | undefined {
  const value = source[key];
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined;
}

function recordNullableNumber(source: Record<string, unknown>, key: string): number | null {
  const value = source[key];
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

export function toAppGoal(snapshot: unknown): AppGoal | null {
  if (!snapshot || typeof snapshot !== 'object') return null;
  const source = snapshot as Record<string, unknown>;
  const status = recordString(source, 'status');
  if (status !== 'active' && status !== 'paused' && status !== 'blocked' && status !== 'complete') {
    return null;
  }

  const budgetRaw = source['budget'];
  const budget = budgetRaw && typeof budgetRaw === 'object' ? budgetRaw as Record<string, unknown> : {};

  return {
    goalId: recordString(source, 'goalId') ?? recordString(source, 'goal_id') ?? 'goal',
    objective: recordString(source, 'objective') ?? '',
    completionCriterion: recordString(source, 'completionCriterion') ?? recordString(source, 'completion_criterion'),
    status,
    turnsUsed: recordNumber(source, 'turnsUsed') ?? recordNumber(source, 'turns_used') ?? 0,
    tokensUsed: recordNumber(source, 'tokensUsed') ?? recordNumber(source, 'tokens_used') ?? 0,
    wallClockMs: recordNumber(source, 'wallClockMs') ?? recordNumber(source, 'wall_clock_ms') ?? 0,
    terminalReason: recordString(source, 'terminalReason') ?? recordString(source, 'terminal_reason'),
    budget: {
      tokenBudget: recordNullableNumber(budget, 'tokenBudget') ?? recordNullableNumber(budget, 'token_budget'),
      remainingTokens: recordNullableNumber(budget, 'remainingTokens') ?? recordNullableNumber(budget, 'remaining_tokens'),
      turnBudget: recordNullableNumber(budget, 'turnBudget') ?? recordNullableNumber(budget, 'turn_budget'),
      remainingTurns: recordNullableNumber(budget, 'remainingTurns') ?? recordNullableNumber(budget, 'remaining_turns'),
      wallClockBudgetMs: recordNullableNumber(budget, 'wallClockBudgetMs') ?? recordNullableNumber(budget, 'wall_clock_budget_ms'),
      remainingWallClockMs: recordNullableNumber(budget, 'remainingWallClockMs') ?? recordNullableNumber(budget, 'remaining_wall_clock_ms'),
      overBudget: budget['overBudget'] === true || budget['over_budget'] === true,
    },
  };
}

/**
 * Map a WireEvent to an AppEvent.
 *
 * Decision: reducer consumes AppEvent.
 * - Visible events are fully mapped to their camelCase AppEvent variant.
 * - No-op-but-known streaming/tool events (tool.*, assistant.tool_use_*,
 *   assistant.completed) are folded to { type: 'unknown', raw } so the reducer
 *   can advance lastSeqBySession without emitting warnings.
 *   We use a dedicated sentinel raw: { _noop: true } so Task 7 reducer can
 *   distinguish real unknowns (push warning) from no-op knowns (silent advance).
 * - Truly unknown events are also { type: 'unknown', raw } but raw._noop is absent.
 */
export function toAppEvent(wire: WireEvent): AppEvent {
  // TypeScript cannot narrow the WireEvent union through specific `case` arms
  // because the catch-all `WireEventUnknown` member has `type: string` (broad)
  // and `payload: unknown`, which prevents discriminated-union narrowing.
  // We cast to `any` once here; individual cases are still logically type-safe
  // because the union member types document the actual payload shapes.
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const w = wire as any;
  switch ((wire as { type: string }).type) {
    // ----- Session lifecycle -----
    case 'event.session.created':
      // Two dialects: the engine's camelCase `SessionView` (the live
      // announcement every creation path emits — SDR-127) and the REST
      // daemon's snake_case row. The dialect-tolerant reader lives in
      // `toAppSessionFromEvent`.
      return { type: 'sessionCreated', session: toAppSessionFromEvent(w.payload.session) };

    case 'event.session.updated':
      return {
        type: 'sessionUpdated',
        session: toAppSession(w.payload.session),
        changedFields: w.payload.changed_fields,
      };

    case 'event.session.deleted':
      return { type: 'sessionDeleted', sessionId: w.session_id };

    // ----- Workspace lifecycle -----
    case 'event.workspace.created':
      return { type: 'workspaceCreated', workspace: toAppWorkspace(w.payload.workspace) };

    case 'event.workspace.updated':
      return { type: 'workspaceUpdated', workspace: toAppWorkspace(w.payload.workspace) };

    case 'event.workspace.deleted': {
      // Both dialects: the TS daemon's snake_case and the rust engine's
      // camelCase (`workspaceId`) — the same tolerant read the created/
      // updated branches apply to the workspace object.
      const payload = w.payload as { workspace_id?: string; workspaceId?: string; root?: string };
      return {
        type: 'workspaceDeleted',
        workspaceId: payload.workspace_id ?? payload.workspaceId ?? '',
        root: payload.root ?? '',
      };
    }

    case 'event.session.work_changed':
      return {
        type: 'sessionWorkChanged',
        sessionId: w.session_id,
        busy: w.payload.busy,
        mainTurnActive: w.payload.main_turn_active,
        pendingInteraction: w.payload.pending_interaction,
        lastTurnReason: w.payload.last_turn_reason,
        // The wire seq rides the app event (the same convention
        // model_switched uses) so clients can dedupe replayed frames.
        seq: w.seq,
      };

    // Deprecated: old journals may still carry status_changed; fold it onto
    // the busy flag (awaiting/running were live work, aborted was not).
    case 'event.session.status_changed':
      return {
        type: 'sessionWorkChanged',
        sessionId: w.session_id,
        busy: w.payload.status !== 'idle' && w.payload.status !== 'aborted',
        mainTurnActive: w.payload.status !== 'idle' && w.payload.status !== 'aborted',
        pendingInteraction:
          w.payload.status === 'awaiting_approval'
            ? 'approval'
            : w.payload.status === 'awaiting_question'
              ? 'question'
              : 'none',
        lastTurnReason: w.payload.status === 'aborted' ? 'cancelled' : undefined,
      };

    case 'event.session.usage_updated':
      return {
        type: 'sessionUsageUpdated',
        sessionId: w.session_id,
        usage: toAppSessionUsage(w.payload.usage),
      };

    case 'event.session.model_switched':
      return {
        type: 'sessionModelSwitched',
        sessionId: w.session_id,
        // The rust engine frames params flat camelCase; the envelope keys
        // (sessionId/seq/epoch/volatile) are lifted by the RPC client, so the
        // payload carries the model names and `seq` rides the wire seq.
        from: w.payload.from,
        to: w.payload.to,
        seq: w.seq,
      };

    case 'event.session.history_compacted':
      return {
        type: 'historyCompacted',
        sessionId: w.session_id,
        beforeSeq: w.payload.before_seq,
        reason: w.payload.reason,
        summaryMessageId: w.payload.summary_message_id,
      };

    case 'event.goal.updated': {
      const goal = toAppGoal(w.payload.snapshot ?? null);
      return {
        type: 'goalUpdated',
        sessionId: w.session_id,
        goal: goal?.status === 'complete' ? null : goal,
      };
    }

    // ----- Message lifecycle -----
    case 'event.message.created':
      return { type: 'messageCreated', message: toAppMessage(w.payload.message) };

    // The engine's message-receipt ack (a 120-char content summary the
    // turn publishes before running). The full user message arrives as
    // event.message.created — this is a redundant no-op for the web.
    case 'event.message.received':
      return { type: 'unknown', raw: { _noop: true, _wireType: w.type } };

    case 'event.message.updated':
      return {
        type: 'messageUpdated',
        sessionId: w.session_id,
        messageId: w.payload.message_id,
        content: w.payload.content.map(toAppMessageContent),
        status: w.payload.status,
      };

    // ----- Assistant streaming -----
    case 'event.assistant.delta':
      return {
        type: 'assistantDelta',
        sessionId: w.session_id,
        messageId: w.payload.message_id,
        contentIndex: w.payload.content_index,
        delta: w.payload.delta,
      };

    // No-op streaming events — advance seq silently
    case 'event.assistant.tool_use_started':
    case 'event.assistant.tool_use_delta':
    case 'event.assistant.tool_use_completed':
    case 'event.assistant.completed':
    case 'event.tool.started':
      return { type: 'unknown', raw: { _noop: true, _wireType: w.type } };

    case 'event.tool.output':
      return {
        type: 'toolOutput',
        sessionId: w.session_id,
        toolCallId: w.payload.tool_call_id,
        outputChunk: w.payload.chunk,
        stream: w.payload.stream,
      };

    case 'event.tool.progress':
      if (typeof w.payload.message === 'string' && w.payload.message.length > 0) {
        return {
          type: 'toolOutput',
          sessionId: w.session_id,
          toolCallId: w.payload.tool_call_id,
          outputChunk: w.payload.message,
          stream: 'stdout',
        };
      }
      return { type: 'unknown', raw: { _noop: true, _wireType: w.type } };

    case 'event.tool.completed':
      return { type: 'unknown', raw: { _noop: true, _wireType: w.type } };

    // ----- Approval -----
    case 'event.approval.requested':
      return {
        type: 'approvalRequested',
        sessionId: w.session_id,
        approval: toAppApprovalRequest(w.payload),
      };

    case 'event.approval.resolved': {
      // Dual-shape read (see toAppApprovalRequest): the TS daemon wire is
      // snake_case (`approval_id`/`decision`/`resolved_at`); the rust
      // engine's projection sends camelCase `{requestId, approved}` with no
      // timestamp. The id MUST survive both — the UI clears the approval
      // card by this id, and the engine's gate is first-one-wins.
      const p = w.payload as Record<string, unknown>;
      return {
        type: 'approvalResolved',
        sessionId: w.session_id,
        approvalId: recordString(p, 'approval_id') ?? recordString(p, 'requestId') ?? '',
        decision: (recordString(p, 'decision') ?? (p['approved'] === true ? 'approved' : 'rejected')) as ApprovalDecision,
        resolvedAt: recordString(p, 'resolved_at') ?? new Date().toISOString(),
      };
    }

    case 'event.approval.expired': {
      // Dual-shape read: `approval_id` (TS daemon) / `requestId` (rust).
      const p = w.payload as Record<string, unknown>;
      return {
        type: 'approvalExpired',
        sessionId: w.session_id,
        approvalId: recordString(p, 'approval_id') ?? recordString(p, 'requestId') ?? '',
      };
    }

    // ----- Question -----
    case 'event.question.requested':
      return {
        type: 'questionRequested',
        sessionId: w.session_id,
        question: toAppQuestionRequest(w.payload),
      };

    case 'event.question.answered': {
      // Dual-shape read: `question_id`/`resolved_at` (TS daemon) /
      // `requestId` (rust projection, no timestamp — stamped at receipt).
      const p = w.payload as Record<string, unknown>;
      return {
        type: 'questionAnswered',
        sessionId: w.session_id,
        questionId: recordString(p, 'question_id') ?? recordString(p, 'requestId') ?? '',
        resolvedAt: recordString(p, 'resolved_at') ?? new Date().toISOString(),
      };
    }

    case 'event.question.dismissed': {
      // Dual-shape read: `question_id`/`dismissed_at` (TS daemon) /
      // `requestId` (rust projection).
      const p = w.payload as Record<string, unknown>;
      return {
        type: 'questionDismissed',
        sessionId: w.session_id,
        questionId: recordString(p, 'question_id') ?? recordString(p, 'requestId') ?? '',
        dismissedAt: recordString(p, 'dismissed_at') ?? new Date().toISOString(),
      };
    }

    // ----- Background tasks -----
    case 'event.task.created':
      return {
        type: 'taskCreated',
        sessionId: w.session_id,
        task: toAppTask(w.payload.task),
      };

    case 'event.task.progress':
      return {
        type: 'taskProgress',
        sessionId: w.session_id,
        taskId: w.payload.task_id,
        outputChunk: w.payload.output_chunk,
        stream: w.payload.stream,
      };

    case 'event.task.completed':
      return {
        type: 'taskCompleted',
        sessionId: w.session_id,
        taskId: w.payload.task_id,
        status: w.payload.status as AppTaskStatus,
        outputPreview: w.payload.output_preview,
        outputBytes: w.payload.output_bytes,
      };

    case 'event.config.changed':
      return {
        type: 'configChanged',
        changedFields: w.payload.changed_fields,
        config: toAppConfig(w.payload.config),
      };

    case 'event.agent.profiles_changed':
      return { type: 'agentProfilesChanged' };

    case 'event.model_catalog.changed':
      return {
        type: 'modelCatalogChanged',
        changed: w.payload.changed.map(
          (item: { provider_id: string; provider_name: string; added: number; removed: number }) => ({
            providerId: item.provider_id,
            providerName: item.provider_name,
            added: item.added,
            removed: item.removed,
          }),
        ),
        unchanged: w.payload.unchanged,
        failed: w.payload.failed,
      };

    // Rust core MCP pool transition — the payload is already camelCase
    // (event_projection.rs), so it passes through verbatim.
    case 'event.mcp.server.status':
      return {
        type: 'mcpServerStatus',
        sessionId: w.session_id,
        server: w.payload.server,
      };

    default: {
      // Truly unknown event — record warning
      return { type: 'unknown', raw: wire };
    }
  }
}

// ---------------------------------------------------------------------------
// Model + Provider mappers
// PRESUMED — not in current daemon docs; isolated here, swap when backend defines them.
// ---------------------------------------------------------------------------

export function toAppModel(wire: WireModel): AppModel {
  return {
    id: wire.model,
    provider: wire.provider,
    model: wire.model,
    displayName: wire.display_name,
    maxContextSize: wire.max_context_size,
    capabilities: wire.capabilities,
    supportEfforts: wire.support_efforts,
    defaultEffort: wire.default_effort,
  };
}

export function toAppProvider(wire: WireProvider): AppProvider {
  return {
    id: wire.id,
    type: wire.type,
    baseUrl: wire.base_url,
    defaultModel: wire.default_model,
    hasApiKey: wire.has_api_key,
    apiKeyDisplay: wire.api_key_display ?? null,
    status: wire.status,
    models: wire.models,
  };
}

export function toAppCatalogModel(wire: WireCatalogModel): AppCatalogModel {
  return {
    id: wire.id,
    name: wire.name,
    maxContextSize: wire.max_context_size,
    capabilities: wire.capabilities,
    reasoning: wire.reasoning,
  };
}

export function toAppCatalogProvider(wire: WireCatalogProvider): AppCatalogProvider {
  return {
    id: wire.id,
    name: wire.name,
    wireType: wire.wire_type,
    guessed: wire.guessed,
    needsBaseUrl: wire.needs_base_url,
    rejected: wire.rejected,
    rejectReason: wire.reject_reason,
    envKey: wire.env_key,
    models: (wire.models ?? []).map(toAppCatalogModel),
  };
}

/** v2 `POST /providers` create body: explicit id + wire type + models. The
 *  server zod schema strips unknown/undefined keys, so absent optionals are
 *  passed as `undefined` (dropped by JSON.stringify). */
export function toWireAddProviderBody(input: AppAddProviderInput): Record<string, unknown> {
  return {
    id: input.id,
    type: input.type,
    api_key: input.apiKey,
    base_url: input.baseUrl,
    default_model: input.defaultModel,
    models: input.models.map((model) => ({
      model: model.model,
      max_context_size: model.maxContextSize,
      display_name: model.displayName,
      capabilities: model.capabilities,
      max_output_size: model.maxOutputSize,
      support_efforts: model.supportEfforts,
      adaptive_thinking: model.adaptiveThinking,
    })),
  };
}

/** `POST /providers:import_catalog` body: import a models.dev entry as a
 *  configured provider. `id` overrides the catalog id as the local provider
 *  id; `base_url` is required when the entry resolves to needs-base-url;
 *  `exclude_model_ids` lists raw model ids the user unchecked (B8). */
export function toWireImportCatalogBody(input: {
  catalogId: string;
  id?: string;
  apiKey?: string;
  baseUrl?: string;
  excludeModelIds?: string[];
}): Record<string, unknown> {
  return {
    catalog_id: input.catalogId,
    id: input.id,
    api_key: input.apiKey,
    base_url: input.baseUrl,
    exclude_model_ids: input.excludeModelIds,
  };
}

export function toAppModelAlias(wire: WireModelAlias): AppModelAlias {
  return {
    provider: wire.provider,
    model: wire.model,
    maxContextSize: wire.max_context_size,
    maxOutputSize: wire.max_output_size,
    capabilities: wire.capabilities,
    displayName: wire.display_name,
    description: wire.description,
    reasoningKey: wire.reasoning_key,
    protocol: wire.protocol,
    adaptiveThinking: wire.adaptive_thinking,
    supportEfforts: wire.support_efforts,
    defaultEffort: wire.default_effort,
    betaApi: wire.beta_api,
    nativeToolSearchUser: wire.native_tool_search_user ?? wire.nativeToolSearchUser,
  };
}

export function toAppConfig(wire: WireConfig): AppConfig {
  const providers: Record<string, AppConfigProvider> = {};
  for (const [id, provider] of Object.entries(wire.providers)) {
    providers[id] = {
      type: provider.type,
      baseUrl: provider.base_url,
      defaultModel: provider.default_model,
      hasApiKey: provider.has_api_key,
      apiKeyDisplay: provider.api_key_display ?? null,
    };
  }
  const models: Record<string, AppModelAlias> | undefined = wire.models
    ? Object.fromEntries(Object.entries(wire.models).map(([id, m]) => [id, toAppModelAlias(m)]))
    : undefined;
  return {
    providers,
    defaultProvider: wire.default_provider,
    defaultModel: wire.default_model,
    models,
    thinking: wire.thinking as { enabled?: boolean; effort?: string } | undefined,
    planMode: wire.plan_mode,
    yolo: wire.yolo,
    defaultPermissionMode: wire.default_permission_mode,
    defaultPlanMode: wire.default_plan_mode,
    permission: wire.permission,
    hooks: wire.hooks,
    services: wire.services,
    mergeAllAvailableSkills: wire.merge_all_available_skills,
    extraSkillDirs: wire.extra_skill_dirs,
    disabledSkills: wire.disabled_skills,
    extraAgentDirs: wire.extra_agent_dirs,
    disabledAgents: wire.disabled_agents,
    loopControl: wire.loop_control,
    background: wire.background,
    experimental: wire.experimental,
    telemetry: wire.telemetry,
    raw: wire.raw,
  };
}

export function toAppProfile(wire: WireAgentProfile): AppAgentProfile {
  return {
    name: wire.name,
    description: wire.description,
    source: wire.source,
    builtin: wire.builtin,
    essential: wire.essential,
    enabled: wire.enabled,
    hasOverride: wire.has_override,
    filePath: wire.file_path,
    defaultModel: wire.default_model,
    tools: wire.tools,
    disallowedTools: wire.disallowed_tools,
    capabilitiesRequired: wire.capabilities_required,
    subagents: wire.subagents,
    suppressedCandidates: wire.suppressed_candidates?.map((c) => ({
      source: c.source,
      priority: c.priority,
      reason: c.reason,
    })),
    whenToUse: wire.when_to_use,
    systemPromptTemplate: wire.system_prompt_template,
    promptForm: wire.prompt_form,
    basePromptOverride: wire.base_prompt_override,
    basePromptTemplate: wire.base_prompt_template,
    basePromptDefaultTemplate: wire.base_prompt_default_template,
    effectiveSystemPrompt: wire.effective_system_prompt,
  };
}

/** Map the `GET /agents` list response — items plus skipped-file warnings. */
export function toAppAgentProfileList(wire: WireAgentProfileList): AppAgentProfileList {
  return {
    profiles: (wire.items ?? []).map(toAppProfile),
    skippedAgentFiles: (wire.skipped ?? []).map((s) => ({ path: s.path, reason: s.reason })),
  };
}

// Helper to extract sessionId from a WireEvent (needed by reducer for lastSeq update)
export function wireEventSessionId(wire: WireEvent): string {
  return wire.session_id;
}

export function wireEventSeq(wire: WireEvent): number {
  return wire.seq;
}
