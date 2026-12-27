// @vitest-environment jsdom
// apps/mirri-web/test/subagent-dock-panel.e2e.test.ts
//
// The dock's batch-grouped subagent list (ADR-015 ④ / US2.9): one head per
// delegation batch with its members underneath, the expand default following the
// batch phase (waiting / running open, settled folded) with a manual choice
// remembered for the panel's lifetime, and every entry routing upward — the
// panel holds expand state and nothing else.
//
// Mounted for real in jsdom: the contract under test is what the rows expose to
// the pointer and what they report upward. Scrolling (the dock panel's own
// `overflow-y: auto`) is CSS and is not asserted here.
//
// The second half mounts ChatDock itself: the panel must reach the dock's
// `openSurface` emit with BOTH keys (batch + member), and the subagent pill must
// carry the needs-you badge whenever a batch waits on the user — the signal that
// replaces the retired auto-revival of a closed tab.

import { mount } from '@vue/test-utils';
import { defineComponent, h } from 'vue';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createI18n } from 'vue-i18n';

import ChatDock from '../src/components/chat/ChatDock.vue';
import PanelSource from '../src/components/chat/SubagentDockPanel.vue?raw';
import SubagentDockPanel from '../src/components/chat/SubagentDockPanel.vue';
import type { DockGroup, DockGroupMember } from '../src/lib/subagentDockGroups';
import type { SurfacePhase } from '../src/lib/agentSurfaces';
import type { ConversationStatus, TaskItem } from '../src/types';
import { messages } from '../src/i18n/locales';

// The dock and its rows resolve glyphs through the unplugin icon registry, whose
// virtual modules have no resolver under vitest (the same stub
// test/agent-surface.test.ts and test/member-blocks.test.ts use). `<Icon>`
// renders nothing on a missing entry, which is exactly what these assertions
// want: the DOM classes, not the glyphs.
vi.mock('../src/lib/icons', () => ({
  SIZE_PX: { sm: 14, md: 16, lg: 20 },
  getIcon: () => undefined,
  iconSvg: () => '',
}));

// The dock's pending cards pull in the markdown renderer, whose katex/mermaid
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

function member(id: string, over: Partial<DockGroupMember> = {}): DockGroupMember {
  return {
    id,
    name: id,
    phase: 'working',
    createdAt: '2026-12-09T00:00:00Z',
    timing: '',
    activity: '',
    ...over,
  };
}

function group(id: string, over: Partial<DockGroup> = {}): DockGroup {
  const members = over.members ?? [member(`${id}-m1`)];
  return {
    id,
    label: id,
    phase: 'running' satisfies SurfacePhase,
    done: 0,
    total: members.length,
    unclassified: false,
    ...over,
  };
}

function mountPanel(groups: DockGroup[], expandedIds?: Set<string>) {
  // Attached to the document: jsdom's `getComputedStyle` only resolves a style
  // sheet/inline cascade for a node that is actually rendered, and the v-show
  // fold is exactly what these cases assert.
  const host = document.createElement('div');
  document.body.append(host);
  return mount(SubagentDockPanel, {
    props: { groups, expandedIds },
    global: { plugins: [i18n()] },
    attachTo: host,
  });
}

describe('SubagentDockPanel', () => {
  afterEach(() => {
    document.body.innerHTML = '';
  });
  it('should render one group head per batch with description, count and phase', () => {
    // Given a running batch with one of two members done and a settled batch
    const w = mountPanel([
      group('b1', {
        label: 'audit the parser',
        phase: 'running',
        done: 1,
        total: 2,
        members: [member('m1', { phase: 'completed' }), member('m2')],
      }),
      group('b2', {
        label: 'write the report',
        phase: 'ok',
        done: 2,
        total: 2,
        members: [member('m3', { phase: 'completed' }), member('m4', { phase: 'completed' })],
      }),
    ]);

    // Then each batch reads as its own head: the description, the done/total
    // count and the aggregate's status dot — enough to tell the batches apart
    // without unfolding either of them
    const heads = w.findAll('.sdg-head');
    expect(heads).toHaveLength(2);
    expect(heads[0]!.text()).toContain('audit the parser');
    expect(heads[0]!.text()).toContain('1/2');
    expect(heads[0]!.find('.dot--running').exists()).toBe(true);
    expect(heads[1]!.text()).toContain('write the report');
    expect(heads[1]!.text()).toContain('2/2');
    expect(heads[1]!.find('.dot--ok').exists()).toBe(true);
  });

  it('should use the unclassified identity for a batch without a description', () => {
    // Given the synthetic batch that holds members with no parent tool call
    const w = mountPanel([group('unmapped', { label: '', unclassified: true, phase: 'attention' })]);

    // Then the head carries the fixed unclassified identity instead of a
    // fabricated description
    expect(w.find('.sdg-head .sdg-label').text()).toBe(messages.en!.surface!.unclassified);
  });

  it('should open the batch surface without member when the group head is clicked', async () => {
    // Given two batches
    const w = mountPanel([group('b1'), group('b2')]);

    // When the second head is clicked
    await w.findAll('.sdg-head')[1]!.trigger('click');

    // Then the batch itself is the target — no member is preselected
    expect(w.emitted('open')?.[0]).toEqual(['b2']);
  });

  it('should open with member focus when a member row is clicked', async () => {
    // Given a batch with two members
    const w = mountPanel([
      group('b1', { members: [member('m1'), member('m2')] }),
    ]);

    // When the second row is clicked
    await w.findAll('.sdg-member')[1]!.trigger('click');

    // Then both keys travel up: the batch to open and the member to focus
    expect(w.emitted('openMember')?.[0]).toEqual(['b1', 'm2']);
  });

  it('should emit cancel when a running member stop is clicked and hide it when settled', async () => {
    // Given one live member and one already settled
    const w = mountPanel([
      group('b1', {
        members: [member('m1', { phase: 'working' }), member('m2', { phase: 'completed' })],
      }),
    ]);
    const rows = w.findAll('.sdg-member-row');
    expect(rows).toHaveLength(2);

    // Then only a stoppable member offers the entry (US5.1: 只在可停止时出现)
    expect(rows[0]!.find('.sdg-stop').exists()).toBe(true);
    expect(rows[1]!.find('.sdg-stop').exists()).toBe(false);

    // When the stop is clicked
    await rows[0]!.find('.sdg-stop').trigger('click');

    // Then the cancel names the member and the row does not also open the
    // surface — one control, one action
    expect(w.emitted('cancel')?.[0]).toEqual(['m1']);
    expect(w.emitted('openMember')).toBeUndefined();
  });

  it('should give every member phase its own dot rule so no live phase falls through', () => {
    // The dot colour lives in scoped CSS, which jsdom does not apply (the
    // stylesheet is never inserted, so `getComputedStyle` sees no background).
    // The regression this guards is a MISSING selector rather than a wrong
    // paint, and a missing selector is exactly what the source can answer: a
    // member phase with no rule of its own falls through to the faint base and
    // a live member silently reads as dead.
    //
    // Given the panel's style block
    const style = PanelSource.slice(PanelSource.indexOf('<style'));
    const hasRule = (phase: string): boolean =>
      new RegExp(`\\.dot--${phase}\\b[^{]*\\{[^}]*\\}`).test(style) ||
      new RegExp(`\\.dot--[\\w,\\s.\\-]*\\.dot--${phase}\\b[^{]*\\{[^}]*\\}`).test(style);

    // Then every phase a member row can carry is styled — the accent pulse for
    // live work, warning for a wait, success for done, danger for failure, and
    // the faint base for "nothing to report"
    for (const phase of [
      'working',
      'awaiting',
      'suspended',
      'backoff',
      'completed',
      'failed',
      'aborted',
      'queued',
    ]) {
      expect(hasRule(phase), `no dot rule for the member phase \`${phase}\``).toBe(true);
    }
  });

  it('should show an accent pulsing dot for a working member and a faint one for a queued member', () => {
    // Given a batch with one member actively working and one still queued
    const w = mountPanel([
      group('b1', {
        members: [
          member('m1', { phase: 'working' }),
          member('m2', { phase: 'queued' }),
        ],
      }),
    ]);
    const dots = w.findAll('.sdg-member .dot');

    // Then each member phase carries its own dot: a live member reads as live
    // (the same accent pulse the tab strip and the member rail use), and a
    // queued one recedes. A missing entry would silently fall through to the
    // faint base and make working look dead.
    expect(dots[0]!.classes()).toContain('dot--working');
    expect(dots[1]!.classes()).toContain('dot--queued');
  });

  it('should offer the stop entry to a waiting member when it is still live', async () => {
    // Given a member parked on the user's decision — it has not finished, so it
    // is still stoppable (US5.1: the entry appears only when the member can be
    // stopped, and a wait is not an end)
    const w = mountPanel([
      group('b1', { phase: 'attention', members: [member('m1', { phase: 'awaiting' })] }),
    ]);
    const row = w.find('.sdg-member-row');
    expect(row.find('.sdg-stop').exists()).toBe(true);

    // When it is clicked
    await row.find('.sdg-stop').trigger('click');

    // Then the resulting cancel names the waiting member
    expect(w.emitted('cancel')?.[0]).toEqual(['m1']);
  });

  it('should name the member in the stop entry accessible label', () => {
    // Given two live members in one batch
    const w = mountPanel([
      group('b1', {
        members: [member('m1', { name: 'audit the parser' }), member('m2', { name: 'write the report' })],
      }),
    ]);

    // Then each stop entry says WHICH member it stops — "stop" repeated several
    // times per panel is not a usable accessible name (US5.1)
    expect(w.findAll('.sdg-stop').map((b) => b.attributes('aria-label'))).toEqual([
      'Stop audit the parser',
      'Stop write the report',
    ]);
  });

  it('should show the localized waiting copy when a member waits for the user', () => {
    // Given a waiting member — the derivation layer leaves its activity empty
    // because it owns no i18n
    const w = mountPanel([
      group('b1', {
        phase: 'attention',
        members: [member('m1', { phase: 'awaiting', activity: '' })],
      }),
    ]);

    // Then the row still says what it is waiting for, in the locale's words
    expect(w.find('.sdg-member').text()).toContain(messages.en!.surface!.memberAwaiting);
  });

  it('should expand waiting and running groups and collapse settled ones by default', () => {
    // Given one batch per tier
    const w = mountPanel([
      group('wait', { phase: 'attention', members: [member('w', { phase: 'awaiting' })] }),
      group('run', { phase: 'running', members: [member('r')] }),
      group('ok', { phase: 'ok', members: [member('d', { phase: 'completed' })] }),
      group('err', { phase: 'error', members: [member('e', { phase: 'failed' })] }),
    ]);
    const heads = w.findAll('.sdg-head');
    const rowsOf = (i: number) => w.findAll('.sdg-members')[i]!.findAll('.sdg-member');

    // Then the batches that need watching are open and the settled ones folded
    // — the default answers "which batch is still working" with no clicks
    expect(heads[0]!.attributes('aria-expanded')).toBe('true');
    expect(rowsOf(0)[0]!.isVisible()).toBe(true);
    expect(heads[1]!.attributes('aria-expanded')).toBe('true');
    expect(rowsOf(1)[0]!.isVisible()).toBe(true);
    expect(heads[2]!.attributes('aria-expanded')).toBe('false');
    expect(rowsOf(2)[0]!.isVisible()).toBe(false);
    expect(heads[3]!.attributes('aria-expanded')).toBe('false');
    expect(rowsOf(3)[0]!.isVisible()).toBe(false);
  });

  it('should remember a manual expand within the panel lifetime and reset after remount', async () => {
    // Given a settled batch, folded by default
    const settled = () => [
      group('b1', { phase: 'ok', members: [member('m1', { phase: 'completed' })] }),
    ];
    const w = mountPanel(settled());
    expect(w.find('.sdg-member').isVisible()).toBe(false);

    // When its head is clicked
    await w.find('.sdg-head').trigger('click');

    // Then it opens, and it stays open across a re-derivation with fresh group
    // objects — the panel remembers the choice, not the object identity
    expect(w.find('.sdg-member').isVisible()).toBe(true);
    await w.setProps({ groups: settled() });
    expect(w.find('.sdg-member').isVisible()).toBe(true);

    // And a remount forgets it: the panel's lifetime is the memory's lifetime
    const again = mountPanel(settled());
    expect(again.find('.sdg-member').isVisible()).toBe(false);
  });

  it('should keep a manual collapse when the group phase still defaults to open', async () => {
    // Given a waiting batch, open by default
    const waiting = () => [
      group('b1', { phase: 'attention', members: [member('m1', { phase: 'awaiting' })] }),
    ];
    const w = mountPanel(waiting());
    expect(w.find('.sdg-member').isVisible()).toBe(true);

    // When the user folds it
    await w.find('.sdg-head').trigger('click');

    // Then a later re-render cannot pop it back open — the manual choice wins
    // over the phase default for the rest of the panel's life
    await w.setProps({ groups: waiting() });
    expect(w.find('.sdg-head').attributes('aria-expanded')).toBe('false');
    expect(w.find('.sdg-member').isVisible()).toBe(false);
  });

  it('should default-expand an attention group that appears after mount', async () => {
    // Given one running batch at mount time
    const w = mountPanel([group('run', { phase: 'running', members: [member('r')] })]);

    // When a batch that waits on the user arrives later
    await w.setProps({
      groups: [
        group('run', { phase: 'running', members: [member('r')] }),
        group('wait', { phase: 'attention', members: [member('w', { phase: 'awaiting' })] }),
      ],
    });

    // Then it is open without any click: an untouched batch always follows its
    // phase default, so a wait can never arrive folded and unnoticed
    const late = w.findAll('.sdg-group')[1]!;
    expect(late.find('.sdg-head').attributes('aria-expanded')).toBe('true');
    expect(late.find('.sdg-member').isVisible()).toBe(true);
  });

  it('should follow the expandedIds prop when the host owns the expand state', async () => {
    // Given a controlled panel whose host expands only the settled batch
    const w = mountPanel(
      [
        group('wait', { phase: 'attention', members: [member('w', { phase: 'awaiting' })] }),
        group('ok', { phase: 'ok', members: [member('d', { phase: 'completed' })] }),
      ],
      new Set(['ok']),
    );
    const rowsOf = (i: number) => w.findAll('.sdg-members')[i]!.findAll('.sdg-member')[0]!;

    // Then the prop wins over both phase defaults and any local choice
    expect(rowsOf(0).isVisible()).toBe(false);
    expect(rowsOf(1).isVisible()).toBe(true);

    // And a head click only routes the open — the panel keeps no state of its
    // own while controlled, so nothing flips without the host's word
    await w.findAll('.sdg-head')[0]!.trigger('click');
    expect(w.emitted('open')?.[0]).toEqual(['wait']);
    expect(rowsOf(0).isVisible()).toBe(false);
  });
});

// ---------------------------------------------------------------------------
// ChatDock integration (ADR-015 ③④): the pill's waiting badge and the two-key
// open route.
// ---------------------------------------------------------------------------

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

function task(id: string): TaskItem {
  return { id, name: id, kind: 'subagent', state: 'run', timing: '' };
}

/** The dock's heavy children are stubbed: this suite is about the subagent
 *  panel and the pill badge, and the composer (a real editor) has its own
 *  suite. The panel itself stays real — its DOM is the thing under test. */
function mountDock(over: Record<string, unknown> = {}) {
  return mount(ChatDock, {
    props: {
      status: STATUS,
      dockPanel: 'subagent',
      bashTasks: [],
      subagentTasks: [task('m1')],
      bashRunning: 0,
      subagentRunning: 1,
      todoDoneCount: 0,
      hasDockWork: true,
      todos: [],
      ...over,
    },
    global: {
      plugins: [i18n()],
      stubs: {
        Composer: true,
        UsageStatsBar: true,
        TurnFailureBar: true,
        GoalStrip: true,
        TodoCard: true,
        QuestionCard: true,
        ApprovalCard: true,
      },
    },
  });
}

describe('ChatDock subagent dock panel', () => {
  it('should render the batch-grouped panel instead of the flat task list', () => {
    // Given the subagent panel is open with one batch
    const w = mountDock({ subagentGroups: [group('b1', { label: 'audit the parser' })] });

    // Then the dock shows grouped rows — one head per batch
    expect(w.findAll('.sdg-head')).toHaveLength(1);
    expect(w.find('.taskspane').exists()).toBe(false);
  });

  it('should forward the batch key and the member id when a member row is clicked', async () => {
    // Given a batch with a member
    const w = mountDock({
      subagentGroups: [group('b1', { members: [member('m1', { phase: 'working' })] })],
    });

    // When the member row is clicked
    await w.find('.sdg-member').trigger('click');

    // Then the dock emits both keys — the batch to open and the member to focus
    expect(w.emitted('openSurface')?.[0]).toEqual(['b1', 'm1']);
  });

  it('should forward only the batch key when a group head is clicked', async () => {
    // Given a batch with a member
    const w = mountDock({
      subagentGroups: [group('b1', { members: [member('m1', { phase: 'working' })] })],
    });

    // When the head is clicked
    await w.findAll('.sdg-head')[0]!.trigger('click');

    // Then the batch opens with no member preselected
    expect(w.emitted('openSurface')?.[0]).toEqual(['b1']);
  });

  it('should show the needs-you badge on the subagent pill when a batch waits', () => {
    // Given one waiting batch among others
    const w = mountDock({
      subagentGroups: [
        group('b1', { phase: 'running' }),
        group('b2', { phase: 'attention', members: [member('w', { phase: 'awaiting' })] }),
      ],
    });

    // Then the dock's subagent entry says so in words, not only in colour
    // (US2.9) — the signal that replaces a closed tab popping back open
    const badge = w.find('.dock-workbar .dw-badge');
    expect(badge.exists()).toBe(true);
    expect(badge.text()).toBe(messages.en!.surface!.needsYou);
  });

  it('should keep the pill plain when no batch waits', () => {
    // Given only running and settled batches
    const w = mountDock({
      subagentGroups: [group('b1', { phase: 'running' }), group('b2', { phase: 'ok' })],
    });

    // Then no badge is rendered — a badge that is always on is not a signal
    expect(w.find('.dock-workbar .dw-badge').exists()).toBe(false);
  });
});
