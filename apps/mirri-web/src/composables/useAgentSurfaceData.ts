// apps/mirri-web/src/composables/useAgentSurfaceData.ts
// The agent surface's data projection (ADR-013 ③④⑥): batch members per
// surface, the focused member of each surface, and that member's narrative —
// streamed from the task store while it runs, read from its own journal once
// it settles (ADR-009).
//
// View state only: selections and loaded journals live in memory, and the
// journal read is the member-scoped `message.list` face the detail panel
// already uses.
import { computed, reactive, watch, type ComputedRef, type Ref } from 'vue';
import type { AppTask } from '../api/types';
import type { AssistantRenderBlock } from '../components/chatTurnRendering';
import { renderBlocksFromBlocks } from '../components/chatTurnRendering';
import { swarmMembersByToolCall, type SwarmMember } from './swarmGroups';
import { isMemberLive } from '../lib/taskStatus';
import { liveStreamingView, memberBlocksFromLive, memberBlocksFromMessages } from '../lib/memberBlocks';
import { UNCLASSIFIED_SURFACE_ID } from '../lib/agentSurfaces';
import { getMirriWebApi } from '../api';
import type { TurnBlock } from '../types';

export interface AgentSurfaceData {
  /** Batch key → the batch's members, in the same `SwarmMember` shape the
   *  delegation cards use (ADR-013 ⑥: one derivation, so a member looks the
   *  same in both places). */
  membersBySurface: ComputedRef<Map<string, SwarmMember[]>>;
  focusedMemberId: (surfaceId: string) => string | undefined;
  selectMember: (surfaceId: string, memberId: string) => void;
  blocksFor: (surfaceId: string) => AssistantRenderBlock[];
  isStreamingFor: (surfaceId: string) => (blk: AssistantRenderBlock) => boolean;
  historyLoadingFor: (surfaceId: string) => boolean;
  historyFailedFor: (surfaceId: string) => boolean;
  retryJournal: (surfaceId: string) => void;
}

/** The journal slot key. Composite, so the same member reached through two
 *  surfaces never shares a cache entry. */
function slotOf(surfaceId: string, memberId: string): string {
  return `${surfaceId}\u0000${memberId}`;
}

/** Phases a member never leaves — the same terminal set `agentSurfaces.ts`
 *  aggregates over. */
/** Stable empty plan: a fresh `[]` per call would defeat memoisation. */
const EMPTY_PLAN: AssistantRenderBlock[] = [];

const TERMINAL_MEMBER_PHASES: ReadonlySet<SwarmMember['phase']> = new Set([
  'completed',
  'failed',
  'aborted',
]);

/** A rail member is live while its derived phase is not terminal. The phase
 *  comes from `deriveMemberPhase` at member construction, so this agrees with
 *  the task row without carrying a second status field.
 *
 *  `isMemberLive` can NOT be applied to a `SwarmMember`: it takes a task
 *  `status`, which a member does not have, so it would read `undefined` and
 *  call every member settled — fetching a journal for a member that is still
 *  running. Tasks are checked with `isMemberLive`; members with this. */
function isMemberLivePhase(member: SwarmMember): boolean {
  return !TERMINAL_MEMBER_PHASES.has(member.phase);
}

export function useAgentSurfaceData(
  tasks: Ref<AppTask[]>,
  sessionId: Ref<string | undefined>,
): AgentSurfaceData {
  const membersBySurface = computed<Map<string, SwarmMember[]>>(() => {
    // Members with no batch key get the synthetic key so they land on a
    // surface of their own (ADR-013 ④) — routed through the SAME constructor
    // keeps one construction site for the SwarmMember shape.
    const keyed = tasks.value.map((task) =>
      task.kind === 'subagent' && !task.parentToolCallId
        ? { ...task, parentToolCallId: UNCLASSIFIED_SURFACE_ID }
        : task,
    );
    return swarmMembersByToolCall(keyed);
  });

  /** Everything the narrative path needs about one member, looked up by id. */
  const subagentById = computed(() => {
    const map = new Map<string, AppTask>();
    for (const task of tasks.value) {
      if (task.kind === 'subagent') map.set(task.id, task);
    }
    return map;
  });

  // ---- per-surface member selection ---------------------------------------
  // Selection is view state: it survives a surface switch (the surface stays
  // mounted behind v-show) and is forgotten with the surface when the batch
  // goes away.
  const selected = reactive(new Map<string, string>());

  function defaultMemberFor(surfaceId: string): string | undefined {
    const list = membersBySurface.value.get(surfaceId) ?? [];
    // A member waiting on the user is the one the surface exists to show.
    return (list.find((m) => m.phase === 'awaiting') ?? list[0])?.id;
  }

  function focusedMemberId(surfaceId: string): string | undefined {
    const list = membersBySurface.value.get(surfaceId) ?? [];
    const chosen = selected.get(surfaceId);
    // A stale selection (its member left the batch) falls back to the default
    // rather than pinning the surface on a member that is no longer there.
    if (chosen !== undefined && list.some((m) => m.id === chosen)) return chosen;
    return defaultMemberFor(surfaceId);
  }

  function selectMember(surfaceId: string, memberId: string): void {
    selected.set(surfaceId, memberId);
  }

  // ---- settled members' journals ------------------------------------------
  const journals = reactive(new Map<string, TurnBlock[]>());
  const loading = reactive(new Set<string>());
  /** Slots whose read failed. A failed read must not be memoised as "empty":
   *  that turns a transient failure into a permanently blank log. These are
   *  retried on demand (see `retryJournal`). */
  const failed = reactive(new Set<string>());

  /** Every settled member with its batch key, derived from the tasks array
   *  itself (not from `membersBySurface`): the read below must see a member
   *  settle even when nobody re-reads the members computed, and it must stay
   *  a plain string of ids so that a cloned row with identical content
   *  produces an identical key.
   *
   *  Why not the member or task object: the task store clones every row on
   *  each WS event, so keying on the object would re-run the read on every
   *  unrelated frame — the detail panel's regression
   *  (useDetailPanel.ts:190-198). */
  function settledMemberKeys(): string {
    const keys: string[] = [];
    for (const task of tasks.value) {
      if (isMemberLive(task)) continue;
      const batchKey = task.parentToolCallId ?? UNCLASSIFIED_SURFACE_ID;
      keys.push(slotOf(batchKey, task.id));
    }
    return [sessionId.value ?? '', ...keys.sort()].join('\n');
  }

  /** Fetch every settled member's journal once. `flush: 'sync'` starts the
   *  read the moment a member settles instead of waiting for a render tick;
   *  the slot guard makes a re-entry free. */
  watch(
    settledMemberKeys,
    () => {
      const session = sessionId.value;
      if (!session) return;
      for (const [surfaceId, list] of membersBySurface.value) {
        for (const member of list) {
          if (isMemberLivePhase(member)) continue;
          const slot = slotOf(surfaceId, member.id);
          if (journals.has(slot) || loading.has(slot)) continue;
          loading.add(slot);
          void getMirriWebApi()
            .listMessages(session, { agentId: member.id })
            .then((page) => {
              failed.delete(slot);
              journals.set(slot, memberBlocksFromMessages(page.items));
            })
            // Record the failure so the surface can offer a retry instead of
            // showing a blank log forever.
            .catch(() => failed.add(slot))
            .finally(() => loading.delete(slot));
        }
      }
    },
    { immediate: true, flush: 'sync' },
  );

  /** Drop bookkeeping for surfaces whose batch has left the data, so a
   *  recycled batch key can never inherit a stale journal or selection.
   *  The key snapshot is taken before deleting: mutating a Map mid-iteration
   *  visits entries that no longer exist. */
  watch(
    membersBySurface,
    (groups) => {
      for (const id of Array.from(selected.keys())) if (!groups.has(id)) selected.delete(id);
      for (const slot of Array.from(journals.keys())) {
        if (!groups.has(slot.split('\u0000')[0]!)) journals.delete(slot);
      }
      for (const slot of Array.from(failed)) {
        if (!groups.has(slot.split('\u0000')[0]!)) failed.delete(slot);
      }
    },
    { flush: 'pre', immediate: true },
  );

  // ---- narrative blocks ---------------------------------------------------
  /** Render plans, cached per surface. Without this the plan is rebuilt on
   *  every render of the pane that hosts the surfaces — any unrelated state
   *  change (the dock, the transcript's follow pill, a TOC hit test) would
   *  re-derive every block and hand `BlockStream` a fresh array, re-rendering
   *  the whole narrative subtree. Both the plan and the streaming predicate
   *  read from this one cache so a frame derives it once (US2.7). */
  const plans = computed(() => {
    const out = new Map<string, AssistantRenderBlock[]>();
    const groups = membersBySurface.value;
    for (const surfaceId of groups.keys()) {
      out.set(surfaceId, renderBlocksFromBlocks(rawBlocksFor(surfaceId).blocks));
    }
    return out;
  });

  function rawBlocksFor(surfaceId: string): { blocks: TurnBlock[]; live: boolean } {
    const memberId = focusedMemberId(surfaceId);
    if (!memberId) return { blocks: [], live: false };
    const task = subagentById.value.get(memberId);
    if (!task) return { blocks: [], live: false };
    if (isMemberLive(task)) {
      return { blocks: memberBlocksFromLive(task.segments, task.steps), live: true };
    }
    // Until the journal lands, fall back to the live fields frozen at settle:
    // an accurate snapshot beats a blank pane in the live→journal handoff
    // (the same fallback the old member panel used).
    return {
      blocks:
        journals.get(slotOf(surfaceId, memberId)) ??
        memberBlocksFromLive(task.segments, task.steps),
      live: false,
    };
  }

  function blocksFor(surfaceId: string): AssistantRenderBlock[] {
    return plans.value.get(surfaceId) ?? EMPTY_PLAN;
  }

  function isStreamingFor(surfaceId: string): (blk: AssistantRenderBlock) => boolean {
    const memberId = focusedMemberId(surfaceId);
    if (!memberId) return () => false;
    const task = subagentById.value.get(memberId);
    if (!task || !isMemberLive(task)) return () => false;
    // The same rule the member panel applies (ADR-011): a block is open only
    // while its narrative segment is — "the last block is text" would mark a
    // settled tool tail as still growing.
    //
    // `liveStreamingView` identifies the open block by OBJECT IDENTITY, and
    // the render plan is rebuilt on every read, so its predicate has to be
    // evaluated against the very array we hand the component. `blocksFor` is
    // the only place that array comes from, which is why the predicate is
    // derived from a fresh plan here and matched by `sourceIndex` — the one
    // field the plan preserves from the raw block.
    // Same cached plan the component renders, so "the open block" and "the
    // block on screen" can never disagree.
    const plan = blocksFor(surfaceId);
    const openIsLast = liveStreamingView(task.segments, true, plan);
    const last = plan.at(-1);
    // `tool-stack` carries no sourceIndex (it groups several blocks), and the
    // existing rule never marks it open anyway.
    if (!last || last.kind === 'tool-stack' || !openIsLast(last)) return () => false;
    const lastIndex = last.sourceIndex;
    return (blk) => blk.kind !== 'tool-stack' && blk.sourceIndex === lastIndex;
  }

  /** Whether the focused member's journal failed to load (drives the retry
   *  affordance — no silent permanent blank). */
  function historyFailedFor(surfaceId: string): boolean {
    const memberId = focusedMemberId(surfaceId);
    return memberId !== undefined && failed.has(slotOf(surfaceId, memberId));
  }

  /** Drop the failed mark so the read watch picks the slot up again. */
  function retryJournal(surfaceId: string): void {
    const memberId = focusedMemberId(surfaceId);
    if (memberId !== undefined) failed.delete(slotOf(surfaceId, memberId));
  }

  function historyLoadingFor(surfaceId: string): boolean {
    const memberId = focusedMemberId(surfaceId);
    if (!memberId) return false;
    return loading.has(slotOf(surfaceId, memberId));
  }

  return {
    membersBySurface,
    focusedMemberId,
    selectMember,
    blocksFor,
    isStreamingFor,
    historyLoadingFor,
    historyFailedFor,
    retryJournal,
  };
}
