// apps/mirri-web/src/components/chat/questionAnswers.ts
// Pure answer-state helpers for the AskUserQuestion card. The card can be
// built from two sources that describe the same request with different item
// ids — the reverse-RPC `question.ask` payload mints `q<idx>`, while the
// durable `event.question.requested` / snapshot rows are normalized to
// `q_<idx>` — and the reducer replaces one source with the other while the
// card stays mounted. Answers must therefore always be keyed by the items
// currently on screen: anything else would ride the submit into the tool
// result as a choice the user never made.

import type { QuestionAnswer, QuestionItem } from '../../api/types';

export interface QuestionAnswerState {
  answers: Record<string, QuestionAnswer>;
  otherTexts: Record<string, string>;
}

function isRecommendedOption(option: { label: string; description?: string; recommended?: boolean }): boolean {
  if (option.recommended === true) return true;
  return /\b(?:recommended|recommend)\b|推荐/.test(`${option.label} ${option.description ?? ''}`.toLowerCase());
}

/** Preselect the recommended option for every question the user has not
 *  answered yet. Answers already present (including a free-text one) win. */
export function seedRecommendedAnswers(
  questions: readonly QuestionItem[],
  answers: Record<string, QuestionAnswer>,
): Record<string, QuestionAnswer> {
  let next = answers;
  for (const question of questions) {
    if (next[question.id] !== undefined) continue;
    const recommended = question.options.filter(isRecommendedOption);
    if (recommended.length === 0) continue;
    next = {
      ...next,
      [question.id]: question.multiSelect
        ? { kind: 'multi', optionIds: recommended.map((option) => option.id) }
        : { kind: 'single', optionId: recommended[0]!.id },
    };
  }
  return next;
}

/** Re-key the answer state onto the items currently on screen.
 *
 *  Item ids carry no meaning beyond their position, so an answer follows its
 *  index when the id is re-minted (`q0` → `q_0`) and is dropped when its
 *  question disappeared. Positional migration keeps the user's in-progress
 *  input across a re-announcement; dropping the rest keeps stale preselected
 *  answers out of the submitted map. */
export function reconcileQuestionAnswers(
  questions: readonly QuestionItem[],
  previousIds: readonly string[],
  state: QuestionAnswerState,
): QuestionAnswerState {
  const answers: Record<string, QuestionAnswer> = {};
  const otherTexts: Record<string, string> = {};
  questions.forEach((question, index) => {
    const previousId = previousIds[index];
    const answer =
      state.answers[question.id] ?? (previousId === undefined ? undefined : state.answers[previousId]);
    if (answer !== undefined) answers[question.id] = answer;
    const text =
      state.otherTexts[question.id] ??
      (previousId === undefined ? undefined : state.otherTexts[previousId]);
    if (text !== undefined) otherTexts[question.id] = text;
  });
  return { answers, otherTexts };
}
