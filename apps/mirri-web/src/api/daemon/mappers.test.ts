// apps/mirri-web/src/api/daemon/mappers.test.ts
// Catalog wire (v2) mapping + provider write-payload builders. The web UI is
// v2-only (kap-server): catalog items arrive in the flat shape
// (capabilities[]/max_context_size/reasoning + import metadata), and provider
// creation requires an explicit id + models list.

import { describe, expect, it } from 'vitest';
import {
  toAppCatalogModel,
  toAppCatalogProvider,
  toAppEvent,
  toAppApprovalRequest,
  toAppProfile,
  toAppSession,
  toAppTask,
  mergeSnapshotSession,
  toWireAddProviderBody,
  toWireImportCatalogBody,
} from './mappers';
import { createAgentProjector } from './agentEventProjector';
import type { AppEvent } from '../types';
import {
  approvalRequestFromAskParams,
  isSessionlessFrameRoutable,
  routeRpcEventToAppEvents,
} from './ws-rpc-event-bridge';
import { buildApprovalBlock } from '../../lib/approvalDisplay';
import type { RpcEvent } from './json-rpc-client';
import { toAppRetentionEntry, toAppSessionFromRpcView } from './ws-rpc-api';
import type { WireBackgroundTask, WireCatalogModel, WireCatalogProvider, WireEvent, WireSession } from './wire';

describe('catalog wire (v2) mapping', () => {
  it('maps a flat v2 catalog model to the app shape', () => {
    const wire: WireCatalogModel = {
      id: 'gpt-5.2',
      name: 'GPT-5.2',
      max_context_size: 400000,
      capabilities: ['image_in', 'thinking', 'tool_use'],
      reasoning: true,
    };
    expect(toAppCatalogModel(wire)).toEqual({
      id: 'gpt-5.2',
      name: 'GPT-5.2',
      maxContextSize: 400000,
      capabilities: ['image_in', 'thinking', 'tool_use'],
      reasoning: true,
    });
  });

  it('maps a v2 catalog provider with import metadata', () => {
    const wire: WireCatalogProvider = {
      id: 'azure',
      name: 'Azure',
      wire_type: 'openai',
      guessed: false,
      needs_base_url: true,
      rejected: false,
      reject_reason: null,
      env_key: 'AZURE_RESOURCE_NAME',
      models: [
        {
          id: 'phi-4-mini-reasoning',
          name: 'Phi-4-mini-reasoning',
          max_context_size: 128000,
          capabilities: ['thinking', 'tool_use'],
          reasoning: true,
        },
      ],
    };
    expect(toAppCatalogProvider(wire)).toEqual({
      id: 'azure',
      name: 'Azure',
      wireType: 'openai',
      guessed: false,
      needsBaseUrl: true,
      rejected: false,
      rejectReason: null,
      envKey: 'AZURE_RESOURCE_NAME',
      models: [
        {
          id: 'phi-4-mini-reasoning',
          name: 'Phi-4-mini-reasoning',
          maxContextSize: 128000,
          capabilities: ['thinking', 'tool_use'],
          reasoning: true,
        },
      ],
    });
  });

  it('keeps rejected providers visible with their reason', () => {
    const wire: WireCatalogProvider = {
      id: 'bedrock',
      name: 'Amazon Bedrock',
      wire_type: null,
      guessed: false,
      needs_base_url: false,
      rejected: true,
      reject_reason: 'proprietary-sdk',
      env_key: null,
      models: [],
    };
    const app = toAppCatalogProvider(wire);
    expect(app.rejected).toBe(true);
    expect(app.rejectReason).toBe('proprietary-sdk');
    expect(app.wireType).toBeNull();
  });
});

describe('provider write-payload builders (v2)', () => {
  it('builds the add-provider payload with snake_case models', () => {
    expect(
      toWireAddProviderBody({
        id: 'custom',
        type: 'openai',
        apiKey: 'sk-test',
        baseUrl: 'https://gateway.example.test/v1',
        models: [
          {
            model: 'gpt-5.2',
            maxContextSize: 400000,
            capabilities: ['thinking', 'tool_use'],
            supportEfforts: ['low', 'high'],
            adaptiveThinking: true,
          },
        ],
      }),
    ).toEqual({
      id: 'custom',
      type: 'openai',
      api_key: 'sk-test',
      base_url: 'https://gateway.example.test/v1',
      default_model: undefined,
      models: [
        {
          model: 'gpt-5.2',
          max_context_size: 400000,
          display_name: undefined,
          capabilities: ['thinking', 'tool_use'],
          max_output_size: undefined,
          support_efforts: ['low', 'high'],
          adaptive_thinking: true,
        },
      ],
    });
  });

  it('should send an empty models list when the add-provider payload carries zero models', () => {
    // Given a custom provider create with no model rows (the v2 schema
    // requires the key but allows the list to be empty)

    // When the wire body is built
    const body = toWireAddProviderBody({
      id: 'custom',
      type: 'openai',
      apiKey: 'sk-test',
      models: [],
    });

    // Then `models` is present and empty on the wire
    expect(body).toEqual({
      id: 'custom',
      type: 'openai',
      api_key: 'sk-test',
      base_url: undefined,
      default_model: undefined,
      models: [],
    });
  });

  it('builds the import-catalog payload', () => {
    expect(
      toWireImportCatalogBody({
        catalogId: 'azure',
        id: 'my-azure',
        apiKey: 'sk-test',
        baseUrl: 'https://azure.example.test',
      }),
    ).toEqual({
      catalog_id: 'azure',
      id: 'my-azure',
      api_key: 'sk-test',
      base_url: 'https://azure.example.test',
    });
    expect(toWireImportCatalogBody({ catalogId: 'azure' })).toEqual({
      catalog_id: 'azure',
      id: undefined,
      api_key: undefined,
      base_url: undefined,
    });
  });

  it('should carry exclude_model_ids when the import excludes models', () => {
    expect(
      toWireImportCatalogBody({ catalogId: 'azure', excludeModelIds: ['imp-small'] }),
    ).toEqual({
      catalog_id: 'azure',
      id: undefined,
      api_key: undefined,
      base_url: undefined,
      exclude_model_ids: ['imp-small'],
    });
  });

  it('should omit the exclude_model_ids key when no models are excluded', () => {
    expect(toWireImportCatalogBody({ catalogId: 'azure' })).toEqual({
      catalog_id: 'azure',
      id: undefined,
      api_key: undefined,
      base_url: undefined,
      exclude_model_ids: undefined,
    });
  });
});

describe('toAppTask (REST /tasks wire → app shape)', () => {
  it('carries the resolved subagent model onto the app task', () => {
    const wire: WireBackgroundTask = {
      id: 'task-1',
      session_id: 'session-1',
      kind: 'subagent',
      description: 'explore the codebase',
      status: 'running',
      created_at: '2026-01-01T00:00:00.000Z',
      subagent_type: 'coder',
      model: 'claude-sonnet',
    };
    const task = toAppTask(wire);
    expect(task.model).toBe('claude-sonnet');
    expect(task.subagentType).toBe('coder');
  });

  it('leaves model undefined when the wire task carries none', () => {
    const wire: WireBackgroundTask = {
      id: 'task-2',
      session_id: 'session-1',
      kind: 'bash',
      description: 'pnpm test',
      status: 'running',
      created_at: '2026-01-01T00:00:00.000Z',
    };
    expect(toAppTask(wire).model).toBeUndefined();
  });
});

describe('toAppEvent — event.session.work_changed', () => {
  it('should map the work-facts transition onto a sessionWorkChanged app event when the payload carries the tuple', () => {
    // The rust engine's durable work_changed frame (US4.4/SDR-013):
    // snake_case payload keys, the same vocabulary the TS v2 reference
    // emits — the sidebar's busy/mainTurnActive rows update without a
    // per-session subscription.
    const wire: WireEvent = {
      type: 'event.session.work_changed',
      session_id: 'session-1',
      seq: 11,
      timestamp: '2026-01-01T00:00:00.000Z',
      payload: {
        busy: true,
        main_turn_active: true,
        pending_interaction: 'none',
        last_turn_reason: 'completed',
      },
    };
    expect(toAppEvent(wire)).toEqual({
      type: 'sessionWorkChanged',
      sessionId: 'session-1',
      busy: true,
      mainTurnActive: true,
      pendingInteraction: 'none',
      lastTurnReason: 'completed',
      seq: 11,
    });
  });

  it('should keep the wire seq on the app event when the notification arrives through the RPC bridge', () => {
    const event: RpcEvent = {
      type: 'event.session.work_changed',
      sessionId: 'session-1',
      seq: 12,
      payload: {
        busy: false,
        main_turn_active: false,
        pending_interaction: 'none',
        last_turn_reason: 'cancelled',
      },
    };
    expect(routeRpcEventToAppEvents(createAgentProjector(), event)).toEqual([
      {
        type: 'sessionWorkChanged',
        sessionId: 'session-1',
        busy: false,
        mainTurnActive: false,
        pendingInteraction: 'none',
        lastTurnReason: 'cancelled',
        seq: 12,
      },
    ]);
  });
});

describe('toAppEvent — event.session.model_switched', () => {
  it('should map the engine model-switch notification onto a sessionModelSwitched app event when the payload names the previous and new model', () => {
    const wire: WireEvent = {
      type: 'event.session.model_switched',
      session_id: 'session-1',
      seq: 7,
      timestamp: '2026-01-01T00:00:00.000Z',
      payload: { from: 'model-a', to: 'model-b', timestamp: '2026-01-01T00:00:00.000Z' },
    };
    expect(toAppEvent(wire)).toEqual({
      type: 'sessionModelSwitched',
      sessionId: 'session-1',
      from: 'model-a',
      to: 'model-b',
      seq: 7,
    });
  });

  it('should keep the wire seq on the app event when the notification arrives through the RPC bridge', () => {
    const event: RpcEvent = {
      type: 'event.session.model_switched',
      sessionId: 'session-1',
      seq: 42,
      payload: { from: 'model-a', to: 'model-b', timestamp: '2026-01-01T00:00:00.000Z' },
    };
    expect(routeRpcEventToAppEvents(createAgentProjector(), event)).toEqual([
      {
        type: 'sessionModelSwitched',
        sessionId: 'session-1',
        from: 'model-a',
        to: 'model-b',
        seq: 42,
      },
    ]);
  });
});

describe('toAppEvent — event.mcp.server.status', () => {
  it('should map the rust core MCP pool notification onto an mcpServerStatus app event when the payload carries the server snapshot', () => {
    const wire: WireEvent = {
      type: 'event.mcp.server.status',
      session_id: 'session-1',
      seq: 9,
      timestamp: '2026-01-01T00:00:00.000Z',
      payload: {
        server: {
          name: 'github',
          transport: 'stdio',
          status: 'connected',
          toolCount: 12,
          pool: 'workspace',
          changeKind: 'status',
        },
      },
    };
    expect(toAppEvent(wire)).toEqual({
      type: 'mcpServerStatus',
      sessionId: 'session-1',
      server: {
        name: 'github',
        transport: 'stdio',
        status: 'connected',
        toolCount: 12,
        pool: 'workspace',
        changeKind: 'status',
      },
    });
  });

  it('should route through the RPC bridge instead of falling into the unhandled-event warning path', () => {
    const event: RpcEvent = {
      type: 'event.mcp.server.status',
      sessionId: 'session-1',
      seq: 10,
      payload: {
        server: { name: 'linear', transport: 'http', status: 'failed', toolCount: 0, pool: 'user', error: '401' },
      },
    };
    expect(routeRpcEventToAppEvents(createAgentProjector(), event)).toEqual([
      {
        type: 'mcpServerStatus',
        sessionId: 'session-1',
        server: { name: 'linear', transport: 'http', status: 'failed', toolCount: 0, pool: 'user', error: '401' },
      },
    ]);
  });
});

describe('toAppEvent — event.session.created (engine row dialect, SDR-127)', () => {
  it('should map the engine session row onto an app session when the announcement carries the list-row view', () => {
    // Given an `event.session.created` frame carrying the rust engine's OWN
    // listing row (camelCase `SessionView` — the shape `session.list` items
    // have, re-exported verbatim so a live row and a refreshed row are
    // identical)
    const wire = {
      type: 'event.session.created',
      session_id: '',
      seq: 0,
      timestamp: '2026-11-15T01:00:00.000Z',
      payload: {
        session: {
          id: 'session-run-1',
          title: 'Nightly patrol',
          createdAt: '2026-11-15T01:00:00.000Z',
          updatedAt: '2026-11-15T01:00:00.000Z',
          agentCount: 1,
          tags: ['cron-task:task-1'],
          status: 'running',
          busy: true,
          mainTurnActive: true,
          pendingInteraction: 'none',
          model: 'mirri-default',
          cwd: '/workspace/project',
          archived: false,
          usage: { inputTokens: 12, outputTokens: 3, cacheReadTokens: 0, cacheCreationTokens: 0 },
          messageCount: 2,
          lastSeq: 4,
          lastPrompt: 'patrol the workspace',
          pinned: false,
        },
      },
    } as unknown as WireEvent;

    // When it is mapped
    const appEvent = toAppEvent(wire);

    // Then the tree row carries the identity, title and prompt preview the
    // sidebar renders — read off the engine's camelCase spelling, which the
    // REST snake_case mapper would have thrown on (silently dropping the
    // whole frame)
    expect(appEvent.type).toBe('sessionCreated');
    if (appEvent.type !== 'sessionCreated') return;
    expect(appEvent.session).toMatchObject({
      id: 'session-run-1',
      title: 'Nightly patrol',
      lastPrompt: 'patrol the workspace',
      cwd: '/workspace/project',
      busy: true,
      mainTurnActive: true,
      model: 'mirri-default',
      messageCount: 2,
      lastSeq: 4,
      archived: false,
    });
  });

  it('should still map the REST daemon snake_case row when the announcement comes from the v2 backend', () => {
    // Given the REST daemon's dialect — the row carries `metadata` /
    // `agent_config`, which the engine row never does
    const wire: WireEvent = {
      type: 'event.session.created',
      session_id: 'session-v2',
      seq: 3,
      timestamp: '2026-11-15T01:00:00.000Z',
      payload: {
        session: {
          id: 'session-v2',
          title: 'v2 session',
          created_at: '2026-11-15T01:00:00.000Z',
          updated_at: '2026-11-15T01:00:00.000Z',
          busy: false,
          archived: false,
          last_prompt: 'v2 prompt',
          metadata: { cwd: '/v2/root' },
          agent_config: { model: 'v2-model' },
          usage: {
            input_tokens: 1,
            output_tokens: 2,
            cache_read_tokens: 3,
            cache_creation_tokens: 4,
            total_cost_usd: 0,
            context_tokens: 0,
            context_limit: 0,
            turn_count: 0,
          },
          message_count: 5,
          last_seq: 6,
        },
      },
    };

    // When it is mapped
    const appEvent = toAppEvent(wire);

    // Then the snake_case row still lands (the dialect switch must not
    // regress the older backend)
    expect(appEvent.type).toBe('sessionCreated');
    if (appEvent.type !== 'sessionCreated') return;
    expect(appEvent.session.id).toBe('session-v2');
    expect(appEvent.session.title).toBe('v2 session');
    expect(appEvent.session.lastPrompt).toBe('v2 prompt');
    expect(appEvent.session.cwd).toBe('/v2/root');
  });
});

describe('approval request identity (supervision B1)', () => {
  it('should map the requesting member agent id when the wire row carries one, and leave it absent otherwise', () => {
    // Given an approval ask from a member agent and one from the main agent
    // (no agent_id) — the toAppApprovalRequest wire shape
    const wire = {
      approval_id: 'ap-9',
      session_id: 'session-1',
      tool_call_id: 'call-9',
      tool_name: 'Bash',
      action: 'execute Bash',
      tool_input_display: { kind: 'shell', command: 'ls' },
      created_at: '2026-09-14T00:00:00Z',
    };
    // When mapping both rows
    const member = toAppApprovalRequest({ ...wire, agent_id: 'agent-11111111-1111-4111-8111-111111111111' });
    const main = toAppApprovalRequest(wire);

    // Then the member's row carries the full agent id (the roster key) and
    // the main-agent row stays unattributed
    expect(member.agentId).toBe('agent-11111111-1111-4111-8111-111111111111');
    expect(main.agentId).toBeUndefined();
  });

  it('should map the member agent id from the approval.ask reverse-RPC params', () => {
    // Given an approval.ask payload the engine's permission hook built for a
    // member flow
    const params = {
      tool_name: 'Bash',
      tool_call_id: 'call-m',
      action: 'execute Bash',
      display: { kind: 'command', command: 'cargo test' },
      reason: 'approval required',
      request_id: 'req-1',
      agent_id: 'agent-22222222-2222-4222-8222-222222222222',
    };

    // When mapping the ask params
    const approval = approvalRequestFromAskParams(params, 'session-1');

    // Then the request carries the member's full agent id (the live badge
    // source); an ask without agent_id maps to an unattributed request
    expect(approval?.agentId).toBe('agent-22222222-2222-4222-8222-222222222222');
    expect(approval?.display).toEqual({ kind: 'command', command: 'cargo test' });
    expect(approvalRequestFromAskParams({ ...params, agent_id: undefined }, 'session-1')?.agentId)
      .toBeUndefined();
  });
});

describe('member tool event routing (supervision P2+1)', () => {
  it('should route a member tool call to its task row and never the main transcript when the frame carries the member agentId', () => {
    // Given a swarm member (agent-34d6376b…) starts a tool call while the
    // main agent's transcript is streaming (turn.step.started opens the
    // assistant message the projector tracks for the main transcript)
    const projector = createAgentProjector();
    const sessionId = 'session-1';
    projector.project('turn.started', { turnId: 'turn-1' }, sessionId);
    projector.project('turn.step.started', { turnId: 'turn-1' }, sessionId);
    projector.project('assistant.delta', { agentId: 'main', delta: 'thinking about the batch' }, sessionId);
    // (seed the member's task row the way the live stream does)
    projector.project('subagent.spawned', {
      subagentId: 'agent-34d6376b-c9ed-4555-9f99-2256e024348d',
      description: 'swarm #1 (coder)',
      parentToolCallId: 'call-swarm',
      swarmIndex: 0,
    }, sessionId);

    // When the member's tool call frame arrives tagged with its agentId
    const events = projector.project('tool.call.started', {
      agentId: 'agent-34d6376b-c9ed-4555-9f99-2256e024348d',
      toolCallId: 'call-read-1',
      name: 'Read',
      args: { file_path: 'note.txt' },
    }, sessionId);

    // Then the frame lands on the member's task row (taskProgress carrying
    // the synthesized "Calling Read" activity line) and the main transcript
    // gains NO tool slot (no messageUpdated with a toolUse content part)
    const progress = events.filter((e) => e.type === 'taskProgress');
    expect(progress).toHaveLength(1);
    expect(progress[0]!.taskId).toBe('agent-34d6376b-c9ed-4555-9f99-2256e024348d');
    const transcriptUpdates = events.filter(
      (e) => e.type === 'messageUpdated' || e.type === 'assistantDelta',
    );
    expect(transcriptUpdates).toHaveLength(0);
  });

  it('should keep an unattributed tool call in the main transcript when the frame carries no agentId', () => {
    // Given the main agent's transcript is streaming
    const projector = createAgentProjector();
    const sessionId = 'session-1';
    projector.project('turn.started', { turnId: 'turn-1' }, sessionId);
    projector.project('turn.step.started', { turnId: 'turn-1' }, sessionId);
    projector.project('assistant.delta', { agentId: 'main', delta: 'let me check' }, sessionId);

    // When a tool frame arrives without agentId (the main agent's dialect
    // before the engine stamp — kept working for older engines)
    const events = projector.project('tool.call.started', {
      toolCallId: 'call-main-1',
      name: 'Read',
      args: { file_path: 'plan.md' },
    }, sessionId);

    // Then the main transcript gains the tool slot
    expect(events.some((e) => e.type === 'messageUpdated')).toBe(true);
  });
});

describe('member compaction gating (CR5 agent attribution)', () => {
  const MEMBER_ID = 'agent-34d6376b-c9ed-4555-9f99-2256e024348d';

  it('should keep session compaction state untouched when a member agent compacts', () => {
    // Given a swarm member with a live task row while the session-level
    // compaction state is idle (the divider/banner the reducer owns)
    const projector = createAgentProjector();
    const sessionId = 'session-1';
    projector.project('subagent.spawned', {
      subagentId: MEMBER_ID,
      description: 'swarm #1 (coder)',
      parentToolCallId: 'call-swarm',
      swarmIndex: 0,
    }, sessionId);

    // When the member's auto-compaction finishes (frame stamped with its agentId)
    const events = projector.project('compaction.completed', {
      agentId: MEMBER_ID,
      result: { tokensBefore: 9000, tokensAfter: 1200, summary: 'member history summarized' },
    }, sessionId);

    // Then NO session-level compaction AppEvent fires (the member's compaction
    // is not the session's history being compacted — emitting it would clobber
    // the divider/banner state)
    const sessionCompaction = events.filter(
      (e) => e.type === 'compactionCompleted' || e.type === 'historyCompacted' || e.type === 'compactionStarted' || e.type === 'compactionCancelled',
    );
    expect(sessionCompaction).toHaveLength(0);

    // And the member row receives the progress attribution instead
    const progress = events.filter((e): e is Extract<AppEvent, { type: 'taskProgress' }> => e.type === 'taskProgress');
    expect(progress).toHaveLength(1);
    expect(progress[0]?.taskId).toBe(MEMBER_ID);
    expect(progress[0]?.outputChunk).toContain('compacted');
  });

  it('should emit session compaction state when the main agent compacts', () => {
    // Given the main agent's auto-compaction finished (frame stamped 'main')
    const projector = createAgentProjector();
    const events = projector.project('compaction.completed', {
      agentId: 'main',
      result: { tokensBefore: 9000, tokensAfter: 1200, summary: 'history summarized' },
    }, 'session-1');

    // Then the existing session-level AppEvents fire unchanged (zero regression)
    const completed = events.find((e) => e.type === 'compactionCompleted');
    expect(completed?.type === 'compactionCompleted' ? completed.tokensBefore : undefined).toBe(9000);
    expect(events.some((e) => e.type === 'historyCompacted')).toBe(true);
  });

  it('should emit session compaction state when the frame carries no agentId (legacy engines)', () => {
    // Given an older engine that never stamped agentId on compaction frames
    const projector = createAgentProjector();
    const events = projector.project('compaction.completed', {
      result: { tokensBefore: 9000, tokensAfter: 1200 },
    }, 'session-1');

    // Then the session-level AppEvents still fire — absent agentId is main
    expect(events.some((e) => e.type === 'compactionCompleted')).toBe(true);
    expect(events.some((e) => e.type === 'historyCompacted')).toBe(true);
  });
});

describe('structured agent status consumption (CR4)', () => {
  const MEMBER_ID = 'agent-0192-bbb-4c2f-8e5d-member000001';

  function spawnedMember(projector: ReturnType<typeof createAgentProjector>, sessionId: string) {
    projector.project('subagent.spawned', {
      subagentId: MEMBER_ID,
      description: 'swarm #1 (coder)',
      parentToolCallId: 'call-swarm',
      swarmIndex: 0,
    }, sessionId);
  }

  it('should record the member phase on its task row when an attributed status update arrives', () => {
    // Given a swarm member with a live task row
    const projector = createAgentProjector();
    const sessionId = 'session-1';
    spawnedMember(projector, sessionId);

    // When the member's structured status frame arrives (CR4: agentId + phase
    // plus the optional status bag)
    const events = projector.project('agent.status.updated', {
      agentId: MEMBER_ID,
      phase: 'tool_call',
      model: 'claude-sonnet-4.6',
      contextTokens: 1200,
      maxContextTokens: 200000,
      thinkingEffort: 'medium',
    }, sessionId);

    // Then the member task row carries the live phase — mapped onto the badge
    // vocabulary (`AppSubagentPhase` in types.ts is the display contract: a
    // wire `tool_call` is a working state on the badge)
    const created = events.find((e) => e.type === 'taskCreated');
    const task = created?.type === 'taskCreated' ? created.task : undefined;
    expect(task?.id).toBe(MEMBER_ID);
    expect(task?.subagentPhase).toBe('working');

    // And the member's status bag does NOT leak into the session-level usage —
    // the session's own watermark/model stays owned by the main agent's frame
    expect(events.some((e) => e.type === 'sessionUsageUpdated')).toBe(false);
  });

  it('should map the wire awaiting_approval phase onto the awaiting badge phase', () => {
    // Given a member that already started working
    const projector = createAgentProjector();
    const sessionId = 'session-1';
    spawnedMember(projector, sessionId);
    projector.project('subagent.started', { subagentId: MEMBER_ID }, sessionId);

    // When the member enters approval wait (CR4 wire phase)
    const events = projector.project('agent.status.updated', {
      agentId: MEMBER_ID,
      phase: 'awaiting_approval',
    }, sessionId);

    // Then the badge shows the awaiting-user phase (ADR-008 ①)
    const created = events.find((e) => e.type === 'taskCreated');
    expect(created?.type === 'taskCreated' ? created.task.subagentPhase : undefined).toBe('awaiting');
  });

  it('should ignore a member status frame without phase (v2 engines / older rust builds)', () => {
    // Given a queued member and a status frame that carries no `phase` — the
    // v2 TS engine's status bag and pre-CR4 rust builds omit it entirely
    const projector = createAgentProjector();
    const sessionId = 'session-1';
    spawnedMember(projector, sessionId);

    const events = projector.project('agent.status.updated', {
      agentId: MEMBER_ID,
      model: 'claude-sonnet-4.6',
      contextTokens: 10,
      maxContextTokens: 100,
    }, sessionId);

    // Then the frame is tolerated silently — no crash, no state churn, the
    // task row keeps its previous phase
    expect(events).toEqual([]);
    expect(projector.state(sessionId).subagentMeta.get(MEMBER_ID)?.subagentPhase).toBe('queued');
  });

  it('should ignore an unknown member phase value instead of corrupting the badge', () => {
    // Given a live member and a phase string the web has not learned (a future
    // engine vocabulary member)
    const projector = createAgentProjector();
    const sessionId = 'session-1';
    spawnedMember(projector, sessionId);

    const events = projector.project('agent.status.updated', {
      agentId: MEMBER_ID,
      phase: 'hovering',
    }, sessionId);

    // Then the foreign value never lands on AppTask.subagentPhase (the badge's
    // Record<AppSubagentPhase, number> counts must stay well-formed)
    expect(events).toEqual([]);
    expect(projector.state(sessionId).subagentMeta.get(MEMBER_ID)?.subagentPhase).toBe('queued');
  });

  it('should not resurrect a finished member row from a late status frame', () => {
    // Given a member whose lifecycle already decided the terminal state
    const projector = createAgentProjector();
    const sessionId = 'session-1';
    spawnedMember(projector, sessionId);
    projector.project('subagent.completed', { subagentId: MEMBER_ID, resultSummary: 'done' }, sessionId);

    // When a racing/late status frame arrives after the end (out-of-order WS
    // redelivery after a reconnect)
    const events = projector.project('agent.status.updated', {
      agentId: MEMBER_ID,
      phase: 'ended',
    }, sessionId);

    // Then the terminal state stays untouched — lifecycle events own the end
    expect(events).toEqual([]);
    expect(projector.state(sessionId).subagentMeta.get(MEMBER_ID)?.subagentPhase).toBe('completed');
  });

  it('should refresh session usage when the main agent status carries watermark', () => {
    // Given the main agent's structured status frame with the context
    // watermark (CR4 payload, main-attributed)
    const projector = createAgentProjector();
    const events = projector.project('agent.status.updated', {
      agentId: 'main',
      phase: 'running',
      contextTokens: 1,
      maxContextTokens: 2,
      usage: { inputOther: 1, output: 2, inputCacheRead: 3, inputCacheCreation: 4 },
    }, 'session-1');

    // Then the existing sessionUsageUpdated path fires with the watermark
    // applied (zero regression — the main arm reads the same keys as before)
    const usageEvent = events.find((e) => e.type === 'sessionUsageUpdated');
    expect(usageEvent?.type === 'sessionUsageUpdated' ? usageEvent.usage.contextTokens : undefined).toBe(1);
    expect(usageEvent?.type === 'sessionUsageUpdated' ? usageEvent.usage.contextLimit : undefined).toBe(2);
  });
});

describe('structured member suspension projection (P3b, ADR-011)', () => {
  const MEMBER_ID = 'agent-34d6376b-c9ed-4555-9f99-2256e024348d';

  function suspendedTask(reason: unknown) {
    const projector = createAgentProjector();
    const events = projector.project(
      'subagent.suspended',
      { subagentId: MEMBER_ID, reason },
      'session-1',
    );
    const created = events.find((e) => e.type === 'taskCreated');
    return created && created.type === 'taskCreated' ? created.task : null;
  }

  it('should project a structured approval suspension onto the awaiting phase when the raw reason carries kind approval', () => {
    // Given a raw subagent.suspended event whose reason is the ADR-011
    // structured object { kind: 'approval', request_id, tool_call_id }
    const task = suspendedTask({ kind: 'approval', request_id: 'r1', tool_call_id: 't1' });

    // Then the task lands on the event-driven awaiting phase and carries the
    // structured reason in camelCase with the gate ids intact
    expect(task?.subagentPhase).toBe('awaiting');
    expect(task?.suspendedReason).toEqual({ kind: 'approval', requestId: 'r1', toolCallId: 't1' });
  });

  it('should project a structured question suspension onto the awaiting phase when the raw reason carries kind question', () => {
    // Given a structured question suspension whose tool call id is absent
    const task = suspendedTask({ kind: 'question', request_id: 'q1' });

    // Then the task lands on awaiting with the question gate id and no
    // tool-call placeholder
    expect(task?.subagentPhase).toBe('awaiting');
    expect(task?.suspendedReason).toEqual({ kind: 'question', requestId: 'q1' });
  });

  it('should project a structured rate-limit suspension onto the backoff phase when the raw reason carries kind rate_limit', () => {
    // Given a structured rate-limit suspension (the swarm scheduler's requeue)
    const task = suspendedTask({ kind: 'rate_limit' });

    // Then the task lands on the backoff phase — distinguishable from waiting
    // on the user, per ADR-008 ①/ADR-011
    expect(task?.subagentPhase).toBe('backoff');
    expect(task?.suspendedReason).toEqual({ kind: 'rate_limit' });
  });

  it('should map a legacy string suspension reason onto the suspended phase when the raw reason is a string', () => {
    // Given the pre-ADR-011 free-form string (compat window — the brief's
    // ambiguity is pinned here: NO string sniffing, 'rate limit' text included)
    const task = suspendedTask('Provider rate limit; subagent requeued for retry.');

    // Then the legacy string maps to the plain suspended phase and passes
    // through verbatim
    expect(task?.subagentPhase).toBe('suspended');
    expect(task?.suspendedReason).toBe('Provider rate limit; subagent requeued for retry.');
  });

  it('should keep the member running while suspended so the lifecycle stays non-terminal', () => {
    // Given any suspension reason shape
    const task = suspendedTask('Provider rate limit; subagent requeued for retry.');

    // Then the task stays running — a later subagent.started resumption or a
    // terminal event decides the end
    expect(task?.status).toBe('running');
  });

  it('should project the same structured phase through the prefixed RPC event route', () => {
    // Given an event.subagent.suspended frame arriving via the RPC bridge (the
    // daemon's prefixed dialect — the classifier strips the prefix and projects)
    const event: RpcEvent = {
      type: 'event.subagent.suspended',
      sessionId: 'session-1',
      seq: 7,
      payload: { subagentId: MEMBER_ID, reason: { kind: 'approval', request_id: 'r1' } },
    };

    // When the bridge routes it through the projector
    const appEvents = routeRpcEventToAppEvents(createAgentProjector(), event);

    // Then the projected task carries the event-driven awaiting phase
    const created = appEvents.find((e) => e.type === 'taskCreated');
    expect(created?.type === 'taskCreated' ? created.task.subagentPhase : undefined).toBe('awaiting');
  });
});

// --- agent profile wire mapping (base-prompt override fields, D21/US-A8) ---

describe('toAppProfile (agent row wire → app shape)', () => {
  const baseWire = {
    name: 'agent',
    source: 'builtin' as const,
    builtin: true,
    essential: true,
    enabled: true,
    has_override: false,
  };

  it('should carry the override disclosure when SYSTEM.md exists', () => {
    // Given an essential row whose wire carries the override fields
    const wire = {
      ...baseWire,
      base_prompt_override: true,
      base_prompt_template: 'CUSTOM_LAYER ${base_prompt}',
    };

    // When the row maps onto the app shape
    const app = toAppProfile(wire);

    // Then both fields survive the mapping
    expect(app.basePromptOverride).toBe(true);
    expect(app.basePromptTemplate).toBe('CUSTOM_LAYER ${base_prompt}');
  });

  it('should keep the fields absent when no override exists', () => {
    // Given an essential row without the override
    const wire = { ...baseWire, base_prompt_override: false };

    const app = toAppProfile(wire);

    // Then the flag maps but the template stays absent
    expect(app.basePromptOverride).toBe(false);
    expect(app.basePromptTemplate).toBeUndefined();
  });
});

// ---------------------------------------------------------------------------
// session lastUsedAt mapping (event-delivery ADR-003 / SDR-014)
// ---------------------------------------------------------------------------

describe('session lastUsedAt mapping (event-delivery ADR-003)', () => {
  /** A full v1 WireSession fixture (snake_case) — only the fields the
   *  session mapper reads, per the WireSession interface. */
  function makeWireSession(overrides: Record<string, unknown> = {}): WireSession {
    return {
      id: 's1',
      title: 'session one',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-02-01T00:00:00Z',
      busy: false,
      archived: false,
      metadata: { cwd: '/tmp/w' },
      agent_config: { model: 'model-a' },
      usage: {
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        total_cost_usd: 0,
        context_tokens: 0,
        context_limit: 0,
        turn_count: 0,
      },
      permission_rules: [],
      message_count: 1,
      last_seq: 0,
      ...overrides,
    };
  }

  it('should map the v1 wire last_used_at onto the session when present', () => {
    const wire = makeWireSession({ last_used_at: '2026-03-01T00:00:00Z' });
    const mapped = toAppSession(wire);
    expect(mapped.lastUsedAt).toBe('2026-03-01T00:00:00Z');
    expect(mapped.updatedAt).toBe(wire.updated_at);
  });

  it('should accept the camelCase spelling on the v1 wire (dual-dialect tolerance)', () => {
    const wire = makeWireSession({ lastUsedAt: '2026-03-02T00:00:00Z' });
    const mapped = toAppSession(wire);
    expect(mapped.lastUsedAt).toBe('2026-03-02T00:00:00Z');
  });

  it('should leave lastUsedAt undefined when the v1 wire omits it', () => {
    const mapped = toAppSession(makeWireSession());
    expect(mapped.lastUsedAt).toBeUndefined();
  });

  it('should keep the existing lastUsedAt when a snapshot view omits it (legacy engines)', () => {
    // mergeSnapshotSession's preserve-white rule: a snapshot that does not
    // carry lastUsedAt (older engines) must not wipe the record's value.
    const existing = toAppSession(
      makeWireSession({ last_used_at: '2026-03-01T00:00:00Z' }),
    );
    const snapshot = toAppSession(makeWireSession());
    const merged = mergeSnapshotSession(existing, snapshot, true);
    expect(merged.lastUsedAt).toBe('2026-03-01T00:00:00Z');
  });

  it('should adopt the snapshot lastUsedAt when the snapshot carries it', () => {
    const existing = toAppSession(
      makeWireSession({ last_used_at: '2026-03-01T00:00:00Z' }),
    );
    const snapshot = toAppSession(
      makeWireSession({ last_used_at: '2026-04-01T00:00:00Z' }),
    );
    const merged = mergeSnapshotSession(existing, snapshot, true);
    expect(merged.lastUsedAt).toBe('2026-04-01T00:00:00Z');
  });

  it('should keep the pin when a snapshot view carries no pin fields', () => {
    // The snapshot view has no pin trio, so the mapper degrades it to
    // `pinned: false`. Spreading it unpinned the record the moment a session was
    // opened — the row silently left the sidebar's pinned section while the
    // engine row still said pinned.
    const existing = {
      ...toAppSession(makeWireSession()),
      pinned: true,
      pinnedAt: '2026-03-01T00:00:00Z',
      pinColor: 'blue' as const,
    };
    const snapshot = toAppSession(makeWireSession());

    const merged = mergeSnapshotSession(existing, snapshot, true);

    expect(merged.pinned, '打开会话不应取消置顶').toBe(true);
    expect(merged.pinnedAt, '置顶时刻应保留').toBe('2026-03-01T00:00:00Z');
    expect(merged.pinColor, '置顶颜色应保留').toBe('blue');
  });

  it('should keep an unpinned session unpinned when a snapshot view carries no pin fields', () => {
    const existing = toAppSession(makeWireSession());
    const snapshot = toAppSession(makeWireSession());
    const merged = mergeSnapshotSession(existing, snapshot, true);
    expect(merged.pinned).toBe(false);
  });
});

describe('v2 session view lastUsedAt mapping (event-delivery ADR-003)', () => {
  it('should map the wire lastUsedAt onto the session view when present', () => {
    // v2 path: ws-rpc-api.ts's toAppSession (RpcSessionView, camelCase).
    const view = makeRpcSessionView({ lastUsedAt: '2026-03-01T00:00:00Z' });
    const mapped = toAppSessionFromRpcView(view);
    expect(mapped.lastUsedAt).toBe('2026-03-01T00:00:00Z');
    expect(mapped.updatedAt).toBe(view.updatedAt);
  });

  it('should leave lastUsedAt undefined when the wire omits it (legacy engines)', () => {
    const mapped = toAppSessionFromRpcView(makeRpcSessionView());
    expect(mapped.lastUsedAt).toBeUndefined();
  });

  /** A full RpcSessionView fixture per the ws-rpc-api.ts interface —
   *  camelCase, the actual v2 wire shape the rust engine serializes. */
  function makeRpcSessionView(
    overrides: Record<string, unknown> = {},
  ): Parameters<typeof toAppSessionFromRpcView>[0] {
    return {
      id: 's1',
      title: 'session one',
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-02-01T00:00:00Z',
      agentCount: 1,
      busy: false,
      archived: false,
      cwd: '/tmp/w',
      model: 'model-a',
      messageCount: 1,
      lastSeq: 0,
      ...overrides,
    };
  }
});

// ---------------------------------------------------------------------------
// toAppRetentionEntry (retention.list wire row → app shape, ADR-010)
// ---------------------------------------------------------------------------

describe('toAppRetentionEntry (retention.list wire → app shape)', () => {
  it('should map the snake_case wire row onto the camelCase app shape when a full row arrives', () => {
    const mapped = toAppRetentionEntry({
      session_id: 's-1',
      title: 'A task',
      workspace: '/ws',
      created_at: '2025-12-01T00:00:00Z',
      archived_at: '2026-01-01T00:00:00Z',
      compressed_at: null,
      current_size_bytes: 2048,
      saved_bytes: null,
      compressed_days: null,
    });
    expect(mapped).toEqual({
      sessionId: 's-1',
      title: 'A task',
      workspace: '/ws',
      createdAt: '2025-12-01T00:00:00Z',
      archivedAt: '2026-01-01T00:00:00Z',
      compressedAt: null,
      currentSizeBytes: 2048,
      savedBytes: null,
      compressedDays: null,
    });
  });

  it('should answer an empty createdAt when the wire row predates the field', () => {
    // ADR-010: the unreadable-state stamp degrades to '' (unknown sinks
    // last when sorting) rather than surfacing `undefined` to the app.
    const wireRow = {
      session_id: 's-1',
      title: 'A task',
      workspace: '/ws',
      created_at: undefined,
      archived_at: null,
      compressed_at: null,
      current_size_bytes: 2048,
      saved_bytes: null,
      compressed_days: null,
    } as unknown as Parameters<typeof toAppRetentionEntry>[0];
    const mapped = toAppRetentionEntry(wireRow);
    expect(mapped.createdAt).toBe('');
  });
});

// ---------------------------------------------------------------------------
// SDR-009 / ADR-012 — approval payload inseparability
// ---------------------------------------------------------------------------

describe('approval payload inseparability (SDR-009 / ADR-012)', () => {
  // SDR-009 red test 1: the broadcast event alone must be self-sufficient —
  // a frame carrying ONLY the event payload must route to a full approval
  // card (command text + cwd), not a tool-name-only generic row.
  it('should render the full command card when only the broadcast event frame is available', () => {
    const frame = {
      type: 'event.approval.requested',
      sessionId: 's1',
      payload: {
        requestId: 'req-evt-1',
        agentId: 'agent-1',
        toolName: 'Bash',
        action: 'run `cargo test -p mirri-core`',
        tool_call_id: 'c1',
        display: { kind: 'command', command: 'cargo test -p mirri-core', cwd: '/repo/rust' },
        hint: { kind: 'resolved_fact', text: 'this URL actually resolves to a private address' },
      },
    };
    const events = routeRpcEventToAppEvents(createAgentProjector(), frame as never);
    const approvalEvent = events.find((e) => e.type === 'approvalRequested');
    expect(approvalEvent).toBeDefined();
    if (approvalEvent?.type !== 'approvalRequested') throw new Error('expected approvalRequested');
    expect(approvalEvent.approval.display).toEqual({
      kind: 'command',
      command: 'cargo test -p mirri-core',
      cwd: '/repo/rust',
    });
    const block = buildApprovalBlock(approvalEvent.approval);
    expect(block.kind).toBe('shell');
    // ADR-012: the two-variant hint rides the event line (T3 emits, T7
    // reads) — red today because no mapper reads `hint` yet.
    expect(approvalEvent.approval.hint).toEqual({
      kind: 'resolved_fact',
      text: 'this URL actually resolves to a private address',
    });
  });

  // SDR-009 red test 2: the replayed approval.ask notification (id-less, no
  // session frame) must be consumed — two gates currently drop it (the
  // no-sessionId early return, then the unknown-type default branch).
  it('should consume the replayed approval payload when it arrives as an id-less notification', () => {
    const frame = {
      type: 'approval.ask',
      sessionId: 's1', // the api layer injects lastSessionId before routing (T7 Step 2)
      payload: {
        request_id: 'req-replay-1',
        tool_name: 'Bash',
        tool_call_id: 'c9',
        action: 'run `make build`',
        display: { kind: 'command', command: 'make build', cwd: '/repo' },
      },
    };
    const events = routeRpcEventToAppEvents(createAgentProjector(), frame as never);
    expect(events.length).toBeGreaterThan(0);
    const approvalEvent = events.find((e) => e.type === 'approvalRequested');
    expect(approvalEvent).toBeDefined();
    if (approvalEvent?.type !== 'approvalRequested') throw new Error('expected approvalRequested');
    expect(approvalEvent.approval.display).toEqual({
      kind: 'command',
      command: 'make build',
      cwd: '/repo',
    });
  });

  // F2 companion: the sessionless frame (BEFORE the api layer injects the
  // session id) is routable, not dropped — this pins gate one (the
  // routability check the api layer's early return delegates to).
  it('should keep the sessionless replayed ask routable when no session id was injected yet', () => {
    const frame = {
      type: 'approval.ask',
      sessionId: undefined,
      payload: {
        request_id: 'req-replay-2',
        tool_name: 'Bash',
        tool_call_id: 'c10',
        action: 'run `make test`',
        display: { kind: 'command', command: 'make test', cwd: '/repo' },
      },
    };
    // Gate one is the shared routability predicate (T7 Step 2 item 3).
    expect(isSessionlessFrameRoutable('approval.ask')).toBe(true);
    // And with a session id injected the full chain routes the payload.
    const events = routeRpcEventToAppEvents(createAgentProjector(), { ...frame, sessionId: 's1' } as never);
    expect(events.some((e) => e.type === 'approvalRequested')).toBe(true);
  });

  // ADR-012 decision 6: the event line's payload must pass the contract
  // schema — mapping correctness AND completeness are both enforced.
  it('should pass the approval event schema when the engine-shaped event payload is parsed', async () => {
    const { approvalEventPayloadSchema } = await import('@mirri-ai/protocol');
    const parsed = approvalEventPayloadSchema.parse({
      requestId: 'req-evt-3',
      agentId: 'agent-1',
      toolName: 'Bash',
      action: 'run `ls -la`',
      tool_call_id: 'c2',
      display: { kind: 'command', command: 'ls -la', cwd: '/repo' },
    });
    expect(parsed.display).toEqual({ kind: 'command', command: 'ls -la', cwd: '/repo' });
  });
});
