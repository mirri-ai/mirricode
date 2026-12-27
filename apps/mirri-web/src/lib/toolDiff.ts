// apps/mirri-web/src/lib/toolDiff.ts
// Helpers for previewing Edit/Write tool calls: build the line diff and locate
// a live tool call in the session turns so the side panel can stay reactive.

import type { ChatTurn, DiffViewLine, ToolCall } from '../types';
import { buildDiffLines } from './diffLines';
import { normalizeToolName } from './toolMeta';

export function parseArg(arg: string): Record<string, unknown> | null {
  const s = arg.trim();
  if (!s.startsWith('{')) return null;
  try {
    const v = JSON.parse(s);
    return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

/**
 * `text` of the divider row drawn between two hunks of a multi-hunk Edit. The
 * row type is `hunk`, so it carries no line numbers and never counts toward
 * the +/- chip.
 */
export const HUNK_DIVIDER = '__HUNK__';

/**
 * `text` of the row standing in for an `all: true` hunk. Such a hunk replaces
 * every occurrence of `old`, so there is no line-level diff to show; the
 * component layer maps this placeholder to the localized "replace all" label.
 */
export const REPLACE_ALL_MARKER = '__REPLACE_ALL__';

interface EditHunk {
  old: string;
  new: string;
  all: boolean;
}

/**
 * Read the canonical `changes[]` batch. Returns null when any item is not a
 * `{old, new}` string pair — a partial diff would misrepresent the call.
 */
function readHunks(items: unknown[]): EditHunk[] | null {
  const hunks: EditHunk[] = [];
  for (const item of items) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) return null;
    const change = item as Record<string, unknown>;
    if (typeof change.old !== 'string' || typeof change.new !== 'string') return null;
    hunks.push({ old: change.old, new: change.new, all: change.all === true });
  }
  return hunks;
}

/**
 * Diff each hunk independently (line numbers restart per hunk — hunks are never
 * merged into one coordinate space) and join them with divider rows, keeping
 * call order. Returns null when any diffable hunk exceeds the LCS budget.
 */
function buildHunkDiffLines(hunks: EditHunk[]): DiffViewLine[] | null {
  const rows: DiffViewLine[] = [];
  for (const [i, hunk] of hunks.entries()) {
    if (i > 0) rows.push({ type: 'hunk', text: HUNK_DIVIDER });
    if (hunk.all) {
      rows.push({ type: 'hunk', text: REPLACE_ALL_MARKER });
      continue;
    }
    const diff = buildDiffLines(hunk.old, hunk.new);
    if (!diff) return null;
    rows.push(...diff);
  }
  return rows;
}

/**
 * Build a line diff for an Edit/Write tool call from its input. An Edit renders
 * the canonical `changes[]` batch (one diff per hunk, divider-separated, an
 * `all: true` hunk reduced to a marker row); an Edit without that batch falls
 * back to the legacy single `old_string`/`new_string` pair. Returns null for any
 * other tool, for operations a from-args diff cannot represent (legacy
 * replace_all, append), and when the inputs are too large to diff cheaply.
 */
export function buildEditDiffLines(tool: { name: string; arg: string }): DiffViewLine[] | null {
  const kind = normalizeToolName(tool.name);
  if (kind !== 'edit' && kind !== 'write') return null;
  const d = parseArg(tool.arg);
  if (!d) return null;
  if (kind === 'edit') {
    // Canonical shape wins: when `changes[]` is present it is the only diff
    // source, and a malformed batch degrades to null rather than to the legacy
    // keys (which the engine rejects alongside `changes`).
    if (Array.isArray(d.changes) && d.changes.length > 0) {
      const hunks = readHunks(d.changes);
      return hunks ? buildHunkDiffLines(hunks) : null;
    }
    // Legacy sessions and pre-canonical tool shapes carry one string pair.
    if (d.replace_all === true) return null;
    const before = typeof d.old_string === 'string' ? d.old_string : undefined;
    const after = typeof d.new_string === 'string' ? d.new_string : undefined;
    if (before === undefined || after === undefined) return null;
    return buildDiffLines(before, after);
  }
  // Write only reports the new content (and whether it appended); the client
  // cannot tell a new file from an overwrite of an existing one. A from-empty
  // diff would show an overwrite as "all additions, no deletions", which is
  // misleading — so fall back to the tool output for every Write.
  return null;
}

/** Pull the file path out of an Edit/Write tool call's input, if present. */
export function extractEditPath(arg: string): string | undefined {
  const d = parseArg(arg);
  return d && typeof d.path === 'string' ? d.path : undefined;
}

/** Find a tool call by id across all session turns (for the live panel lookup). */
export function findToolCallById(turns: ChatTurn[], id: string): ToolCall | undefined {
  for (const turn of turns) {
    const found = turn.tools?.find((t) => t.id === id);
    if (found) return found;
  }
  return undefined;
}
