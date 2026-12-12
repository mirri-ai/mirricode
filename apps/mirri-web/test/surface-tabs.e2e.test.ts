// @vitest-environment jsdom
// apps/mirri-web/test/surface-tabs.e2e.test.ts
//
// The surface tab strip (ADR-013): a controlled tablist that reports
// activation and closing upward and never holds selection state itself.
// Mounted for real in jsdom — the strip's contract is its keyboard and ARIA
// surface, which is exactly what jsdom can observe. Scroll behaviour under
// overflow is CSS and is not asserted here.
//
// `surface.*` i18n keys are registered in a later task; until then vue-i18n
// falls back to printing the key name. Assertions therefore never depend on
// the rendered copy.

import { mount } from '@vue/test-utils';
import { describe, expect, it } from 'vitest';
import { createI18n } from 'vue-i18n';

import SurfaceTabs from '../src/components/chat/SurfaceTabs.vue';
import type { SurfaceTabItem } from '../src/composables/useConversationSurfaces';
import { messages } from '../src/i18n/locales';

function item(id: string, over: Partial<SurfaceTabItem> = {}): SurfaceTabItem {
  return {
    id,
    label: id,
    phase: 'running',
    closable: true,
    attention: false,
    unclassified: false,
    ...over,
  };
}

function mountTabs(items: SurfaceTabItem[], activeId = items[0]?.id ?? 'main') {
  return mount(SurfaceTabs, {
    props: { items, activeId },
    global: { plugins: [createI18n({ legacy: false, locale: 'en', messages })] },
  });
}

describe('SurfaceTabs', () => {
  it('should render nothing when there is no surface at all', () => {
    expect(mountTabs([]).find('[role="tablist"]').exists()).toBe(false);
  });

  it('should mark only the active tab as selected', () => {
    const w = mountTabs([item('a'), item('b')], 'b');
    const tabs = w.findAll('[role="tab"]');
    expect(tabs).toHaveLength(2);
    expect(tabs[0].attributes('aria-selected')).toBe('false');
    expect(tabs[1].attributes('aria-selected')).toBe('true');
  });

  it('should wrap from the first tab to the last when the left arrow is pressed', async () => {
    const w = mountTabs([item('a'), item('b'), item('c')], 'a');
    await w.findAll('[role="tab"]')[0].trigger('keydown', { key: 'ArrowLeft' });
    expect(w.emitted('activate')?.at(-1)).toEqual(['c']);
  });

  it('should wrap from the last tab to the first when the right arrow is pressed', async () => {
    const w = mountTabs([item('a'), item('b'), item('c')], 'c');
    await w.findAll('[role="tab"]')[2].trigger('keydown', { key: 'ArrowRight' });
    expect(w.emitted('activate')?.at(-1)).toEqual(['a']);
  });

  it('should jump to the first and last tab with Home and End', async () => {
    const w = mountTabs([item('a'), item('b'), item('c')], 'b');
    const tabs = w.findAll('[role="tab"]');
    await tabs[1].trigger('keydown', { key: 'End' });
    expect(w.emitted('activate')?.at(-1)).toEqual(['c']);
    await tabs[1].trigger('keydown', { key: 'Home' });
    expect(w.emitted('activate')?.at(-1)).toEqual(['a']);
  });

  it('should put only the active tab in the tab order', () => {
    const w = mountTabs([item('a'), item('b')], 'a');
    const tabs = w.findAll('[role="tab"]');
    expect(tabs[0].attributes('tabindex')).toBe('0');
    expect(tabs[1].attributes('tabindex')).toBe('-1');
  });

  it('should emit close without also activating the tab when the close button is clicked', async () => {
    const w = mountTabs([item('a'), item('b')], 'a');
    await w.find('[data-close-id="b"]').trigger('click');
    expect(w.emitted('close')?.at(-1)).toEqual(['b']);
    expect(w.emitted('activate')).toBeUndefined();
  });

  it('should render a count only when the batch has more than one member', () => {
    const w = mountTabs([item('a', { count: '2/3' }), item('b')], 'a');
    expect(w.findAll('.count').map((n) => n.text())).toEqual(['2/3']);
  });
});

describe('SurfaceTabs pinned main tab (SDR-012)', () => {
  const mainTab = (): SurfaceTabItem => ({
    id: 'main',
    label: '',
    phase: 'idle',
    closable: false,
    attention: false,
    unclassified: false,
  });

  it('should render the main tab first without dot, count, badge, or close button', () => {
    const w = mountTabs([mainTab(), item('b1')], 'b1');
    const tabs = w.findAll('[role="tab"]');
    expect(tabs).toHaveLength(2);
    const main = w.find('[data-surface-id="main"]');
    expect(main.exists()).toBe(true);
    expect(main.find('.dot').exists()).toBe(false);
    expect(main.find('.count').exists()).toBe(false);
    expect(main.find('.badge').exists()).toBe(false);
    // No sibling close button — the main surface cannot be closed.
    expect(w.find('[data-close-id="main"]').exists()).toBe(false);
    expect(w.find('[data-close-id="b1"]').exists()).toBe(true);
  });

  it('should render the main tab label and fall back to the locale copy when blank', () => {
    const blank = mountTabs([mainTab(), item('b1')], 'main');
    expect(blank.find('[data-surface-id="main"] .label').text()).toBe(
      messages.en!.surface!.mainTab as string,
    );
    const titled = mountTabs(
      [item('main', { label: 'Audit sweep', closable: false, phase: 'idle' }), item('b1')],
      'main',
    );
    expect(titled.find('[data-surface-id="main"] .label').text()).toBe('Audit sweep');
  });

  it('should switch the visible surface when the main tab is clicked', async () => {
    const w = mountTabs([mainTab(), item('b1')], 'b1');
    await w.find('[data-surface-id="main"]').trigger('click');
    expect(w.emitted('activate')?.at(-1)).toEqual(['main']);
  });

  it('should land Home on the main tab and keep the batch tab last', async () => {
    const w = mountTabs([mainTab(), item('b1')], 'b1');
    await w.findAll('[role="tab"]')[1].trigger('keydown', { key: 'Home' });
    expect(w.emitted('activate')?.at(-1)).toEqual(['main']);
    await w.findAll('[role="tab"]')[0].trigger('keydown', { key: 'End' });
    expect(w.emitted('activate')?.at(-1)).toEqual(['b1']);
  });
});
