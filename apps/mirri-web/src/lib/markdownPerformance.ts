export type MarkdownCodeRenderer = 'pre' | 'shiki';

export interface MarkdownRenderPlan {
  codeRenderer: MarkdownCodeRenderer;
  codeFenceCount: number;
  codeChars: number;
}

const HEAVY_TEXT_CHARS = 120_000;
const HEAVY_CODE_CHARS = 60_000;
const HEAVY_CODE_FENCES = 32;
const HEAVY_SINGLE_FENCE_CHARS = 30_000;

const CODE_FENCE_RE = /(^|\n)(`{3,}|~{3,})[^\n]*\n([\s\S]*?)(?:\n)?\2(?=\n|$)/g;

export function markdownRenderPlan(text: string): MarkdownRenderPlan {
  let codeFenceCount = 0;
  let codeChars = 0;
  let longestFence = 0;
  CODE_FENCE_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = CODE_FENCE_RE.exec(text)) !== null) {
    const code = match[3] ?? '';
    codeFenceCount += 1;
    codeChars += code.length;
    longestFence = Math.max(longestFence, code.length);
  }

  const heavy =
    text.length >= HEAVY_TEXT_CHARS ||
    codeChars >= HEAVY_CODE_CHARS ||
    codeFenceCount >= HEAVY_CODE_FENCES ||
    longestFence >= HEAVY_SINGLE_FENCE_CHARS;

  return {
    codeRenderer: heavy ? 'pre' : 'shiki',
    codeFenceCount,
    codeChars,
  };
}

/** Full render-plan decision: streaming turns always use the plain `pre`
 *  renderer (event-delivery ADR-004 — no per-frame shiki re-highlighting
 *  while streaming; one remount at turn end is the accepted trade-off). */
export function markdownRenderPlanFor(streaming: boolean, text: string): MarkdownRenderPlan {
  if (streaming) return { codeRenderer: 'pre', codeFenceCount: 0, codeChars: 0 };
  return markdownRenderPlan(text);
}

/** Gutter line numbers only pair with the Shiki renderer. markstream's plain
 *  `pre` fallback (`code-pre-fallback`) does not pad the code column for a
 *  gutter — numbers overlap the text (see session-b128e82b repro). */
export function markdownCodeBlockShowLineNumbers(
  streaming: boolean,
  codeRenderer: MarkdownCodeRenderer,
): boolean {
  return !streaming && codeRenderer === 'shiki';
}
