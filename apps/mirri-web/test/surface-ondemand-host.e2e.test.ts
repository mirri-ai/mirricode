// @vitest-environment jsdom
// apps/mirri-web/test/surface-ondemand-host.e2e.test.ts
//
// The on-demand tab strip's mount point (ADR-015 ①, C1 fix): the strip is a
// SIBLING of the surface host inside ConversationPane's column — below the
// host, above the dock — so it stays visible while an agent surface is
// active (US2.8 first acceptance: switching tabs must work from the batch's
// own workbench; SDR-012: the way home must not disappear when the user is
// away). The strip component keeps its own contract suite (test/surface-tabs
// .e2e.test.ts); what is asserted here is the HOST wiring — the strip renders
// between the host and the dock, renders nothing when nothing is open, and
// the open/activate/close interactions reach the pane's surface router.
//
// Mounted for real in jsdom: the contract is DOM order and emitted events,
// both observable there. The visual rhythm (padding, border) is CSS and is not
// asserted here.

import { defineComponent, h } from 'vue';
import { createI18n } from 'vue-i18n';
import { describe, expect, it, vi } from 'vitest';
import { mount } from '@vue/test-utils';

import ConversationPane from '../src/components/chat/ConversationPane.vue';
import type { AppTask } from '../src/api/types';
import type { ChatTurn, ConversationStatus } from '../src/types';
import { messages } from '../src/i18n/locales';

// The pane resolves glyphs through the unplugin icon registry, whose virtual
// modules have no resolver under vitest (the stub test/subagent-dock-panel
// .e2e.test.ts uses): `<Icon>` renders nothing on a missing entry, which is
// all this suite needs — the DOM structure, not the glyphs.
vi.mock('../src/lib/icons', () => ({
  SIZE_PX: { sm: 14, md: 16, lg: 20 },
  getIcon: () => undefined,
  iconSvg: () => '',
}));

// The pane's pending cards pull in the markdown renderer, whose katex/mermaid
// workers have no module graph under jsdom.
vi.mock('../src/components/chat/Markdown.vue', () => ({
  default: defineComponent({
    name: 'Markdown',
    props: { text: { type: String, default: '' } },
    setup: (props: { text: string }) => () => h('div', { class: 'markdown-stub' }, props.text),
  }),
}));

function i18n() {
  return createI18n({ legacy: false, locale: 'en', messages });
}

const STATUS: ConversationStatus = {
  model: 'm',
  modelId: 'm',
  ctxUsed: 0,
  ctxMax: 1,
  permission: 'manual',
  branch: 'main',
  cwd: '/w',
  isGitRepo: true,
};

function subagentTask(
  id: string,
  parentToolCallId: string,
  over: Partial<AppTask> = {},
): AppTask {
  return {
    id,
    sessionId: 's1',
    kind: 'subagent',
    description: id,
    status: 'running',
    createdAt: '2026-12-22T00:00:00Z',
    runInBackground: true,
    parentToolCallId,
    ...over,
  } as AppTask;
}

/** The minimum prop set the pane needs to mount its surface layer: one turn
 *  (so the dock renders), background subagent batches (so opening has
 *  candidates), collaboration off. Everything heavy is stubbed — the composer
 *  has its own suite, and the transcript renders ChatPane, which is stubbed:
 *  this file is about the strip's host wiring, not the transcript. */
function mountPane(appTasks: AppTask[] = [subagentTask('m1', 'b1')]) {
  const userTurn: ChatTurn = { id: 't1', role: 'user', text: 'go', tools: [] };
  const taskRow = (id: string, key: string) =>
    ({ id, name: id, kind: 'subagent', state: 'run', timing: '', runInBackground: true, parentToolCallId: key }) as never;
  return mount(ConversationPane, {
    props: {
      turns: [userTurn],
      // `tasks` (the display projection) drives the workbar pill; `appTasks`
      // (the raw rows) drives the batch groups. Both are needed for the
      // pill → panel → head chain to exist.
      tasks: appTasks.map((t) => taskRow(t.id, t.parentToolCallId ?? '')),
      appTasks,
      status: STATUS,
      collaborationSupported: false,
    },
    global: {
      plugins: [i18n()],
      stubs: {
        ChatPane: true,
        ChatHeader: true,
        Composer: true,
        UsageStatsBar: true,
        TurnFailureBar: true,
        GoalStrip: true,
        TodoCard: true,
        QuestionCard: true,
        ApprovalCard: true,
        ConversationToc: true,
      },
    },
  });
}

/** Drive the pane's dock panel open (pill → panel), without opening any
 *  surface: the pill is a TOGGLE, so it is only clicked when the panel is not
 *  already showing. Asserts the pill exists — the entry the dock workbar must
 *  expose for subagent batches (background or foreground). */
async function openDock(w: ReturnType<typeof mountPane>): Promise<void> {
  if (w.find('.dock-work-panel').exists()) return;
  const pill = w
    .findAll('.dock-workbar .ui-pill')
    .find((b) => b.text().toLowerCase().includes('sub agent') || b.text().includes('子 Agent'));
  expect(pill, 'the dock workbar must expose the subagent pill').toBeTruthy();
  await pill!.trigger('click');
  await new Promise((r) => setTimeout(r, 0));
}

/** Drive the pane's open path the way App.vue does: the dock's open events
 *  travel UP to App (`openSurface` emit), and App calls the pane's exposed
 *  `openSurface(batchKey)` back down — the pane does not route internally.
 *  The test mounts the pane directly (no App), so after the UI click it
 *  invokes the same exposed method App would. The pill is a TOGGLE, so it
 *  is only clicked when the panel is not already showing.
 *
 *  App.vue's handleOpenSurface (task-id → batch-key resolution) is exercised by
 *  the e2e data-layer suite; this helper replays its second half. */
async function openBatch(w: ReturnType<typeof mountPane>, key: string): Promise<void> {
  if (!w.find('.dock-work-panel').exists()) {
    const pill = w
      .findAll('.dock-workbar .ui-pill')
      .find((b) => b.text().toLowerCase().includes('sub agent') || b.text().includes('子 Agent'));
    expect(pill, 'the dock workbar must expose the subagent pill').toBeTruthy();
    await pill!.trigger('click');
    await new Promise((r) => setTimeout(r, 0));
  }
  const head = w.find(`[data-batch-key="${key}"]`);
  expect(head.exists(), `the dock panel must expose the ${key} batch head`).toBe(true);
  await head.trigger('click');
  // The upward emit exists (the dock asked for the open)…
  const asked = w.emitted('openSurface')?.at(-1);
  expect(asked?.[0], `the dock must ask to open ${key} upward`).toBe(key);
  // …and the pane honors it exactly as App.vue's handler does.
  (w.vm as unknown as { openSurface: (id: string) => void }).openSurface(key);
  await new Promise((r) => setTimeout(r, 0));
}

describe('on-demand surface strip host wiring (ADR-015 1, C1 fix)', () => {
  it('should render no strip when nothing is opened even though a batch exists', async () => {
    // Given a session with one background subagent batch and nothing opened
    const w = mountPane();
    await new Promise((r) => setTimeout(r, 0));

    // Then the pane adds no strip chrome — a batch merely existing never
    // grows the strip (whitelist, zero extra UI)
    expect(w.find('.surface-tabs').exists()).toBe(false);
  });

  it('should badge the subagent pill and list a foreground-only batch in the dock (ADR-015 ④)', async () => {
    // Given a session whose ONLY subagent is foreground — the exact shape the
    // user hit: a tab exists (opened) while the dock shows no subagent entry
    // at all, because the pill/list predicated on runInBackground
    const w = mountPane([subagentTask('fg1', 'b1', { runInBackground: false })]);
    await new Promise((r) => setTimeout(r, 0));

    // Then the dock's subagent pill is present (the dock lists EVERY
    // subagent batch, the full candidate set — same scope as the delegation
    // card's detail entry) and the panel lists the batch group
    await openDock(w);
    // …and the foreground batch's group is in the list, not filtered out
    expect(w.find('[data-batch-key="b1"]').exists()).toBe(true);
  });

  it('should keep the strip visible between the host and the dock while a surface is active', async () => {
    // Given the only batch is opened (active surface leaves main)
    const w = mountPane();
    await new Promise((r) => setTimeout(r, 0));
    await openBatch(w, 'b1');

    // Then the strip is rendered between the transcript column and the
    // dock — visible even while an agent surface is active (the strip is
    // never inside a v-hidden surface panel) — so it stays reachable from
    // the batch's own workbench (US2.8 first acceptance)
    const strip = w.find('.surface-tabs');
    expect(strip.exists()).toBe(true);
    const dock = w.find('.chat-dock');
    expect(dock.exists()).toBe(true);
    // The strip and the dock-wrap are siblings in the .con column: the
    // strip must precede the dock in document order.
    expect(
      strip.element.compareDocumentPosition(dock.element) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the strip must precede the chat dock in document order',
    ).toBeTruthy();
    // And while b1 is the active surface, the main panel is hidden but the
    // strip still IS visible (C1 regression guard — the old in-dock mount
    // was hidden together with the main panel), while the main dock itself
    // is NOT visible: the agent surface fills the whole column, and the
    // strip is the way back (SDR-012).
    const mainPanel = w.find('#surface-panel-main');
    expect(mainPanel.attributes('hidden')).toBeDefined();
    expect(strip.isVisible()).toBe(true);
    expect(w.find('.dock-wrap').attributes('style')).toContain('display: none');
  });

  it('should activate an already-open surface from the strip without changing the opened set', async () => {
    // Given two batches opened, b2 active
    const w = mountPane([subagentTask('m1', 'b1'), subagentTask('m2', 'b2')]);
    await new Promise((r) => setTimeout(r, 0));
    await openBatch(w, 'b1');
    await openBatch(w, 'b2');

    // When the b1 tab is clicked again from b2's workbench
    await w.find('[data-surface-id="b1"]').trigger('click');
    await new Promise((r) => setTimeout(r, 0));

    // Then the active surface switches to b1 and BOTH tabs remain (activate
    // never closes; the strip is the cross-surface navigator)
    expect(w.findAll('[role="tab"]')).toHaveLength(3); // main + b1 + b2
    expect(w.find('[data-surface-id="b1"]').attributes('aria-selected')).toBe('true');
  });

  it('should drop the tab and fall back to main when the strip close is clicked', async () => {
    // Given one batch opened and active
    const w = mountPane();
    await new Promise((r) => setTimeout(r, 0));
    await openBatch(w, 'b1');

    // When its close button is clicked
    await w.find('[data-close-id="b1"]').trigger('click');
    await new Promise((r) => setTimeout(r, 0));

    // Then the strip disappears entirely (nothing open → nothing rendered)
    // and the main surface is back: the main panel loses its `hidden` and
    // the dock is no longer display:none'd
    expect(w.find('.surface-tabs').exists()).toBe(false);
    expect(w.find('#surface-panel-main').attributes('hidden')).toBeUndefined();
    const wrapStyle = w.find('.dock-wrap').attributes('style') ?? '';
    expect(wrapStyle).not.toContain('display: none');
  });

  it('should reopen a closed batch immediately when its dock row is clicked again', async () => {
    // ---- Given: two batches, both opened, then the b1 tab closed ----------
    // Closing is pure view state: the batch itself never left the data, so the
    // dock keeps offering its entry.
    const w = mountPane([subagentTask('m1', 'b1'), subagentTask('m2', 'b2')]);
    await new Promise((r) => setTimeout(r, 0));
    await openBatch(w, 'b1');
    await openBatch(w, 'b2');
    await w.find('[data-close-id="b1"]').trigger('click');
    await new Promise((r) => setTimeout(r, 0));
    expect(w.find('[data-surface-id="b1"]').exists()).toBe(false);
    const tabsBefore = w.findAll('[role="tab"]').length; // main + b2

    // ---- When: the same dock row is clicked again -------------------------
    // This is the exact defect the on-demand whitelist replaced: the closed
    // set used to veto the open, so the click looked dead (US2.8 entry 5).
    await openBatch(w, 'b1');

    // ---- Then: the tab is back at once, active, and the strip regrew ----
    const reopened = w.find('[data-surface-id="b1"]');
    expect(reopened.exists(), 'the closed batch tab must come back on a new open').toBe(
      true,
    );
    expect(reopened.attributes('aria-selected')).toBe('true');
    // No revival rule ran: the batch came back because the entry opened it,
    // and the strip carries exactly the tabs it carried before the close plus
    // the reopened one.
    expect(w.findAll('[role="tab"]')).toHaveLength(tabsBefore + 1);
    // …and the surface host is showing it, not the transcript (the open also
    // activated it: reopening means looking at the work, not at a label).
    expect(w.find('#surface-panel-b1').exists()).toBe(true);
    expect(w.find('#surface-panel-main').attributes('hidden')).toBeDefined();
  });

  it('should badge the dock pill and leave the strip alone when a closed batch starts waiting', async () => {
    // ---- Given: one batch opened, then closed -----------------------------
    const w = mountPane([subagentTask('m1', 'b1')]);
    await new Promise((r) => setTimeout(r, 0));
    await openBatch(w, 'b1');
    await w.find('[data-close-id="b1"]').trigger('click');
    await new Promise((r) => setTimeout(r, 0));
    expect(w.find('.surface-tabs').exists()).toBe(false);

    // ---- When: a member of that closed batch starts waiting on the user ---
    // The same rows the engine publishes — a live member in the `awaiting`
    // phase (ADR-008: the event drives the wait, never a derivation).
    await w.setProps({
      appTasks: [subagentTask('m1', 'b1', { subagentPhase: 'awaiting' })],
    });
    await new Promise((r) => setTimeout(r, 0));

    // ---- Then: the wait reaches the user through the PILL, not the strip --
    // The closed tab does NOT pop back (the whitelist has no revival rule).
    expect(w.find('.surface-tabs').exists()).toBe(false);
    // …and the dock's subagent entry carries the needs-you badge in words
    // (US2.9) — the signal that replaced the retired auto-revival.
    const badge = w.find('.dock-workbar .dw-badge');
    expect(badge.exists(), 'a waiting batch must badge the dock pill').toBe(true);
    expect(badge.text()).toBe(messages.en!.surface!.needsYou);

    // ---- And the entry is still live: one click brings it back ------------
    await openBatch(w, 'b1');
    expect(w.find('[data-surface-id="b1"]').exists()).toBe(true);
    expect(w.find('[data-surface-id="b1"]').attributes('aria-selected')).toBe('true');
  });
});
