// apps/mirri-web/test/subagent-dock-groups.test.ts
// Spec for the dock's batch grouping (ADR-015 ④ / US2.9): the list data
// source is the FULL candidate set — background AND foreground subagents,
// running and settled — each appears once, under the delegation batch that
// spawned it, ordered by (phase tier, batch start newest first) — and routine
// activity never reorders the list, only a tier change does.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { UNCLASSIFIED_SURFACE_ID } from '../src/lib/agentSurfaces';
import { subagentDockGroups } from '../src/lib/subagentDockGroups';
import type { AppTask } from '../src/api/types';

/** The dock lists every subagent batch, so the factory starts from that shape
 *  — a test that needs a foreground row overrides `runInBackground`. */
function subagent(over: Partial<AppTask> & { id: string }): AppTask {
  return {
    sessionId: 's1',
    kind: 'subagent',
    description: over.id,
    status: 'running',
    createdAt: '2026-12-09T00:00:00Z',
    runInBackground: true,
    ...over,
  } as AppTask;
}

function bash(over: Partial<AppTask> & { id: string }): AppTask {
  return {
    sessionId: 's1',
    kind: 'bash',
    description: over.id,
    status: 'running',
    createdAt: '2026-12-09T00:00:00Z',
    ...over,
  } as AppTask;
}

describe('subagentDockGroups', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('should group all background subagent batches including settled ones', () => {
    // Given one running batch and one that has already settled
    const groups = subagentDockGroups([
      subagent({ id: 'a', parentToolCallId: 'b1' }),
      subagent({
        id: 'b',
        parentToolCallId: 'b2',
        status: 'completed',
        subagentPhase: 'completed',
      }),
    ]);

    // Then both batches are listed — a finished batch stays reachable so its
    // surface can be reopened from the dock (ADR-015 ④)
    expect(groups.map((g) => g.id)).toEqual(['b1', 'b2']);
    const settled = groups.find((g) => g.id === 'b2');
    expect(settled?.phase).toBe('ok');
    expect(settled?.done).toBe(1);
    expect(settled?.total).toBe(1);
    expect(settled?.unclassified).toBe(false);
  });

  it('should sort groups by phase tier then newest first', () => {
    // Given one batch per tier, deliberately not in tier order
    const groups = subagentDockGroups([
      subagent({ id: 'ok-member', parentToolCallId: 'b3', status: 'completed' }),
      subagent({ id: 'run-member', parentToolCallId: 'b1', subagentPhase: 'working' }),
      subagent({ id: 'err-member', parentToolCallId: 'b4', status: 'failed' }),
      subagent({ id: 'wait-member', parentToolCallId: 'b2', subagentPhase: 'awaiting' }),
    ]);

    // Then waiting comes first, then running, then settled-with-failure, then
    // settled-all-good (ADR-015 ④)
    expect(groups.map((g) => g.id)).toEqual(['b2', 'b1', 'b4', 'b3']);
  });

  it('should order same-tier groups newest first', () => {
    // Given two running batches started at different times
    const groups = subagentDockGroups([
      subagent({
        id: 'older',
        parentToolCallId: 'b-old',
        createdAt: '2026-12-09T00:01:00Z',
      }),
      subagent({
        id: 'newer',
        parentToolCallId: 'b-new',
        createdAt: '2026-12-09T00:02:00Z',
      }),
    ]);

    // Then the most recently started batch is on top
    expect(groups.map((g) => g.id)).toEqual(['b-new', 'b-old']);
  });

  it('should keep group order stable when only routine activity happens', () => {
    // Given two running batches, the newer one on top
    const before = subagentDockGroups([
      subagent({ id: 'a', parentToolCallId: 'b1', createdAt: '2026-12-09T00:01:00Z' }),
      subagent({ id: 'b', parentToolCallId: 'b2', createdAt: '2026-12-09T00:02:00Z' }),
      subagent({ id: 'c', parentToolCallId: 'b2', createdAt: '2026-12-09T00:02:00Z' }),
    ]);
    expect(before.map((g) => g.id)).toEqual(['b2', 'b1']);

    // When a member finishes inside b2 but the batch is still running
    // (backoff) — routine activity: the done count moves, the phase does not
    const after = subagentDockGroups([
      subagent({ id: 'a', parentToolCallId: 'b1', createdAt: '2026-12-09T00:01:00Z' }),
      subagent({
        id: 'b',
        parentToolCallId: 'b2',
        createdAt: '2026-12-09T00:02:00Z',
        status: 'completed',
      }),
      subagent({
        id: 'c',
        parentToolCallId: 'b2',
        createdAt: '2026-12-09T00:02:00Z',
        subagentPhase: 'backoff',
      }),
    ]);

    // Then the order is unchanged and only the count moved
    expect(after.map((g) => g.id)).toEqual(['b2', 'b1']);
    expect(after.find((g) => g.id === 'b2')?.done).toBe(1);
    expect(after.find((g) => g.id === 'b2')?.phase).toBe('running');
  });

  it('should fold unparented members into one unclassified group with per-member names', () => {
    // Given two members with no batch key (missed spawn frames, restored rows)
    const groups = subagentDockGroups([
      subagent({ id: 'x', description: 'audit the parser' }),
      subagent({ id: 'y', description: 'audit the lexer' }),
    ]);

    // Then they share one synthetic group whose head carries the neutral
    // identity, while each row keeps its own name
    expect(groups).toHaveLength(1);
    expect(groups[0]?.id).toBe(UNCLASSIFIED_SURFACE_ID);
    expect(groups[0]?.unclassified).toBe(true);
    expect(groups[0]?.label).toBe('');
    expect(groups[0]?.members.map((m) => m.name)).toEqual(['audit the parser', 'audit the lexer']);
  });

  it('should list foreground subagents under their batch too (candidate-set scope, ADR-015 ④)', () => {
    // Given background and foreground members of the same batch, plus a
    // foreground-only batch and a bash row
    const groups = subagentDockGroups([
      subagent({ id: 'bg-true', parentToolCallId: 'b1', runInBackground: true }),
      subagent({ id: 'fg-false', parentToolCallId: 'b1', runInBackground: false }),
      subagent({ id: 'fg-only', parentToolCallId: 'b2', runInBackground: false }),
      subagent({ id: 'absent', parentToolCallId: 'b3' }), // no background flag at all
      bash({ id: 'bash-1', runInBackground: true }),
    ]);

    // Then every subagent batch is listed — the dock's list is the FULL
    // candidate set (same scope as the delegation card's detail entry:
    // "the card can open it, the list must carry it", ADR-015 ④), never a
    // background-only subset. A foreground member lives inline in the
    // transcript AND here: the row is the reopen entry, the card is not a
    // second registry.
    expect(groups.map((g) => g.id)).toEqual(['b1', 'b2', 'b3']);
    const b1 = groups.find((g) => g.id === 'b1');
    expect(b1?.members.map((m) => m.id)).toEqual(['bg-true', 'fg-false']);
    expect(b1?.total).toBe(2);
    const b2 = groups.find((g) => g.id === 'b2');
    expect(b2?.members.map((m) => m.id)).toEqual(['fg-only']);
    // The bash row is still not a subagent batch
    expect(groups.some((g) => g.members.some((m) => m.id === 'bash-1'))).toBe(false);
  });

  it('should order by the FIRST member start when a member joins mid-batch', () => {
    // Given b1 started at 00:01 and gained a 00:10 member, while b2 is a single
    // 00:05 batch — the two key choices disagree here: the earliest start puts
    // b2 first, the latest start would put b1 first
    const groups = subagentDockGroups([
      subagent({ id: 'a', parentToolCallId: 'b1', createdAt: '2026-12-09T00:01:00Z' }),
      subagent({ id: 'joined', parentToolCallId: 'b1', createdAt: '2026-12-09T00:10:00Z' }),
      subagent({ id: 'b', parentToolCallId: 'b2', createdAt: '2026-12-09T00:05:00Z' }),
    ]);

    // Then the batch keys on its earliest member, so the later join cannot
    // promote it (US2.9: only a tier change reorders)
    expect(groups.map((g) => g.id)).toEqual(['b2', 'b1']);
  });

  it('should keep the batch place when a member joins after another batch started', () => {
    // Given two running batches ordered by their FIRST member's start time
    const first = subagentDockGroups([
      subagent({ id: 'a', parentToolCallId: 'b1', createdAt: '2026-12-09T00:02:00Z' }),
      subagent({ id: 'b', parentToolCallId: 'b2', createdAt: '2026-12-09T00:01:00Z' }),
    ]);
    expect(first.map((g) => g.id)).toEqual(['b1', 'b2']);

    // When b1 gains a member that started later than anything in b2
    const after = subagentDockGroups([
      subagent({ id: 'a', parentToolCallId: 'b1', createdAt: '2026-12-09T00:02:00Z' }),
      subagent({ id: 'b', parentToolCallId: 'b2', createdAt: '2026-12-09T00:01:00Z' }),
      subagent({ id: 'c', parentToolCallId: 'b1', createdAt: '2026-12-09T00:05:00Z' }),
    ]);

    // Then the batch keeps its place
    expect(after.map((g) => g.id)).toEqual(['b1', 'b2']);
  });

  it('should derive each member name, timing and activity from its task', () => {
    // Given a settled member with a start/end span and output lines, plus a
    // live member that is 5s into its run
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-09T00:00:05Z'));
    const groups = subagentDockGroups([
      subagent({
        id: 'settled',
        parentToolCallId: 'b1',
        description: 'audit the parser',
        startedAt: '2026-12-09T00:00:00Z',
        completedAt: '2026-12-09T00:00:12Z',
        status: 'completed',
        outputLines: ['reading src/a.ts', 'wrote the report'],
      }),
      subagent({
        id: 'typed',
        parentToolCallId: 'b1',
        description: '',
        subagentType: 'explore',
        startedAt: '2026-12-09T00:00:00Z',
        subagentPhase: 'working',
      }),
    ]);

    // Then the name follows the surface label chain, timing reads the measured
    // span (end time for a settled member, now for a live one), and the
    // activity is the member's own latest output line
    const [settled, typed] = groups[0]?.members ?? [];
    expect(settled?.name).toBe('audit the parser');
    expect(settled?.timing).toBe('12.0s');
    expect(settled?.activity).toBe('wrote the report');
    expect(typed?.name).toBe('explore');
    expect(typed?.timing).toBe('5.0s');
    expect(typed?.activity).toBe('');
    expect(groups[0]?.label).toBe('audit the parser');
  });

  it('should leave timing empty when the task never started', () => {
    // Given a queued member that has not been started yet
    const groups = subagentDockGroups([
      subagent({ id: 'queued', parentToolCallId: 'b1', subagentPhase: 'queued' }),
    ]);

    // Then nothing is invented — the row shows no duration
    expect(groups[0]?.members[0]?.timing).toBe('');
  });

  it('should stop the clock on a member whose derived phase is terminal', () => {
    // Given a row whose phase says settled but whose raw status never flipped —
    // the exact shape where the two readings disagree: the phase comes from
    // `subagentPhase` (terminal status is absent), so the row's badge and the
    // batch's done count both call it finished
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-09T01:00:00Z'));
    const groups = subagentDockGroups([
      subagent({
        id: 'phase-settled',
        parentToolCallId: 'b1',
        startedAt: '2026-12-09T00:00:00Z',
        completedAt: '2026-12-09T00:00:07Z',
        subagentPhase: 'completed',
      }),
    ]);

    // Then the clock stops at the measured span instead of counting up to now
    // — a row cannot read "done" in one column and keep running in another
    const member = groups[0]?.members[0];
    expect(member?.phase).toBe('completed');
    expect(groups[0]?.done).toBe(1);
    expect(member?.timing).toBe('7.0s');
  });

  it('should leave timing empty when a settled member carries no end time', () => {
    // Given a member reported settled with only a start (a snapshot restore
    // that lost the end frame)
    const groups = subagentDockGroups([
      subagent({
        id: 'no-end',
        parentToolCallId: 'b1',
        startedAt: '2026-12-09T00:00:00Z',
        status: 'completed',
      }),
    ]);

    // Then no duration is fabricated from "now" — a settled member must not
    // keep counting up
    expect(groups[0]?.members[0]?.timing).toBe('');
  });

  it('should return the same grouping when the input array is derived twice', () => {
    // Given a mixed list (one live batch, one settled batch, two unparented)
    const tasks = [
      subagent({ id: 'a', parentToolCallId: 'b1', createdAt: '2026-12-09T00:02:00Z' }),
      subagent({ id: 'b', parentToolCallId: 'b2', status: 'completed' }),
      subagent({ id: 'c' }),
      subagent({ id: 'd' }),
    ];

    // Then deriving is pure and repeatable — the same input never reshuffles,
    // and the input array itself is left alone
    const snapshot = tasks.map((t) => t.id);
    expect(subagentDockGroups(tasks)).toEqual(subagentDockGroups(tasks));
    expect(tasks.map((t) => t.id)).toEqual(snapshot);
  });
});
