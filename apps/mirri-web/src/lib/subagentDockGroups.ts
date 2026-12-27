// apps/mirri-web/src/lib/subagentDockGroups.ts
// Pure derivation for the dock's batch-grouped subagent list (ADR-015 ④ /
// US2.9): EVERY subagent appears under the delegation batch that spawned it
// — background and foreground, running and settled. The list's data source is
// the FULL candidate set (the same scope as the delegation card's detail
// entry and the strip's candidates), so whatever an entry can open, the list
// carries; a finished batch stays reachable and its surface can be reopened
// from the dock.
//
// A foreground subagent renders inline in the transcript as the `Agent` tool
// card AND carries a row here on purpose (ADR-015 ④: "the card can open it,
// the list must carry it") — the card is an entry, not the registry; the dock
// list is the session's one full roster.
import type { AppSubagentPhase, AppTask } from '../api/types';
import {
  aggregatePhase,
  isSettledMember,
  memberLabel,
  UNCLASSIFIED_SURFACE_ID,
  type SurfacePhase,
} from './agentSurfaces';
import { formatDuration } from './formatDuration';
import { liveTextTail } from './memberBlocks';
import { swarmMemberActivity } from './swarmCardRows';
import { deriveMemberPhase, isTerminalPhase } from './taskStatus';

export interface DockGroupMember {
  id: string;
  /** `description` → `subagentType` → id, the same chain the surface label
   *  uses, so a member reads identically on its tab and in its dock row. */
  name: string;
  phase: AppSubagentPhase;
  /** The member's start — the group's intra-tier sort key derives from it. */
  createdAt: string;
  /** Elapsed display text; '' when the member has no measured span. */
  timing: string;
  /** One-line activity summary; '' when the member has nothing to show. */
  activity: string;
}

export interface DockGroup {
  /** Batch key (`parentToolCallId`), or `UNCLASSIFIED_SURFACE_ID`. */
  id: string;
  /** Batch description; '' for the unclassified group (its head renders a
   *  fixed "unclassified" identity instead). */
  label: string;
  /** The batch's aggregate phase — `agentSurfaces`' one aggregation rule, so a
   *  batch never reads "running" on its tab and "waiting" in the dock. */
  phase: SurfacePhase;
  done: number;
  total: number;
  unclassified: boolean;
  members: DockGroupMember[];
}

/** Tier per aggregate phase, lowest first (ADR-015 ④ / US2.9): batches waiting
 *  on the user, then batches still running, then settled batches that contain a
 *  failure or abort, then settled batches that came out clean. */
const TIER: Record<SurfacePhase, number> = {
  attention: 0,
  running: 1,
  error: 2,
  ok: 3,
  // A non-empty group never aggregates to `idle` (it always has a member). The
  // entry keeps the map total and sorts last if a future source produces one.
  idle: 4,
};

/** The member's elapsed display text, the two-branch rule the dock's task rows
 *  already apply: a live member reads `startedAt` → now, a settled one reads
 *  `startedAt` → `completedAt`. A member that never started has no duration,
 *  and a settled member with no end time gets no invented one — the display
 *  shows facts, not estimates (honest-progress rule).
 *
 *  "Settled" is the DERIVED phase, not the raw status: the row's phase badge
 *  and its `done` count both come from `deriveMemberPhase` (ADR-010 ③), so a row
 *  whose phase already says settled — even while its status has not flipped —
 *  must not read "done" in one column and keep counting up in the other.
 *
 *  A live member's value is read at derivation time, so it updates whenever the
 *  member re-derives (the dock re-derives on every task-store write). It never
 *  feeds the ordering, so a growing duration cannot reorder the list. */
function memberTiming(task: AppTask, phase: AppSubagentPhase): string {
  if (!task.startedAt) return '';
  const startedAt = Date.parse(task.startedAt);
  if (Number.isNaN(startedAt)) return '';
  const endMs = isTerminalPhase(phase)
    ? task.completedAt
      ? Date.parse(task.completedAt)
      : Number.NaN
    : Date.now();
  if (Number.isNaN(endMs)) return '';
  return formatDuration(Math.max(0, endMs - startedAt));
}

/** The member's activity line, through the SAME chain the delegation card's
 *  member row uses (`swarmMemberActivity`): suspended-reason prose → the live
 *  text-segment tail → the latest output line → the output preview. Reusing
 *  the rule (rather than restating it) keeps one activity definition in the app
 *  and no second state source; the object below is the adapter from the task
 *  row to that chain's input shape.
 *
 *  No awaiting label is passed: the pure layer owns no i18n. A member waiting
 *  on the user therefore carries no activity text here — its phase (already on
 *  the member) is what says "waiting", and the row renders that copy itself. */
function memberActivity(task: AppTask, phase: AppSubagentPhase): string {
  return swarmMemberActivity({
    phase,
    summary: task.outputPreview,
    outputLines: task.outputLines,
    text: liveTextTail(task.segments),
    suspendedReason: task.suspendedReason,
  });
}

function toDockMember(task: AppTask): DockGroupMember {
  // One derivation per member: the phase computed here is the same value the
  // row renders, the timing branches on and the group aggregates over.
  const phase = deriveMemberPhase(task);
  return {
    id: task.id,
    name: memberLabel(task),
    phase,
    createdAt: task.createdAt,
    timing: memberTiming(task, phase),
    activity: memberActivity(task, phase),
  };
}

/** A batch's start: its EARLIEST member's `createdAt` — a member joining
 *  mid-batch must not move the batch in the list (US2.9: only a tier change
 *  reorders). A member whose stamp does not parse contributes nothing; a batch
 *  with no parseable start at all has no start to order by, so it gets
 *  `-Infinity` and sorts LAST within its tier (the sort is newest first, so the
 *  smallest key is the rear) instead of jumping to the top. */
function batchStart(members: readonly { createdAt: string }[]): number {
  let start = Number.POSITIVE_INFINITY;
  for (const member of members) {
    const at = Date.parse(member.createdAt);
    if (Number.isNaN(at)) continue;
    if (at < start) start = at;
  }
  return Number.isFinite(start) ? start : Number.NEGATIVE_INFINITY;
}

/** Batch key for a member: its parent tool call, or the synthetic unclassified
 *  batch when the spawn frame was missed (a process that really happened must
 *  not be dropped). An empty id is "no batch key", not a batch named "". */
function batchKey(task: AppTask): string {
  const parentId = task.parentToolCallId;
  return parentId !== undefined && parentId !== '' ? parentId : UNCLASSIFIED_SURFACE_ID;
}

/** Every subagent batch (the full candidate set), grouped and tier-sorted.
 *  Pure: the input array is never mutated, and equal (tier, start) pairs keep
 *  the data's own order, so routine activity — streamed text, a rising done
 *  count — cannot reorder the list. */
export function subagentDockGroups(tasks: AppTask[]): DockGroup[] {
  const buckets = new Map<string, AppTask[]>();
  for (const task of tasks) {
    if (task.kind !== 'subagent') continue;
    const key = batchKey(task);
    const list = buckets.get(key) ?? [];
    list.push(task);
    buckets.set(key, list);
  }

  const groups: DockGroup[] = [];
  for (const [id, members] of buckets) {
    const unclassified = id === UNCLASSIFIED_SURFACE_ID;
    const first = members[0];
    groups.push({
      id,
      label: unclassified || !first ? '' : memberLabel(first),
      phase: aggregatePhase(members),
      done: members.filter(isSettledMember).length,
      total: members.length,
      unclassified,
      members: members.map(toDockMember),
    });
  }

  return groups.sort((a, b) => {
    const tier = TIER[a.phase] - TIER[b.phase];
    if (tier !== 0) return tier;
    const aStart = batchStart(a.members);
    const bStart = batchStart(b.members);
    if (aStart !== bStart) return aStart > bStart ? -1 : 1;
    // Same tier and same start: keep the data's own order (`Array#sort` is
    // stable), so the two batches hold their places.
    return 0;
  });
}
