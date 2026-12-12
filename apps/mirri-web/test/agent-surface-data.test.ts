// apps/mirri-web/test/agent-surface-data.test.ts
// Spec for the agent surface's data projection (ADR-013 ③/④/⑥): which members
// belong to which surface, which member a surface focuses, and where that
// member's narrative comes from — the live task store while it runs, its own
// journal (the member-scoped `message.list`) once it settles.
//
// The journal read is the part most likely to regress: the task store clones
// every row on each WS frame, so a watcher keyed on the member OBJECT refetches
// on every unrelated event (the detail panel's regression, useDetailPanel.ts).
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, nextTick, ref, type Ref } from 'vue';
import { flushPromises } from '@vue/test-utils';
import { UNCLASSIFIED_SURFACE_ID } from '../src/lib/agentSurfaces';
import type { AppMessage, AppTask } from '../src/api/types';
import type { SwarmMember } from '../src/composables/swarmGroups';
import { useAgentSurfaceData } from '../src/composables/useAgentSurfaceData';

const apiMock = vi.hoisted(() => ({
  listMessages: vi.fn(),
}));

vi.mock('../src/api', () => ({
  getMirriWebApi: () => apiMock,
}));

function subagent(over: Partial<AppTask> & { id: string }): AppTask {
  return {
    sessionId: 's1',
    kind: 'subagent',
    description: over.id,
    status: 'running',
    createdAt: '2026-12-09T00:00:00Z',
    ...over,
  } as AppTask;
}

function settled(over: Partial<AppTask> & { id: string }): AppTask {
  return subagent({ status: 'completed', subagentPhase: 'completed', ...over });
}

function message(id: string, text: string): AppMessage {
  return {
    id,
    sessionId: 's1',
    role: 'assistant',
    content: [{ type: 'text', text }],
    createdAt: '2026-12-09T00:00:00Z',
  };
}

function messageFor(agentId: string): AppMessage {
  return message(`m-${agentId}`, `journal of ${agentId}`);
}

function textOf(blocks: { kind: string }[]): string[] {
  return blocks.flatMap((b) => (b.kind === 'text' ? [(b as { text: string }).text] : []));
}

/** Members of a bucket, in the surf's own order — a convenience for asserts. */
function membersOf(data: ReturnType<typeof useAgentSurfaceData>, id: string): SwarmMember[] {
  return data.membersBySurface.value.get(id) ?? [];
}

function setup(tasks: Ref<AppTask[]>, sessionId: Ref<string | undefined> = ref('s1' as string | undefined)) {
  return useAgentSurfaceData(computed(() => tasks.value), computed(() => sessionId.value));
}

beforeEach(() => {
  apiMock.listMessages.mockImplementation(async (_sid: string, input: { agentId?: string }) => ({
    items: [messageFor(input.agentId ?? '?')],
    hasMore: false,
  }));
});

afterEach(() => {
  vi.clearAllMocks();
});

describe('useAgentSurfaceData', () => {
  it('should bucket a member with no batch key into the unmapped surface', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'orphan' })]);
    const data = setup(tasks);
    await nextTick();

    expect([...data.membersBySurface.value.keys()]).toEqual([UNCLASSIFIED_SURFACE_ID]);
    expect(membersOf(data, UNCLASSIFIED_SURFACE_ID).map((m) => m.id)).toEqual(['orphan']);
  });

  it('should keep same-batch members on one surface and never leak them into another', async () => {
    const tasks = ref<AppTask[]>([
      subagent({ id: 'a', parentToolCallId: 'b1' }),
      subagent({ id: 'b', parentToolCallId: 'b1' }),
      subagent({ id: 'c', parentToolCallId: 'b2' }),
    ]);
    const data = setup(tasks);
    await nextTick();

    expect([...data.membersBySurface.value.keys()].sort()).toEqual(['b1', 'b2']);
    expect(membersOf(data, 'b1').map((m) => m.id).sort()).toEqual(['a', 'b']);
    expect(membersOf(data, 'b2').map((m) => m.id)).toEqual(['c']);
  });

  it('should not derive members from non-subagent tasks', async () => {
    const tasks = ref<AppTask[]>([
      subagent({ id: 'a', parentToolCallId: 'b1' }),
      { ...subagent({ id: 'bash' }), kind: 'bash' },
    ]);
    const data = setup(tasks);
    await nextTick();

    expect(membersOf(data, 'b1').map((m) => m.id)).toEqual(['a']);
    expect(data.membersBySurface.value.has(UNCLASSIFIED_SURFACE_ID)).toBe(false);
  });

  it('should read a live member from its task segments and steps without touching the journal', async () => {
    const tasks = ref<AppTask[]>([
      subagent({
        id: 'live',
        parentToolCallId: 'b1',
        segments: [{ id: 'seg-1', kind: 'text', text: 'streaming so far', seq: 1 }],
        steps: [
          { id: 'call-1', name: 'Read', arg: 'a.ts', status: 'ok', outputLines: [], seq: 2 },
        ],
      }),
    ]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();

    expect(apiMock.listMessages).not.toHaveBeenCalled();
    expect(membersOf(data, 'b1')).toHaveLength(1);
    expect(textOf(data.blocksFor('b1'))).toEqual(['streaming so far']);
    expect(data.blocksFor('b1').map((b) => b.kind)).toEqual(['text', 'tool']);
    expect(data.historyLoadingFor('b1')).toBe(false);
  });

  it('should stream only the trailing block of a live member', async () => {
    const tasks = ref<AppTask[]>([
      subagent({
        id: 'live',
        parentToolCallId: 'b1',
        segments: [
          { id: 'seg-1', kind: 'text', text: 'first', seq: 1 },
          { id: 'seg-2', kind: 'text', text: 'second', seq: 2 },
        ],
      }),
    ]);
    const data = setup(tasks);
    await nextTick();

    let blocks = data.blocksFor('b1');
    expect(blocks.map((b) => b.kind)).toEqual(['text']);
    expect(blocks.map((b) => data.isStreamingFor('b1')(b))).toEqual([true]);

    // A tool card landing past the text settles the text block on the spot:
    // only the trailing text can still be growing, and a tool card never is.
    tasks.value = [
      subagent({
        id: 'live',
        parentToolCallId: 'b1',
        segments: [
          { id: 'seg-1', kind: 'text', text: 'first', seq: 1 },
          { id: 'seg-2', kind: 'text', text: 'second', seq: 2 },
        ],
        steps: [{ id: 'call-1', name: 'Read', arg: 'a.ts', status: 'running', outputLines: [], seq: 3 }],
      }),
    ];
    await nextTick();
    blocks = data.blocksFor('b1');
    expect(blocks.map((b) => b.kind)).toEqual(['text', 'tool']);
    expect(blocks.map((b) => data.isStreamingFor('b1')(b))).toEqual([false, false]);
  });

  it('should never stream a settled member', async () => {
    const tasks = ref<AppTask[]>([settled({ id: 'done', parentToolCallId: 'b1' })]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();

    const blocks = data.blocksFor('b1');
    expect(blocks.length).toBeGreaterThan(0);
    expect(blocks.some((b) => data.isStreamingFor('b1')(b))).toBe(false);
  });

  it('should fetch the journal exactly once for a settled member', async () => {
    const tasks = ref<AppTask[]>([settled({ id: 'done', parentToolCallId: 'b1' })]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();

    expect(apiMock.listMessages).toHaveBeenCalledTimes(1);
    expect(apiMock.listMessages).toHaveBeenCalledWith('s1', { agentId: 'done' });
    expect(textOf(data.blocksFor('b1'))).toEqual(['journal of done']);

    // A second identical frame must not refetch: the journal is already there.
    tasks.value = tasks.value.map((t) => ({ ...t }));
    await nextTick();
    await flushPromises();
    expect(apiMock.listMessages).toHaveBeenCalledTimes(1);
  });

  it('should not refetch when an unrelated frame replaces every task object', async () => {
    const tasks = ref<AppTask[]>([settled({ id: 'done', parentToolCallId: 'b1' })]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();
    expect(apiMock.listMessages).toHaveBeenCalledTimes(1);

    // The store's exact behaviour: every row of the array is a fresh clone on
    // every WS event, including frames that never mention this member.
    tasks.value = tasks.value.map((t) => ({ ...t }));
    await nextTick();
    await flushPromises();
    tasks.value = [...tasks.value, subagent({ id: 'bash', kind: 'bash' } as Partial<AppTask> & { id: string })];
    await nextTick();
    await flushPromises();

    expect(apiMock.listMessages).toHaveBeenCalledTimes(1);
  });

  it('should load the journal when a member settles after running live', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'm', parentToolCallId: 'b1' })]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();
    expect(apiMock.listMessages).not.toHaveBeenCalled();

    tasks.value = [settled({ id: 'm', parentToolCallId: 'b1' })];
    await nextTick();
    await flushPromises();

    expect(apiMock.listMessages).toHaveBeenCalledTimes(1);
    expect(apiMock.listMessages).toHaveBeenCalledWith('s1', { agentId: 'm' });
    expect(textOf(data.blocksFor('b1'))).toEqual(['journal of m']);
  });

  it('should fetch each settled member of a multi-member batch independently', async () => {
    const tasks = ref<AppTask[]>([
      settled({ id: 'a', parentToolCallId: 'b1', description: 'A' }),
      settled({ id: 'b', parentToolCallId: 'b1', description: 'B' }),
    ]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();

    expect(apiMock.listMessages).toHaveBeenCalledTimes(2);
    expect(apiMock.listMessages.mock.calls.map((c) => c[1])).toEqual(
      expect.arrayContaining([{ agentId: 'a' }, { agentId: 'b' }]),
    );

    data.selectMember('b1', 'b');
    expect(textOf(data.blocksFor('b1'))).toEqual(['journal of b']);
    data.selectMember('b1', 'a');
    expect(textOf(data.blocksFor('b1'))).toEqual(['journal of a']);
  });

  it('should not fetch a journal without a session id, and fetch once it arrives', async () => {
    const sessionId = ref<string | undefined>(undefined);
    const tasks = ref<AppTask[]>([settled({ id: 'done', parentToolCallId: 'b1' })]);
    const data = setup(tasks, sessionId);
    await nextTick();
    await flushPromises();
    expect(apiMock.listMessages).not.toHaveBeenCalled();

    sessionId.value = 's2';
    await nextTick();
    await flushPromises();
    expect(apiMock.listMessages).toHaveBeenCalledTimes(1);
    expect(apiMock.listMessages).toHaveBeenCalledWith('s2', { agentId: 'done' });
    expect(textOf(data.blocksFor('b1'))).toEqual(['journal of done']);
  });

  it('should render no narrative rather than a failure when the journal fetch fails', async () => {
    apiMock.listMessages.mockRejectedValueOnce(new Error('boom'));
    const tasks = ref<AppTask[]>([settled({ id: 'done', parentToolCallId: 'b1' })]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();

    expect(data.blocksFor('b1')).toEqual([]);
    expect(data.historyLoadingFor('b1')).toBe(false);
  });

  it('should focus the awaiting member over the first member of the batch', async () => {
    const tasks = ref<AppTask[]>([
      settled({ id: 'done', parentToolCallId: 'b1', swarmIndex: 0 }),
      subagent({ id: 'waiting', parentToolCallId: 'b1', swarmIndex: 1, subagentPhase: 'awaiting' }),
    ]);
    const data = setup(tasks);
    await nextTick();

    expect(data.focusedMemberId('b1')).toBe('waiting');
  });

  it('should focus the first member when nobody is awaiting', async () => {
    const tasks = ref<AppTask[]>([
      subagent({ id: 'second', parentToolCallId: 'b1', swarmIndex: 1 }),
      subagent({ id: 'first', parentToolCallId: 'b1', swarmIndex: 0 }),
    ]);
    const data = setup(tasks);
    await nextTick();

    expect(data.focusedMemberId('b1')).toBe('first');
  });

  it('should return no focused member for a surface that has none', async () => {
    const data = setup(ref<AppTask[]>([]));
    await nextTick();

    expect(data.focusedMemberId('missing')).toBeUndefined();
    expect(data.blocksFor('missing')).toEqual([]);
    expect(data.historyLoadingFor('missing')).toBe(false);
  });

  it('should keep the user selection when the task store refreshes', async () => {
    const tasks = ref<AppTask[]>([
      settled({ id: 'a', parentToolCallId: 'b1', swarmIndex: 0 }),
      settled({ id: 'b', parentToolCallId: 'b1', swarmIndex: 1 }),
    ]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();
    expect(data.focusedMemberId('b1')).toBe('a');

    data.selectMember('b1', 'b');
    expect(data.focusedMemberId('b1')).toBe('b');

    // Every row is a fresh clone; the selection must not snap back to a.
    tasks.value = tasks.value.map((t) => ({ ...t }));
    await nextTick();
    expect(data.focusedMemberId('b1')).toBe('b');
    expect(textOf(data.blocksFor('b1'))).toEqual(['journal of b']);
  });

  it('should fall back to the default member when the chosen one leaves the batch', async () => {
    const tasks = ref<AppTask[]>([
      settled({ id: 'a', parentToolCallId: 'b1', swarmIndex: 0 }),
      settled({ id: 'b', parentToolCallId: 'b1', swarmIndex: 1 }),
    ]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();
    data.selectMember('b1', 'b');

    tasks.value = tasks.value.filter((t) => t.id !== 'b');
    await nextTick();
    expect(data.focusedMemberId('b1')).toBe('a');
  });

  it('should keep per-surface selections independent', async () => {
    const tasks = ref<AppTask[]>([
      settled({ id: 'a1', parentToolCallId: 'b1', swarmIndex: 0 }),
      settled({ id: 'b1m', parentToolCallId: 'b1', swarmIndex: 1 }),
      settled({ id: 'c1', parentToolCallId: 'b2', swarmIndex: 0 }),
      settled({ id: 'd1', parentToolCallId: 'b2', swarmIndex: 1 }),
    ]);
    const data = setup(tasks);
    await nextTick();
    await flushPromises();

    data.selectMember('b1', 'b1m');
    data.selectMember('b2', 'd1');
    expect(data.focusedMemberId('b1')).toBe('b1m');
    expect(data.focusedMemberId('b2')).toBe('d1');
  });
});
