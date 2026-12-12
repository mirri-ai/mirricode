// apps/mirri-web/src/lib/agentSurfaces.ts
// Pure derivation for the agent surfaces (ADR-013 ④/⑤): one surface per
// delegation batch (`parentToolCallId`), an aggregate phase per batch, and the
// visible set = derived set − this session's closed set.
import type { AppTask, AppSubagentPhase } from '../api/types';
import { deriveMemberPhase } from './taskStatus';

export type SurfacePhase = 'running' | 'attention' | 'ok' | 'error' | 'idle';

export interface AgentSurfaceCandidate {
  /** Batch key (`parentToolCallId`), or `UNCLASSIFIED_SURFACE_ID`. */
  id: string;
  kind: 'agent';
  /** True only for the synthetic surface (ADR-013 ④). */
  unclassified: boolean;
  /** Batch description; '' for the unclassified surface (its head renders a
   *  fixed "unclassified" identity, never a batch description). */
  label: string;
  phase: SurfacePhase;
  done: number;
  total: number;
}

/** Synthetic batch key for members that carry no parent tool call (missed
 *  spawn frames, snapshot-restored rows). Their process really happened, so
 *  dropping the entry would hide work the user paid for (ADR-013 ④). */
export const UNCLASSIFIED_SURFACE_ID = 'unmapped';

/** Terminal phases — a member in one of these has stopped for good. */
const TERMINAL: ReadonlySet<AppSubagentPhase> = new Set(['completed', 'failed', 'aborted']);

/** Batch-level aggregate phase. Deliberately mirrors `delegationSummary`
 *  (`lib/delegationCard.ts`), the batch summary the transcript already shows,
 *  so a batch reads the same in the card and on its surface:
 *
 *  - a real failure wins over a wait — a parked approval must not hide a
 *    member that failed (`counts.failed > 0 → error` there);
 *  - attention = someone waits AND nobody has finished;
 *  - anything still running (including `backoff`, a rate-limit sub-state of a
 *    running member) is `running`;
 *  - otherwise the batch is done.
 *
 *  Phase comes from `deriveMemberPhase`, the single derivation point
 *  (ADR-010 ③), so a terminal status always beats a stale `subagentPhase`. */
function aggregatePhase(members: AppTask[]): SurfacePhase {
  if (members.length === 0) return 'idle';
  const phases = members.map((m) => deriveMemberPhase(m));
  const hasFailed = phases.includes('failed');
  const hasAwaiting = phases.includes('awaiting');
  const hasTerminal = phases.some((p) => TERMINAL.has(p));
  const hasLive = phases.some((p) => !TERMINAL.has(p));

  if (hasFailed) return 'error';
  if (hasAwaiting && !hasTerminal) return 'attention';
  if (hasLive) return 'running';
  return 'ok';
}

function settled(task: AppTask): boolean {
  return TERMINAL.has(deriveMemberPhase(task));
}

function labelFor(members: AppTask[]): string {
  const first = members[0];
  if (!first) return '';
  // An empty description is "no description", so fall through — `??` would
  // stop at the empty string and leave the tab unlabelled.
  if (first.description) return first.description;
  if (first.subagentType) return first.subagentType;
  return first.id;
}

export function agentSurfaceCandidates(tasks: AppTask[]): AgentSurfaceCandidate[] {
  const buckets = new Map<string, AppTask[]>();
  for (const task of tasks) {
    if (task.kind !== 'subagent') continue;
    // An empty id is "no batch key", not a batch named "".
    const parentId = task.parentToolCallId;
    const key = parentId !== undefined && parentId !== '' ? parentId : UNCLASSIFIED_SURFACE_ID;
    const list = buckets.get(key) ?? [];
    list.push(task);
    buckets.set(key, list);
  }

  const out: AgentSurfaceCandidate[] = [];
  for (const [id, members] of buckets) {
    const unclassified = id === UNCLASSIFIED_SURFACE_ID;
    out.push({
      id,
      kind: 'agent',
      unclassified,
      label: unclassified ? '' : labelFor(members),
      phase: aggregatePhase(members),
      done: members.filter(settled).length,
      total: members.length,
    });
  }
  // Deterministic order: real batches first (insertion order), unclassified last.
  return out.sort((a, b) => Number(a.unclassified) - Number(b.unclassified));
}

/** Visible set = candidates − closed. Pure: pruning is a separate call so a
 *  `computed` can depend on it without mutating state during evaluation. */
export function visibleSurfaces(
  candidates: AgentSurfaceCandidate[],
  closed: Set<string>,
): AgentSurfaceCandidate[] {
  return candidates.filter((c) => !closed.has(c.id));
}

/** Drop closed ids whose batch no longer exists, so a recycled key can never
 *  inherit a stale tombstone (ADR-013 ⑤: no record once the data is gone).
 *  Called from the state layer when the candidates change — not from a
 *  computed getter, which must stay side-effect free. */
export function pruneClosedIds(
  candidates: AgentSurfaceCandidate[],
  closed: Set<string>,
): void {
  const alive = new Set(candidates.map((c) => c.id));
  for (const id of Array.from(closed)) {
    if (!alive.has(id)) closed.delete(id);
  }
}

/** A closed surface comes back only on a batch-level STATE TRANSITION, never
 *  on routine activity — otherwise closing a running batch would be undone by
 *  the very next tool call (ADR-013 ⑤). The three transitions are: a member
 *  starts waiting on the user, the batch settles, the batch starts running
 *  again from a settled phase. */
export function revivedSurfaceIds(
  previous: AgentSurfaceCandidate[],
  next: AgentSurfaceCandidate[],
): string[] {
  const before = new Map(previous.map((s) => [s.id, s]));
  const revived: string[] = [];
  for (const surface of next) {
    const old = before.get(surface.id);
    if (!old) continue; // brand new, not a revival
    if (old.phase === surface.phase) continue; // routine activity
    if (surface.phase === 'attention') revived.push(surface.id);
    else if (surface.phase === 'ok' || surface.phase === 'error') revived.push(surface.id);
    else if (old.phase === 'ok' || old.phase === 'error') revived.push(surface.id);
  }
  return revived;
}

/** Resolve an entry's payload to the batch key that names its surface.
 *
 *  Two callers pass different keys: a delegation card already holds the batch
 *  key (the spawning tool call id), while the dock holds a TASK id. A member
 *  with no parent tool call belongs to the synthetic unclassified surface, so
 *  it still has somewhere to open — returning `undefined` for it would make
 *  the entry silently do nothing.
 *
 *  `hasSurface` is the caller's own existence check, injected so this stays a
 *  pure function of the data it is given. */
export function resolveSurfaceKey(
  id: string,
  tasks: AppTask[],
  hasSurface: (key: string) => boolean,
): string | undefined {
  if (hasSurface(id)) return id;
  const task = tasks.find((t) => t.id === id);
  if (!task || task.kind !== 'subagent') return undefined;
  const batchKey = task.parentToolCallId ?? UNCLASSIFIED_SURFACE_ID;
  return hasSurface(batchKey) ? batchKey : undefined;
}
