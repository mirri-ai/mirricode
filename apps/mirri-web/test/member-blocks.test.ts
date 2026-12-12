// @vitest-environment jsdom
// apps/mirri-web/test/member-blocks.test.ts
// Spec for the member narrative's content-block read faces (supervision
// ADR-009): the settled journal path and the live task path must both produce
// the main transcript's ordered block model (thinking / text / tool cards),
// with tool pairing, status and order preserved.
//
// It also pins the member path's render contract on the two components that
// consume it (the rail and the worklog): which block kinds reach BlockStream,
// how the rail assigns colors across the batch, and how a phase maps onto the
// shared status-dot vocabulary. `surface.*` i18n keys are registered in a
// later task, so no assertion depends on the rendered copy.
import { mount } from '@vue/test-utils';
import { defineComponent, h } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import { createI18n } from 'vue-i18n';
import { blockStreamKinds } from '../src/lib/blockStreamContract';
import { memberBlocksFromLive, memberBlocksFromMessages } from '../src/lib/memberBlocks';
import { renderBlocksFromBlocks } from '../src/components/chatTurnRendering';
import MemberRail from '../src/components/chat/MemberRail.vue';
import MemberWorklog from '../src/components/chat/MemberWorklog.vue';
import BlockStream from '../src/components/chat/BlockStream.vue';
import type { SwarmMember } from '../src/composables/swarmGroups';
import { messages } from '../src/i18n/locales';
import type { AppMessage, AppMessageContent, AgentStep, AppSubagentPhase } from '../src/api/types';

// Markdown.vue pulls the stream-markdown/katex worker chain, which does not
// load under jsdom — the same reason test/approval-card.test.ts stubs it. The
// stub keeps the text visible so the result section can still be asserted.
vi.mock('../src/components/chat/Markdown.vue', () => ({
  default: defineComponent({
    name: 'Markdown',
    props: { text: { type: String, default: '' } },
    setup: (props: { text: string }) => () => h('div', { class: 'markdown-stub' }, props.text),
  }),
}));

// The tool cards resolve their glyphs through the unplugin icon registry,
// whose virtual modules have no resolver under vitest.
vi.mock('../src/lib/icons', () => ({
  SIZE_PX: { sm: 14, md: 16, lg: 20 },
  getIcon: () => undefined,
  iconSvg: () => '',
}));

function message(role: AppMessage['role'], content: AppMessageContent[]): AppMessage {
  return {
    id: `msg_${Math.random().toString(36).slice(2)}`,
    sessionId: 'sess_1',
    role,
    content,
    createdAt: '2026-10-18T00:00:00.000Z',
  };
}

describe('memberBlocksFromMessages', () => {
  it('should produce thinking, text and tool blocks in happening order when the journal interleaves them', () => {
    // Given a member journal: thinking → text → tool call → result → final text.
    const messages: AppMessage[] = [
      message('assistant', [
        { type: 'thinking', thinking: 'Let me look at the repo first.' },
        { type: 'text', text: 'Investigating the panel rendering.' },
        { type: 'toolUse', toolCallId: 'tc_1', toolName: 'Read', input: { path: 'a.ts' } },
      ]),
      message('tool', [{ type: 'toolResult', toolCallId: 'tc_1', output: 'file body', isError: false }]),
      message('assistant', [{ type: 'text', text: 'The panel needs restructuring.' }]),
    ];

    const blocks = memberBlocksFromMessages(messages);

    // Then the block kinds follow the journal's true order (the second
    // assistant message seams in as a step boundary).
    expect(blocks.map((b) => b.kind)).toEqual(['thinking', 'text', 'tool', 'stepBoundary', 'text']);
  });

  it('should pair a tool result onto its tool card with status and output when the journal contains both', () => {
    const messages: AppMessage[] = [
      message('assistant', [{ type: 'toolUse', toolCallId: 'tc_1', toolName: 'Bash', input: 'cargo test' }]),
      message('tool', [{ type: 'toolResult', toolCallId: 'tc_1', output: 'test result: ok', isError: true }]),
    ];

    const [toolBlock] = memberBlocksFromMessages(messages);

    expect(toolBlock?.kind).toBe('tool');
    if (toolBlock?.kind === 'tool') {
      expect(toolBlock.tool.name).toBe('Bash');
      expect(toolBlock.tool.status).toBe('error');
      expect(toolBlock.tool.output).toEqual(['test result: ok']);
      expect(toolBlock.tool.arg).toBe('cargo test');
    }
  });

  it('should keep a tool card running when the journal ends before its result arrives', () => {
    const messages: AppMessage[] = [
      message('assistant', [{ type: 'toolUse', toolCallId: 'tc_1', toolName: 'Read', input: 'b.ts' }]),
    ];

    const [toolBlock] = memberBlocksFromMessages(messages);

    expect(toolBlock?.kind).toBe('tool');
    if (toolBlock?.kind === 'tool') expect(toolBlock.tool.status).toBe('running');
  });

  it('should drop an orphan tool result when the journal starts mid-flight without its call', () => {
    const messages: AppMessage[] = [
      message('tool', [{ type: 'toolResult', toolCallId: 'tc_missing', output: 'late output', isError: false }]),
    ];

    expect(memberBlocksFromMessages(messages)).toEqual([]);
  });

  it('should merge consecutive text segments into one block instead of fragmenting them', () => {
    // Given two text parts within ONE assistant message (no seam)
    const messages: AppMessage[] = [
      message('assistant', [
        { type: 'text', text: 'Part one.' },
        { type: 'text', text: 'Part two.' },
      ]),
    ];

    const blocks = memberBlocksFromMessages(messages);

    expect(blocks).toEqual([{ kind: 'text', text: 'Part one.\nPart two.' }]);
  });

  it('should keep toolUse progress lines as the running card output when present', () => {
    const messages: AppMessage[] = [
      message('assistant', [
        {
          type: 'toolUse',
          toolCallId: 'tc_1',
          toolName: 'Bash',
          input: 'sleep 1',
          outputLines: ['line 1', 'line 2'],
        },
      ]),
    ];

    const [toolBlock] = memberBlocksFromMessages(messages);

    expect(toolBlock?.kind).toBe('tool');
    expect(toolBlock?.kind === 'tool' && toolBlock.tool.output).toEqual(['line 1', 'line 2']);
  });
});

describe('memberBlocksFromLive', () => {
  function step(overrides: Partial<AgentStep> = {}): AgentStep {
    return {
      id: 'tc_1',
      name: 'Read',
      arg: 'a.ts',
      status: 'ok',
      outputLines: [],
      seq: 1,
      ...overrides,
    };
  }

  it('should interleave narrative segments with tool steps in arrival order', () => {
    const blocks = memberBlocksFromLive(
      [
        { id: 's0', kind: 'thinking', text: 'Pondering.', seq: 0 },
        { id: 's1', kind: 'text', text: 'Summarizing findings.', seq: 3 },
      ],
      [step(), step({ id: 'tc_2', name: 'Bash', arg: 'ls', status: 'running', outputLines: ['a', 'b'], seq: 2 })],

    );

    expect(blocks.map((b) => b.kind)).toEqual(['thinking', 'tool', 'tool', 'text']);
    if (blocks[1]?.kind === 'tool') {
      expect(blocks[1].tool.status).toBe('ok');
    }
    if (blocks[2]?.kind === 'tool') {
      expect(blocks[2].tool.status).toBe('running');
      expect(blocks[2].tool.output).toEqual(['a', 'b']);
    }
    if (blocks[3]?.kind === 'text') expect(blocks[3].text).toBe('Summarizing findings.');
  });

  it('should return only tool cards when the member has no segments yet', () => {
    const blocks = memberBlocksFromLive(undefined, [step()]);
    expect(blocks.map((b) => b.kind)).toEqual(['tool']);
  });

  it('should merge adjacent same-kind segments into one block when nothing separates them', () => {
    const blocks = memberBlocksFromLive(
      [
        { id: 's0', kind: 'text', text: 'Part one.', seq: 0 },
        { id: 's1', kind: 'text', text: 'Part two.', seq: 1 },
      ],
      [],
    );
    expect(blocks).toEqual([{ kind: 'text', text: 'Part one.\nPart two.' }]);
  });

  it('should return an empty stream when the live member has produced nothing', () => {
    expect(memberBlocksFromLive(undefined, undefined)).toEqual([]);
  });
});

describe('member narrative block kinds', () => {
  it('should only produce kinds the member worklog renders when given live steps', () => {
    const steps: AgentStep[] = [
      { id: 's1', seq: 0, name: 'read', arg: '{"path":"a.rs"}', status: 'ok', outputLines: [] },
    ];
    const blocks = renderBlocksFromBlocks(memberBlocksFromLive(undefined, steps));
    expect(blocks.length).toBeGreaterThan(0);
    for (const b of blocks) {
      expect(blockStreamKinds).toContain(b.kind);
    }
  });
});

// ---------------------------------------------------------------------------
// Component contracts (ADR-013 ⑥) — the rail and the worklog.
// ---------------------------------------------------------------------------

function i18n() {
  return createI18n({ legacy: false, locale: 'en', fallbackLocale: 'en', messages });
}

function member(id: string, over: Partial<SwarmMember> = {}): SwarmMember {
  return {
    id,
    name: id,
    phase: 'working',
    swarmIndex: 0,
    ...over,
  };
}

describe('MemberRail', () => {
  it('should render one tab per member and mark the selected one when a selection is given', () => {
    const w = mount(MemberRail, {
      props: { members: [member('a'), member('b'), member('c')], selectedId: 'b' },
      global: { plugins: [i18n()] },
    });
    const tabs = w.findAll('[role="tab"]');
    expect(tabs.map((t) => t.attributes('data-member-id'))).toEqual(['a', 'b', 'c']);
    expect(tabs.map((t) => t.attributes('aria-selected'))).toEqual(['false', 'true', 'false']);
  });

  it('should emit the member id when a chip is clicked', async () => {
    const w = mount(MemberRail, {
      props: { members: [member('a'), member('b')] },
      global: { plugins: [i18n()] },
    });
    await w.find('[data-member-id="b"]').trigger('click');
    expect(w.emitted('select')?.at(-1)).toEqual(['b']);
  });

  it('should give every member of the batch a distinct color when several members share the rail', () => {
    // m0 and m8 hash to the same palette slot: the single-member color lookup
    // would paint both the same, so the batch assignment is what this pins.
    const ids = ['m0', 'm1', 'm2', 'm3', 'm4', 'm5', 'm6', 'm8'];
    const w = mount(MemberRail, {
      props: { members: ids.map((id) => member(id)) },
      global: { plugins: [i18n()] },
    });
    const colors = w.findAll('[role="tab"] .idcol').map((el) => (el.element as HTMLElement).style.background);
    expect(colors).toHaveLength(ids.length);
    expect(new Set(colors).size).toBe(ids.length);
  });

  it('should use the AppSubagentPhase vocabulary on the status dot of every member', () => {
    const phases: AppSubagentPhase[] = [
      'queued',
      'working',
      'suspended',
      'awaiting',
      'backoff',
      'completed',
      'failed',
      'aborted',
    ];
    const w = mount(MemberRail, {
      props: { members: phases.map((phase, i) => member(`m${i}`, { phase })) },
      global: { plugins: [i18n()] },
    });
    const dots = w.findAll('[role="tab"] .dot').map((d) => d.classes().find((c) => c.startsWith('dot--')));
    expect(dots).toEqual(phases.map((p) => `dot--${p}`));
  });
});

describe('MemberWorklog', () => {
  const isStreaming = () => false;

  function mountWorklog(props: Record<string, unknown>) {
    return mount(MemberWorklog, {
      props: { blocks: [], isStreaming, ...props },
      global: { plugins: [i18n()] },
      attachTo: document.body,
    });
  }

  it('should render the member identity with its AppSubagentPhase dot when a member is given', () => {
    const w = mountWorklog({ member: member('a', { phase: 'awaiting', subagentType: 'explore', model: 'x' }) });
    expect(w.find('.wl-name').text()).toBe('a');
    expect(w.find('.wl-head .dot').classes()).toContain('dot--awaiting');
    w.unmount();
  });

  it('should show the original task text when the parent supplies it', () => {
    const w = mountWorklog({ member: member('a'), taskText: 'Audit the retry path.' });
    expect(w.find('.wl-task').text()).toBe('Audit the retry path.');
    w.unmount();
  });

  it('should render no task section when the task text is absent', () => {
    const w = mountWorklog({ member: member('a') });
    expect(w.find('.wl-task').exists()).toBe(false);
    w.unmount();
  });

  it('should render the awaiting banner and emit focusApproval when the handle button is pressed', async () => {
    const w = mountWorklog({ member: member('a', { phase: 'awaiting' }), awaitsApproval: true });
    const banner = w.find('.wl-await');
    expect(banner.exists()).toBe(true);
    const button = banner.find('button');
    expect(button.exists()).toBe(true);
    await button.trigger('click');
    expect(w.emitted('focusApproval')).toHaveLength(1);
    w.unmount();
  });

  it('should render no awaiting banner when the member is not waiting on the user', () => {
    const w = mountWorklog({ member: member('a'), awaitsApproval: false });
    expect(w.find('.wl-await').exists()).toBe(false);
    w.unmount();
  });

  it('should render the history-loading hint while the settled journal is loading', () => {
    const w = mountWorklog({ member: member('a'), historyLoading: true });
    // The copy is registered now, so assert on it rather than on the key:
    // asserting the key name would keep passing if the namespace vanished.
    expect(w.text()).toContain('Loading the member record');
    w.unmount();
  });

  it('should render the narrative through the member-safe block stream when blocks are given', () => {
    const w = mountWorklog({
      member: member('a'),
      blocks: renderBlocksFromBlocks(
        memberBlocksFromMessages([
          message('assistant', [{ type: 'toolUse', toolCallId: 'tc_1', toolName: 'Read', input: 'a.ts' }]),
          message('tool', [{ type: 'toolResult', toolCallId: 'tc_1', output: 'body', isError: false }]),
        ]),
      ),
    });
    const stream = w.findComponent({ name: 'BlockStream' });
    expect(stream.exists()).toBe(true);
    expect(stream.props('blocks')).toHaveLength(1);
    expect(stream.props('mobile')).toBe(true);
    // A member log enables the diff panel and file references, never the agent
    // surface drill-down or detach (a member cannot delegate further or be
    // backgrounded).
    expect(stream.props('toolDiffPanel')).toBe(true);
    expect(stream.props('openFileEnabled')).toBe(true);
    expect(stream.props('openSurfaceEnabled')).toBe(false);
    expect(stream.props('detachEnabled')).toBe(false);
    w.unmount();
  });

  it('should forward the narrative entry events to its parent when the block stream emits them', async () => {
    const w = mountWorklog({ member: member('a'), blocks: renderBlocksFromBlocks([{ kind: 'text', text: 'hi' }]) });
    const stream = w.findComponent({ name: 'BlockStream' });
    const target = { path: 'src/a.ts' };
    const tool = { id: 'tc_1', name: 'edit', arg: '{}', status: 'ok' as const };
    stream.vm.$emit('openFile', target);
    stream.vm.$emit('openToolDiff', tool);
    await w.vm.$nextTick();
    expect(w.emitted('openFile')?.at(-1)).toEqual([target]);
    expect(w.emitted('openToolDiff')?.at(-1)).toEqual([tool]);
    w.unmount();
  });

  it('should render the member result through the rich-text renderer when a summary is given', () => {
    const w = mountWorklog({ member: member('a', { summary: 'All retries now back off.' }) });
    expect(w.find('.markdown-stub').text()).toBe('All retries now back off.');
    w.unmount();
  });

  it('should render no narrative stream when the member has produced no blocks', () => {
    const w = mountWorklog({ member: member('a') });
    expect(w.findComponent({ name: 'BlockStream' }).exists()).toBe(false);
    expect(w.find('.wl-narrative').exists()).toBe(false);
    w.unmount();
  });

  it('should not own a scrolling container when its content overflows', () => {
    const w = mountWorklog({ member: member('a') });
    const root = w.find('.worklog').element as HTMLElement;
    // The scroller belongs to AgentSurface, which also owns the follow-along
    // behaviour; the worklog itself is content only.
    expect(root.className.split(' ')).not.toContain('mf-body');
    expect(root.style.overflowY).toBe('');
    w.unmount();
  });
});

describe('MemberWorklog entry points', () => {
  it('should forward media when a member produced one', async () => {
    // A tool card for an ok+media call renders a preview the user can click.
    // If the worklog never listens to the media event, that preview is a
    // control that does nothing — the dead entry US2.6 forbids.
    const w = mount(MemberWorklog, {
      props: {
        member: member('m1', { phase: 'completed' }),
        blocks: [{ kind: 'text', text: 'hi', sourceIndex: 0 }],
        isStreaming: () => false,
      },
      global: { plugins: [i18n()] },
    });
    const stream = w.findComponent(BlockStream);
    stream.vm.$emit('openMedia', { kind: 'image', url: 'u' });
    expect(w.emitted('openMedia')?.[0]?.[0]).toMatchObject({ url: 'u' });
  });

  it('should forward a steer attachment raw instead of resolving it locally', async () => {
    const w = mount(MemberWorklog, {
      props: {
        member: member('m1'),
        blocks: [{ kind: 'text', text: 'hi', sourceIndex: 0 }],
        isStreaming: () => false,
      },
      global: { plugins: [i18n()] },
    });
    const stream = w.findComponent(BlockStream);
    const att = { kind: 'image', url: 'u', name: 'a.png' };
    stream.vm.$emit('activateAttachment', att);
    expect(w.emitted('activateAttachment')?.[0]?.[0]).toMatchObject({ url: 'u' });
  });

  it('should never offer agent drill-down or detach on a member log', () => {
    const w = mount(MemberWorklog, {
      props: {
        member: member('m1'),
        blocks: [{ kind: 'text', text: 'hi', sourceIndex: 0 }],
        isStreaming: () => false,
      },
      global: { plugins: [i18n()] },
    });
    const stream = w.findComponent(BlockStream);
    expect(stream.props('openSurfaceEnabled')).not.toBe(true);
    expect(stream.props('detachEnabled')).not.toBe(true);
  });
});
