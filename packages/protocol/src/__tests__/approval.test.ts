import { describe, it, expect } from 'vitest';

import {
  approvalDecisionSchema,
  approvalHintSchema,
  approvalScopeSchema,
  approvalRequestSchema,
  approvalResponseSchema,
  approvalEventPayloadSchema,
} from '../approval';
import {
  approvalResolveRequestSchema,
  approvalResolveResultSchema,
  approvalAlreadyResolvedDataSchema,
  listPendingApprovalsQuerySchema,
  listPendingApprovalsResponseSchema,
} from '../rest/approval';

describe('approvalDecisionSchema (SCHEMAS §6.1)', () => {
  it.each(['approved', 'rejected', 'cancelled'] as const)('accepts %s', (d) => {
    expect(approvalDecisionSchema.parse(d)).toBe(d);
  });

  it('rejects unknown decision', () => {
    expect(() => approvalDecisionSchema.parse('expired')).toThrow();
  });
});

describe('approvalScopeSchema', () => {
  it('accepts "session"', () => {
    expect(approvalScopeSchema.parse('session')).toBe('session');
  });

  it('rejects unknown scope', () => {
    expect(() => approvalScopeSchema.parse('workspace')).toThrow();
  });
});

describe('approvalRequestSchema (SCHEMAS §6.1)', () => {
  const base = {
    approval_id: '01J0000000APPROVAL',
    session_id: 'sess_x',
    tool_call_id: 'tc_1',
    tool_name: 'shell.run',
    action: 'Run `rm -rf foo/`',
    tool_input_display: { kind: 'command', command: 'rm -rf foo/' },
    created_at: '2026-06-04T10:30:00Z',
    expires_at: '2026-06-04T10:31:00Z',
  };

  it('accepts a full approval request', () => {
    const parsed = approvalRequestSchema.parse(base);
    expect(parsed.approval_id).toBe('01J0000000APPROVAL');
    expect(parsed.tool_call_id).toBe('tc_1');
  });

  it('should reject the approval request when tool_input_display kind is not canonical', () => {
    const exotic = { ...base, tool_input_display: { kind: 'future_unknown_kind', summary: 'hi' } };
    expect(() => approvalRequestSchema.parse(exotic)).toThrow();
  });

  it('should reject the approval request when tool_input_display uses a legacy v1 dialect kind', () => {
    const legacy = { ...base, tool_input_display: { kind: 'shell', command: 'ls' } };
    expect(() => approvalRequestSchema.parse(legacy)).toThrow();
  });

  it('accepts optional turn_id', () => {
    const parsed = approvalRequestSchema.parse({ ...base, turn_id: 42 });
    expect(parsed.turn_id).toBe(42);
  });

  it('normalizes timestamps', () => {
    const parsed = approvalRequestSchema.parse({
      ...base,
      created_at: '2026-06-04T18:30:00+08:00',
    });
    expect(parsed.created_at).toBe('2026-06-04T10:30:00.000Z');
  });

  it('rejects missing approval_id', () => {
    const { approval_id: _, ...rest } = base;
    void _;
    expect(() => approvalRequestSchema.parse(rest)).toThrow();
  });

  it('should accept a null expires_at when the read face omits the expiry', () => {
    const parsed = approvalRequestSchema.parse({ ...base, expires_at: null });
    expect(parsed.expires_at).toBeNull();
  });

  it('should accept the read face when expires_at is absent', () => {
    const { expires_at: _, ...rest } = base;
    void _;
    expect(approvalRequestSchema.parse(rest).expires_at).toBeUndefined();
  });

  it('should keep the display reachable through the legacy tool_input_display key when the snapshot row carries both keys', () => {
    const row = {
      ...base,
      expires_at: null,
      display: { kind: 'command', command: 'rm -rf foo/' },
    };
    const parsed = approvalRequestSchema.parse(row);
    expect(parsed.tool_input_display).toEqual({ kind: 'command', command: 'rm -rf foo/' });
  });
});

describe('approvalHintSchema (SDR-009 decision 4)', () => {
  it.each(['resolved_fact', 'protected_area'] as const)(
    'should accept the %s variant when it carries user-facing text',
    (kind) => {
      expect(approvalHintSchema.parse({ kind, text: 'touches a protected area' })).toEqual({
        kind,
        text: 'touches a protected area',
      });
    },
  );

  it('should reject a policy identifier dressed as a hint when the kind is outside the two-variant vocabulary', () => {
    expect(() => approvalHintSchema.parse({ kind: 'policy_name', text: 'sensitive-file' })).toThrow();
  });

  it('should reject an empty hint text when the kind is legal', () => {
    expect(() => approvalHintSchema.parse({ kind: 'resolved_fact', text: '' })).toThrow();
  });
});

describe('approvalEventPayloadSchema (ADR-012)', () => {
  const engineEvent = {
    requestId: 'req-evt-1',
    agentId: 'agent-1',
    toolName: 'Bash',
    action: 'run `cargo test -p mirri-core`',
    display: { kind: 'command', command: 'cargo test -p mirri-core', cwd: '/repo/rust' },
    tool_call_id: 'c1',
  };

  it('should parse the engine-shaped broadcast payload when only the self-sufficient content is present', () => {
    const parsed = approvalEventPayloadSchema.parse(engineEvent);
    expect(parsed.display).toEqual({
      kind: 'command',
      command: 'cargo test -p mirri-core',
      cwd: '/repo/rust',
    });
    expect(parsed.hint).toBeUndefined();
  });

  it('should accept the payload when it carries a hint and the engine approval-rule facet', () => {
    const parsed = approvalEventPayloadSchema.parse({
      ...engineEvent,
      hint: { kind: 'protected_area', text: 'this may trigger a system authorization prompt' },
      approval_rule: 'Bash(cargo test -p mirri-core)',
      turn_id: 3,
    });
    expect(parsed.hint?.kind).toBe('protected_area');
    expect(parsed.approval_rule).toBe('Bash(cargo test -p mirri-core)');
  });

  it('should accept the command display when the engine reports a danger fact', () => {
    const parsed = approvalEventPayloadSchema.parse({
      ...engineEvent,
      display: {
        kind: 'command',
        command: 'rm -rf /',
        danger: 'this command recursively force-deletes outside the workspace',
      },
    });
    expect(parsed.display).toMatchObject({ kind: 'command', command: 'rm -rf /' });
  });

  it.each(['requestId', 'toolName', 'action', 'display'] as const)(
    'should reject the payload when the mandatory %s field is missing',
    (field) => {
      const { [field]: _, ...rest } = engineEvent;
      void _;
      expect(() => approvalEventPayloadSchema.parse(rest)).toThrow();
    },
  );

  it('should reject the payload when the action text is blank', () => {
    expect(() => approvalEventPayloadSchema.parse({ ...engineEvent, action: '' })).toThrow();
  });

  it('should reject the payload when the display is not a canonical wire shape', () => {
    expect(() =>
      approvalEventPayloadSchema.parse({ ...engineEvent, display: { kind: 'shell', command: 'ls' } }),
    ).toThrow();
  });
});

describe('ToolInputDisplaySchema content guarantee (ADR-012 decision 2)', () => {
  it('should reject a generic display whose summary is blank', async () => {
    const { ToolInputDisplaySchema } = await import('../display');
    expect(() => ToolInputDisplaySchema.parse({ kind: 'generic', summary: '' })).toThrow();
  });
});

describe('approvalResponseSchema (SCHEMAS §6.1)', () => {
  it('accepts a minimal approval', () => {
    expect(approvalResponseSchema.parse({ decision: 'approved' })).toEqual({
      decision: 'approved',
    });
  });

  it('accepts full response with scope/feedback/selected_label', () => {
    const parsed = approvalResponseSchema.parse({
      decision: 'approved',
      scope: 'session',
      feedback: 'looks good',
      selected_label: 'Run command',
    });
    expect(parsed.scope).toBe('session');
    expect(parsed.feedback).toBe('looks good');
    expect(parsed.selected_label).toBe('Run command');
  });

  it('rejects unknown decision value', () => {
    expect(() => approvalResponseSchema.parse({ decision: 'maybe' })).toThrow();
  });
});

describe('approvalResolveRequestSchema (REST §3.6)', () => {
  it('aliases approvalResponseSchema', () => {
    const value = approvalResolveRequestSchema.parse({ decision: 'rejected', feedback: 'no' });
    expect(value.decision).toBe('rejected');
  });
});

describe('approvalResolveResultSchema (REST §3.6)', () => {
  it('requires resolved:true literal and ISO resolved_at', () => {
    const parsed = approvalResolveResultSchema.parse({
      resolved: true,
      resolved_at: '2026-06-04T10:31:00Z',
    });
    expect(parsed.resolved).toBe(true);
    expect(parsed.resolved_at).toBe('2026-06-04T10:31:00.000Z');
  });

  it('rejects resolved:false here (that path uses approvalAlreadyResolvedDataSchema)', () => {
    expect(() =>
      approvalResolveResultSchema.parse({ resolved: false, resolved_at: '2026-06-04T10:31:00Z' }),
    ).toThrow();
  });
});

describe('approvalAlreadyResolvedDataSchema (REST §3.6 idempotent 40902)', () => {
  it('accepts the idempotent shape', () => {
    expect(approvalAlreadyResolvedDataSchema.parse({ resolved: false })).toEqual({
      resolved: false,
    });
  });

  it('rejects resolved:true here', () => {
    expect(() => approvalAlreadyResolvedDataSchema.parse({ resolved: true })).toThrow();
  });
});

describe('listPendingApprovalsResponseSchema (REST pending recovery)', () => {
  const pendingApproval = {
    approval_id: '01J0000000APPROVAL',
    session_id: 'sess_x',
    tool_call_id: 'tc_1',
    tool_name: 'shell.run',
    action: 'Run `ls`',
    tool_input_display: { kind: 'command', command: 'ls' },
    created_at: '2026-06-04T10:30:00Z',
    expires_at: '2026-06-04T10:31:00Z',
  };

  it('accepts status=pending query', () => {
    expect(listPendingApprovalsQuerySchema.parse({ status: 'pending' })).toEqual({
      status: 'pending',
    });
  });

  it('rejects unsupported status query', () => {
    expect(() =>
      listPendingApprovalsQuerySchema.parse({ status: 'resolved' }),
    ).toThrow();
  });

  it('returns approval request items', () => {
    const parsed = listPendingApprovalsResponseSchema.parse({
      items: [pendingApproval],
    });
    expect(parsed.items[0]?.approval_id).toBe('01J0000000APPROVAL');
    expect(parsed.items[0]?.tool_input_display).toEqual({
      kind: 'command',
      command: 'ls',
    });
  });
});

describe('ToolInputDisplaySchema scheduled_task_create (ADR-022)', () => {
  it('should accept the structured creation display with every parameter the user judges', async () => {
    const { ToolInputDisplaySchema } = await import('../display');
    const parsed = ToolInputDisplaySchema.parse({
      kind: 'scheduled_task_create',
      cron: '15 10 * * 1-5',
      timezone: 'Asia/Tokyo',
      workspace_id: 'wd_demo',
      permission_mode: 'manual',
      title: 'Pick Up Review',
      prompt: 'review tickets',
      recurring: true,
    });
    expect(parsed.kind).toBe('scheduled_task_create');
  });

  it('should reject a creation display that omits the cron expression', async () => {
    const { ToolInputDisplaySchema } = await import('../display');
    expect(() =>
      ToolInputDisplaySchema.parse({
        kind: 'scheduled_task_create',
        workspace_id: 'wd_demo',
        prompt: 'p',
        recurring: true,
      }),
    ).toThrow();
  });
});
