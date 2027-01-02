// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest';
import { mount } from '@vue/test-utils';
import { createI18n } from 'vue-i18n';
import { messages } from '../src/i18n/locales';
import { reconcileQuestionAnswers, seedRecommendedAnswers } from '../src/components/chat/questionAnswers';
import QuestionCard from '../src/components/chat/QuestionCard.vue';
import type { UIQuestion } from '../src/types';
import type { QuestionAnswer, QuestionItem } from '../src/api/types';

// lib/icons pulls the icon set through unplugin-icons virtual modules, which
// vitest cannot resolve outside the bundler pipeline.
vi.mock('../src/lib/icons', () => ({
  SIZE_PX: { sm: 14, md: 16, lg: 20 },
  getIcon: () => undefined,
  iconSvg: () => '',
}));

// Markdown pulls in the markstream/katex worker pipeline, which vitest cannot
// load outside the bundler; the card only renders it for a question body,
// which these fixtures omit.
vi.mock('../src/components/chat/Markdown.vue', () => ({
  default: { name: 'Markdown', template: '<div />' },
}));

const RECOMMENDED_LABEL = 'Persist to disk (recommended)';

function question(id: string, options: string[] = [RECOMMENDED_LABEL, 'Only live']): QuestionItem {
  return {
    id,
    question: 'Which persistence mode?',
    options: options.map((label) => ({ id: label, label })),
    // The engine advertises the free-text Other option on every question.
    allowOther: true,
  };
}

describe('seedRecommendedAnswers', () => {
  it('should preselect the recommended option when the question is unanswered', () => {
    const seeded = seedRecommendedAnswers([question('q0')], {});

    expect(seeded).toEqual({
      q0: { kind: 'single', optionId: RECOMMENDED_LABEL },
    });
  });

  it('should keep the existing answer when the question already has one', () => {
    const answered: Record<string, QuestionAnswer> = {
      q0: { kind: 'other', text: 'typed by the user' },
    };

    expect(seedRecommendedAnswers([question('q0')], answered)).toEqual(answered);
  });
});

describe('reconcileQuestionAnswers', () => {
  it('should re-key the answer when the same question is re-announced with a re-minted id', () => {
    const next = reconcileQuestionAnswers([question('q_0')], ['q0'], {
      answers: { q0: { kind: 'other', text: 'typed by the user' } },
      otherTexts: { q0: 'typed by the user' },
    });

    expect(next).toEqual({
      answers: { q_0: { kind: 'other', text: 'typed by the user' } },
      otherTexts: { q_0: 'typed by the user' },
    });
  });

  it('should drop every answer whose question is no longer on screen', () => {
    const next = reconcileQuestionAnswers([question('q_0')], ['q0', 'q1'], {
      answers: {
        q0: { kind: 'single', optionId: RECOMMENDED_LABEL },
        q1: { kind: 'other', text: 'second question' },
      },
      otherTexts: {},
    });

    expect(Object.keys(next.answers)).toEqual(['q_0']);
  });

  it('should leave the answers untouched when the ids are stable', () => {
    const answers: Record<string, QuestionAnswer> = {
      q0: { kind: 'single', optionId: RECOMMENDED_LABEL },
    };

    expect(reconcileQuestionAnswers([question('q0')], ['q0'], { answers, otherTexts: {} })).toEqual({
      answers,
      otherTexts: {},
    });
  });
});

describe('question card answer state', () => {
  // The reported bug: the recommended option was preselected, then the same
  // request was announced again with the restored id scheme (q0 → q_0). The
  // user only typed a free-text answer, but the stale preselected entry rode
  // the submit into the tool result as a choice they never made.
  it('should submit only the typed answer when the request is re-announced mid-edit', async () => {
    const request = (itemId: string): UIQuestion => ({
      questionId: 'req-1',
      sessionId: 's-1',
      questions: [question(itemId)],
    });
    const i18n = createI18n({ legacy: false, locale: 'en', fallbackLocale: 'en', messages });
    const wrapper = mount(QuestionCard, {
      props: { question: request('q0') },
      global: { plugins: [i18n] },
    });

    // The durable event re-announces the same request with the normalized id
    // scheme while the card stays mounted on the same questionId.
    await wrapper.setProps({ question: request('q_0') });

    const typed = 'question: does this reach the wire?';
    const otherInput = wrapper.find('input.other-input');
    await otherInput.setValue(typed);
    await otherInput.trigger('focus');
    await wrapper.find('.qfoot-main').trigger('click');

    expect(wrapper.emitted('answer')).toEqual([
      ['req-1', { answers: { q_0: { kind: 'other', text: typed } }, method: 'click' }],
    ]);
  });
});
