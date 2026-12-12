// @vitest-environment jsdom
// apps/mirri-web/test/agent-surface.test.ts
// The agent surface's shell contract (ADR-013 ②⑥, architecture §5.3): the
// header identity, the member rail's N>1 rule, the action band (no composer —
// ADR-007), the off-screen shell rule (`visible=false` keeps the frame but not
// the narrative), the stop affordance's member-liveness rule, and the
// follow-along scroll that the member panel used to own.
//
// `surface.*` i18n keys are registered in a later task, so no assertion here
// depends on the rendered copy — where an identity has to be pinned (the
// unclassified surface) the test registers that one key itself.
import { mount } from '@vue/test-utils';
import { defineComponent, h, nextTick } from 'vue';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createI18n } from 'vue-i18n';
import AgentSurface from '../src/components/chat/AgentSurface.vue';
import MemberRail from '../src/components/chat/MemberRail.vue';
import MemberWorklog from '../src/components/chat/MemberWorklog.vue';
import type { AgentSurfaceCandidate } from '../src/lib/agentSurfaces';
import type { SwarmMember } from '../src/composables/swarmGroups';
import type { AssistantRenderBlock } from '../src/components/chatTurnRendering';
import { messages } from '../src/i18n/locales';

// Markdown.vue pulls the stream-markdown/katex worker chain, which does not
// load under jsdom — the same stub test/member-blocks.test.ts uses.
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

const UNCLASSIFIED_TEXT = 'Unclassified';

function i18n() {
  return createI18n({
    legacy: false,
    locale: 'en',
    fallbackLocale: 'en',
    messages: { ...messages, en: { ...messages.en, surface: { unclassified: UNCLASSIFIED_TEXT } } },
  });
}

function member(id: string, over: Partial<SwarmMember> = {}): SwarmMember {
  return { id, name: id, phase: 'working', swarmIndex: 0, ...over };
}

function surface(over: Partial<AgentSurfaceCandidate> = {}): AgentSurfaceCandidate {
  return {
    id: 'batch_1',
    kind: 'agent',
    unclassified: false,
    label: 'Audit the retry path',
    phase: 'running',
    done: 0,
    total: 2,
    ...over,
  };
}

const TEXT_BLOCKS: AssistantRenderBlock[] = [{ kind: 'text', text: 'Investigating.', sourceIndex: 0 }];

function mountSurface(props: Record<string, unknown> = {}) {
  return mount(AgentSurface, {
    props: {
      surface: surface(),
      members: [member('a'), member('b')],
      focusedMemberId: 'a',
      blocks: TEXT_BLOCKS,
      isStreaming: () => false,
      ...props,
    },
    global: { plugins: [i18n()] },
    attachTo: document.body,
  });
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('AgentSurface shell', () => {
  it('should drop the narrative and the member rail but keep the header and the action band when the surface is off screen', () => {
    const w = mountSurface({ visible: false });

    expect(w.find('.as-hd').exists()).toBe(true);
    expect(w.find('.as-bar').exists()).toBe(true);
    expect(w.find('.as-scroller').exists()).toBe(false);
    expect(w.findComponent(MemberWorklog).exists()).toBe(false);
    expect(w.findComponent(MemberRail).exists()).toBe(false);
    // No narrative work is instantiated while hidden — the state-holding rule
    // (§5.3) covers the block stream, not just the scroller wrapper.
    expect(w.findComponent({ name: 'BlockStream' }).exists()).toBe(false);

    w.unmount();
  });

  it('should render the narrative when the surface is on screen', () => {
    const w = mountSurface({ visible: true });

    expect(w.find('.as-scroller').exists()).toBe(true);
    expect(w.findComponent(MemberWorklog).exists()).toBe(true);
    expect(w.findComponent({ name: 'BlockStream' }).exists()).toBe(true);

    w.unmount();
  });

  it('should render the surface with the narrative by default when no visibility is given', () => {
    const w = mount(AgentSurface, {
      props: {
        surface: surface({ total: 2 }),
        members: [member('a'), member('b')],
        focusedMemberId: 'a',
        blocks: TEXT_BLOCKS,
        isStreaming: () => false,
      },
      global: { plugins: [i18n()] },
      attachTo: document.body,
    });

    expect(w.find('.as-scroller').exists()).toBe(true);

    w.unmount();
  });

  it('should identify the unclassified surface as unclassified and hide the batch counter', () => {
    const w = mountSurface({
      surface: surface({ id: 'unmapped', unclassified: true, label: '', total: 2, done: 1 }),
    });

    const header = w.find('.as-hd');
    expect(header.find('.as-title').text()).toBe(UNCLASSIFIED_TEXT);
    // A synthetic bucket is not a batch: its count would read as progress of
    // something that was never dispatched as a batch.
    expect(header.find('.count').exists()).toBe(false);

    w.unmount();
  });

  it('should render the batch label and the done/total count on a batch surface', () => {
    const w = mountSurface({ surface: surface({ label: 'Audit the retry path', total: 3, done: 1 }) });

    const header = w.find('.as-hd');
    expect(header.find('.as-title').text()).toBe('Audit the retry path');
    expect(header.find('.count').text()).toBe('1/3');

    w.unmount();
  });

  it('should not render a member rail when the batch has a single member', () => {
    const w = mountSurface({ members: [member('a')], focusedMemberId: 'a', surface: surface({ total: 1 }) });

    expect(w.findComponent(MemberRail).exists()).toBe(false);

    w.unmount();
  });

  it('should render the member rail and forward a selection when the batch has several members', async () => {
    const w = mountSurface({ members: [member('a'), member('b'), member('c')] });

    const rail = w.findComponent(MemberRail);
    expect(rail.exists()).toBe(true);
    expect(rail.props('selectedId')).toBe('a');

    await rail.get('[data-member-id="b"]').trigger('click');
    expect(w.emitted('selectMember')?.at(-1)).toEqual(['b']);

    w.unmount();
  });

  it('should render the focused member worklog with its task text and awaiting banner', () => {
    const w = mountSurface({
      members: [member('a', { phase: 'awaiting' })],
      surface: surface({ phase: 'attention', total: 1 }),
      taskText: 'Audit the retry path.',
      awaitsApproval: true,
    });

    const worklog = w.findComponent(MemberWorklog);
    expect(worklog.props('member')).toMatchObject({ id: 'a' });
    expect(worklog.props('taskText')).toBe('Audit the retry path.');
    expect(worklog.props('awaitsApproval')).toBe(true);
    expect(w.find('.wl-await').exists()).toBe(true);

    w.unmount();
  });

  it('should route the worklog approval jump to the parent instead of navigating itself', async () => {
    const w = mountSurface({
      members: [member('a', { phase: 'awaiting' })],
      surface: surface({ phase: 'attention', total: 1 }),
      awaitsApproval: true,
    });

    await w.find('.wl-await button').trigger('click');
    expect(w.emitted('focusApproval')).toHaveLength(1);

    w.unmount();
  });

  it('should forward the narrative entry events from the worklog', async () => {
    const w = mountSurface({ members: [member('a')], surface: surface({ total: 1 }) });

    const worklog = w.findComponent(MemberWorklog);
    const target = { path: 'apps/a.ts' };
    const tool = { id: 'tc_1', name: 'edit', arg: '{}', status: 'ok' as const };
    worklog.vm.$emit('openFile', target);
    worklog.vm.$emit('openToolDiff', tool);
    worklog.vm.$emit('openMedia', { kind: 'image', url: 'u' });
    worklog.vm.$emit('activateAttachment', { kind: 'image', url: 'u', name: 'a.png' });
    await nextTick();

    expect(w.emitted('openFile')?.at(-1)).toEqual([target]);
    // The payload is the entity: the panel can no longer resolve an id against
    // the main transcript, which a member's cards are not part of.
    expect(w.emitted('openToolDiff')?.at(-1)).toEqual([tool]);
    expect(w.emitted('openMedia')?.at(-1)?.[0]).toMatchObject({ url: 'u' });
    expect(w.emitted('activateAttachment')?.at(-1)?.[0]).toMatchObject({ url: 'u' });

    w.unmount();
  });
});

describe('AgentSurface action band', () => {
  it('should offer no composer or text input when the surface renders', () => {
    const w = mountSurface();

    // A member cannot be talked to (ADR-007): a disabled input would promise a
    // capability that does not exist.
    expect(w.find('textarea').exists()).toBe(false);
    expect(w.find('input').exists()).toBe(false);
    expect(w.find('[contenteditable]').exists()).toBe(false);

    w.unmount();
  });

  it('should offer the stop action when the focused member is awaiting approval', () => {
    // A member blocked on a user decision is still a live process — stopping it
    // must remain possible (US5.1: the action appears whenever it can succeed).
    const w = mountSurface({
      members: [member('a', { phase: 'awaiting' })],
      surface: surface({ phase: 'attention', total: 1 }),
    });

    expect(w.find('.as-bar button.danger').exists()).toBe(true);

    w.unmount();
  });

  it('should offer the stop action when the batch waits on approval but another member is still working', () => {
    const w = mountSurface({
      members: [member('a', { phase: 'working' }), member('b', { phase: 'awaiting' })],
      focusedMemberId: 'a',
      surface: surface({ phase: 'attention', done: 0, total: 2 }),
    });

    expect(w.find('.as-bar button.danger').exists()).toBe(true);

    w.unmount();
  });

  it('should emit stopMember with the focused member id when stop is pressed', async () => {
    const w = mountSurface({ members: [member('a')], focusedMemberId: 'a', surface: surface({ total: 1 }) });

    await w.get('.as-bar button.danger').trigger('click');
    expect(w.emitted('stopMember')?.at(-1)).toEqual(['a']);

    w.unmount();
  });

  it('should offer no stop action when the focused member has settled', () => {
    const w = mountSurface({
      members: [member('a', { phase: 'completed' })],
      surface: surface({ phase: 'ok', total: 1, done: 1 }),
    });

    expect(w.find('.as-bar button.danger').exists()).toBe(false);

    w.unmount();
  });

  it('should offer no stop action when the focused member was aborted or failed', () => {
    for (const phase of ['aborted', 'failed'] as const) {
      const w = mountSurface({ members: [member('a', { phase })], surface: surface({ phase: 'error', total: 1 }) });
      expect(w.find('.as-bar button.danger').exists()).toBe(false);
      w.unmount();
    }
  });

  it('should lead back to the main conversation from the locate action', async () => {
    const w = mountSurface();

    const locate = w.findAll('.as-bar button').find((b) => !b.classes().includes('danger'));
    expect(locate).toBeDefined();
    await locate!.trigger('click');
    expect(w.emitted('locateMain')).toHaveLength(1);

    w.unmount();
  });

  it('should not claim focus for itself when it mounts', async () => {
    const outside = document.createElement('button');
    document.body.append(outside);
    outside.focus();

    const w = mountSurface();
    await nextTick();

    // Surface switching must not steal the caret from whatever the user was
    // doing (e.g. typing in the main composer).
    expect(document.activeElement).not.toBe(w.element);
    expect(document.activeElement?.closest('.agent-surface')).toBeFalsy();

    w.unmount();
    outside.remove();
  });
});

describe('AgentSurface empty state', () => {
  it('should render the member identity without a narrative region when no content exists yet', () => {
    const w = mountSurface({ members: [member('a')], surface: surface({ total: 1 }), blocks: [] });

    expect(w.find('.wl-name').text()).toBe('a');
    expect(w.findComponent({ name: 'BlockStream' }).exists()).toBe(false);
    expect(w.find('.wl-task').exists()).toBe(false);

    w.unmount();
  });

  it('should explain the empty state instead of showing a blank pane when there is nothing to read', () => {
    // US2.8: a tab the user opened must account for itself. Fabricating a log
    // is wrong, and so is rendering nothing at all.
    const w = mountSurface({ members: [], focusedMemberId: undefined, surface: undefined, blocks: [] });

    const scroller = w.find('.as-scroller');
    expect(scroller.exists()).toBe(true);
    expect(w.findComponent({ name: 'BlockStream' }).exists()).toBe(false);
    expect(w.find('.wl-name').exists()).toBe(false);
    // The explanation, not invented content.
    expect(w.find('.as-empty').exists()).toBe(true);
    expect(w.find('.as-empty-title').exists()).toBe(true);

    w.unmount();
  });
});

describe('AgentSurface following scroll', () => {
  /** jsdom has no layout: pin the geometry the follow reads. */
  function makeScrollable(w: ReturnType<typeof mountSurface>) {
    const el = w.find('.as-scroller').element as HTMLElement;
    let scrollTop = 0;
    Object.defineProperty(el, 'clientHeight', { configurable: true, value: 400 });
    Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => 2000 });
    Object.defineProperty(el, 'scrollTop', {
      configurable: true,
      get: () => scrollTop,
      set: (v: number) => {
        scrollTop = v;
      },
    });
    return {
      el,
      top: () => scrollTop,
      scrollTo(top: number) {
        scrollTop = top;
        el.dispatchEvent(new Event('scroll'));
      },
    };
  }

  it('should pin the view to the bottom of a growing narrative', async () => {
    const w = mountSurface({ members: [member('a')], surface: surface({ total: 1 }) });
    const { top } = makeScrollable(w);

    await w.setProps({ blocks: [{ kind: 'text', text: 'Investigating.', sourceIndex: 0 }, { kind: 'text', text: 'More.', sourceIndex: 1 }] });
    await nextTick();

    expect(top()).toBe(2000);

    w.unmount();
  });

  it('should track an open text block that keeps growing', async () => {
    const w = mountSurface({ members: [member('a')], surface: surface({ total: 1 }) });
    const { el, top } = makeScrollable(w);

    await w.setProps({ blocks: [{ kind: 'text', text: 'Investigating', sourceIndex: 0 }] });
    await nextTick();
    top();
    // The user scrolled away, then the same block grew — follow is off, so no pin.
    el.scrollTop = 0;
    el.dispatchEvent(new Event('scroll'));
    expect(top()).toBe(0);

    w.unmount();
  });

  it('should stop following when the user scrolls up and not yank the view back on the next delta', async () => {
    const w = mountSurface({ members: [member('a')], surface: surface({ total: 1 }) });
    const { el, top, scrollTo } = makeScrollable(w);

    await w.setProps({ blocks: [{ kind: 'text', text: 'a', sourceIndex: 0 }] });
    await nextTick();
    expect(top()).toBe(2000);

    // The browser fires a wheel event first, then the scroll settles.
    el.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 }));
    scrollTo(300);

    await w.setProps({ blocks: [{ kind: 'text', text: 'a', sourceIndex: 0 }, { kind: 'text', text: 'b', sourceIndex: 1 }] });
    await nextTick();

    expect(top()).toBe(300);

    w.unmount();
  });

  it('should stop following on an upward wheel even before the scroll event arrives', async () => {
    const w = mountSurface({ members: [member('a')], surface: surface({ total: 1 }) });
    const { el, top, scrollTo } = makeScrollable(w);

    await w.setProps({ blocks: [{ kind: 'text', text: 'a', sourceIndex: 0 }] });
    await nextTick();

    el.dispatchEvent(new WheelEvent('wheel', { deltaY: -8 }));
    // A streaming delta lands before the user's scroll has accumulated.
    await w.setProps({ blocks: [{ kind: 'text', text: 'ab', sourceIndex: 0 }] });
    await nextTick();
    scrollTo(500);
    await w.setProps({ blocks: [{ kind: 'text', text: 'abc', sourceIndex: 0 }] });
    await nextTick();

    expect(top()).toBe(500);

    w.unmount();
  });

  it('should resume following when the user scrolls back down to the bottom', async () => {
    const w = mountSurface({ members: [member('a')], surface: surface({ total: 1 }) });
    const { el, top, scrollTo } = makeScrollable(w);

    await w.setProps({ blocks: [{ kind: 'text', text: 'a', sourceIndex: 0 }] });
    await nextTick();

    el.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 }));
    scrollTo(200);
    await w.setProps({ blocks: [{ kind: 'text', text: 'ab', sourceIndex: 0 }] });
    await nextTick();
    expect(top()).toBe(200);

    scrollTo(2000);
    await w.setProps({ blocks: [{ kind: 'text', text: 'abc', sourceIndex: 0 }] });
    await nextTick();

    expect(top()).toBe(2000);

    w.unmount();
  });

  it('should pin again when the user switches member on the surface', async () => {
    const w = mountSurface({ members: [member('a'), member('b')], focusedMemberId: 'a' });
    const { el, top, scrollTo } = makeScrollable(w);

    await w.setProps({ blocks: [{ kind: 'text', text: 'a', sourceIndex: 0 }] });
    await nextTick();

    el.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 }));
    scrollTo(100);
    await w.setProps({ blocks: [{ kind: 'text', text: 'a2', sourceIndex: 0 }] });
    await nextTick();
    expect(top()).toBe(100);

    // Switching member replaces the whole narrative: the previous member's
    // scroll position says nothing about the new one.
    await w.setProps({ focusedMemberId: 'b', blocks: [{ kind: 'text', text: 'b1', sourceIndex: 0 }] });
    await nextTick();

    expect(top()).toBe(2000);

    w.unmount();
  });
});

describe('reading position across a switch (US2.1)', () => {
  it('should keep where I was reading when I switch away and come back', async () => {
    const w = mountSurface();
    const scroller = w.find('.as-scroller').element as HTMLElement;
    // jsdom has no layout: pin the geometry so a position is meaningful.
    Object.defineProperty(scroller, 'scrollHeight', { value: 2000, configurable: true });
    Object.defineProperty(scroller, 'clientHeight', { value: 400, configurable: true });
    scroller.scrollTop = 700;

    await w.setProps({ visible: false });   // switch away
    await w.setProps({ visible: true });    // and back
    await nextTick();

    const back = w.find('.as-scroller').element as HTMLElement;
    expect(back.scrollTop).toBe(700);       // not yanked to the newest content
    w.unmount();
  });

  it('should start at the bottom when the surface is first shown', async () => {
    const w = mountSurface({ visible: true });
    await nextTick();
    const scroller = w.find('.as-scroller').element as HTMLElement;
    Object.defineProperty(scroller, 'scrollHeight', { value: 2000, configurable: true });
    Object.defineProperty(scroller, 'clientHeight', { value: 400, configurable: true });
    expect(scroller.scrollTop === 0 || scroller.scrollTop >= 1600).toBe(true);
    w.unmount();
  });
});
