import { beforeAll, describe, expect, it } from 'vitest';

import { i18n } from '../i18n';
import { toolChip, toolSummary } from './toolMeta';

/** Summarize a Read call from its JSON-stringified arguments, the way the
    collapsed tool row does (`full` is the expanded body's call). */
function readSummary(args: unknown, full = false): string {
  return toolSummary('Read', JSON.stringify(args), full);
}

/** The engine's meta footer as the result text splits into lines: marker, one
    compact JSON line, end marker, and the block's trailing newline. */
function footerLines(marker: string, payload: string): string[] {
  return [marker, payload, '<<<end>>>', ''];
}

const READ_ARGS = JSON.stringify({ path: 'src/a.ts' });

const READ_META_JSON =
  '{"items":[{"path":"src/a.ts","revision":"ab12cd34ef56","from_line":1,"to_line":4,"total_lines":4,"complete":true,"next_from_line":null}],"batch_complete":true,"pending_from_index":null}';

describe('toolSummary (read batch)', () => {
  it('should show the first path with its range and the remaining file count when reading many files', () => {
    const summary = readSummary({
      reads: [
        { path: 'src/a.ts', from_line: 1, max_lines: 120 },
        { path: 'src/b.ts' },
      ],
    });

    expect(summary).toBe('src/a.ts:1-120 · +1');
  });

  it('should show only the path and range when the batch holds a single file', () => {
    expect(readSummary({ reads: [{ path: 'src/a.ts', from_line: 1, max_lines: 40 }] })).toBe('src/a.ts:1-40');
  });

  it('should show the bare path when the entry asks for no line range', () => {
    expect(readSummary({ reads: [{ path: 'src/a.ts' }] })).toBe('src/a.ts');
  });

  it('should leave the range open-ended when the entry sets only from_line', () => {
    expect(readSummary({ reads: [{ path: 'src/a.ts', from_line: 20 }] })).toBe('src/a.ts:20-');
  });

  it('should start the range at line 1 when the entry sets only max_lines', () => {
    expect(readSummary({ reads: [{ path: 'src/a.ts', max_lines: 50 }] })).toBe('src/a.ts:1-50');
  });

  it('should show the bare path when from_line counts back from the end of the file', () => {
    // A negative `from_line` is a tail window: the first delivered line number
    // is only knowable after the file is read, so no range can be stated.
    expect(readSummary({ reads: [{ path: 'src/a.ts', from_line: -200, max_lines: 100 }] })).toBe('src/a.ts');
  });

  it('should ignore a non-positive start line the engine would reject rather than render it', () => {
    expect(readSummary({ reads: [{ path: 'src/a.ts', from_line: 0 }] })).toBe('src/a.ts');
  });

  it('should ignore a non-positive max_lines the engine would reject rather than invent a range', () => {
    expect(readSummary({ reads: [{ path: 'src/a.ts', max_lines: 0 }] })).toBe('src/a.ts');
  });

  it('should read the batch regardless of how many files it holds', () => {
    expect(readSummary({ reads: [{ path: 'a.ts' }, { path: 'b.ts' }, { path: 'c.ts' }] })).toBe('a.ts · +2');
  });

  it('should ignore an unreadable reads value and fall back to the raw argument', () => {
    expect(readSummary({ reads: 'nope' })).toBe('{"reads":"nope"}');
    expect(readSummary({ reads: [] })).toBe('{"reads":[]}');
    expect(readSummary({ reads: [null] })).toBe('{"reads":[null]}');
  });

  it('should summarize canonical path offset and limit', () => {
    expect(readSummary({ path: 'src/a.ts', offset: 1, limit: 40 })).toBe('src/a.ts:1-40');
    expect(readSummary({ path: 'src/old.ts', offset: 10, limit: 20 })).toBe('src/old.ts:10-29');
  });

  it('should fall back to the legacy keys when the first batch entry has no usable path', () => {
    expect(readSummary({ path: 'src/old.ts', offset: 10, limit: 20, reads: [{ from_line: 3 }] })).toBe('src/old.ts:10-29');
  });

  it('should keep the file-count segment when the summary clips a long path', () => {
    const path = `src/${'a'.repeat(180)}.ts`;
    const summary = readSummary({ reads: [{ path, from_line: 1, max_lines: 10 }, { path: 'src/b.ts' }] });

    // The path is clipped (its `…` sits right before the separator), so the
    // count was appended after clipping rather than counted inside the budget.
    expect(summary.endsWith('… · +1')).toBe(true);
    expect(summary.startsWith(`src/${'a'.repeat(20)}`)).toBe(true);
  });

  it('should show the whole path with the file count when the expanded summary skips clipping', () => {
    const path = `src/${'a'.repeat(180)}.ts`;

    expect(readSummary({ reads: [{ path, from_line: 1, max_lines: 10 }, { path: 'src/b.ts' }] }, true)).toBe(
      `${path}:1-10 · +1`,
    );
  });

  it('should return the raw argument when it carries nothing to summarize', () => {
    expect(toolSummary('Read', 'src/a.ts')).toBe('src/a.ts');
    expect(toolSummary('Read', '{not json')).toBe('{not json');
  });
});

describe('toolChip (read)', () => {
  // The chip is a localized template; pin English so the expectations do not
  // depend on the runner's navigator language.
  beforeAll(() => {
    i18n.global.locale.value = 'en';
  });

  it('should count only numbered body lines when the settled result ends with a meta footer', () => {
    const chip = toolChip({
      name: 'Read',
      arg: READ_ARGS,
      status: 'ok',
      output: [
        '--- src/a.ts ---',
        '1\tconst a = 1;',
        '2\t',
        '3\tconst c = 3;',
        '4\tconst d = 4;',
        ...footerLines('<<<read_meta>>>', READ_META_JSON),
      ],
    });

    // The blank numbered line is presentation, not a delivered line, and the
    // section header plus the three footer lines are not lines of the file.
    expect(chip).toBe('3 lines');
  });

  it('should return no chip when the result is empty or the call is still running', () => {
    expect(toolChip({ name: 'Read', arg: READ_ARGS, status: 'ok', output: [] })).toBe('');
    expect(toolChip({ name: 'Read', arg: READ_ARGS, status: 'ok', output: undefined })).toBe('');
    // Nothing was delivered, so there is nothing to count even though the
    // result carries a well-formed footer.
    expect(
      toolChip({
        name: 'Read',
        arg: READ_ARGS,
        status: 'ok',
        output: footerLines('<<<read_meta>>>', READ_META_JSON),
      }),
    ).toBe('');
    // A running call is still streaming: the footer parser runs only on a
    // terminal result (SDR-001 决策摘要 1「时机」).
    expect(
      toolChip({
        name: 'Read',
        arg: READ_ARGS,
        status: 'running',
        output: ['1\tconst a = 1;', ...footerLines('<<<read_meta>>>', READ_META_JSON)],
      }),
    ).toBe('');
  });

  it('should count the shortened body when the engine truncates a result but keeps its footer', () => {
    // Engine truncation trims the body prefix and preserves the meta tail, so
    // the footer still claims the whole window (`from_line: 1, to_line: 900`)
    // while only three numbered lines actually survived, the last cut mid-line.
    // The chip reports what arrived — reading the footer's window instead would
    // claim 900 and inflate the badge back to a number the user never saw.
    const chip = toolChip({
      name: 'Read',
      arg: READ_ARGS,
      status: 'ok',
      output: [
        '--- src/big.ts ---',
        '1\tfirst',
        '2\tsecond',
        '3\tpartial li',
        ...footerLines(
          '<<<read_meta>>>',
          '{"items":[{"path":"src/big.ts","revision":"ab12cd34ef56","from_line":1,"to_line":900,"total_lines":900,"complete":false,"next_from_line":null}],"batch_complete":true,"pending_from_index":null}',
        ),
      ],
    });

    expect(chip).toBe('3 lines');
  });

  it('should still count numbered lines when a legacy result carries no meta footer', () => {
    // Pre-canonical transcripts have no footer at all; the count degrades to
    // the visible body instead of disappearing.
    const chip = toolChip({
      name: 'Read',
      arg: JSON.stringify({ path: 'src/old.ts', offset: 10, limit: 20 }),
      status: 'ok',
      output: ['--- src/old.ts ---', '10\tconst a = 1;', '11\tconst b = 2;'],
    });

    expect(chip).toBe('2 lines');
  });
});

// ---------------------------------------------------------------------------
// Write chip + summary (file-operations 决策摘要 4): the chip counts the
// ARGUMENT content's lines — parameter-only, like the summary — instead of
// scavenging `+A −B` out of the result text.
// ---------------------------------------------------------------------------

describe('toolChip (write)', () => {
  beforeAll(() => {
    i18n.global.locale.value = 'en';
  });

  function writeChip(args: unknown, status = 'ok'): string {
    return toolChip({ name: 'Write', arg: JSON.stringify(args), status });
  }

  it('should count the content lines when the written content ends with a newline', () => {
    expect(writeChip({ path: 'src/a.ts', content: 'a\nb\nc\n' })).toBe('3 lines');
  });

  it('should count the content lines when the written content has no trailing newline', () => {
    expect(writeChip({ path: 'src/a.ts', content: 'a\nb\nc' })).toBe('3 lines');
  });

  it('should use the singular form when the written content is a single line', () => {
    // vue-i18n plural: "1 line", not "1 lines".
    expect(writeChip({ path: 'src/a.ts', content: 'only\n' })).toBe('1 line');
  });

  it('should drop only the final newline when the content ends with a blank line', () => {
    // `a\n\n` is line "a" plus one empty content line: only the single
    // terminating newline is not a line (the same rule diffLines splitLines
    // applies to an edit's old/new text).
    expect(writeChip({ path: 'src/a.ts', content: 'a\n\n' })).toBe('2 lines');
  });

  it('should return no chip when the content is empty or the call is still running', () => {
    expect(writeChip({ path: 'src/a.ts', content: '' })).toBe('');
    expect(writeChip({ path: 'src/a.ts', content: 'a\nb' }, 'running')).toBe('');
  });

  it('should count the argument content instead of scavenging numbers from the result', () => {
    // A result line that LOOKS like a unified-diff summary must not become the
    // chip: the count describes what was sent, not what the text happens to
    // contain (the old regex branch read `+2 −1` out of it).
    const chip = toolChip({
      name: 'Write',
      arg: JSON.stringify({ path: 'src/a.ts', content: 'a\nb' }),
      status: 'ok',
      output: ['+2 −1'],
    });

    expect(chip).toBe('2 lines');
  });

  it('should return no chip when the write failed, since nothing was written', () => {
    // A line count on a red failure card reads as "written N lines" — the
    // number describes an attempt, not an outcome. Edit's error branch already
    // drops its chip; write now matches it.
    expect(writeChip({ path: 'src/a.ts', content: 'a\nb\nc\n' }, 'error')).toBe('');
  });

  it('should return no chip when the argument carries no content to count', () => {
    expect(writeChip({ path: 'src/a.ts' })).toBe('');
    expect(toolChip({ name: 'Write', arg: 'src/a.ts', status: 'ok' })).toBe('');
  });
});

describe('toolSummary (write)', () => {
  it('should show just the path when a write is summarized from its arguments', () => {
    const arg = JSON.stringify({ path: 'src/a.ts', content: 'x' });
    // The operation kind needs the result, so it lives on the card's badge —
    // the parameter-only summary carries no suffix at all.
    expect(toolSummary('Write', arg)).toBe('src/a.ts');
    expect(toolSummary('Write', arg, true)).toBe('src/a.ts');
  });

  it('should fall back to the raw argument when the write argument has no path', () => {
    expect(toolSummary('Write', JSON.stringify({ content: 'x' }))).toBe('{"content":"x"}');
  });
});
