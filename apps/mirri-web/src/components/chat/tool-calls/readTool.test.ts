// @vitest-environment jsdom
// apps/mirri-web/src/components/chat/tool-calls/readTool.test.ts
//
// Spec for the dedicated Read card (file-operations SDR-002): a read call is
// a batch, so the card answers three questions at a glance — which files were
// read, was each delivered whole, and did the batch finish. Structure comes
// from the engine's machine footer (lib/fileIoMeta.ts), so these cases pin
// the projection built on top of it, not the parsing itself:
// - the collapsed row keeps the parameter-only summary (first file + count),
// - the expanded body groups per file with the three-state delivery status,
// - a section header absent from items[] renders as a failed-file group,
// - the batch-incomplete badge counts reads[] − items[] (legacy args omit it),
// - a missing footer degrades to the raw-lines view (GenericTool behavior),
// - a running call is never parsed (accumulated lines, no groups, no badge),
// - the chip aggregates numbered lines across every section of the batch.
//
// The file also hosts the Edit card's presentation cases (file-operations
// 决策摘要 3): the multi-hunk marker rows DiffLines maps to a divider bar / a
// replace-all label, the chip's arg-side counts for `all` hunks, and the
// dry-run badge that never shows the pre-write revision.
//
// The Edit card's expanded body strips the machine footer on a settled
// SUCCESS only — a running call is still streaming and an error's text may
// itself carry block semantics, so both render their lines verbatim
// (SDR-001「时机」; the detail panel's error branch keeps output raw too).
//
// ReadTool/EditTool pull ToolRow → lib/icons, whose unplugin virtual modules
// have no resolver under vitest — stubbed the same way as
// test/member-blocks.test.ts.

import { beforeAll, describe, expect, it, vi } from 'vitest';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createI18n } from 'vue-i18n';

import ReadTool from './ReadTool.vue';
import EditTool from './EditTool.vue';
import { resolveToolRenderer } from './toolRegistry';
import DiffLines from '../DiffLines.vue';
import ToolDiffPanel from '../ToolDiffPanel.vue';
import { i18n } from '../../../i18n';
import { messages } from '../../../i18n/locales';
import { toolDiffTargetFrom } from '../../../composables/useDetailPanel';
import { HUNK_DIVIDER, REPLACE_ALL_MARKER } from '../../../lib/toolDiff';
import type { DiffViewLine, ToolCall, ToolDiffTarget } from '../../../types';

vi.mock('../../../lib/icons', () => ({
  SIZE_PX: { sm: 14, md: 16, lg: 20 },
  getIcon: () => undefined,
  iconSvg: () => '',
}));

// The chip string is produced by lib/toolMeta through the app-wide i18n
// instance (not the component's plugin), so pin it for deterministic text.
beforeAll(() => {
  i18n.global.locale.value = 'en';
});

function readTool(over: Partial<ToolCall> = {}): ToolCall {
  return {
    id: 'call-read-1',
    name: 'read',
    arg: JSON.stringify({ reads: [{ path: 'src/a.ts' }] }),
    status: 'ok',
    ...over,
  };
}

/** The engine's meta footer as result lines: marker, compact JSON, end
    marker, and the block's trailing newline (a single empty tail line). */
function footer(json: string): string[] {
  return ['<<<read_meta>>>', json, '<<<end>>>', ''];
}

function meta(items: object[], batchComplete = true, pendingFromIndex: number | null = null): string {
  return JSON.stringify({ items, batch_complete: batchComplete, pending_from_index: pendingFromIndex });
}

/** One footer items[] entry, snake_case exactly as the engine writes it. */
function item(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    path: 'src/a.ts',
    revision: 'ab12cd34ef56',
    from_line: 1,
    to_line: 4,
    total_lines: 4,
    complete: true,
    next_from_line: null,
    ...over,
  };
}

/** The card's own copy (group statuses, badge) is component-localized; pin
    Chinese so the spec's exact wording is what gets asserted. */
function mountRead(tool: ToolCall, locale: 'zh' | 'en' = 'zh'): VueWrapper {
  return mount(ReadTool, {
    props: { tool },
    global: { plugins: [createI18n({ legacy: false, locale, fallbackLocale: locale, messages })] },
  });
}

describe('ReadTool', () => {
  it('should show the first file range and the remaining file count in the collapsed row when a settled batch read covers several files', () => {
    const w = mountRead(
      readTool({
        arg: JSON.stringify({
          reads: [
            { path: 'src/a.ts', from_line: 1, max_lines: 120 },
            { path: 'src/b.ts' },
            { path: 'src/c.ts' },
          ],
        }),
        output: ['--- src/a.ts ---', '1\tconst a = 1;', ...footer(meta([item()]))],
      }),
    );

    expect(w.find('.p-cmd').text()).toBe('src/a.ts:1-120 · +2');
    w.unmount();
  });

  it('should group the expanded body per file with its delivery status when the settled output carries a read footer', () => {
    const w = mountRead(
      readTool({
        arg: JSON.stringify({ reads: [{ path: 'a.ts' }, { path: 'b.ts' }] }),
        defaultExpanded: true,
        output: [
          '--- a.ts ---',
          '1\tconst a = 1;',
          '2\tconst b = 2;',
          '--- b.ts ---',
          '1\texport const b = 2;',
          ...footer(
            meta(
              [
                item({ path: 'a.ts', from_line: 1, to_line: 120, total_lines: 860 }),
                item({ path: 'b.ts', from_line: 1, to_line: 40, total_lines: 120, complete: false, next_from_line: 41 }),
              ],
              true,
            ),
          ),
        ],
      }),
    );

    const heads = w.findAll('.group-head');
    expect(heads.map((h) => h.text())).toEqual(['a.ts · 1-120/860 · 读取完成', 'b.ts · 1-40/120 · 还有更多']);

    // The line-number view survives grouping: engine lines are `{n}\t{content}`.
    expect(w.findAll('.ln-no').map((n) => n.text())).toEqual(['1', '2', '1']);
    expect(w.findAll('.ln-text').map((l) => l.text())).toEqual(['const a = 1;', 'const b = 2;', 'export const b = 2;']);
    w.unmount();
  });

  it('should render the failed file as an error-colored group when a body section header has no matching footer item', () => {
    const w = mountRead(
      readTool({
        defaultExpanded: true,
        output: [
          '--- src/a.ts ---',
          '1\tconst a = 1;',
          '--- c.ts ---',
          "Read failed: 'c.ts' is a directory",
          ...footer(meta([item()])),
        ],
      }),
    );

    expect(w.findAll('.group-head').map((h) => h.text())).toEqual(['src/a.ts · 1-4/4 · 读取完成', 'c.ts · 读取失败']);

    // The failed file gets the error treatment without masking the
    // successful delivery next to it (SDR-002 批内失败文件).
    const groups = w.findAll('.file-group');
    expect(groups).toHaveLength(2);
    const [okGroup, failedGroup] = groups;
    expect(okGroup?.classes()).not.toContain('failed');
    expect(okGroup?.text()).toContain('const a = 1;');
    expect(failedGroup?.classes()).toContain('failed');
    expect(failedGroup?.text()).toContain("Read failed: 'c.ts' is a directory");
    w.unmount();
  });

  it('should show the batch-incomplete badge when the footer stops the batch with files still unread', () => {
    const w = mountRead(
      readTool({
        arg: JSON.stringify({ reads: [{ path: 'src/a.ts' }, { path: 'src/b.ts' }] }),
        output: ['--- src/a.ts ---', '1\tconst a = 1;', ...footer(meta([item()], false, 1))],
      }),
    );

    // k = 2 asked − 1 delivered; the badge sits next to the chip in the row.
    expect(w.find('.batch-badge').text()).toBe('批次未完（1 个文件未读）');
    w.unmount();
  });

  it('should omit the batch-incomplete badge when the legacy argument carries no reads array', () => {
    const w = mountRead(
      readTool({
        arg: JSON.stringify({ path: 'src/old.ts', offset: 1, limit: 10 }),
        output: ['--- src/a.ts ---', '1\tconst a = 1;', ...footer(meta([item()], false, 1))],
      }),
    );

    expect(w.find('.batch-badge').exists()).toBe(false);
    w.unmount();
  });

  it('should degrade to raw output lines when the settled output has no parsable footer', () => {
    const w = mountRead(
      readTool({
        defaultExpanded: true,
        output: ['--- src/old.ts ---', '10\tconst a = 1;', '11\tconst b = 2;'],
      }),
    );

    expect(w.find('.file-group').exists()).toBe(false);
    expect(w.find('.group-head').exists()).toBe(false);
    // Same shape as the generic card: one line per output entry, verbatim.
    expect(w.text()).toContain('--- src/old.ts ---');
    expect(w.text()).toContain('10\tconst a = 1;');
    w.unmount();
  });

  it('should keep showing the accumulated output lines without grouping while the call is still running', () => {
    const w = mountRead(
      readTool({
        status: 'running',
        output: ['--- src/a.ts ---', '1\tpartial li', '<<<read_meta>>>', '{"items":[]}', '<<<end>>>'],
      }),
    );

    // SDR-001「时机」: a running call is never parsed, so no group structure,
    // no badge and no chip — only the accumulated raw lines.
    expect(w.find('.file-group').exists()).toBe(false);
    expect(w.find('.group-head').exists()).toBe(false);
    expect(w.find('.batch-badge').exists()).toBe(false);
    expect(w.find('.chip').exists()).toBe(false);
    expect(w.text()).toContain('1\tpartial li');
    w.unmount();
  });

  it('should count the numbered lines across every section of the batch in the chip when several files were delivered', () => {
    const w = mountRead(
      readTool({
        output: [
          '--- src/a.ts ---',
          '1\tconst a = 1;',
          '--- src/b.ts ---',
          '1\texport const b = 2;',
          ...footer(meta([item(), item({ path: 'src/b.ts' })])),
        ],
      }),
      'en',
    );

    // Section headers are presentation, not delivered lines: two numbered
    // lines across two sections count as exactly two.
    expect(w.find('.chip').text()).toBe('2 lines');
    w.unmount();
  });
});

describe('resolveToolRenderer (read)', () => {
  it('should route a read call to the dedicated card when the registry resolves the renderer', () => {
    expect(resolveToolRenderer(readTool())).toBe(ReadTool);
    // Daemon tool names arrive CamelCase; the registry folds them first.
    expect(resolveToolRenderer(readTool({ name: 'Read' }))).toBe(ReadTool);
  });
});

// ---------------------------------------------------------------------------
// Edit card (file-operations 决策摘要 3): multi-hunk diff rendering, the
// replace-all label, arg-side chip counting, and the dry-run badge.
// ---------------------------------------------------------------------------

function editTool(over: Partial<ToolCall> = {}): ToolCall {
  return {
    id: 'call-edit-1',
    name: 'edit',
    arg: JSON.stringify({
      path: 'src/a.ts',
      changes: [
        { old: 'x\ny\n', new: 'z\nw\n' },
        { old: 'p', new: 'q' },
      ],
    }),
    status: 'ok',
    ...over,
  };
}

/** The engine's edit footer as result lines (marker, compact JSON, end,
    terminator), mirroring `footer()` above for the edit variant. */
function editFooter(meta: object): string[] {
  return ['<<<edit_meta>>>', JSON.stringify(meta), '<<<end>>>', ''];
}

function mountEdit(tool: ToolCall, locale: 'zh' | 'en' = 'zh'): VueWrapper {
  return mount(EditTool, {
    props: { tool },
    global: { plugins: [createI18n({ legacy: false, locale, fallbackLocale: locale, messages })] },
  });
}

/** A realistic 64-char SHA-256 hex revision, sharing only its first 8 chars
    with its sibling so the short-form/still-full assertions can tell them
    apart. Shared by the inline card and the diff panel specs below. */
const EXPECTED_REV = `aaaa1111${'0'.repeat(56)}`;
const CURRENT_REV = `bbbb2222${'1'.repeat(56)}`;

function mountDiffLines(lines: DiffViewLine[], locale: 'zh' | 'en' = 'zh'): VueWrapper {
  return mount(DiffLines, {
    props: { lines },
    global: { plugins: [createI18n({ legacy: false, locale, fallbackLocale: locale, messages })] },
  });
}

describe('EditTool', () => {
  it('should render the hunk divider as a bare bar and never print the marker text when a mixed changes array carries several hunks', () => {
    const tool = editTool();
    // The projection is the diff panel's input: marker rows survive it.
    const target = toolDiffTargetFrom(tool);
    expect(target?.lines).toEqual([
      { type: 'del', text: 'x', oldNo: 1 },
      { type: 'del', text: 'y', oldNo: 2 },
      { type: 'add', text: 'z', newNo: 1 },
      { type: 'add', text: 'w', newNo: 2 },
      { type: 'hunk', text: '__HUNK__' },
      { type: 'del', text: 'p', oldNo: 1 },
      { type: 'add', text: 'q', newNo: 1 },
    ]);

    const w = mountDiffLines(target!.lines!);
    // The divider row keeps the hunk band semantics but is a bare hairline —
    // identified by its row class, not by any printed text.
    expect(w.findAll('.dl-hunk.hunk-divider')).toHaveLength(1);
    // The placeholder is a rendering contract, never user-facing text.
    expect(w.text()).not.toContain(HUNK_DIVIDER);
    expect(w.text()).not.toContain(REPLACE_ALL_MARKER);
    w.unmount();
  });

  it('should render the replace-all label at the hunk position when an all-true hunk is mixed with normal hunks', () => {
    const tool = editTool({
      arg: JSON.stringify({
        path: 'src/a.ts',
        changes: [
          { old: 'a', new: 'b' },
          { old: 'x', new: 'y', all: true },
          { old: 'c', new: 'd' },
        ],
      }),
    });
    const target = toolDiffTargetFrom(tool);
    expect(target?.lines).toEqual([
      { type: 'del', text: 'a', oldNo: 1 },
      { type: 'add', text: 'b', newNo: 1 },
      { type: 'hunk', text: '__HUNK__' },
      { type: 'hunk', text: '__REPLACE_ALL__' },
      { type: 'hunk', text: '__HUNK__' },
      { type: 'del', text: 'c', oldNo: 1 },
      { type: 'add', text: 'd', newNo: 1 },
    ]);

    const w = mountDiffLines(target!.lines!);
    // The marker row maps to the localized label, printed once, at its hunk's
    // call position (spec 决策摘要 3: 不给行级对比).
    expect(w.findAll('.replace-all-label')).toHaveLength(1);
    expect(w.find('.replace-all-label').text()).toBe('全部替换');
    expect(w.text()).not.toContain(REPLACE_ALL_MARKER);
    w.unmount();
  });

  it('should keep rendering a real unified hunk header verbatim when the hunk row carries no marker text', () => {
    const w = mountDiffLines([
      { type: 'hunk', text: '@@ -1,3 +1,4 @@' },
      { type: 'context', text: 'ctx', oldNo: 1, newNo: 1 },
    ]);

    // Real `@@` headers share the `hunk` type with the markers — only the
    // exact text discriminates, so the header keeps its verbatim rendering.
    expect(w.find('.hunk-text').text()).toBe('@@ -1,3 +1,4 @@');
    expect(w.find('.hunk-divider').exists()).toBe(false);
    expect(w.find('.replace-all-label').exists()).toBe(false);
    w.unmount();
  });

  it('should compute the chip from the arg diff when the diff builds', () => {
    // One pure-add hunk (+2) and one pure-delete hunk (−1): the chip sums
    // the arg-side totals across hunks.
    const w = mountEdit(
      editTool({
        arg: JSON.stringify({
          path: 'src/a.ts',
          changes: [
            { old: '', new: 'a\nb' },
            { old: 'c', new: '' },
          ],
        }),
      }),
    );

    expect(w.find('.chip').text()).toBe('+2 −1');
    w.unmount();
  });

  it('should count an all-true hunk by its old/new text line counts when computing the chip', () => {
    // 3-line old / 5-line new `all` hunk → the marker rows carry no add/del,
    // so the chip counts the arg-side lines: +5 −3 (spec 决策摘要 3).
    const w = mountEdit(
      editTool({
        arg: JSON.stringify({
          path: 'src/a.ts',
          changes: [
            { old: 'a\nb\nc\n', new: 'x\ny\nz\nw\nv\n', all: true },
            { old: 'p', new: 'q' },
          ],
        }),
      }),
    );

    expect(w.find('.chip').text()).toBe('+6 −4');
    w.unmount();
  });

  it('should still show a chip when every hunk in the edit is all-true', () => {
    // An all-`all` edit emits only marker rows (diffStats 0/0); the arg-side
    // counts are the only signal left, and they must keep the chip alive.
    const w = mountEdit(
      editTool({
        arg: JSON.stringify({
          path: 'src/a.ts',
          changes: [{ old: 'a\nb\nc', new: 'x\ny\nz\nw\nv', all: true }],
        }),
      }),
    );

    expect(w.find('.chip').text()).toBe('+5 −3');
    w.unmount();
  });

  it('should show the dry-run badge without the revision when the arg carries dry_run and the call succeeded', () => {
    const revision = 'a'.repeat(64);
    const w = mountEdit(
      editTool({
        arg: JSON.stringify({
          path: 'src/a.ts',
          dry_run: true,
          changes: [{ old: 'x', new: 'y\nz\n' }],
        }),
        output: [
          `Edit dry run for 'src/a.ts': would replace 1 occurrence(s) across 1 change(s); revision is ${revision}`,
          ...editFooter({ path: 'src/a.ts', revision, hunks_applied: 1 }),
        ],
      }),
    );

    // 预演（未写盘）: the badge says the file was NOT written.
    expect(w.find('.dry-run-badge').text()).toBe('预演（未写盘）');
    // The pre-write revision must not render anywhere on the card — it would
    // read as the post-write version (spec 决策摘要 3).
    expect(w.text()).not.toContain(revision);
    w.unmount();
  });

  it('should keep the diff-based chip for a dry-run edit when the arg still builds a diff', () => {
    // Dry-run does not change what the model PROPOSED: the chip still counts
    // the arg diff, only the badge differs.
    const w = mountEdit(
      editTool({
        arg: JSON.stringify({
          path: 'src/a.ts',
          dry_run: true,
          changes: [{ old: 'a', new: 'b\nc' }],
        }),
        output: [
          "Edit dry run for 'src/a.ts': would replace 1 occurrence(s) across 1 change(s); revision is abc",
          ...editFooter({ path: 'src/a.ts', revision: 'abc', hunks_applied: 1 }),
        ],
      }),
      'en',
    );

    expect(w.find('.dry-run-badge').text()).toBe('Dry run (not written)');
    expect(w.find('.chip').text()).toBe('+2 −1');
    w.unmount();
  });

  it('should render only the human body when a successful write carries a write footer', async () => {
    const revision = 'c'.repeat(64);
    const w = mountEdit(
      editTool({
        name: 'write',
        arg: JSON.stringify({ path: 'src/a.ts', content: 'const a = 1;\n' }),
        output: [
          'Wrote 15 bytes to src/a.ts',
          '<<<write_meta>>>',
          JSON.stringify({ path: 'src/a.ts', revision, bytes_written: 15 }),
          '<<<end>>>',
          '',
        ],
      }),
    );
    await w.find('.bh').trigger('click');

    // 视觉噪音消失 (spec 用户可感知的变化): the machine footer is data, never
    // body text — the human line survives, the block and its revision do not.
    const body = w.find('.bb-code').text();
    expect(body).toBe('Wrote 15 bytes to src/a.ts');
    expect(body).not.toContain('<<<');
    expect(body).not.toContain('"revision"');
    w.unmount();
  });

  it('should render only the human body when a successful edit carries an edit footer', async () => {
    const revision = 'd'.repeat(64);
    const w = mountEdit(
      editTool({
        output: [
          "Edited 'src/a.ts': replaced 1 occurrence(s) in 1 hunk(s)",
          ...editFooter({ path: 'src/a.ts', revision, hunks_applied: 1 }),
        ],
      }),
    );
    await w.find('.bh').trigger('click');

    const body = w.find('.bb-code').text();
    expect(body).toBe("Edited 'src/a.ts': replaced 1 occurrence(s) in 1 hunk(s)");
    expect(body).not.toContain('<<<');
    expect(body).not.toContain(revision);
    w.unmount();
  });

  it('should render every accumulated line verbatim while the call is still running', async () => {
    const output = [
      'Wrote 3 bytes to src/a.ts',
      '<<<write_meta>>>',
      '{"path":"src/a.ts","revision":"abc","bytes_written":3}',
      '<<<end>>>',
    ];
    const w = mountEdit(
      editTool({
        name: 'write',
        status: 'running',
        arg: JSON.stringify({ path: 'src/a.ts', content: 'abc' }),
        output,
      }),
    );
    await w.find('.bh').trigger('click');

    // SDR-001「时机」: a running result is mid-stream — nothing is settled to
    // split, so the body is the raw lines exactly as they arrived.
    expect(w.findAll('.bb-code > div').map((d) => d.text())).toEqual(output);
    w.unmount();
  });

  it('should render a footer-shaped error body verbatim when the call failed', async () => {
    const output = [
      "Edit failed: hunk 1 'old_string' was not found in 'src/a.ts'",
      '<<<edit_meta>>>',
      '{"path":"src/a.ts","revision":"abc","hunks_applied":1}',
      '<<<end>>>',
    ];
    const w = mountEdit(editTool({ status: 'error', output }));
    await w.find('.bh').trigger('click');

    // Failure text is the engine's own message: block-looking lines in it are
    // the message, not a footer to hide (the detail panel keeps error output
    // raw for the same reason).
    expect(w.findAll('.bb-code > div').map((d) => d.text())).toEqual(output);
    w.unmount();
  });

  // -------------------------------------------------------------------------
  // 版本冲突 (spec 决策摘要 5 / SDR-003): a `revision_mismatch:` result is not
  // rendered as a raw English error line — it becomes a reason sentence plus an
  // expected/current revision comparison. The card offers no retry button:
  // retrying is the model's move, so the history keeps the failure fact.
  // -------------------------------------------------------------------------

  it('should render a structured conflict with short revisions when the output is a revision mismatch', async () => {
    const w = mountEdit(
      editTool({
        status: 'error',
        output: [
          `revision_mismatch: Edit failed for 'src/a.ts' (revision ${EXPECTED_REV}, current ${CURRENT_REV}). Re-Read and copy revision from <<<read_meta>>>.`,
        ],
      }),
    );
    await w.find('.bh').trigger('click');

    expect(w.find('.conflict-title').text()).toBe('版本冲突');
    expect(w.find('.conflict-reason').text()).toBe('文件在你读取之后被修改过');

    // 短摘要取前 8 位、等宽字体；完整值只在 title 属性里（可复制），不占版面。
    const revs = w.findAll('.conflict-rev');
    expect(revs.map((r) => r.text())).toEqual(['aaaa1111', 'bbbb2222']);
    expect(revs.map((r) => r.attributes('title'))).toEqual([EXPECTED_REV, CURRENT_REV]);

    // The error code itself is gone: the card states the fact in human terms.
    expect(w.find('.bb-code').text()).not.toContain('revision_mismatch');
    // SDR-003: no retry / re-read control anywhere on the conflict card.
    expect(w.find('.conflict button').exists()).toBe(false);
    w.unmount();
  });

  it('should render the missing-file variant without a current side when the write target does not exist', async () => {
    const w = mountEdit(
      editTool({
        name: 'write',
        arg: JSON.stringify({ path: 'src/a.ts', content: 'x', revision: EXPECTED_REV }),
        status: 'error',
        output: [
          `revision_mismatch: Write failed for 'src/a.ts' (revision ${EXPECTED_REV}, file does not exist). Omit 'revision' to create a new file.`,
        ],
      }),
    );
    await w.find('.bh').trigger('click');

    expect(w.find('.conflict-title').text()).toBe('版本冲突');
    expect(w.find('.conflict-reason').text()).toBe('目标文件已不存在');

    // 仅期望侧：there is no current revision to compare against.
    const revs = w.findAll('.conflict-rev');
    expect(revs.map((r) => r.text())).toEqual(['aaaa1111']);
    expect(revs[0]?.attributes('title')).toBe(EXPECTED_REV);
    expect(w.find('.conflict-side.current').exists()).toBe(false);
    w.unmount();
  });

  it('should fall back to plain error rendering when the mismatch text is malformed', async () => {
    const output = [
      // Non-hex revisions: a drifted error wording must not become a
      // half-parsed card stating a comparison the engine never made.
      `revision_mismatch: Edit failed for 'src/a.ts' (revision zzzz9999, current ${CURRENT_REV}). Re-Read and copy revision from <<<read_meta>>>.`,
    ];
    const w = mountEdit(editTool({ status: 'error', output }));
    await w.find('.bh').trigger('click');

    expect(w.find('.conflict').exists()).toBe(false);
    expect(w.findAll('.bb-code > div').map((d) => d.text())).toEqual(output);
    w.unmount();
  });

  it('should keep the conflict revisions inside the shared comparison container when the card expands inline', async () => {
    const w = mountEdit(
      editTool({
        status: 'error',
        output: [
          `revision_mismatch: Edit failed for 'src/a.ts' (revision ${EXPECTED_REV}, current ${CURRENT_REV}). Re-Read and copy revision from <<<read_meta>>>.`,
        ],
      }),
    );
    await w.find('.bh').trigger('click');

    // The monospace pairing is a DOM contract, not a comment: `.conflict-revs`
    // is the container the scoped CSS sets `--font-mono` on, and every revision
    // chip must sit inside it — a chip rendered elsewhere would silently lose
    // the comparison's alignment.
    const revs = w.find('.conflict-revs');
    expect(revs.exists()).toBe(true);
    expect(revs.findAll('.conflict-rev')).toHaveLength(2);
    w.unmount();
  });
});

// ---------------------------------------------------------------------------
// Write operation kind (file-operations 决策摘要 4): the card says which of
// 追加 / 覆盖 the call was, judged from the ARGUMENT plus — only where the
// argument cannot tell — the RESULT's missing-file conflict. That is why the
// badge is a component-level projection and not part of toolSummary: the
// summary stays parameter-only (SDR-001 决策摘要 6 boundary). A blind write wears
// no badge at all — 决策摘要 4 promises the operation kind「能判定时」, and a
// neutral「写入」 would only repeat the row's own label.
// ---------------------------------------------------------------------------

function writeTool(over: Partial<ToolCall> = {}): ToolCall {
  return {
    id: 'call-write-1',
    name: 'write',
    arg: JSON.stringify({ path: 'src/a.ts', content: 'const a = 1;\n' }),
    status: 'ok',
    ...over,
  };
}

function mountWrite(tool: ToolCall, locale: 'zh' | 'en' = 'zh'): VueWrapper {
  return mount(EditTool, {
    props: { tool },
    global: { plugins: [createI18n({ legacy: false, locale, fallbackLocale: locale, messages })] },
  });
}

describe('EditTool (write operation kind)', () => {
  it('should badge 追加 when the argument asks for append mode', () => {
    const w = mountWrite(
      writeTool({ arg: JSON.stringify({ path: 'src/a.ts', content: 'tail\n', mode: 'append' }) }),
    );

    expect(w.find('.op-badge').text()).toBe('追加');
    w.unmount();
  });

  it('should badge 覆盖 when the argument carries a concrete revision', () => {
    const w = mountWrite(
      writeTool({ arg: JSON.stringify({ path: 'src/a.ts', content: 'x', revision: 'ab12cd34' }) }),
    );

    expect(w.find('.op-badge').text()).toBe('覆盖');
    w.unmount();
  });

  it('should badge 追加 when append mode and a revision arrive together', () => {
    // Both signals are present, so the label must pick a side: append states
    // WHAT the call does, while the revision only proves the target existed.
    const w = mountWrite(
      writeTool({
        arg: JSON.stringify({ path: 'src/a.ts', content: 'tail\n', mode: 'append', revision: EXPECTED_REV }),
      }),
    );

    expect(w.find('.op-badge').text()).toBe('追加');
    w.unmount();
  });

  it('should show no badge when the argument sends revision "any", which skips the CAS and cannot tell', () => {
    // `revision: "any"` is the explicit opt-out of CAS: the call says nothing
    // about the target's prior existence, so there is no operation kind to
    // state — and a neutral「写入」 would just repeat the row label.
    const w = mountWrite(
      writeTool({ arg: JSON.stringify({ path: 'src/a.ts', content: 'x', revision: 'any' }) }),
    );

    expect(w.find('.op-badge').exists()).toBe(false);
    w.unmount();
  });

  it('should badge 覆盖 when the failed result says the CAS target file does not exist', () => {
    // The missing-file conflict proves the model EXPECTED an existing file to
    // overwrite — the only case where the result, not the argument, settles it.
    const w = mountWrite(
      writeTool({
        arg: JSON.stringify({ path: 'src/a.ts', content: 'x', revision: EXPECTED_REV }),
        status: 'error',
        output: [
          `revision_mismatch: Write failed for 'src/a.ts' (revision ${EXPECTED_REV}, file does not exist). Omit 'revision' to create a new file.`,
        ],
      }),
    );

    expect(w.find('.op-badge').text()).toBe('覆盖');
    w.unmount();
  });

  it('should show no badge when nothing distinguishes a blind write', () => {
    const w = mountWrite(writeTool());

    expect(w.find('.op-badge').exists()).toBe(false);
    w.unmount();
  });

  it('should show the argument content line count in the chip', () => {
    // 决策摘要 4: 行数角标 = 参数 content 行数. A write has no diff (the client cannot
    // tell a create from an overwrite), so the card must take the count from
    // the argument rather than from a diff it will never have.
    const w = mountWrite(
      writeTool({ arg: JSON.stringify({ path: 'src/a.ts', content: 'a\nb\nc\n' }) }),
      'en',
    );

    expect(w.find('.chip').text()).toBe('3 lines');
    w.unmount();
  });

  it('should badge 覆盖 from the result alone when the argument carries no revision', () => {
    // The result rule has to stand on its own: a replay or a drifted argument
    // may reach the card without the revision the engine saw, and the
    // missing-file conflict still proves the call targeted an existing file.
    const w = mountWrite(
      writeTool({
        arg: JSON.stringify({ path: 'src/a.ts', content: 'x' }),
        status: 'error',
        output: [
          `revision_mismatch: Write failed for 'src/a.ts' (revision ${EXPECTED_REV}, file does not exist). Omit 'revision' to create a new file.`,
        ],
      }),
    );

    expect(w.find('.op-badge').text()).toBe('覆盖');
    w.unmount();
  });

  it('should show no badge when the failed result says the file changed under the write', () => {
    // The current-variant conflict only ever follows a revision-bound write;
    // without one in the argument it proves nothing about the operation kind,
    // so the badge stays empty rather than guessing 覆盖.
    const w = mountWrite(
      writeTool({
        status: 'error',
        output: [
          `revision_mismatch: Write failed for 'src/a.ts' (revision ${EXPECTED_REV}, current ${CURRENT_REV}). Re-Read and copy revision from <<<read_meta>>>.`,
        ],
      }),
    );

    expect(w.find('.op-badge').exists()).toBe(false);
    w.unmount();
  });

  it('should show no badge when a blind write fails for an unrelated reason', () => {
    const w = mountWrite(
      writeTool({ status: 'error', output: ["Write failed for 'src/a.ts': permission denied"] }),
    );

    expect(w.find('.op-badge').exists()).toBe(false);
    w.unmount();
  });

  it('should never show the badge on an edit call', () => {
    // The badge is Write-only: an edit replaces a passage, it does not choose
    // between create/overwrite/append.
    const w = mountEdit(editTool());

    expect(w.find('.op-badge').exists()).toBe(false);
    w.unmount();
  });

  it('should keep the summary to the bare path', () => {
    const w = mountWrite(writeTool());

    // 已创建 is gone: creation cannot be inferred from the parameters, and a
    // blind write renders no operation badge either (SDR-004).
    expect(w.find('.p-cmd').text()).toBe('src/a.ts');
    w.unmount();
  });

  it('should localize the badge when the card renders in English', () => {
    const w = mountWrite(
      writeTool({ arg: JSON.stringify({ path: 'src/a.ts', content: 'tail\n', mode: 'append' }) }),
      'en',
    );

    expect(w.find('.op-badge').text()).toBe('Append');
    w.unmount();
  });
});

// ---------------------------------------------------------------------------
// 版本冲突 — the MAIN conversation path (SDR-003). In the conversation pane the
// cards are mounted with `tool-diff-panel`, so clicking an Edit/Write card opens
// ToolDiffPanel instead of expanding inline. On error the panel receives no diff
// (`toolDiffTargetFrom` nulls `lines`), so its output branch is the ONLY place
// the user can read a conflict there. Rendering raw lines there would leave the
// main path on the plain English error code SDR-003 rejected.
// ---------------------------------------------------------------------------

/** The real projection for a failed call: no diff, output only — exactly what
    the conversation pane hands the panel. */
function errorPanelTarget(output: string[]): ToolDiffTarget {
  const target = toolDiffTargetFrom(editTool({ status: 'error', output }));
  if (!target) throw new Error('expected a diff target for a failed tool call');
  return target;
}

function mountToolDiffPanel(target: ToolDiffTarget, locale: 'zh' | 'en' = 'zh'): VueWrapper {
  return mount(ToolDiffPanel, {
    props: { target },
    global: { plugins: [createI18n({ legacy: false, locale, fallbackLocale: locale, messages })] },
  });
}

describe('ToolDiffPanel (revision mismatch)', () => {
  it('should render the structured conflict when the panel output is a revision mismatch', () => {
    const output = [
      `revision_mismatch: Edit failed for 'src/a.ts' (revision ${EXPECTED_REV}, current ${CURRENT_REV}). Re-Read and copy revision from <<<read_meta>>>.`,
    ];
    const w = mountToolDiffPanel(errorPanelTarget(output));

    expect(w.find('.conflict-title').text()).toBe('版本冲突');
    expect(w.find('.conflict-reason').text()).toBe('文件在你读取之后被修改过');

    const revs = w.find('.conflict-revs').findAll('.conflict-rev');
    expect(revs.map((r) => r.text())).toEqual(['aaaa1111', 'bbbb2222']);
    expect(revs.map((r) => r.attributes('title'))).toEqual([EXPECTED_REV, CURRENT_REV]);

    // The English error code is gone from the panel body — the whole point of
    // moving the conflict projection onto this path.
    expect(w.find('.tdp-body').text()).not.toContain('revision_mismatch');
    expect(w.find('.conflict button').exists()).toBe(false);
    w.unmount();
  });

  it('should render the missing-file variant without a current side in the panel', () => {
    const output = [
      `revision_mismatch: Write failed for 'src/a.ts' (revision ${EXPECTED_REV}, file does not exist). Omit 'revision' to create a new file.`,
    ];
    const w = mountToolDiffPanel(errorPanelTarget(output));

    expect(w.find('.conflict-title').text()).toBe('版本冲突');
    expect(w.find('.conflict-reason').text()).toBe('目标文件已不存在');
    const revs = w.find('.conflict-revs').findAll('.conflict-rev');
    expect(revs.map((r) => r.text())).toEqual(['aaaa1111']);
    expect(w.find('.conflict-side.current').exists()).toBe(false);
    w.unmount();
  });

  it('should keep rendering the raw error lines when the panel output is not a revision mismatch', () => {
    const output = ["Edit failed: hunk 1 'old_string' was not found in 'src/a.ts'"];
    const w = mountToolDiffPanel(errorPanelTarget(output));

    // Every other failure keeps today's verbatim treatment: the message IS the
    // information, and the conflict block only covers the CAS family.
    expect(w.find('.conflict').exists()).toBe(false);
    expect(w.find('.tdp-output').text()).toBe(output[0]);
    w.unmount();
  });
});
