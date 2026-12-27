// apps/mirri-web/src/lib/fileIoMeta.ts
// Split the engine's machine-readable file-IO footers (`<<<read_meta>>>` /
// `<<<edit_meta>>>` / `<<<write_meta>>>`, compact JSON, closed by `<<<end>>>`)
// off a tool result: one pass producing "human body + structured meta".
// Every chip / diff / expanded-body / conflict renderer takes its data from
// here instead of re-guessing structure from the raw text.
// Defensive: never throws.

// ---------------------------------------------------------------------------
// Shape of the parsed meta (camelCase; the engine emits snake_case)
// ---------------------------------------------------------------------------

export interface ReadMetaItem {
  path: string;
  revision: string;
  fromLine: number;
  toLine: number;
  totalLines: number;
  complete: boolean;
  nextFromLine: number | null;
}

export interface ReadBatchMeta {
  items: ReadMetaItem[];
  batchComplete: boolean;
  pendingFromIndex: number | null;
}

export interface EditMeta {
  path: string;
  revision: string;
  hunksApplied: number;
}

export interface WriteMeta {
  path: string;
  revision: string | null;
  bytesWritten: number;
}

// ---------------------------------------------------------------------------
// Field coercion: the footer is engine-owned JSON, so a hostile or partially
// upgraded payload must degrade to defaults rather than throw. Only a JSON
// parse failure degrades the whole block back to body text — a parseable block
// is always split, so nothing is ever silently hidden.
// ---------------------------------------------------------------------------

type JsonRecord = Record<string, unknown>;

function isRecord(v: unknown): v is JsonRecord {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function metaString(v: unknown): string {
  return typeof v === 'string' ? v : '';
}

function metaNumber(v: unknown): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : 0;
}

function metaNullableNumber(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function metaNullableString(v: unknown): string | null {
  return typeof v === 'string' ? v : null;
}

function metaBoolean(v: unknown): boolean {
  return v === true;
}

function readMetaItem(v: unknown): ReadMetaItem {
  const d = isRecord(v) ? v : {};
  return {
    path: metaString(d.path),
    revision: metaString(d.revision),
    fromLine: metaNumber(d.from_line),
    toLine: metaNumber(d.to_line),
    totalLines: metaNumber(d.total_lines),
    complete: metaBoolean(d.complete),
    nextFromLine: metaNullableNumber(d.next_from_line),
  };
}

function readBatchMeta(d: JsonRecord): ReadBatchMeta {
  return {
    items: Array.isArray(d.items) ? d.items.map(readMetaItem) : [],
    batchComplete: metaBoolean(d.batch_complete),
    pendingFromIndex: metaNullableNumber(d.pending_from_index),
  };
}

function editMeta(d: JsonRecord): EditMeta {
  return {
    path: metaString(d.path),
    revision: metaString(d.revision),
    hunksApplied: metaNumber(d.hunks_applied),
  };
}

function writeMeta(d: JsonRecord): WriteMeta {
  return {
    path: metaString(d.path),
    revision: metaNullableString(d.revision),
    bytesWritten: metaNumber(d.bytes_written),
  };
}

// ---------------------------------------------------------------------------
// splitFileIoMeta: anchor-based split of the trailing meta footer.
//
// Anchor rule (spec 决策摘要 1): a footer is the *last* complete block of the
// text — the start marker owns a whole line, the end marker is the final line.
// Anything else (streaming mid-flight output, malformed JSON, a marker quoted
// inside file content with no closing block) is body text, kept verbatim.
// ---------------------------------------------------------------------------

const META_END = '<<<end>>>';

// A `Map` (not an object literal): an object table answers inherited keys such
// as `toString`, which would resolve truthy and fall through the switch below.
const META_MARKERS = new Map<string, 'read' | 'edit' | 'write'>([
  ['<<<read_meta>>>', 'read'],
  ['<<<edit_meta>>>', 'edit'],
  ['<<<write_meta>>>', 'write'],
]);

/** Drop a `\r` left over from CRLF text so line anchors still match. */
function stripCr(line: string): string {
  return line.endsWith('\r') ? line.slice(0, -1) : line;
}

/** The one-pass result: human body plus whichever single footer was split off. */
type SplitFileIoResult = {
  body: string;
  readMeta: ReadBatchMeta | null;
  editMeta: EditMeta | null;
  writeMeta: WriteMeta | null;
};

export function splitFileIoMeta(text: string): SplitFileIoResult {
  const unsplit: SplitFileIoResult = { body: text, readMeta: null, editMeta: null, writeMeta: null };
  if (!text) return unsplit;

  const lines = text.split('\n');
  // The engine terminates the block with exactly one newline, so a single empty
  // tail line is that terminator. Any further blank line belongs to the body —
  // then the end marker is no longer the last line and the block is not a footer.
  let end = lines.length - 1;
  if (end >= 0 && stripCr(lines[end] ?? '') === '') end--;

  // Three lines minimum: start marker, JSON, end marker.
  if (end < 2) return unsplit;
  const startLine = lines[end - 2];
  const jsonLine = lines[end - 1];
  const endLine = lines[end];
  if (startLine === undefined || jsonLine === undefined || endLine === undefined) return unsplit;
  if (stripCr(endLine) !== META_END) return unsplit;

  const kind = META_MARKERS.get(stripCr(startLine));
  if (!kind) return unsplit;

  let parsed: unknown;
  try {
    parsed = JSON.parse(stripCr(jsonLine));
  } catch {
    return unsplit;
  }
  if (!isRecord(parsed)) return unsplit;

  const body = lines.slice(0, end - 2).join('\n');
  switch (kind) {
    case 'read':
      return { body, readMeta: readBatchMeta(parsed), editMeta: null, writeMeta: null };
    case 'edit':
      return { body, readMeta: null, editMeta: editMeta(parsed), writeMeta: null };
    case 'write':
      return { body, readMeta: null, editMeta: null, writeMeta: writeMeta(parsed) };
  }
}

// ---------------------------------------------------------------------------
// countReadBodyLines: the Read chip (`42 lines`, builtin-tools §1.1).
//
// Only numbered lines with real content count — the engine renders each line as
// `{n}\t{content}`. Section headers (`--- {path} ---`), inline error messages
// and blank lines are presentation, not delivered lines, so they never inflate
// the count.
// ---------------------------------------------------------------------------

const NUMBERED_CONTENT_LINE = /^\d+\t\s*\S/;

export function countReadBodyLines(body: string): number {
  if (!body) return 0;
  let count = 0;
  for (const line of body.split('\n')) {
    if (NUMBERED_CONTENT_LINE.test(line)) count++;
  }
  return count;
}

// ---------------------------------------------------------------------------
// parseRevisionMismatch: the CAS conflict result (spec 决策摘要 5, SDR-003).
//
// A conflict is an ERROR text, not a footer — the engine emits one line
// (`rust/crates/mirri-core/src/tools/edit.rs` / `write.rs`), in one of two
// shapes:
//   revision_mismatch: Edit failed for '{path}' (revision {expected},
//                      current {current}). Re-Read and copy revision …
//   revision_mismatch: Write failed for '{path}' (revision {expected},
//                      file does not exist). Omit 'revision' …
// The card turns a parse into a reason sentence plus an expected/current
// comparison; anything else (drifted wording, non-hex payload, a conflict
// phrase quoted inside unrelated text) returns null so the caller keeps the
// plain error body. A half-parse would state a comparison the engine never
// made, which is worse than showing the raw message.
// ---------------------------------------------------------------------------

export interface RevisionMismatch {
  /** The revision the call was issued against. */
  expected: string;
  /** The revision on disk at check time; null for the missing-file variant. */
  current: string | null;
}

// Both patterns anchor on the `revision_mismatch:` prefix owning a line: the
// prefix is what marks the result as a conflict, so a matching parenthetical
// elsewhere stays body text. `.*` cannot cross lines, so the parenthetical is
// required to sit on that same first line.
const MISMATCH_CURRENT = /^revision_mismatch: .*\(revision ([0-9a-f]+), current ([0-9a-f]+)\)/m;
const MISMATCH_MISSING = /^revision_mismatch: .*\(revision ([0-9a-f]+), file does not exist\)/m;

export function parseRevisionMismatch(output: string): RevisionMismatch | null {
  if (!output) return null;

  const current = MISMATCH_CURRENT.exec(output);
  if (current?.[1] !== undefined && current[2] !== undefined) {
    return { expected: current[1], current: current[2] };
  }

  const missing = MISMATCH_MISSING.exec(output);
  if (missing?.[1] !== undefined) return { expected: missing[1], current: null };

  return null;
}
