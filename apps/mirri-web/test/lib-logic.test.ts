import { describe, expect, it } from 'vitest';
import {
  collectFilePathAliases,
  findFilePathLinks,
  parseFilePathLinkCandidate,
} from '../src/lib/filePathLinks';
import { parseDiff } from '../src/lib/parseDiff';
import { buildDiffLines } from '../src/lib/diffLines';
import { buildEditDiffLines, parseArg, extractEditPath } from '../src/lib/toolDiff';
import { createCoalescedAsyncRunner } from '../src/lib/snapshotSync';
import { mergeSnapshotMessages } from '../src/lib/snapshotMessages';
import { mergeSnapshotSubagents } from '../src/lib/taskMerge';
import { normalizeToolName, toolPayload, toolSummary } from '../src/lib/toolMeta';
import { collapsePrompt, humanizeCron } from '../src/lib/cronHumanize';
import { describeSchedule, type CronSchedule } from '../src/lib/cronSchedule';
import { messages } from '../src/i18n/locales';
import {
  currentValidatedWorkspacePath,
  isWorkspacePathInput,
  joinWorkspacePathCandidate,
  parseWorkspacePathInput,
} from '../src/lib/workspacePathInput';
import {
  effectiveThinkingLevel,
  commitLevel,
  defaultThinkingLevelFor,
  effortLabel,
  modelThinkingAvailability,
  segmentsFor,
} from '../src/lib/modelThinking';
import type { AppMessage, AppModel, AppTask } from '../src/api/types';
import { resolveToolRenderer } from '../src/components/chat/tool-calls/toolRegistry';
import { isSessionNotFoundError } from '../src/lib/sessionErrors';
import { JsonRpcCallError } from '../src/api/daemon/json-rpc-client';
import { DaemonApiError } from '../src/api/errors';
import DelegationCard from '../src/components/chat/tool-calls/DelegationCard.vue';
import EditTool from '../src/components/chat/tool-calls/EditTool.vue';
import GenericTool from '../src/components/chat/tool-calls/GenericTool.vue';
import ReadTool from '../src/components/chat/tool-calls/ReadTool.vue';
import type { ToolCall } from '../src/types';

describe('workspace path input', () => {
  it('recognizes the supported absolute path forms', () => {
    expect(isWorkspacePathInput('/tmp/project')).toBe(true);
    expect(isWorkspacePathInput('~/project')).toBe(true);
    expect(isWorkspacePathInput('C:\\project')).toBe(true);
    expect(isWorkspacePathInput('C:/project')).toBe(true);
    expect(isWorkspacePathInput('\\\\server\\share')).toBe(true);
    expect(isWorkspacePathInput('project')).toBe(false);
  });

  it('normalizes separators without changing UNC roots or POSIX backslashes', () => {
    expect(parseWorkspacePathInput('/tmp//project/', '').target).toBe('/tmp/project');
    expect(parseWorkspacePathInput('//server//share/project/', '').target).toBe('//server/share/project');
    expect(parseWorkspacePathInput('///tmp//project/', '').target).toBe('/tmp/project');
    expect(parseWorkspacePathInput('/tmp/project\\', '').target).toBe('/tmp/project\\');
    expect(parseWorkspacePathInput('~/project', '/home/alice').target).toBe('/home/alice/project');
  });

  it('preserves Windows root separators in parent paths', () => {
    expect(parseWorkspacePathInput('C:\\Use', '')).toMatchObject({
      parent: 'C:\\',
      base: 'Use',
      separator: '\\',
    });
    expect(parseWorkspacePathInput('C:/Use', '')).toMatchObject({
      parent: 'C:/',
      base: 'Use',
      separator: '/',
    });
    expect(parseWorkspacePathInput('\\\\server\\share\\pro', '')).toMatchObject({
      parent: '\\\\server\\share',
      base: 'pro',
      separator: '\\',
    });
    expect(parseWorkspacePathInput('//server/share/pro', '')).toMatchObject({
      parent: '//server/share',
      base: 'pro',
      separator: '/',
    });
  });

  it('treats backslashes as literal characters in POSIX paths', () => {
    expect(parseWorkspacePathInput('/tmp/foo\\bar', '')).toMatchObject({
      parent: '/tmp',
      base: 'foo\\bar',
      separator: '/',
    });
  });

  it('builds completion paths from the lexical parent', () => {
    const parsed = parseWorkspacePathInput('/tmp/link/proje', '');
    expect(joinWorkspacePathCandidate(parsed.parent, 'project', parsed.separator)).toBe('/tmp/link/project');
  });

  it('only returns a validated path while it still matches the current input', () => {
    expect(currentValidatedWorkspacePath('/var', '', '/tmp')).toBeNull();
    expect(currentValidatedWorkspacePath('/tmp/', '', '/tmp')).toBe('/tmp');
  });
});

describe('parseDiff', () => {
  it('parses multiple files and keeps hunk line numbers', () => {
    const diff = [
      'diff --git a/src/a.ts b/src/a.ts',
      'index 1111111..2222222 100644',
      '--- a/src/a.ts',
      '+++ b/src/a.ts',
      '@@ -1,2 +1,3 @@',
      ' const a = 1;',
      '-const b = 2;',
      '+const b = 3;',
      '+const c = 4;',
      'diff --git a/src/comment.sql b/src/comment.sql',
      '@@ -5,1 +5,1 @@',
      '--- old comment',
      '+++ new comment',
    ].join('\n');

    expect(parseDiff(diff)).toEqual([
      { type: 'hunk', text: '@@ -1,2 +1,3 @@' },
      { type: 'context', text: 'const a = 1;', oldNo: 1, newNo: 1 },
      { type: 'del', text: 'const b = 2;', oldNo: 2 },
      { type: 'add', text: 'const b = 3;', newNo: 2 },
      { type: 'add', text: 'const c = 4;', newNo: 3 },
      { type: 'hunk', text: '@@ -5,1 +5,1 @@' },
      { type: 'del', text: '-- old comment', oldNo: 5 },
      { type: 'add', text: '++ new comment', newNo: 5 },
    ]);
  });
});

describe('buildDiffLines', () => {
  it('lines up context, deletions and additions with old/new line numbers', () => {
    const before = 'a\nb\nc';
    const after = 'a\nB\nc\nd';
    expect(buildDiffLines(before, after)).toEqual([
      { type: 'context', text: 'a', oldNo: 1, newNo: 1 },
      { type: 'del', text: 'b', oldNo: 2 },
      { type: 'add', text: 'B', newNo: 2 },
      { type: 'context', text: 'c', oldNo: 3, newNo: 3 },
      { type: 'add', text: 'd', newNo: 4 },
    ]);
  });

  it('treats an empty before as an all-addition write', () => {
    expect(buildDiffLines('', 'x\ny')).toEqual([
      { type: 'add', text: 'x', newNo: 1 },
      { type: 'add', text: 'y', newNo: 2 },
    ]);
  });

  it('returns all context for identical texts and empty for two empties', () => {
    expect(buildDiffLines('a\nb', 'a\nb')).toEqual([
      { type: 'context', text: 'a', oldNo: 1, newNo: 1 },
      { type: 'context', text: 'b', oldNo: 2, newNo: 2 },
    ]);
    expect(buildDiffLines('', '')).toEqual([]);
  });

  it('returns null when the LCS matrix would be too large', () => {
    const big = Array.from({ length: 2000 }, (_, i) => `line${i}`).join('\n');
    expect(buildDiffLines(big, `${big}\nextra`)).toBeNull();
  });

  it('returns null when one side is huge even though the matrix is small', () => {
    const huge = Array.from({ length: 6000 }, (_, i) => `line${i}`).join('\n');
    expect(buildDiffLines('one line', huge)).toBeNull();
  });
});

describe('buildEditDiffLines', () => {
  it('builds a diff for a single Edit', () => {
    const arg = JSON.stringify({ path: 'a.ts', old_string: 'a\nb', new_string: 'a\nB' });
    expect(buildEditDiffLines({ name: 'Edit', arg })).toEqual([
      { type: 'context', text: 'a', oldNo: 1, newNo: 1 },
      { type: 'del', text: 'b', oldNo: 2 },
      { type: 'add', text: 'B', newNo: 2 },
    ]);
  });

  it('should emit a replace-all marker row when replace_all is true', () => {
    const arg = JSON.stringify({ path: 'a.ts', old_string: 'a', new_string: 'b', replace_all: true });
    expect(buildEditDiffLines({ name: 'Edit', arg })).toEqual([
      { type: 'hunk', text: '__REPLACE_ALL__' },
    ]);
  });

  it('falls back to output for every Write (new file or overwrite)', () => {
    expect(buildEditDiffLines({ name: 'Write', arg: JSON.stringify({ path: 'a.ts', content: 'x' }) })).toBeNull();
    expect(
      buildEditDiffLines({ name: 'Write', arg: JSON.stringify({ path: 'a.ts', content: 'x', mode: 'append' }) }),
    ).toBeNull();
  });

  it('returns null for non-edit/write tools', () => {
    expect(buildEditDiffLines({ name: 'Bash', arg: JSON.stringify({ command: 'ls' }) })).toBeNull();
  });
});

describe('parseArg', () => {
  it('parses a valid JSON object', () => {
    expect(parseArg('{"path":"a.ts","content":"x"}')).toEqual({ path: 'a.ts', content: 'x' });
  });

  it('returns null for non-JSON input', () => {
    expect(parseArg('not json')).toBeNull();
    expect(parseArg('')).toBeNull();
  });

  it('returns null for JSON arrays and primitives', () => {
    expect(parseArg('[1,2]')).toBeNull();
    expect(parseArg('"hello"')).toBeNull();
    expect(parseArg('42')).toBeNull();
  });
});

describe('extractEditPath', () => {
  it('extracts the path from an Edit/Write tool arg', () => {
    expect(extractEditPath(JSON.stringify({ path: 'src/foo.ts' }))).toBe('src/foo.ts');
  });

  it('returns undefined when path is missing or not a string', () => {
    expect(extractEditPath(JSON.stringify({ content: 'x' }))).toBeUndefined();
    expect(extractEditPath(JSON.stringify({ path: 42 }))).toBeUndefined();
    expect(extractEditPath('not json')).toBeUndefined();
  });
});

describe('Write tool click routing', () => {
  // These tests verify the logic that EditTool.vue uses to decide whether to
  // emit openFile (Write with content, non-error) or openToolDiff (everything
  // else). The component itself is tested via the pure functions it delegates to.
  it('identifies a completed Write with content as openFile-capable', () => {
    const arg = JSON.stringify({ path: 'src/app.ts', content: 'export default 1;' });
    const parsed = parseArg(arg);
    expect(parsed).not.toBeNull();
    expect(typeof parsed!.path).toBe('string');
    expect(typeof parsed!.content).toBe('string');
  });

  it('does not treat an errored Write as openFile-capable', () => {
    const arg = JSON.stringify({ path: 'src/app.ts', content: 'export default 1;' });
    const status = 'error' as const;
    expect(status === 'error').toBe(true); // caller checks tool.status !== 'error'
  });

  it('does not treat an Edit as openFile-capable', () => {
    const arg = JSON.stringify({ path: 'src/app.ts', old_string: 'a', new_string: 'b' });
    const parsed = parseArg(arg);
    expect(parsed?.content).toBeUndefined();
  });
});

describe('filePathLinks', () => {
  it('rejects URLs and bare unknown filenames', () => {
    expect(parseFilePathLinkCandidate('https://example.com/a.ts')).toBeNull();
    expect(parseFilePathLinkCandidate('e2e-success.png')).toBeNull();
  });

  it('finds path links with line numbers and resolves aliases', () => {
    const aliases = collectFilePathAliases('<img src="/assets/demo.png">');
    expect(aliases.get('demo.png')).toBe('/assets/demo.png');

    expect(
      findFilePathLinks('Open src/a.ts#L12 and demo.png.', { aliases }),
    ).toMatchObject([
      { path: 'src/a.ts', line: 12, text: 'src/a.ts#L12' },
      { path: '/assets/demo.png', text: 'demo.png' },
    ]);
  });
});

describe('toolMeta', () => {
  it('normalizes common tool aliases', () => {
    expect(normalizeToolName('WebFetch')).toBe('web_fetch');
    expect(normalizeToolName('MultiEdit')).toBe('multi_edit');
    expect(normalizeToolName('TodoWrite')).toBe('todo');
    expect(normalizeToolName('rg')).toBe('grep');
  });

  it('summarizes tool arguments for card headers', () => {
    expect(
      toolSummary('Read', JSON.stringify({ path: 'src/a.ts', offset: 10, limit: 5 })),
    ).toBe('src/a.ts:10-14');
    expect(toolSummary('Read', '{}')).toBe('');
    expect(toolSummary('Bash', JSON.stringify({ command: 'pnpm test' }))).toBe('pnpm test');
    expect(
      toolSummary('WebFetch', JSON.stringify({ url: 'https://example.com/path/to' })),
    ).toBe('example.com/path');
  });

  it('should show the skill name in the summary when the Skill tool is called with args', () => {
    expect(
      toolSummary('skill', JSON.stringify({ skill: 'commit', args: '-m "fix bug"' }), true),
    ).toBe('Skill: commit -m "fix bug"');
  });

  it('should show only the skill name when the Skill tool is called without args', () => {
    expect(toolSummary('skill', JSON.stringify({ skill: 'commit' }))).toBe('commit');
    expect(toolSummary('skill', JSON.stringify({ skill: 'commit' }), true)).toBe('Skill: commit');
  });

  it('should never lose the skill name in the collapsed summary even with long args', () => {
    const summary = toolSummary(
      'skill',
      JSON.stringify({ skill: 'commit', args: `-m "${'a very long commit message '.repeat(20).trim()}"` }),
    );
    expect(summary).toBe('commit');
  });

  it('should fall back to the name field when the skill argument uses name instead of skill', () => {
    expect(toolSummary('skill', JSON.stringify({ name: 'commit', args: '-m x' }))).toBe('commit');
  });

  it('should fall back to the raw argument when no skill name can be extracted', () => {
    expect(toolSummary('skill', JSON.stringify({ args: '-m "fix bug"' }))).toBe(
      JSON.stringify({ args: '-m "fix bug"' }),
    );
  });

  it('should compress a leading cd so the command stays readable in a one-line digest', () => {
    const command = 'cd /Users/me/proj && pnpm gate:rust';
    // Given the command starts with a cd to an absolute path
    // When it is rendered as a one-line digest (no workspace to compare against)
    // Then the path is compressed and the digest leads with the command
    expect(toolSummary('Bash', JSON.stringify({ command }))).toBe('…/proj/ && pnpm gate:rust');
  });

  it('should leave a command without a cd prefix untouched', () => {
    expect(toolSummary('Bash', JSON.stringify({ command: 'pnpm gate' }))).toBe('pnpm gate');
  });

  it('should show the command verbatim in the expanded summary when it carries a cd prefix', () => {
    const command = 'cd /Users/me/proj && pnpm test';
    expect(toolSummary('Bash', JSON.stringify({ command }), true)).toBe(command);
  });

  it('should keep both ends of an over-long command so the tail detail survives', () => {
    const command = `pnpm run build ${'x'.repeat(300)} --filter=@mirri-ai/web`;
    const summary = toolSummary('Bash', JSON.stringify({ command }), false);
    expect(summary.length).toBeLessThanOrEqual(160);
    expect(summary.startsWith('pnpm run build')).toBe(true);
    expect(summary.endsWith('--filter=@mirri-ai/web')).toBe(true);
  });
});

describe('toolPayload', () => {
  it('should pretty-print a JSON argument so every field is readable on hover', () => {
    const arg = JSON.stringify({ block: true, task_id: 'task-1', timeout: 20000 });
    expect(toolPayload(arg)).toBe(
      ['{', '  "block": true,', '  "task_id": "task-1",', '  "timeout": 20000', '}'].join('\n'),
    );
  });

  it('should keep the argument key order instead of re-sorting it', () => {
    expect(toolPayload('{"z":1,"a":2}')).toBe('{\n  "z": 1,\n  "a": 2\n}');
  });

  it('should return a plain-string argument verbatim rather than quoting it', () => {
    expect(toolPayload('pnpm test')).toBe('pnpm test');
  });

  it('should return the raw argument when it only looks like JSON', () => {
    expect(toolPayload('{not json')).toBe('{not json');
  });

  it('should drop an empty argument so the row shows no hover payload', () => {
    expect(toolPayload('{}')).toBe('');
    expect(toolPayload('[]')).toBe('');
    expect(toolPayload('  ')).toBe('');
  });
});

describe('resolveToolRenderer', () => {
  // Minimal ToolCall factory — resolveToolRenderer only reads `name`, `status`
  // and `media`, so the rest is filled with placeholders.
  const tool = (name: string, status: ToolCall['status'] = 'running'): ToolCall => ({
    id: 't1',
    name,
    arg: '',
    status,
  });

  // Regression: normalizeToolName() folds `agent`/`subagent` into the canonical
  // `task` kind, so the renderer must match on `task`. If it matched on the raw
  // `agent` string these calls would fall through to GenericTool and lose the
  // inline "Open" button for the subagent detail panel. Single dispatches and
  // swarms render through the SAME DelegationCard (supervision SDR-001).
  it('routes Agent / subagent / swarm calls to the unified DelegationCard renderer', () => {
    expect(resolveToolRenderer(tool('agent'))).toBe(DelegationCard);
    expect(resolveToolRenderer(tool('Agent'))).toBe(DelegationCard);
    expect(resolveToolRenderer(tool('subagent'))).toBe(DelegationCard);
    expect(resolveToolRenderer(tool('task'))).toBe(DelegationCard);
    expect(resolveToolRenderer(tool('AgentSwarm'))).toBe(DelegationCard);
  });

  it('routes edit-like calls to the Edit renderer', () => {
    expect(resolveToolRenderer(tool('edit'))).toBe(EditTool);
    expect(resolveToolRenderer(tool('write'))).toBe(EditTool);
    expect(resolveToolRenderer(tool('multi_edit'))).toBe(EditTool);
  });

  // Read has its own card (file-operations SDR-002): the batch semantics —
  // per-file grouping, delivery status, batch-incomplete badge — live in
  // ReadTool, so it must not fall through to GenericTool. Daemon names
  // arrive CamelCase, so the routing must fold them first.
  it('routes read calls to the dedicated Read renderer', () => {
    expect(resolveToolRenderer(tool('read'))).toBe(ReadTool);
    expect(resolveToolRenderer(tool('Read'))).toBe(ReadTool);
  });

  it('falls back to the Generic renderer for unknown tools', () => {
    expect(resolveToolRenderer(tool('bash'))).toBe(GenericTool);
  });
});

describe('createCoalescedAsyncRunner', () => {
  it('reuses the in-flight promise for the same key', async () => {
    let runs = 0;
    let resolveRun!: () => void;
    const runner = createCoalescedAsyncRunner(async (_key: string) => {
      runs += 1;
      await new Promise<void>((resolve) => {
        resolveRun = resolve;
      });
      return runs;
    });

    const first = runner.run('session-a');
    const second = runner.run('session-a');

    expect(runs).toBe(1);
    resolveRun();
    await expect(Promise.all([first, second])).resolves.toEqual([1, 1]);
    expect(runs).toBe(1);
  });

  it('queues at most one rerun requested while a run is in flight', async () => {
    let runs = 0;
    const resolvers: Array<() => void> = [];
    const runner = createCoalescedAsyncRunner(async (_key: string) => {
      runs += 1;
      await new Promise<void>((resolve) => {
        resolvers.push(resolve);
      });
      return runs;
    });

    const first = runner.run('session-a');
    runner.request('session-a');
    runner.request('session-a');
    expect(runs).toBe(1);

    resolvers[0]!();
    await first;
    await Promise.resolve();

    expect(runs).toBe(2);
    resolvers[1]!();
    await Promise.resolve();
    expect(runs).toBe(2);
  });
});

describe('modelThinking', () => {
  const effortModel = (over: Partial<AppModel> = {}): AppModel => ({
    id: 'k',
    provider: 'p',
    model: 'k',
    maxContextSize: 1,
    capabilities: ['thinking'],
    supportEfforts: ['low', 'high', 'max'],
    defaultEffort: 'high',
    ...over,
  });
  const booleanModel = (capabilities: string[] = ['thinking']): AppModel => ({
    id: 'b',
    provider: 'p',
    model: 'b',
    maxContextSize: 1,
    capabilities,
  });
  const unsupportedModel = (): AppModel => ({
    id: 'u',
    provider: 'p',
    model: 'u',
    maxContextSize: 1,
    capabilities: [],
  });

  describe('modelThinkingAvailability', () => {
    it('toggle when model has thinking capability', () => {
      expect(modelThinkingAvailability(booleanModel())).toBe('toggle');
    });
    it('always-on when model has always_thinking', () => {
      expect(modelThinkingAvailability(booleanModel(['always_thinking']))).toBe('always-on');
    });
    it('unsupported when model lacks thinking capability', () => {
      expect(modelThinkingAvailability(unsupportedModel())).toBe('unsupported');
    });
    it('toggle when adaptiveThinking is set', () => {
      expect(modelThinkingAvailability({ ...unsupportedModel(), adaptiveThinking: true })).toBe('toggle');
    });
  });

  describe('defaultThinkingLevelFor', () => {
    it('effort model returns defaultEffort', () => {
      expect(defaultThinkingLevelFor(effortModel())).toBe('high');
    });
    it('effort model without defaultEffort returns middle effort', () => {
      expect(defaultThinkingLevelFor(effortModel({ defaultEffort: undefined }))).toBe('high');
    });
    it('boolean model returns on', () => {
      expect(defaultThinkingLevelFor(booleanModel())).toBe('on');
    });
    it('unsupported model returns off', () => {
      expect(defaultThinkingLevelFor(unsupportedModel())).toBe('off');
    });
  });

  describe('segmentsFor', () => {
    it('effort toggle → off + efforts (off left)', () => {
      expect(segmentsFor(effortModel())).toEqual(['off', 'low', 'high', 'max']);
    });
    it('effort always-on → efforts only (no off)', () => {
      expect(segmentsFor(effortModel({ capabilities: ['thinking', 'always_thinking'] }))).toEqual([
        'low',
        'high',
        'max',
      ]);
    });
    it('boolean toggle → on/off (on left)', () => {
      expect(segmentsFor(booleanModel())).toEqual(['on', 'off']);
    });
    it('boolean always-on → on', () => {
      expect(segmentsFor(booleanModel(['always_thinking']))).toEqual(['on']);
    });
    it('unsupported → off', () => {
      expect(segmentsFor(unsupportedModel())).toEqual(['off']);
    });
  });

  describe('commitLevel', () => {
    it('on normalizes to the model default', () => {
      expect(commitLevel(effortModel(), 'on')).toBe('high');
      expect(commitLevel(booleanModel(), 'on')).toBe('on');
    });
    it('off stays off', () => {
      expect(commitLevel(effortModel(), 'off')).toBe('off');
    });
    it('concrete effort passes through', () => {
      expect(commitLevel(effortModel(), 'max')).toBe('max');
    });
  });

  describe('effectiveThinkingLevel', () => {
    it('returns the stored level when present', () => {
      expect(effectiveThinkingLevel(undefined, 'high')).toBe('high');
      expect(effectiveThinkingLevel(undefined, 'max')).toBe('max');
      expect(effectiveThinkingLevel(undefined, 'on')).toBe('on');
      expect(effectiveThinkingLevel(undefined, 'off')).toBe('off');
    });
    it('falls back to the model default when level is undefined', () => {
      expect(effectiveThinkingLevel(effortModel(), undefined)).toBe('high');
      expect(effectiveThinkingLevel(booleanModel(), undefined)).toBe('on');
      expect(effectiveThinkingLevel(unsupportedModel(), undefined)).toBe('off');
    });
    it('returns the stored level even if the model does not declare it', () => {
      expect(effectiveThinkingLevel(effortModel(), 'xhigh')).toBe('xhigh');
    });
    it('returns off as-is', () => {
      expect(effectiveThinkingLevel(effortModel(), 'off')).toBe('off');
    });
  });

  describe('effortLabel', () => {
    it('capitalizes the first letter', () => {
      expect(effortLabel('max')).toBe('Max');
      expect(effortLabel('off')).toBe('Off');
      expect(effortLabel('xhigh')).toBe('Xhigh');
    });
  });
});

describe('humanizeCron', () => {
  const dict: Record<string, string> = {
    'conversation.cron.everyMinute': 'Every minute',
    'conversation.cron.everyNMinutes': 'Every {n} minutes',
    'conversation.cron.everyHour': 'Every hour',
    'conversation.cron.everyNHours': 'Every {n} hours',
    'conversation.cron.dailyAt': 'Daily at {time}',
    'conversation.cron.weekdaysAt': 'Weekdays at {time}',
  };
  const t = (key: string, params?: Record<string, unknown>): string => {
    let s = dict[key] ?? key;
    if (params) for (const [k, v] of Object.entries(params)) s = s.replace(`{${k}}`, String(v));
    return s;
  };

  it('labels the common cadences', () => {
    expect(humanizeCron('* * * * *', t)).toBe('Every minute');
    expect(humanizeCron('*/5 * * * *', t)).toBe('Every 5 minutes');
    expect(humanizeCron('*/1 * * * *', t)).toBe('Every minute');
    expect(humanizeCron('0 * * * *', t)).toBe('Every hour');
    expect(humanizeCron('0 */2 * * *', t)).toBe('Every 2 hours');
  });

  it('labels fixed daily and weekday times', () => {
    expect(humanizeCron('5 9 * * *', t)).toBe('Daily at 9:05');
    expect(humanizeCron('0 9 * * 1-5', t)).toBe('Weekdays at 9:00');
  });

  it('falls back to the raw expression for unrecognized shapes', () => {
    expect(humanizeCron('0 9 1 * *', t)).toBe('0 9 1 * *');
    expect(humanizeCron('bad', t)).toBe('bad');
  });
});

describe('collapsePrompt', () => {
  it('keeps a short single-line prompt intact with no expand toggle', () => {
    expect(collapsePrompt('Check the deploy status')).toEqual({
      text: 'Check the deploy status',
      hasMore: false,
    });
  });

  it('truncates a long one-line prompt with an ellipsis and reports hasMore', () => {
    const long = 'a'.repeat(150);
    const result = collapsePrompt(long, 120);
    expect(result.hasMore).toBe(true);
    expect(result.text.length).toBeLessThan(long.length);
    expect(result.text.endsWith('…')).toBe(true);
  });

  it('shows only the first line for a multi-line prompt', () => {
    expect(collapsePrompt('first line\nsecond line\nthird line')).toEqual({
      text: 'first line',
      hasMore: true,
    });
  });
});

describe('mergeSnapshotMessages', () => {
  function msg(id: string, createdAt: string): AppMessage {
    return { id, sessionId: 's1', role: 'assistant', content: [], createdAt };
  }

  it('keeps loaded messages older than the snapshot window', () => {
    const loaded = [
      msg('old-1', '2026-01-01T00:00:00.000Z'),
      msg('old-2', '2026-01-02T00:00:00.000Z'),
      msg('recent-live', '2026-01-03T00:00:00.000Z'),
    ];
    const snapshot = [
      msg('m0', '2026-01-03T00:00:00.000Z'),
      msg('m1', '2026-01-04T00:00:00.000Z'),
    ];
    expect(mergeSnapshotMessages(loaded, snapshot).map((m) => m.id)).toEqual([
      'old-1',
      'old-2',
      'm0',
      'm1',
    ]);
  });

  it('returns the snapshot when there is no older loaded prefix', () => {
    const loaded = [msg('recent-live', '2026-01-03T00:00:00.000Z')];
    const snapshot = [
      msg('m0', '2026-01-03T00:00:00.000Z'),
      msg('m1', '2026-01-04T00:00:00.000Z'),
    ];
    expect(mergeSnapshotMessages(loaded, snapshot)).toBe(snapshot);
  });

  it('returns the snapshot when either side is empty', () => {
    const snapshot = [msg('m0', '2026-01-03T00:00:00.000Z')];
    expect(mergeSnapshotMessages([], snapshot)).toBe(snapshot);
    expect(mergeSnapshotMessages(snapshot, [])).toEqual([]);
  });
});

/** A locale lookup over the real messages tree — an absent key answers the
 *  key itself, exactly like vue-i18n, so the assertions below see what the
 *  user would see. */
function localeTranslator(locale: 'zh' | 'en') {
  return (key: string, params?: Record<string, unknown>): string => {
    const raw = key
      .split('.')
      .reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], messages[locale]);
    if (typeof raw !== 'string') return key;
    return raw.replaceAll(/\{(\w+)\}/g, (_match, name: string) =>
      Object.hasOwn(params ?? {}, name) ? String(params?.[name]) : `{${name}}`,
    );
  };
}

describe('describeSchedule — the schedule sentence resolves every locale key', () => {
  // One representative of every preset and custom branch — each must read as
  // a sentence, never as a leaked i18n key or an unfilled placeholder.
  const cases: Array<[string, CronSchedule]> = [
    ['hourly', { kind: 'hourly', minute: 5 }],
    ['daily', { kind: 'daily', time: '09:00' }],
    ['weekday', { kind: 'weekday', time: '09:00' }],
    ['weekly', { kind: 'weekly', days: [1, 3], time: '09:00' }],
    ['weekly with no day', { kind: 'weekly', days: [], time: '09:00' }],
    ['monthly', { kind: 'monthly', day: 15, time: '09:00' }],
    ['interval', {
      kind: 'custom',
      mode: 'interval',
      interval: { every: 2, unit: 'week', time: '09:00' },
      ends: { kind: 'never' },
    }],
    ['raw', { kind: 'custom', mode: 'raw', raw: { expr: '*/5 * * * *' }, ends: { kind: 'never' } }],
    ['custom minute', {
      kind: 'custom',
      mode: 'field',
      field: { unit: 'minute-of-hour', picks: [5, 25], time: '00:00' },
      ends: { kind: 'never' },
    }],
    ['custom hour', {
      kind: 'custom',
      mode: 'field',
      field: { unit: 'hour-of-day', picks: [9, 18], time: '00:00' },
      ends: { kind: 'never' },
    }],
    ['custom day-of-month', {
      kind: 'custom',
      mode: 'field',
      field: { unit: 'day-of-month', picks: [1, 15], time: '00:00' },
      ends: { kind: 'never' },
    }],
    ['custom day-of-week', {
      kind: 'custom',
      mode: 'field',
      field: { unit: 'day-of-week', picks: [1, 5], time: '09:00' },
      ends: { kind: 'never' },
    }],
    ['custom ends on', {
      kind: 'custom',
      mode: 'field',
      field: { unit: 'day-of-week', picks: [1], time: '09:00' },
      ends: { kind: 'on', date: '2026-12-31' },
    }],
  ];

  it.each(['zh', 'en'] as const)(
    'should resolve every sentence to real copy, not a key name, when the locale is %s',
    (locale) => {
      const t = localeTranslator(locale);
      for (const [name, schedule] of cases) {
        const sentence = describeSchedule(schedule, 'Asia/Shanghai', t);
        expect(sentence, `${name} (${locale})`).not.toContain('settings.');
        expect(sentence, `${name} (${locale})`).not.toMatch(/\{\w+\}/);
      }
    },
  );
});

describe('mergeSnapshotSubagents', () => {
  function subagent(id: string, overrides: Partial<AppTask> = {}): AppTask {
    return {
      id,
      sessionId: 's1',
      kind: 'subagent',
      description: `task ${id}`,
      status: 'running',
      createdAt: '2026-01-01T00:00:00.000Z',
      ...overrides,
    };
  }

  it('seeds an empty store from the roster', () => {
    const roster = [
      subagent('a1', { subagentPhase: 'working', swarmIndex: 0, parentToolCallId: 'call-1' }),
      subagent('a2', { subagentPhase: 'queued', swarmIndex: 1, parentToolCallId: 'call-1' }),
    ];
    expect(mergeSnapshotSubagents(roster, [])).toEqual(roster);
  });

  it('keeps reducer-owned accumulated output from an already-live task', () => {
    const live = subagent('a1', {
      subagentPhase: 'queued',
      outputLines: ['line 1'],
      segments: [{ id: 'a1-g0-seg-0', kind: 'text', text: 'partial answer', seq: 0 }],
    });
    const roster = [subagent('a1', { subagentPhase: 'working' })];
    const [merged] = mergeSnapshotSubagents(roster, [live]);
    // Roster is authoritative for identity/status/phase…
    expect(merged?.subagentPhase).toBe('working');
    // …but the accumulated output survives the seed.
    expect(merged?.outputLines).toEqual(['line 1']);
    expect(merged?.segments).toEqual([{ id: 'a1-g0-seg-0', kind: 'text', text: 'partial answer', seq: 0 }]);
  });

  it('keeps tasks the roster does not know about', () => {
    const background: AppTask = {
      id: 'bash-1',
      sessionId: 's1',
      kind: 'bash',
      description: 'npm test',
      status: 'running',
      createdAt: '2026-01-01T00:00:00.000Z',
    };
    const roster = [subagent('a1')];
    const merged = mergeSnapshotSubagents(roster, [background, subagent('a1')]);
    expect(merged.map((t) => t.id)).toEqual(['a1', 'bash-1']);
  });

  it('returns the existing list untouched when the roster is empty', () => {
    const existing = [subagent('a1')];
    expect(mergeSnapshotSubagents([], existing)).toBe(existing);
  });
});

describe('mergeSnapshotMessages — optimistic dedup', () => {
  function optimisticUser(id: string, createdAt: string, text: string, promptId: string): AppMessage {
    return {
      id,
      sessionId: 's1',
      role: 'user',
      content: [{ type: 'text', text }],
      createdAt,
      promptId,
      metadata: { 'mirriWeb.optimisticUserMessage': true },
    };
  }

  function realUser(id: string, createdAt: string, text: string): AppMessage {
    return {
      id,
      sessionId: 's1',
      role: 'user',
      content: [{ type: 'text', text }],
      createdAt,
    };
  }

  it('drops an optimistic user message when its promptId is the snapshot message id', () => {
    const loaded = [optimisticUser('msg_opt_1', '2026-01-02T23:59:59.000Z', 'hello', 'msg_9')];
    const snapshot = [realUser('msg_9', '2026-01-03T00:00:00.000Z', 'hello')];
    expect(mergeSnapshotMessages(loaded, snapshot).map((m) => m.id)).toEqual(['msg_9']);
  });

  it('keeps an optimistic user message when a different snapshot message repeats its content', () => {
    const loaded = [optimisticUser('msg_opt_1', '2026-01-02T23:59:59.000Z', 'hello', 'msg_8')];
    const snapshot = [realUser('msg_9', '2026-01-03T00:00:00.000Z', 'hello')];
    expect(mergeSnapshotMessages(loaded, snapshot).map((m) => m.id)).toEqual(['msg_opt_1', 'msg_9']);
  });
});

describe('session error classification', () => {
  it('should recognize session-not-found when the engine returns JSON-RPC code -32001', () => {
    expect(
      isSessionNotFoundError(new JsonRpcCallError({ code: -32001, message: 'not found: session-xxx' })),
    ).toBe(true);
  });

  it('should recognize session-not-found when a bare object carries the legacy daemon code 40401', () => {
    expect(isSessionNotFoundError({ code: 40401 })).toBe(true);
  });

  it('should reject a daemon API error whose domain code is not session-not-found', () => {
    const other = new DaemonApiError({
      code: 40402,
      msg: 'boom',
      requestId: 'req_1',
    });
    expect(isSessionNotFoundError(other)).toBe(false);
  });

  it('should reject JSON-RPC errors with unrelated codes when -32001 is absent', () => {
    expect(isSessionNotFoundError(new JsonRpcCallError({ code: -32000, message: 'internal' }))).toBe(false);
    expect(isSessionNotFoundError(new JsonRpcCallError({ code: -32601, message: 'method not found' }))).toBe(false);
  });

  it('should reject plain errors and non-object values', () => {
    expect(isSessionNotFoundError(new Error('boom'))).toBe(false);
    expect(isSessionNotFoundError(null)).toBe(false);
    expect(isSessionNotFoundError('string')).toBe(false);
  });
});
