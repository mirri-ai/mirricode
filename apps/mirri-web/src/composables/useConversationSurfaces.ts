// apps/mirri-web/src/composables/useConversationSurfaces.ts
// Surface routing state (ADR-013 ②, revised by ADR-015 ①②): which surface is
// shown, and which surfaces the user has opened in this session. The opened
// set is a whitelist — a batch earns a tab only when an entry opens it, and a
// closed tab is reopened by opening it again, with no revival rule in between.
// This is view state, not data.
import { computed, reactive, shallowRef, watch, type ComputedRef, type Ref } from 'vue';
import type { AppTask } from '../api/types';
import {
  agentSurfaceCandidates,
  pruneOpenIds,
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
  /** Batches the user opened in this session (the whitelist). */
  open: Set<string>;
}

function freshState(): SessionSurfaceState {
  return reactive({
    activeId: MAIN_SURFACE_ID,
    open: new Set<string>(),
  });
}

/** Surface routing state is view state, not data: in-memory, per session, and
 *  deliberately forgotten on reload. Coming back to a session should show the
 *  session as it is, not the tabs you had opened before a refresh (ADR-015 ①). */
export function useConversationSurfaces(
  tasks: Ref<AppTask[]>,
  sessionId: Ref<string | undefined>,
  sessionTitle?: Ref<string | undefined>,
): {
  surfaces: ComputedRef<AgentSurfaceCandidate[]>;
  activeId: Ref<string>;
  tabItems: ComputedRef<SurfaceTabItem[]>;
  activate: (id: string) => void;
  open: (id: string) => void;
  close: (id: string) => void;
  hasCandidate: (id: string) => boolean;
} {
  // Small per-session view state; bounded by how many sessions this window
  // has visited. Each entry is a string + the session's open set.
  const bySession = new Map<string, SessionSurfaceState>();
  // The CURRENT session's state must be a reactive ref: `surfaces` reads
  // `state.value.open`, so both a session swap and an open-set mutation are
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

  // Candidates = the data-derived set, independent of what is open. Both the
  // visible set (a subset) and the open entries' existence check read it.
  const candidates = computed<AgentSurfaceCandidate[]>(() =>
    agentSurfaceCandidates(tasks.value),
  );

  /** Drop this session's open records for batches that are gone, so no dead
   *  key survives (ADR-015 ①). Runs both when the data changes AND when the user
   *  returns to the session. */
  function reconcile(current: SessionSurfaceState, next: AgentSurfaceCandidate[]): void {
    pruneOpenIds(next, current.open);
  }

  watch(
    sessionId,
    (id) => {
      const key = id ?? '';
      const next = bySession.get(key) ?? freshState();
      bySession.set(key, next);
      state.value = next;
      // Returning to a session reconciles against the current data, so a batch
      // that vanished while the user was elsewhere leaves no open record.
      reconcile(next, candidates.value);
    },
    { immediate: true },
  );

  const surfaces = computed<AgentSurfaceCandidate[]>(() =>
    visibleSurfaces(candidates.value, state.value.open),
  );

  watch(
    candidates,
    (next) => reconcile(state.value, next),
    { flush: 'post' },
  );

  // The active surface can vanish (the user closed it, or a session switch).
  // Fall back to the main surface rather than a blank host. This covers a
  // surface LEAVING the visible set; it cannot cover an id that never entered
  // it, which is why `open` guards its own input — a Set key it never added
  // triggers no recompute of `surfaces`, so no correction would fire.
  watch(surfaces, (next) => {
    if (activeId.value === MAIN_SURFACE_ID) return;
    if (next.some((s) => s.id === activeId.value)) return;
    activeId.value = MAIN_SURFACE_ID;
  });

  /** Switch between surfaces that are ALREADY open. It does not make a surface
   *  exist: `open` is the only legal way in (ADR-015 ① — the opened set is the
   *  whitelist), so passing an id that is not a candidate would focus a surface
   *  nobody can see, and the blank host would never be corrected. */
  function activate(id: string): void {
    activeId.value = id;
  }

  /** Open a batch's surface: add the tab and focus it (ADR-015 ①). This is the
   *  only legal path into a surface — every "open the subagent" entry funnels
   *  here, so a batch the user closed comes back immediately: no state
   *  transition, no revival rule, no wait. `activate` handles the rest (moving
   *  between surfaces that are already open).
   *
   *  A key with no candidate behind it is dropped: opening it would add a tab
   *  with no data (and, before that, dangle the focus on an invisible surface).
   *  Callers reach here through an existence check, but the guard is what makes
   *  that a safety net rather than the only line of defence. */
  function open(id: string): void {
    if (!hasCandidate(id)) return;
    state.value.open.add(id);
    activate(id);
  }

  function close(id: string): void {
    if (id === MAIN_SURFACE_ID) return; // the main surface is not closable
    state.value.open.delete(id);
    if (activeId.value === id) activate(MAIN_SURFACE_ID);
  }

  /** Whether a batch exists in the data. Deliberately reads the CANDIDATE set,
   *  not the visible set: an entry whose batch is closed but present must still
   *  resolve, otherwise the open request is swallowed and the click looks dead
   *  (ADR-015 ② — the defect this whitelist replaces). */
  function hasCandidate(id: string): boolean {
    return candidates.value.some((s) => s.id === id);
  }

  // The main tab is pinned at the head whenever the strip is visible, so
  // returning to the conversation is one click from any surface (SDR-012 /
  // ADR-014). It is a pure navigation tab — no phase dot, no count, no badge,
  // no close — batch semantics never apply to it. With nothing opened the list
  // stays empty and the strip does not render (ADR-015 ① zero-extra-chrome).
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

  return { surfaces, activeId, tabItems, activate, open, close, hasCandidate };
}
