<!-- apps/mirri-web/src/components/chat/tool-calls/EditTool.vue -->
<script setup lang="ts">
import { computed, inject, ref, type Ref } from 'vue';
import { useI18n } from 'vue-i18n';
import type { DiffViewLine, FilePreviewRequest, ToolCall, ToolMedia } from '../../../types';
import { diffStats } from '../../../lib/diffLines';
import { buildEditDiffLines, parseArg } from '../../../lib/toolDiff';
import { parseRevisionMismatch, splitFileIoMeta } from '../../../lib/fileIoMeta';
import { normalizeToolName, toolChip, toolGlyph, toolLabel, toolSummary } from '../../../lib/toolMeta';
import { formatDuration } from '../../chatTurnRendering';
import ToolRow from '../ToolRow.vue';
import ConflictBlock from './ConflictBlock.vue';

const props = withDefaults(
  defineProps<{
    tool: ToolCall;
    mobile?: boolean;
    stackPosition?: 'single' | 'first' | 'middle' | 'last';
    toolDiffPanel?: boolean;
  }>(),
  { mobile: false, stackPosition: 'single', toolDiffPanel: false },
);

// US3.8 (ADR-7): live elapsed while running with a server anchor — the
// frozen `timing` (server duration or flush freeze) wins once settled.
const tick = inject<Readonly<Ref<number>> | null>('runningToolTick', null);
const liveTime = computed(() =>
  tick?.value !== undefined && props.tool.status === 'running' && props.tool.startedAtMs !== undefined
    ? formatDuration(Math.max(0, tick.value - props.tool.startedAtMs))
    : undefined,
);

const emit = defineEmits<{
  openMedia: [media: ToolMedia];
  openFile: [target: FilePreviewRequest];
  openToolDiff: [tool: ToolCall];
}>();

const { t } = useI18n();

const status = computed<'running' | 'ok' | 'error'>(() => props.tool.status as 'running' | 'ok' | 'error');
const label = computed(() => toolLabel(props.tool.name));
const glyph = computed(() => toolGlyph(props.tool.name));
const summary = computed(() => toolSummary(props.tool.name, props.tool.arg));
const summaryFull = computed(() => toolSummary(props.tool.name, props.tool.arg, true));

const editDiff = computed<DiffViewLine[] | null>(() => buildEditDiffLines(props.tool));

/** Count the content lines of an `all` hunk's old/new text. A single trailing
    newline is not a content line — same rule the diff layer applies to a
    diffable hunk's old/new sides. */
function argLineCount(text: string): number {
  if (text === '') return 0;
  const lines = text.split('\n');
  if (lines.at(-1) === '') lines.pop();
  return lines.length;
}

const chip = computed(() => {
  // Write has no diff to count (buildEditDiffLines returns null for every
  // write: the client cannot tell a create from an overwrite), so its chip is
  // the argument content's line count (决策摘要 4) — the same parameter-side
  // count lib/toolMeta owns, not a second implementation here.
  if (normalizeToolName(props.tool.name) === 'write') {
    return toolChip({ name: props.tool.name, arg: props.tool.arg, status: props.tool.status });
  }
  const diff = editDiff.value;
  if (!diff || props.tool.status === 'error') return '';
  let { added, removed } = diffStats(diff);
  // An `all: true` hunk renders as a marker row only, so diffStats never sees
  // its lines — count the arg-side old/new line totals instead (spec 决策摘要
  // 3: `all` hunk 按 old/new 文本行数各计一次). Counted straight from the
  // parsed `changes[]`: the diff being non-null means the batch is well-formed,
  // and a diff built from the legacy keys implies no `changes` to sum here.
  const d = parseArg(props.tool.arg);
  if (d && Array.isArray(d.changes)) {
    for (const change of d.changes) {
      if (!change || typeof change !== 'object' || Array.isArray(change)) continue;
      const c = change as Record<string, unknown>;
      if (c.all !== true) continue;
      if (typeof c.old === 'string') removed += argLineCount(c.old);
      if (typeof c.new === 'string') added += argLineCount(c.new);
    }
  }
  return added || removed ? `+${added} −${removed}` : '';
});

const hasOutput = computed(() => !!props.tool.output && props.tool.output.length > 0);
const open = ref(false);
const canExpand = computed(() => hasOutput.value && !props.toolDiffPanel);

// 版本冲突 (spec 决策摘要 5 / SDR-003). A failed edit/write whose result starts
// with `revision_mismatch:` did not fail because of the hunks — the file moved
// under the model. Rendering that as a raw English error line makes the user
// decode a hex diff; this projects it into a reason sentence plus an
// expected/current comparison. The parser returning null (drifted wording,
// non-hex payload) keeps the plain error body: a half-parsed card would state a
// comparison the engine never made. No retry control — retrying is the
// model's move, so the card only states the fact (SDR-003).
//
// The block itself is shared with ToolDiffPanel's error branch, which is where
// the MAIN conversation reads a conflict (its cards open the panel instead of
// expanding inline) — one component, so the two paths cannot drift.
const conflict = computed(() => {
  if (props.tool.status !== 'error') return null;
  return parseRevisionMismatch((props.tool.output ?? []).join('\n'));
});

// 预演（未写盘）(spec 决策摘要 3): a dry-run edit validated the hunks without
// writing — the badge says so up front. Read from the ARG (not the result) so
// a running or failed call never wears it; the pre-write revision is
// deliberately not shown anywhere on the card (it would read as the
// post-write version).
const dryRun = computed(
  () =>
    normalizeToolName(props.tool.name) === 'edit' &&
    props.tool.status === 'ok' &&
    parseArg(props.tool.arg)?.dry_run === true,
);

// Write 操作种类 (spec 决策摘要 4): the row states which of 追加 / 覆盖 the call
// was. It cannot live in `toolSummary` — the overwrite rules need the argument
// AND the result, while the summary is parameter-only by contract (决策摘要 6,
// also the boundary swarmCardRows / agentEventProjector rely on).
//
// Order matters: append is the explicit statement of what the call does and
// wins over the revision inference below. A revision (other than "any", the
// documented CAS opt-out) proves the model expected an existing file, so the
// call is an overwrite. Failing that, the missing-file conflict proves the
// same thing from the result side — the one case where the argument alone is
// not enough. Everything else is a blind write: the front end genuinely cannot
// tell whether the target existed, and 决策摘要 4 only promises a label「能判定时」
// — a 「写入」 badge would merely repeat the row's own label, so it stays empty.
const writeOp = computed(() => {
  if (normalizeToolName(props.tool.name) !== 'write') return '';
  const d = parseArg(props.tool.arg);
  if (d?.mode === 'append') return t('tools.write.op.append');
  const revision = typeof d?.revision === 'string' ? d.revision : undefined;
  if (revision !== undefined && revision !== 'any') return t('tools.write.op.overwrite');
  if (props.tool.status === 'error' && conflict.value?.current === null) {
    return t('tools.write.op.overwrite');
  }
  return '';
});

// Expanded body. The engine appends a compact-JSON machine footer to every
// file-IO result, and it is data for the card's projections — never body text
// (spec 用户可感知的变化: 机器可读的版本号数据块不再原样出现在展开区). The split
// runs only on a settled SUCCESS: a running call is still streaming (SDR-001
//「时机」), and an error's text is the engine's own message — a block-shaped
// line inside it is the message, so it stays verbatim (the same conservative
// rule useDetailPanel applies on its error branch).
//
// The revision redaction is what keeps a dry-run honest: its body quotes the
// PRE-write revision inline (“… ; revision is {hex}”), which the footer strip
// does not reach, and showing it would read as the version actually written
// (决策摘要 3: 不显示 revision). Being on the shared path, no future body line
// can reintroduce the leak the footer strip just removed.
const bodyLines = computed<string[]>(() => {
  const lines = props.tool.output ?? [];
  if (props.tool.status !== 'ok') return lines;
  const body = splitFileIoMeta(lines.join('\n')).body;
  return body
    ? body.split('\n').map((line) => line.replace(/; revision is [0-9a-f]+/, ''))
    : [];
});

// Write tool calls carry the full file content in tool.arg — when completed
// successfully, clicking the card opens a FilePreview instead of the diff
// panel, showing the written content directly.
const isWriteWithContent = computed(() => {
  if (normalizeToolName(props.tool.name) !== 'write') return false;
  if (props.tool.status === 'error') return false;
  const d = parseArg(props.tool.arg);
  return !!d && typeof d.path === 'string' && typeof d.content === 'string';
});

const writePreviewTarget = computed<FilePreviewRequest | null>(() => {
  if (!isWriteWithContent.value) return null;
  const d = parseArg(props.tool.arg);
  if (!d || typeof d.path !== 'string' || typeof d.content !== 'string') return null;
  return { path: d.path, content: d.content };
});

function toggle(): void {
  if (props.toolDiffPanel) {
    if (isWriteWithContent.value) {
      const target = writePreviewTarget.value;
      if (target) emit('openFile', target);
      return;
    }
    emit('openToolDiff', props.tool);
    return;
  }
  if (hasOutput.value) open.value = !open.value;
}
</script>

<template>
  <ToolRow
    :status="status"
    :icon="glyph"
    :name="label"
    :arg="!open ? summary : ''"
    :time="liveTime ?? tool.timing"
    :open="open"
    :expandable="canExpand || toolDiffPanel"
    :stacked="stackPosition !== 'single'"
    :stack-position="stackPosition"
    @toggle="toggle"
  >
    <template #trailing>
      <span v-if="writeOp" class="op-badge">{{ writeOp }}</span>
      <span v-if="dryRun" class="dry-run-badge">{{ t('tools.edit.dryRun') }}</span>
      <span v-if="chip" class="chip">{{ chip }}</span>
    </template>
    <div v-if="summaryFull" class="bb-summary">{{ summaryFull }}</div>
    <div class="bb-code">
      <div v-if="!hasOutput" class="bb-empty">Waiting for output…</div>
      <ConflictBlock
        v-else-if="conflict"
        :expected="conflict.expected"
        :current="conflict.current"
      />
      <template v-else>
        <div v-for="(line, i) in bodyLines" :key="i">{{ line }}</div>
      </template>
    </div>
  </ToolRow>
</template>

<style scoped>
.chip {
  color: var(--color-text-muted);
  font-size: var(--text-xs);
  flex: none;
}
/* 预演（未写盘）: the quiet stamp next to the chip — the model previewed the
   edit without writing, so the row must not read as an applied change. */
.dry-run-badge {
  color: var(--color-text-faint);
  font-size: var(--text-xs);
  flex: none;
  white-space: nowrap;
}
/* Write 操作种类 (决策摘要 4): same quiet stamp weight as the chip — the
   operation kind qualifies the path, it is not a state change of its own. */
.op-badge {
  color: var(--color-text-faint);
  font-size: var(--text-xs);
  flex: none;
  white-space: nowrap;
}
.bb-summary {
  color: var(--color-text);
  border-bottom: 1px dashed var(--color-line);
  padding-bottom: 6px;
  margin-bottom: 6px;
  word-break: break-all;
}
.bb-empty {
  color: var(--color-text-muted);
  font-style: italic;
}
.bb-code {
  margin-top: 10px;
  padding: 11px 13px;
  border: 1px solid var(--color-line);
  border-radius: var(--radius-md);
}
</style>
