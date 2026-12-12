// @vitest-environment jsdom
// apps/mirri-web/test/tool-diff-target.test.ts
//
// Spec for the diff entry on a tool card (US2.6 "no fake buttons"; ADR-009
// open item b): opening the diff panel must work from the tool ENTITY alone,
// not from an id resolved against the main transcript. A member's tool cards
// live in the member block model, never in `client.turns`, so the old
// id-based guard silently swallowed every click there.
//
// Two layers are pinned here:
//   1. `toolDiffTargetFrom` — the pure payload projection the panel reads.
//   2. The real render chain (MemberWorklog → BlockStream → ToolCall →
//      EditTool) — a click on a member's edit card must bubble a `ToolCall`
//      (not an id) up to the surface.
import { flushPromises, mount } from '@vue/test-utils';
import { defineComponent, h, nextTick, ref } from 'vue';
import { createI18n } from 'vue-i18n';
import { describe, expect, it, vi } from 'vitest';
import { toolDiffTargetFrom, useDetailPanel } from '../src/composables/useDetailPanel';
import MemberWorklog from '../src/components/chat/MemberWorklog.vue';
import BlockStream from '../src/components/chat/BlockStream.vue';
import { renderBlocksFromBlocks } from '../src/components/chatTurnRendering';
import type { DetailTarget } from '../src/composables/useFilePreview';
import type { useMirriWebClient } from '../src/composables/useMirriWebClient';
import type { SwarmMember } from '../src/composables/swarmGroups';
import { messages } from '../src/i18n/locales';
import type { ChatTurn, ToolCall } from '../src/types';

// Markdown.vue pulls the stream-markdown/katex worker chain, which does not
// load under jsdom (same stub as test/member-blocks.test.ts).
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

function tool(over: Partial<ToolCall> = {}): ToolCall {
  return {
    id: 'tc_1',
    name: 'edit',
    arg: JSON.stringify({ path: 'src/a.ts', old_string: 'one', new_string: 'two' }),
    status: 'ok',
    ...over,
  };
}

describe('toolDiffTargetFrom', () => {
  it('should build a diff target from the tool entity alone when the inputs carry an edit', () => {
    // Given no transcript and no lookup by id — only the tool card's entity.
    const target = toolDiffTargetFrom(tool());

    expect(target).not.toBeNull();
    expect(target?.id).toBe('tc_1');
    expect(target?.path).toBe('src/a.ts');
    expect(target?.lines?.map((l) => l.text)).toEqual(['one', 'two']);
  });

  it('should fall back to the tool output when the status is an error', () => {
    const target = toolDiffTargetFrom(tool({ status: 'error', output: ['permission denied'] }));

    expect(target?.lines).toBeNull();
    expect(target?.output).toEqual(['permission denied']);
  });

  it('should carry the tool id so clicking the same card toggles the panel closed', () => {
    expect(toolDiffTargetFrom(tool({ id: 'tc_other' }))?.id).toBe('tc_other');
  });

  // The card carries no "can diff" flag of its own: a tool with output but no
  // from-args diff still opens — the panel shows that output.
  it('should keep a target with empty diff lines when a tool has output but no edit input', () => {
    const target = toolDiffTargetFrom(tool({ name: 'bash', arg: '· bun test', output: ['42 passed'] }));

    expect(target?.path).toBeUndefined();
    expect(target?.lines).toBeNull();
    expect(target?.output).toEqual(['42 passed']);
  });

  it('should return null when the tool carries no diff payload and no output', () => {
    // Nothing to show — a panel here would be blank with no way to understand it.
    expect(toolDiffTargetFrom(tool({ name: 'bash', arg: '· bun test' }))).toBeNull();
  });
});

describe('member worklog diff entry', () => {
  const isStreaming = (): boolean => false;

  function i18n() {
    return createI18n({ legacy: false, locale: 'en', messages, missingWarn: false, fallbackWarn: false });
  }

  function member(id: string): SwarmMember {
    return { id, name: id, phase: 'working', swarmIndex: 0 };
  }

  function mountWorklog(blocks: ReturnType<typeof renderBlocksFromBlocks>) {
    return mount(MemberWorklog, {
      props: { member: member('a'), blocks, isStreaming },
      global: { plugins: [i18n()] },
      attachTo: document.body,
    });
  }

  it('should emit the tool entity itself when a member edit card is clicked', async () => {
    // Given a member's narrative holding one successful Edit card.
    const edit = tool();
    const w = mountWorklog(renderBlocksFromBlocks([{ kind: 'tool', tool: edit }]));

    // When the user clicks the card (it opens the diff panel in member mode).
    await w.find('.box .bh').trigger('click');
    await flushPromises();

    // Then the diff entry bubbles the entity — an id would strand the panel,
    // which can only resolve ids against the main transcript.
    const emitted = w.emitted('openToolDiff')?.at(-1);
    expect(emitted).toHaveLength(1);
    // The payload is the entity itself, not an id string.
    expect(emitted?.[0]).toEqual(edit);
    expect(typeof emitted?.[0]).toBe('object');
    expect(toolDiffTargetFrom(emitted?.[0] as ToolCall)?.path).toBe('src/a.ts');

    w.unmount();
  });

  it('should keep the diff entry reachable through the shared BlockStream when only the entity is passed', async () => {
    // The worklog renders through BlockStream; the click must survive that hop.
    const edit = tool({ id: 'tc_member' });
    const w = mountWorklog(renderBlocksFromBlocks([{ kind: 'tool', tool: edit }]));

    const stream = w.findComponent(BlockStream);
    expect(stream.props('toolDiffPanel')).toBe(true);
    // A member must still not be able to drill into another surface.
    expect(stream.props('openSurfaceEnabled')).toBe(false);

    await w.find('.box .bh').trigger('click');
    await flushPromises();

    expect(stream.emitted('openToolDiff')?.at(-1)).toEqual([edit]);
    expect(w.emitted('openToolDiff')?.at(-1)).toEqual([edit]);

    w.unmount();
  });
});

describe('openToolDiff panel', () => {
  type MirriWebClient = ReturnType<typeof useMirriWebClient>;

  function createPanel(turns: ChatTurn[]) {
    const client = {
      turns: ref(turns),
      activeSessionId: ref<string | null>('sess_1'),
      loadGitStatus: vi.fn(),
      clearFileDiff: vi.fn(),
      openSideChat: vi.fn(),
      closeSideChat: vi.fn(),
      sideChatVisible: ref(false),
    } as unknown as MirriWebClient;
    const detailTarget: DetailTarget | null = null;
    const slot = ref(detailTarget);
    const panel = useDetailPanel({
      client,
      sideWidth: ref(240),
      detailTarget: slot,
      closeFilePreview: vi.fn(),
    });
    return { panel, slot, client };
  }

  it('should open the panel for a tool that is not in the main transcript', () => {
    // Given an empty transcript — a member's card is nowhere in `turns`.
    const { panel, slot } = createPanel([]);

    panel.openToolDiff(tool());

    expect(slot.value).toBe('toolDiff');
    expect(panel.toolDiffTarget.value?.path).toBe('src/a.ts');
  });

  it('should do nothing when the tool has no diff payload at all', () => {
    const { panel, slot } = createPanel([]);

    panel.openToolDiff(tool({ name: 'bash', arg: '· bun test' }));

    expect(slot.value).toBeNull();
  });

  it('should close the panel when the same card is clicked again', () => {
    const { panel, slot } = createPanel([]);

    panel.openToolDiff(tool());
    panel.openToolDiff(tool());

    expect(slot.value).toBeNull();
  });

  it('should follow a main-transcript tool as its result arrives', async () => {
    // Given a main-transcript tool opened while still running (no output yet).
    const running = tool({ status: 'running', output: undefined });
    const { panel, client } = createPanel([
      { id: 'turn_1', role: 'assistant', tools: [running] } as ChatTurn,
    ]);
    panel.openToolDiff(running);
    expect(panel.toolDiffTarget.value?.output).toBeUndefined();

    // When the result lands, `turns` re-derives every tool call from the
    // session messages — a brand-new object, never the instance above.
    const settled = tool({ status: 'ok', output: ['wrote src/a.ts'] });
    client.turns.value = [{ id: 'turn_1', role: 'assistant', tools: [settled] } as ChatTurn];
    await nextTick();

    // Then the open panel shows the settled result rather than a stale snapshot.
    expect(panel.toolDiffTarget.value?.output).toEqual(['wrote src/a.ts']);
  });
});
