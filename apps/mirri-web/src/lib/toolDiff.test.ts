import { describe, expect, it } from 'vitest';

import type { DiffViewLine } from '../types';
import { diffStats } from './diffLines';
import { HUNK_DIVIDER, REPLACE_ALL_MARKER, buildEditDiffLines } from './toolDiff';

/** Run buildEditDiffLines over a JSON arg object, as a settled Edit tool call. */
function edit(arg: Record<string, unknown>): DiffViewLine[] | null {
  return buildEditDiffLines({ name: 'Edit', arg: JSON.stringify({ path: 'a.ts', ...arg }) });
}

describe('buildEditDiffLines marker contract', () => {
  // Task 6 renders these rows and maps the placeholders to localized copy — the
  // exact text is the cross-module contract, so it is asserted literally.
  it('should expose the divider and replace-all placeholders the renderer maps', () => {
    expect(HUNK_DIVIDER).toBe('__HUNK__');
    expect(REPLACE_ALL_MARKER).toBe('__REPLACE_ALL__');
  });
});

describe('buildEditDiffLines (canonical changes[])', () => {
  it('should build one diff per hunk joined by a divider row when the arg carries a changes array', () => {
    const rows = edit({
      changes: [
        { old: 'x', new: 'y' },
        { old: 'p', new: 'q' },
      ],
    });

    // Line numbers restart at 1 per hunk: hunks are diffed independently and
    // never merged into one coordinate space.
    expect(rows).toEqual([
      { type: 'del', text: 'x', oldNo: 1 },
      { type: 'add', text: 'y', newNo: 1 },
      { type: 'hunk', text: '__HUNK__' },
      { type: 'del', text: 'p', oldNo: 1 },
      { type: 'add', text: 'q', newNo: 1 },
    ]);
    expect(diffStats(rows!)).toEqual({ added: 2, removed: 2 });
  });

  it('should emit a single replace-all marker row and no line rows when a hunk is all-true', () => {
    const rows = edit({ changes: [{ old: 'a', new: 'b', all: true }] });

    expect(rows).toEqual([{ type: 'hunk', text: '__REPLACE_ALL__' }]);
    expect(rows!.some((r) => r.type === 'add' || r.type === 'del')).toBe(false);
    expect(diffStats(rows!)).toEqual({ added: 0, removed: 0 });
  });

  it('should keep the replace-all marker at its call position when normal and all hunks are mixed', () => {
    const rows = edit({
      changes: [
        { old: 'a', new: 'b' },
        { old: 'x', new: 'y', all: true },
        { old: 'c', new: 'd' },
      ],
    });

    expect(rows).toEqual([
      { type: 'del', text: 'a', oldNo: 1 },
      { type: 'add', text: 'b', newNo: 1 },
      { type: 'hunk', text: '__HUNK__' },
      { type: 'hunk', text: '__REPLACE_ALL__' },
      { type: 'hunk', text: '__HUNK__' },
      { type: 'del', text: 'c', oldNo: 1 },
      { type: 'add', text: 'd', newNo: 1 },
    ]);
    // The marker row is a `hunk` row, so the line stats count only the two
    // diffable hunks.
    expect(diffStats(rows!)).toEqual({ added: 2, removed: 2 });
  });

  it('should return null when any hunk exceeds the LCS budget', () => {
    const oversized = Array.from({ length: 1001 }, (_, i) => `line ${i}`).join('\n');

    expect(edit({ changes: [{ old: 'a', new: 'b' }] })).not.toBeNull();
    expect(
      edit({
        changes: [
          { old: 'a', new: 'b' },
          { old: oversized, new: oversized },
        ],
      }),
    ).toBeNull();
  });

  it('should return null when a change item is malformed instead of rendering a partial diff', () => {
    expect(edit({ changes: ['not an object'] })).toBeNull();
    expect(edit({ changes: [{ old: 'a', new: 'b' }, { old: 42, new: 'z' }] })).toBeNull();
  });
});

describe('buildEditDiffLines (legacy fallback)', () => {
  it('should diff the old/new string pair when the arg carries no changes array', () => {
    const rows = edit({ old_string: 'x', new_string: 'y' });

    expect(rows).toEqual([
      { type: 'del', text: 'x', oldNo: 1 },
      { type: 'add', text: 'y', newNo: 1 },
    ]);
  });

  it('should fall back to the legacy pair when the changes array is empty or not an array', () => {
    expect(edit({ changes: [], old_string: 'x', new_string: 'y' })).toEqual([
      { type: 'del', text: 'x', oldNo: 1 },
      { type: 'add', text: 'y', newNo: 1 },
    ]);
    expect(edit({ changes: 'not-an-array', old_string: 'x', new_string: 'y' })).toEqual([
      { type: 'del', text: 'x', oldNo: 1 },
      { type: 'add', text: 'y', newNo: 1 },
    ]);
  });

  it('should emit a replace-all marker row when replace_all is true', () => {
    expect(edit({ old_string: 'x', new_string: 'y', replace_all: true })).toEqual([
      { type: 'hunk', text: '__REPLACE_ALL__' },
    ]);
    expect(edit({ replace_all: true })).toBeNull();
  });
});

describe('buildEditDiffLines (non-edit tools)', () => {
  it('should return null for a write call because a from-args diff cannot tell create from overwrite', () => {
    expect(buildEditDiffLines({ name: 'Write', arg: JSON.stringify({ path: 'a.ts', content: 'x' }) })).toBeNull();
  });

  it('should return null for a tool outside the edit family', () => {
    expect(buildEditDiffLines({ name: 'Bash', arg: JSON.stringify({ command: 'ls' }) })).toBeNull();
  });
});
