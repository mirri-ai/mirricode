import { describe, expect, it } from 'vitest';
import { nextTick, ref } from 'vue';
import {
  agentSurfaceCandidates,
  pruneOpenIds,
  resolveSurfaceKey,
  visibleSurfaces,
} from '../src/lib/agentSurfaces';
import { useConversationSurfaces } from '../src/composables/useConversationSurfaces';
import { subagentDockGroups } from '../src/lib/subagentDockGroups';
import type { AppTask } from '../src/api/types';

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

describe('agentSurfaceCandidates', () => {
  it('should create one surface per parent tool call when several members share a batch', () => {
    const tasks = [
      subagent({ id: 'a', parentToolCallId: 'batch-1' }),
      subagent({ id: 'b', parentToolCallId: 'batch-1' }),
      subagent({ id: 'c', parentToolCallId: 'batch-2' }),
    ];
    const surfaces = agentSurfaceCandidates(tasks);
    expect(surfaces.map((s) => s.id).sort()).toEqual(['batch-1', 'batch-2']);
    expect(surfaces.find((s) => s.id === 'batch-1')?.total).toBe(2);
  });

  it('should omit the done/total count when a batch has a single member', async () => {
    const s = useConversationSurfaces(
      ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]),
      ref('s1'),
    );
    s.open('b1');
    await nextTick();
    const tab = s.tabItems.value.find((item) => item.id === 'b1');
    expect(tab).toBeDefined();
    expect(tab?.count).toBeUndefined();
  });

  it('should report the attention phase when any member waits on the user', () => {
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1', subagentPhase: 'awaiting' }),
      subagent({ id: 'b', parentToolCallId: 'b1', status: 'running' }),
    ]);
    expect(surfaces[0].phase).toBe('attention');
  });

  it('should fold members without a parent tool call into one unclassified surface', () => {
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a' }),
      subagent({ id: 'b' }),
    ]);
    expect(surfaces).toHaveLength(1);
    expect(surfaces[0].id).toBe('unmapped');
    expect(surfaces[0].unclassified).toBe(true);
    expect(surfaces[0].total).toBe(2);
  });

  it('should ignore non-subagent tasks', () => {
    const surfaces = agentSurfaceCandidates([
      { id: 'x', sessionId: 's1', kind: 'bash', description: 'ls', status: 'running', createdAt: '2026-12-09T00:00:00Z' } as AppTask,
    ]);
    expect(surfaces).toEqual([]);
  });
});

describe('visibleSurfaces', () => {
  it('should show only opened surfaces when the opened set is a whitelist', () => {
    const all = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1' }),
      subagent({ id: 'b', parentToolCallId: 'b2' }),
    ]);
    const visible = visibleSurfaces(all, new Set(['b1']));
    expect(visible.map((s) => s.id)).toEqual(['b1']);
  });

  it('should show nothing when nothing is opened', () => {
    const all = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1' }),
    ]);
    expect(visibleSurfaces(all, new Set())).toEqual([]);
  });
});

describe('pruneOpenIds', () => {
  it('should clear the open record when the batch disappears from the data', () => {
    const opened = new Set(['gone', 'still-here']);
    const alive = [{ id: 'still-here', kind: 'agent', unclassified: false, label: 'L', phase: 'running', done: 0, total: 1 }] as const;
    pruneOpenIds([...alive], opened);
    expect([...opened]).toEqual(['still-here']);
  });
});

describe('useConversationSurfaces', () => {
  it('should open and activate a surface when open is called even if it was closed before', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    s.close('b1');
    s.open('b1');
    await nextTick();
    expect(s.activeId.value).toBe('b1');
    expect(s.surfaces.value.map((x) => x.id)).toEqual(['b1']);
  });

  it('should drop the tab but keep the data when close is called and reopen immediately', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    await nextTick();
    s.close('b1');
    await nextTick();
    expect(s.surfaces.value).toEqual([]);
    expect(s.activeId.value).toBe('main');
    // Reopening needs no event and no wait: the batch data was never dropped.
    s.open('b1');
    await nextTick();
    expect(s.surfaces.value.map((x) => x.id)).toEqual(['b1']);
    expect(s.activeId.value).toBe('b1');
  });

  it('should not add a tab when a batch merely appears in the data', async () => {
    const tasks = ref<AppTask[]>([]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    tasks.value = [subagent({ id: 'a', parentToolCallId: 'b1' })];
    await nextTick();
    expect(s.tabItems.value).toEqual([]);
  });

  it('should not open a closed tab when a member starts waiting', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    s.close('b1');
    await nextTick();
    tasks.value = [subagent({ id: 'a', parentToolCallId: 'b1', subagentPhase: 'awaiting' })];
    await nextTick();
    expect(s.surfaces.value).toEqual([]);
  });

  it('should keep a closed batch out of the strip but report it waiting when a new member parks', async () => {
    // Given a batch opened, then closed, and then a second member joining it
    // already parked on the user (both members are background delegations, the
    // only kind the dock lists)
    const tasks = ref<AppTask[]>([
      subagent({ id: 'a', parentToolCallId: 'b1', runInBackground: true }),
    ]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    s.close('b1');
    await nextTick();
    tasks.value = [
      subagent({ id: 'a', parentToolCallId: 'b1', runInBackground: true }),
      subagent({
        id: 'b',
        parentToolCallId: 'b1',
        runInBackground: true,
        subagentPhase: 'awaiting',
      }),
    ];
    await nextTick();

    // Then the wait does NOT reopen the tab — the whitelist has no revival
    // rule, so only an explicit open can put a batch back on the strip
    expect(s.tabItems.value).toEqual([]);
    expect(s.activeId.value).toBe('main');
    // …and the wait still reaches the user through the dock instead: the same
    // batch is attention there, which is what lights the pill badge (US2.9)
    const groups = subagentDockGroups(tasks.value);
    expect(groups.find((group) => group.id === 'b1')?.phase).toBe('attention');
    // The entry stays live, so the user can still open it in one click
    expect(s.hasCandidate('b1')).toBe(true);
  });

  it('should keep each session open set separate', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const session = ref('s1');
    const s = useConversationSurfaces(tasks, session);
    s.open('b1');
    await nextTick();
    expect(s.surfaces.value.map((x) => x.id)).toEqual(['b1']);
    session.value = 's2';
    await nextTick();
    expect(s.surfaces.value).toEqual([]);
  });

  it('should keep an opened tab when the user returns to its session', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const session = ref('s1');
    const s = useConversationSurfaces(tasks, session);
    s.open('b1');
    await nextTick();
    session.value = 's2';
    await nextTick();
    expect(s.surfaces.value).toEqual([]);
    session.value = 's1';
    await nextTick();
    expect(s.surfaces.value.map((x) => x.id)).toEqual(['b1']);
  });

  it('should clear open records when the batch disappears from the data', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    await nextTick();
    tasks.value = [];
    await nextTick();
    expect(s.surfaces.value).toEqual([]);
    // The same batch key coming back is a new batch: the dead open record is
    // gone, so the tab does not reappear on its own.
    tasks.value = [subagent({ id: 'a', parentToolCallId: 'b1' })];
    await nextTick();
    expect(s.surfaces.value).toEqual([]);
  });

  it('should resolve hasCandidate for a closed batch so open entries are never swallowed', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    s.close('b1');
    await nextTick();
    expect(s.surfaces.value).toEqual([]);
    expect(s.hasCandidate('b1')).toBe(true);
    expect(s.hasCandidate('nope')).toBe(false);
  });

  it('should stay on the main surface when open names a batch that does not exist', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('nope');
    await nextTick();
    // Without the guard the active id would dangle on a surface nobody can see:
    // the Set key was never added, so the visible-set watcher cannot correct it.
    expect(s.activeId.value).toBe('main');
    expect(s.surfaces.value).toEqual([]);
    expect(s.tabItems.value).toEqual([]);
  });
});

describe('useConversationSurfaces tabItems (SDR-012)', () => {
  it('should pin the main tab first and make it unclosable when a batch is opened', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    await nextTick();
    const main = s.tabItems.value[0];
    expect(main?.id).toBe('main');
    expect(main?.closable).toBe(false);
    expect(main?.phase).toBe('idle');
    expect(main?.attention).toBe(false);
    // The batch tab follows the pinned main tab.
    expect(s.tabItems.value[1]?.id).toBe('b1');
  });

  it('should render no tabs at all when nothing is opened', async () => {
    // A batch exists, but nobody opened it: zero extra chrome.
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    await nextTick();
    expect(s.tabItems.value).toEqual([]);
  });

  it('should drop the main tab when the last batch tab is closed', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    await nextTick();
    s.close('b1');
    await nextTick();
    expect(s.tabItems.value).toEqual([]);
  });

  it('should label the main tab with the session title when provided', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'), ref('Audit sweep'));
    s.open('b1');
    await nextTick();
    expect(s.tabItems.value[0]?.label).toBe('Audit sweep');
  });

  it('should keep the main tab pinned at the head while a batch tab is active', async () => {
    const tasks = ref<AppTask[]>([subagent({ id: 'a', parentToolCallId: 'b1' })]);
    const s = useConversationSurfaces(tasks, ref('s1'));
    s.open('b1');
    await nextTick();
    expect(s.tabItems.value[0]?.id).toBe('main'); // still pinned at the head
    expect(s.activeId.value).toBe('b1'); // aria-selected comes from activeId, not order
  });
});

describe('batch phase aggregation (mirrors the delegation card)', () => {
  it('should report error when a member failed even if another one waits on the user', () => {
    // A parked approval must not hide a real failure — the same rule the
    // delegation card applies ("等待不掩盖真实失败").
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1', subagentPhase: 'awaiting' }),
      subagent({ id: 'b', parentToolCallId: 'b1', status: 'failed' }),
    ]);
    expect(surfaces[0].phase).toBe('error');
  });

  it('should report attention when someone waits and nobody has finished', () => {
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1', subagentPhase: 'awaiting' }),
      subagent({ id: 'b', parentToolCallId: 'b1', subagentPhase: 'working' }),
    ]);
    expect(surfaces[0].phase).toBe('attention');
  });

  it('should report running when the only odd member is rate-limit backing off', () => {
    // backoff is a sub-state of a RUNNING member, not a wait for the user.
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1', subagentPhase: 'backoff' }),
    ]);
    expect(surfaces[0].phase).toBe('running');
  });

  it('should report running when a member is suspended by the engine', () => {
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1', subagentPhase: 'suspended' }),
    ]);
    expect(surfaces[0].phase).toBe('running');
  });

  it('should report ok when every member reached a terminal state', () => {
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1', status: 'completed' }),
      subagent({ id: 'b', parentToolCallId: 'b1', status: 'cancelled' }),
    ]);
    expect(surfaces[0].phase).toBe('ok');
    expect(surfaces[0].done).toBe(2);
  });

  it('should let a terminal status beat a stale waiting phase', () => {
    // A cancelled member can still carry subagentPhase 'awaiting'; the
    // terminal status is authoritative (ADR-010 ③).
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a', parentToolCallId: 'b1', status: 'cancelled', subagentPhase: 'awaiting' }),
    ]);
    expect(surfaces[0].phase).toBe('ok');
  });
});

describe('surface lifecycle guards', () => {
  it('should refuse to close the main surface', async () => {
    const s = useConversationSurfaces(ref<AppTask[]>([]), ref('s1'));
    s.close('main');
    expect(s.activeId.value).toBe('main');
  });

  it('should list the unclassified surface after real batches', () => {
    const surfaces = agentSurfaceCandidates([
      subagent({ id: 'a' }),
      subagent({ id: 'b', parentToolCallId: 'b1' }),
      subagent({ id: 'c' }),
    ]);
    expect(surfaces.map((x) => x.id)).toEqual(['b1', 'unmapped']);
  });
});

describe('resolveSurfaceKey', () => {
  const tasks = [
    subagent({ id: 'task-1', parentToolCallId: 'batch-1' }),
    subagent({ id: 'task-2' }), // no batch key
  ];
  const has = (key: string) => ['batch-1', 'unmapped'].includes(key);

  it('should pass a batch key straight through when the caller already holds one', () => {
    expect(resolveSurfaceKey('batch-1', tasks, has)).toBe('batch-1');
  });

  it('should resolve a task id to its batch when the dock passes the task', () => {
    // The dock holds task ids; without this the entry silently does nothing.
    expect(resolveSurfaceKey('task-1', tasks, has)).toBe('batch-1');
  });

  it('should route a member with no batch key to the unclassified surface', () => {
    expect(resolveSurfaceKey('task-2', tasks, has)).toBe('unmapped');
  });

  it('should give up when the batch has no surface to show', () => {
    const gone = [subagent({ id: 'task-3', parentToolCallId: 'batch-gone' })];
    expect(resolveSurfaceKey('task-3', gone, has)).toBeUndefined();
  });

  it('should give up on an id that belongs to nothing', () => {
    expect(resolveSurfaceKey('nope', tasks, has)).toBeUndefined();
  });
});
