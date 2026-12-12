// apps/mirri-web/src/composables/useConversationSurfaces.ts
// Surface routing state (ADR-013 ②/⑤): which surface is shown, and which
// surfaces the user has closed in this session. This is view state, not data.
import { computed, reactive, shallowRef, watch, type ComputedRef, type Ref } from 'vue';
import type { AppTask } from '../api/types';
import {
  agentSurfaceCandidates,
  pruneClosedIds,
  revivedSurfaceIds,
  visibleSurfaces,
  type AgentSurfaceCandidate,
  type SurfacePhase,
} from '../lib/agentSurfaces';

export const MAIN_SURFACE_ID = 'main';

export interface SurfaceTabItem {
  id: string;
  label: string;
  phase: SurfacePhase;
  /** "done/total"; omitted when the batch has a single member. */
  count?: string;
  closable: boolean;
  attention: boolean;
  unclassified: boolean;
}

interface SessionSurfaceState {
  activeId: string;
  closed: Set<string>;
  /** The candidate set this session last saw. Kept per session so a state
   *  transition that happened while the user was in ANOTHER session still
   *  revives the tab on return — US2.8 grants no exemption for looking away,
   *  and a member entering a wait in the background is exactly the case the
   *  revival rule exists for. */
  lastCandidates: AgentSurfaceCandidate[];
}

function freshState(): SessionSurfaceState {
  return reactive({
    activeId: MAIN_SURFACE_ID,
    closed: new Set<string>(),
    lastCandidates: [],
  });
}

/** Surface routing state is view state, not data: in-memory, per session, and
 *  deliberately forgotten on reload. Coming back to a session should show the
 *  session as it is, not the tabs you had closed before a refresh (ADR-013 ⑤). */
export function useConversationSurfaces(
  tasks: Ref<AppTask[]>,
  sessionId: Ref<string | undefined>,
  sessionTitle?: Ref<string | undefined>,
): {
  surfaces: ComputedRef<AgentSurfaceCandidate[]>;
  activeId: Ref<string>;
  tabItems: ComputedRef<SurfaceTabItem[]>;
  activate: (id: string) => void;
  close: (id: string) => void;
  maybeAutoActivate: (id: string, mainIdle: boolean) => void;
} {
  // Small per-session view state; bounded by how many sessions this window
  // has visited. Each entry is a string + a Set of ids + a candidate array
  // (the array is a reference to the last computed list, not a copy).
  const bySession = new Map<string, SessionSurfaceState>();
  // The CURRENT session's state must be a reactive ref: `surfaces` reads
  // `state.value.closed`, so both a session swap and a closed-set mutation are
  // tracked. A plain `let` would leave the computed stuck on the old Set.
  const state = shallowRef<SessionSurfaceState>(freshState());
  // Single source of truth: the active surface lives on the session state, so
  // a switch and an activation can never disagree. The old pair (a ref plus a
  // field mirrored at four write sites) is exactly the drift this avoids.
  const activeId = computed<string>({
    get: () => state.value.activeId,
    set: (id) => {
      state.value.activeId = id;
    },
  });

  // Candidates = the data-derived set INCLUDING closed surfaces. Revival must
  // diff against this, never against the visible set.
  const candidates = computed<AgentSurfaceCandidate[]>(() =>
    agentSurfaceCandidates(tasks.value),
  );
  /** Reconcile this session's candidate baseline against the current data:
   *  revive tabs whose batch changed state, and drop records for batches that
   *  are gone (ADR-013 ⑤). Runs both when the data changes AND when the user
   *  returns to the session — a transition that happened while they were
   *  elsewhere only becomes visible at that point. */
  function reconcile(current: SessionSurfaceState, next: AgentSurfaceCandidate[]): void {
    const back = revivedSurfaceIds(current.lastCandidates, next);
    pruneClosedIds(next, current.closed);
    current.lastCandidates = next;
    // Un-closing is the whole revive: the tab reappears by derivation.
    // Focus stays wherever it was — revival must never steal it (ADR-013 ⑦).
    for (const id of back) current.closed.delete(id);
  }

  watch(
    sessionId,
    (id) => {
      const key = id ?? '';
      const next = bySession.get(key) ?? freshState();
      bySession.set(key, next);
      state.value = next;
      // Returning to a session reconciles against what it last saw, so a
      // batch that settled in the background still brings its tab back.
      reconcile(next, candidates.value);
    },
    { immediate: true },
  );

  const surfaces = computed<AgentSurfaceCandidate[]>(() =>
    visibleSurfaces(candidates.value, state.value.closed),
  );

  watch(
    candidates,
    (next) => reconcile(state.value, next),
    { flush: 'post' },
  );

  // The active surface can vanish (the user closed it, or a session switch).
  // Fall back to the main surface rather than a blank host.
  watch(surfaces, (next) => {
    if (activeId.value === MAIN_SURFACE_ID) return;
    if (next.some((s) => s.id === activeId.value)) return;
    activeId.value = MAIN_SURFACE_ID;
  });

  function activate(id: string): void {
    activeId.value = id;
  }

  /** ADR-013 ⑦'s one exception to "a new surface never takes focus": when the
   *  main session has nothing left to read because the command the user just
   *  typed handed the work straight to subagents, switching IS the lesser
   *  surprise. Every other case only adds a tab.
   *
   *  Called explicitly by the host at the moment a command is issued — not
   *  wired into a watch, so the automatic case stays visible and auditable. */
  function maybeAutoActivate(id: string, mainIdle: boolean): void {
    if (!mainIdle) return;
    if (!surfaces.value.some((s) => s.id === id)) return;
    activate(id);
  }

  function close(id: string): void {
    if (id === MAIN_SURFACE_ID) return; // the main surface is not closable
    state.value.closed.add(id);
    if (activeId.value === id) activate(MAIN_SURFACE_ID);
  }

  // The main tab is pinned at the head whenever the strip is visible, so
  // returning to the conversation is one click from any surface (SDR-012 /
  // ADR-014). It is a pure navigation tab — no phase dot, no count, no badge,
  // no close — batch semantics never apply to it. With no batch tabs the list
  // stays empty and the strip does not render (ADR-013 ⑧ zero-extra-chrome,
  // unchanged).
  const tabItems = computed<SurfaceTabItem[]>(() => {
    const batchTabs = surfaces.value.map((s) => ({
      id: s.id,
      label: s.label,
      phase: s.phase,
      count: s.total > 1 ? `${s.done}/${s.total}` : undefined,
      closable: true,
      attention: s.phase === 'attention',
      unclassified: s.unclassified,
    }));
    if (batchTabs.length === 0) return [];
    return [
      {
        id: MAIN_SURFACE_ID,
        label: sessionTitle?.value ?? '',
        phase: 'idle' as SurfacePhase,
        closable: false,
        attention: false,
        unclassified: false,
      },
      ...batchTabs,
    ];
  });

  return { surfaces, activeId, tabItems, activate, close, maybeAutoActivate };
}
