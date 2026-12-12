// apps/mirri-web/src/composables/useDetailPanel.ts
// Unified right-side detail layer. Only one detail is open at a time.

import { computed, ref, toRaw, watch, type Ref } from 'vue';
import type { ToolCall, ToolDiffTarget } from '../types';
import type { DetailTarget } from './useFilePreview';
import type { useMirriWebClient } from './useMirriWebClient';
import { buildEditDiffLines, extractEditPath, findToolCallById } from '../lib/toolDiff';
import { toolLabel } from '../lib/toolMeta';
import { clampPanelWidth, panelMaxWidth, useViewportWidth } from './useViewportWidth';

type MirriWebClient = ReturnType<typeof useMirriWebClient>;

const PREVIEW_WIDTH_KEY = 'mirri-web.file-preview-width';
export const PREVIEW_MIN = 320;

/**
 * Project a tool call onto the diff panel payload.
 *
 * Pure, and takes the tool ENTITY alone (never an id to be looked up in a
 * transcript) — that is what makes a MEMBER's card work: those tools live in
 * the member block model, never in `client.turns`.
 *
 * The projection mirrors the card's own render gate: the diff entry is only
 * offered with `toolDiffPanel`, and the panel shows a from-args diff when one
 * can be built, the tool output otherwise. A tool with NEITHER has nothing to
 * show, so it yields null rather than a blank panel (US2.6 "no fake buttons").
 */
export function toolDiffTargetFrom(tool: ToolCall): ToolDiffTarget | null {
  const lines = tool.status === 'error' ? null : buildEditDiffLines(tool);
  if (!lines && (!tool.output || tool.output.length === 0)) return null;
  return {
    id: tool.id,
    title: toolLabel(tool.name),
    path: extractEditPath(tool.arg),
    // On error the diff describes what was attempted, not what happened —
    // show the tool output (the failure reason) instead.
    lines,
    output: tool.output,
  };
}

export interface UseDetailPanelOptions {
  client: MirriWebClient;
  /** Mirrored sidebar width (px) so the preview max-width stays within the viewport. */
  sideWidth: Ref<number>;
  /** Shared owner of the single right-side slot (also written by useFilePreview). */
  detailTarget: Ref<DetailTarget | null>;
  /** Closes the file preview; injected to avoid a composable-to-composable import cycle. */
  closeFilePreview: () => void;
}

export function useDetailPanel({
  client,
  sideWidth,
  detailTarget,
  closeFilePreview,
}: UseDetailPanelOptions) {
  // ---------------------------------------------------------------------------
  // Panel width helpers
  // ---------------------------------------------------------------------------
  const { viewportWidth } = useViewportWidth();

  // Area available to the right of the sidebar (conversation + preview).
  const previewAreaWidth = computed(() =>
    Math.max(0, viewportWidth.value - sideWidth.value),
  );

  // Largest preview width that still leaves the conversation pane usable.
  const previewMax = computed(() =>
    panelMaxWidth(previewAreaWidth.value, PREVIEW_MIN, PREVIEW_MIN),
  );

  function clampPreviewWidth(width: number): number {
    return clampPanelWidth(Math.round(width), PREVIEW_MIN, previewMax.value);
  }

  function defaultPreviewWidth(): number {
    return clampPreviewWidth(previewAreaWidth.value / 2);
  }

  const previewDefaultWidth = computed(() => defaultPreviewWidth());
  const previewWidth = ref(previewDefaultWidth.value);
  // Rendered width, clamped to the current cap so a restored width or a window
  // shrink can never push the resize handle off-screen.
  const previewPanelWidth = computed(() =>
    clampPanelWidth(previewWidth.value, PREVIEW_MIN, previewMax.value),
  );

  // ---------------------------------------------------------------------------
  // Thinking panel
  // ---------------------------------------------------------------------------
  const thinkingTarget = ref<{ turnId: string; blockIndex: number } | null>(null);

  const thinkingPanelText = computed<string | null>(() => {
    const target = thinkingTarget.value;
    if (!target) return null;
    const turn = client.turns.value.find((tn) => tn.id === target.turnId);
    const blk = turn?.blocks?.[target.blockIndex];
    return blk?.kind === 'thinking' ? blk.thinking : null;
  });

  const thinkingVisible = computed(() => thinkingPanelText.value !== null);

  function openThinkingPanel(target: { turnId: string; blockIndex: number }): void {
    const current = thinkingTarget.value;
    if (current && current.turnId === target.turnId && current.blockIndex === target.blockIndex) {
      thinkingTarget.value = null;
      if (detailTarget.value === 'thinking') detailTarget.value = null;
      return;
    }
    detailTarget.value = 'thinking';
    thinkingTarget.value = target;
  }

  function closeThinkingPanel(): void {
    thinkingTarget.value = null;
    if (detailTarget.value === 'thinking') detailTarget.value = null;
  }

  // ---------------------------------------------------------------------------
  // Compaction summary panel
  // ---------------------------------------------------------------------------
  const compactionTarget = ref<{ turnId: string } | null>(null);

  const compactionPanelText = computed<string | null>(() => {
    const target = compactionTarget.value;
    if (!target) return null;
    const turn = client.turns.value.find((tn) => tn.id === target.turnId);
    return turn?.role === 'compaction' && turn.text ? turn.text : null;
  });

  const compactionPanelVisible = computed(() => compactionPanelText.value !== null);

  function openCompactionPanel(target: { turnId: string }): void {
    if (compactionTarget.value?.turnId === target.turnId) {
      compactionTarget.value = null;
      if (detailTarget.value === 'compaction') detailTarget.value = null;
      return;
    }
    detailTarget.value = 'compaction';
    compactionTarget.value = target;
  }

  function closeCompactionPanel(): void {
    compactionTarget.value = null;
    if (detailTarget.value === 'compaction') detailTarget.value = null;
  }

  // ---------------------------------------------------------------------------
  // Edit/Write tool-call diff preview
  // ---------------------------------------------------------------------------
  // The payload comes from the tool ENTITY the card handed over, not from an
  // id looked up in a transcript: a member's cards live in the member block
  // model and never in `client.turns` (ADR-009 open item b).
  //
  // The id is kept only to RE-resolve against the main transcript: `turns` is
  // re-derived from the session messages on every refresh, so a card opened
  // while running would otherwise freeze on the snapshot taken at open time.
  // When the transcript carries that id, the live entity wins; otherwise (a
  // member card) the handed-over entity is the payload.
  const toolDiffTool = ref<ToolCall | null>(null);

  const toolDiffToolId = computed<string | null>(() => toolDiffTool.value?.id ?? null);

  const liveToolDiffTool = computed<ToolCall | null>(() => {
    const id = toolDiffToolId.value;
    if (!id) return null;
    return findToolCallById(client.turns.value, id) ?? null;
  });

  const toolDiffTarget = computed<ToolDiffTarget | null>(() => {
    const tool = liveToolDiffTool.value ?? toolDiffTool.value;
    return tool ? toolDiffTargetFrom(tool) : null;
  });

  const toolDiffVisible = computed(() => toolDiffTarget.value !== null);

  function openToolDiff(tool: ToolCall): void {
    // No payload, no panel — the card gates its entry, this is the
    // belt-and-braces check (US2.6 "no fake buttons").
    if (!toolDiffTargetFrom(tool)) return;
    if (detailTarget.value === 'toolDiff' && toolDiffToolId.value === tool.id) {
      closeToolDiff();
      return;
    }
    detailTarget.value = 'toolDiff';
    toolDiffTool.value = toRaw(tool);
  }

  function closeToolDiff(): void {
    toolDiffTool.value = null;
    if (detailTarget.value === 'toolDiff') detailTarget.value = null;
  }

  // ---------------------------------------------------------------------------
  // Diff detail layer (opened from the chat header git area)
  // ---------------------------------------------------------------------------
  const detailDiffMode = ref<'list' | 'detail'>('list');
  const detailDiffPath = ref<string | null>(null);

  function openDiffDetail(): void {
    if (detailTarget.value === 'diff') {
      closeDiffDetail();
      return;
    }
    detailTarget.value = 'diff';
    detailDiffMode.value = 'list';
    detailDiffPath.value = null;
    void client.loadGitStatus(client.activeSessionId.value);
  }

  function closeDiffDetail(): void {
    if (detailTarget.value === 'diff') detailTarget.value = null;
    detailDiffMode.value = 'list';
    detailDiffPath.value = null;
    client.clearFileDiff();
  }

  async function selectDiffFile(path: string): Promise<void> {
    detailDiffMode.value = 'detail';
    detailDiffPath.value = path;
    await client.loadFileDiff(path);
  }

  // ---------------------------------------------------------------------------
  // Terminal panel (opened from the chat header / mobile top bar)
  // ---------------------------------------------------------------------------
  // The xterm panel owns its own state via useTerminal (list → create/attach);
  // this layer only claims / releases the shared right-side slot. It is
  // excluded from the per-session snapshot restore on purpose: the terminal
  // is a process-bearing occupant (unlike the purely derived thinking /
  // compaction panels), matching the file/diff exclusion precedent — restoring
  // it would re-attach a live shell the user may not want running.
  function openTerminalPanel(): void {
    // No session scope → no terminal. Both entries are session-gated, but a
    // race (the session archived elsewhere between render and click) must not
    // strand an unrenderable target in the shared slot (on mobile that would
    // be a full-screen overlay with no close affordance).
    if (!client.activeSessionId.value) return;
    if (detailTarget.value === 'terminal') {
      closeTerminalPanel();
      return;
    }
    detailTarget.value = 'terminal';
  }

  function closeTerminalPanel(): void {
    if (detailTarget.value === 'terminal') detailTarget.value = null;
  }

  // ---------------------------------------------------------------------------
  // Side chat (BTW) — now rendered in the unified right-side detail layer.
  // ---------------------------------------------------------------------------
  async function openSideChatTab(prompt?: string): Promise<void> {
    // Empty-composer heal: `/btw [<question>]` from the new-session screen needs
    // a parent session before openSideChat can start a BTW sub-agent. Create one
    // in the active workspace (same path as the first prompt / a new-session
    // skill / goal), then open the side chat on it.
    if (!client.activeSessionId.value && client.activeWorkspaceId.value) {
      await client.startSessionAndOpenSideChat(client.activeWorkspaceId.value, prompt);
    } else {
      await client.openSideChat(prompt);
    }
    detailTarget.value = 'btw';
  }

  function closeSideChat(): void {
    client.closeSideChat();
    if (detailTarget.value === 'btw') detailTarget.value = null;
  }

  // Only hides the right-side BTW panel; the side-chat target is per-session and
  // preserved so switching back to a session restores its BTW transcript.
  function hideSideChatPanel(): void {
    if (detailTarget.value === 'btw') detailTarget.value = null;
  }

  const btwVisible = computed(() => client.sideChatVisible.value);

  /** Any occupant of the shared right-side slot. */
  const sidePanelVisible = computed(
    () =>
      detailTarget.value !== null &&
      (detailTarget.value !== 'thinking' || thinkingVisible.value) &&
      (detailTarget.value !== 'compaction' || compactionPanelVisible.value) &&
      (detailTarget.value !== 'toolDiff' || toolDiffVisible.value) &&
      (detailTarget.value !== 'btw' || btwVisible.value),
  );

  /** True while the panel's resize handle is being dragged — the width
      transition is disabled so the panel follows the pointer 1:1. */
  const panelDragging = ref(false);

  // ---------------------------------------------------------------------------
  // Per-session panel snapshot (in-memory only). Switching sessions still closes
  // the right-side detail layer, but for the transient panels whose content is
  // re-derived from the session's turns (thinking / compaction / toolDiff) or
  // already stored per session (btw), we remember which one was open and
  // restore it when the user switches back.
  //
  // File preview ('file') and git diff ('diff') are intentionally excluded:
  // their content is tied to the active session's cwd / git state and is
  // re-fetched on demand, so restoring them across sessions would be ambiguous.
  // ---------------------------------------------------------------------------
  type PanelSnapshot =
    | { kind: 'thinking'; turnId: string; blockIndex: number }
    | { kind: 'compaction'; turnId: string }
    | { kind: 'toolDiff'; tool: ToolCall }
    | { kind: 'btw' };

  const snapshotBySession = ref<Record<string, PanelSnapshot>>({});

  function captureSnapshot(): PanelSnapshot | null {
    switch (detailTarget.value) {
      case 'thinking':
        return thinkingTarget.value ? { kind: 'thinking', ...thinkingTarget.value } : null;
      case 'compaction':
        return compactionTarget.value ? { kind: 'compaction', ...compactionTarget.value } : null;
      case 'toolDiff':
        return toolDiffTool.value ? { kind: 'toolDiff', tool: toRaw(toolDiffTool.value) } : null;
      case 'btw':
        return { kind: 'btw' };
      default:
        return null;
    }
  }

  function restoreSnapshot(snap: PanelSnapshot | undefined): void {
    if (!snap) return;
    switch (snap.kind) {
      case 'thinking':
        thinkingTarget.value = { turnId: snap.turnId, blockIndex: snap.blockIndex };
        detailTarget.value = 'thinking';
        break;
      case 'compaction':
        compactionTarget.value = { turnId: snap.turnId };
        detailTarget.value = 'compaction';
        break;
      case 'toolDiff': {
        const payload = toolDiffTargetFrom(snap.tool);
        if (!payload) break;
        toolDiffTool.value = snap.tool;
        detailTarget.value = 'toolDiff';
        break;
      }
      case 'btw':
        // Only re-open the BTW panel if this session still has a live side chat;
        // the snapshot can outlive it if the user closed the side chat explicitly.
        if (client.sideChatVisible.value) detailTarget.value = 'btw';
        break;
    }
  }

  // Escape closes whichever transient right-side detail panel is open.
  function closeOpenSidePanel(): boolean {
    if (detailTarget.value === 'thinking' && thinkingVisible.value) { closeThinkingPanel(); return true; }
    if (detailTarget.value === 'compaction' && compactionPanelVisible.value) { closeCompactionPanel(); return true; }
    if (detailTarget.value === 'toolDiff' && toolDiffVisible.value) { closeToolDiff(); return true; }
    if (detailTarget.value === 'file') { closeFilePreview(); return true; }
    if (detailTarget.value === 'diff') { closeDiffDetail(); return true; }
    if (detailTarget.value === 'terminal') { closeTerminalPanel(); return true; }
    if (detailTarget.value === 'btw') { closeSideChat(); return true; }
    return false;
  }

  watch(client.activeSessionId, (newId, oldId) => {
    // Remember the leaving session's open panel (restorable kinds only) before
    // the close calls below wipe the target refs.
    if (oldId) {
      const snap = captureSnapshot();
      if (snap) snapshotBySession.value[oldId] = snap;
      else delete snapshotBySession.value[oldId];
    }
    // Close everything for the incoming session (unchanged behavior).
    closeFilePreview();
    closeThinkingPanel();
    closeCompactionPanel();
    closeToolDiff();
    closeDiffDetail();
    closeTerminalPanel();
    hideSideChatPanel();
    // Restore the entering session's panel, if it had one.
    if (newId) {
      restoreSnapshot(snapshotBySession.value[newId]);
    }
  });

  return {
    PREVIEW_WIDTH_KEY,
    PREVIEW_MIN,
    previewDefaultWidth,
    previewMax,
    previewWidth,
    previewPanelWidth,
    thinkingPanelText,
    thinkingVisible,
    openThinkingPanel,
    closeThinkingPanel,
    compactionPanelText,
    compactionPanelVisible,
    openCompactionPanel,
    closeCompactionPanel,
    toolDiffTarget,
    toolDiffVisible,
    openToolDiff,
    closeToolDiff,
    detailDiffMode,
    detailDiffPath,
    openDiffDetail,
    closeDiffDetail,
    selectDiffFile,
    openTerminalPanel,
    closeTerminalPanel,
    btwVisible,
    openSideChatTab,
    closeSideChat,
    hideSideChatPanel,
    sidePanelVisible,
    panelDragging,
    closeOpenSidePanel,
  };
}
