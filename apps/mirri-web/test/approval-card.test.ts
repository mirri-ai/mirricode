// @vitest-environment jsdom
// apps/mirri-web/test/approval-card.test.ts
//
// The presentation layer of the self-sufficient approval payload (SDR-009 /
// ADR-012): the two-variant hint renders on the card, a content-less payload
// renders as an explicitly-marked incomplete card, and — R1 of the
// always-allow ruling — the card offers NO always-allow entry any more.
//
// Markdown.vue and the icon registry are stubbed for the same jsdom reasons
// as `test/e2e/plan-review-approval.e2e.test.ts`.

import { describe, expect, it, vi } from 'vitest';
import { defineComponent, h } from 'vue';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createI18n } from 'vue-i18n';

import ApprovalCard from '../src/components/chat/ApprovalCard.vue';
import { messages } from '../src/i18n/locales';
import type { ApprovalBlock } from '../src/types';

vi.mock('../src/components/chat/Markdown.vue', () => ({
  default: defineComponent({
    name: 'Markdown',
    props: { text: { type: String, default: '' } },
    setup: (props: { text: string }) => () => h('div', { class: 'markdown-stub' }, props.text),
  }),
}));

vi.mock('../src/lib/icons', () => ({
  SIZE_PX: { sm: 14, md: 16, lg: 20 },
  getIcon: () => undefined,
  iconSvg: () => '',
}));

function mountCard(block: ApprovalBlock): VueWrapper {
  const i18n = createI18n({ legacy: false, locale: 'en', fallbackLocale: 'en', messages });
  return mount(
    defineComponent({
      setup() {
        return () => h(ApprovalCard, { block, onDecide: () => undefined });
      },
    }),
    { global: { plugins: [i18n] } },
  );
}

function shellBlock(extra: Partial<ApprovalBlock> = {}): ApprovalBlock {
  return {
    kind: 'shell',
    command: 'rm -rf build',
    approvalRule: 'Bash(rm -rf *)',
    ...extra,
  } as ApprovalBlock;
}

describe('approval card hint (ADR-012 h)', () => {
  it('should render the resolved-fact text when the block carries a hint', () => {
    const wrapper = mountCard(
      shellBlock({ hint: { kind: 'resolved_fact', text: 'this URL actually resolves to a private address' } }),
    );

    const hint = wrapper.find('[data-testid="approval-hint"]');
    expect(hint.exists()).toBe(true);
    expect(hint.text()).toContain('this URL actually resolves to a private address');

    wrapper.unmount();
  });

  it('should render the protected-area text when the block carries a protected-area hint', () => {
    const wrapper = mountCard(
      shellBlock({ hint: { kind: 'protected_area', text: 'this path is inside a protected area' } }),
    );

    expect(wrapper.find('[data-testid="approval-hint"]').text()).toContain(
      'this path is inside a protected area',
    );

    wrapper.unmount();
  });

  it('should render no hint element when the block carries none', () => {
    const wrapper = mountCard(shellBlock());

    expect(wrapper.find('[data-testid="approval-hint"]').exists()).toBe(false);

    wrapper.unmount();
  });
});

describe('approval card incomplete payload (SDR-009 decision 6)', () => {
  it('should show the tool name and an explicit incomplete marker when the block is incomplete', () => {
    const block = mountIncompleteShell();

    const wrapper = mountCard(block);

    expect(wrapper.text()).toContain('Bash');
    expect(wrapper.find('[data-testid="approval-incomplete"]').exists()).toBe(true);

    wrapper.unmount();
  });
});

/** The block `buildApprovalBlock` produces for a display-less request. */
function mountIncompleteShell(): ApprovalBlock {
  return { kind: 'generic', toolName: 'Bash', summary: 'Bash', incomplete: true };
}

describe('approval card always-allow entry (R1)', () => {
  it('should render no always-allow button when the engine reported an approval-rule facet', () => {
    const wrapper = mountCard(shellBlock());

    // The facet still reaches the card (the settings panel will consume it),
    // but the card itself offers no always-allow entry.
    expect(wrapper.find('[data-testid="always-allow-button"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="always-allow-confirm"]').exists()).toBe(false);
    expect(wrapper.text()).not.toContain('Always allow');

    wrapper.unmount();
  });

  it('should keep the sanctioned answer scopes when the always-allow entry is gone', () => {
    const wrapper = mountCard(shellBlock());

    // approve / approve-session / reject / feedback stay; the session scope is
    // one of the four sanctioned answer scopes (US9.1 / US9.2).
    const labels = wrapper.findAll('.abtn button').map((b) =>
      b.text().replace(/^＋/, '').replace(/\[\d\]$/, ''),
    );
    expect(labels).toEqual(['Approve', 'Approve for session', 'Reject', 'Feedback']);

    wrapper.unmount();
  });
});
