// apps/mirri-web/src/lib/agentSurfaces.ts
// Pure derivation for the agent surfaces (ADR-013 ④/⑤, revised by ADR-015
// ①②): one surface per delegation batch (`parentToolCallId`), an aggregate
// phase per batch, and the visible set = derived set ∩ this session's open set
// — a whitelist, so a batch earns a tab only when the user opens it.
import type { AppTask } from '../api/types';
import { deriveMemberPhase, isTerminalPhase } from './taskStatus';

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
 *  (ADR-010 ③), so a terminal status always beats a stale `subagentPhase`.
 *
 *  Exported because the dock's batch groups (ADR-015 ④) report the same
 *  per-batch phase: a batch must not read "running" on its tab and "waiting"
 *  in the dock, so both call this one rule instead of restating it. */
export function aggregatePhase(members: AppTask[]): SurfacePhase {
  if (members.length === 0) return 'idle';
  const phases = members.map((m) => deriveMemberPhase(m));
  const hasFailed = phases.includes('failed');
  const hasAwaiting = phases.includes('awaiting');
  const hasTerminal = phases.some(isTerminalPhase);
  const hasLive = phases.some((p) => !isTerminalPhase(p));

  if (hasFailed) return 'error';
  if (hasAwaiting && !hasTerminal) return 'attention';
  if (hasLive) return 'running';
  return 'ok';
}

/** Whether the member has stopped for good — the same terminal test
 *  `aggregatePhase` runs, so a batch's `done` count can never disagree with its
 *  phase. Exported for the dock's batch groups (ADR-015 ④). */
export function isSettledMember(task: AppTask): boolean {
  return isTerminalPhase(deriveMemberPhase(task));
}

/** A member's display name: description → subagentType → id. Exported so the
 *  dock's member rows (ADR-015 ④) name a member exactly as its surface tab
 *  does. */
export function memberLabel(task: AppTask): string {
  // An empty description is "no description", so fall through — `??` would
  // stop at the empty string and leave the entry unlabelled.
  if (task.description) return task.description;
  if (task.subagentType) return task.subagentType;
  return task.id;
}

function labelFor(members: AppTask[]): string {
  const first = members[0];
  return first ? memberLabel(first) : '';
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
      done: members.filter(isSettledMember).length,
      total: members.length,
    });
  }
  // Deterministic order: real batches first (insertion order), unclassified last.
  return out.sort((a, b) => Number(a.unclassified) - Number(b.unclassified));
}

/** Visible set = candidates ∩ opened (ADR-015 ①): the opened set is a
 *  whitelist, not a blacklist — a batch is on the strip only because the user
 *  opened it, so nothing the data does can put a tab there. Pure: pruning is a
 *  separate call so a `computed` can depend on it without mutating state during
 *  evaluation. */
export function visibleSurfaces(
  candidates: AgentSurfaceCandidate[],
  opened: Set<string>,
): AgentSurfaceCandidate[] {
  return candidates.filter((c) => opened.has(c.id));
}

/** Drop open ids whose batch no longer exists, so the open record leaves no
 *  dead key behind (ADR-015 ①: the record goes with the data). Called from the
 *  state layer when the candidates change — not from a computed getter, which
 *  must stay side-effect free. */
export function pruneOpenIds(
  candidates: AgentSurfaceCandidate[],
  opened: Set<string>,
): void {
  const alive = new Set(candidates.map((c) => c.id));
  for (const id of Array.from(opened)) {
    if (!alive.has(id)) opened.delete(id);
  }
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
