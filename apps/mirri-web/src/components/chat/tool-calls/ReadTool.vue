<!-- apps/mirri-web/src/components/chat/tool-calls/ReadTool.vue -->
<!-- Dedicated card for the Read tool (file-operations SDR-002): a read call
     is a batch — several files sharing one byte budget, partially
     deliverable. The card answers three questions at a glance: which files
     were read, was each delivered whole, and did the batch finish. Structure
     comes from the engine's machine footer (splitFileIoMeta, parsed only on
     a terminal result, SDR-001「时机」); with no footer the card degrades to
     the generic raw-lines view, and a running call is never parsed. -->
<script setup lang="ts">
import { computed, inject, ref, watch, type Ref } from 'vue';
import { useI18n } from 'vue-i18n';
import type { FilePreviewRequest, ToolCall, ToolMedia } from '../../../types';
import type { ReadMetaItem } from '../../../lib/fileIoMeta';
import { splitFileIoMeta } from '../../../lib/fileIoMeta';
import { parseArg } from '../../../lib/toolDiff';
import { toolChip, toolGlyph, toolLabel, toolPayload, toolSummary } from '../../../lib/toolMeta';
import { formatDuration } from '../../chatTurnRendering';
import ToolRow from '../ToolRow.vue';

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

// Interface parity with the other tool cards: the shell (ToolCall.vue) binds
// these handlers on every renderer. Read never fires them, but declaring
// them keeps the bindings from falling through onto the DOM.
defineEmits<{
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
const payload = computed(() => toolPayload(props.tool.arg));

const hasOutput = computed(() => !!props.tool.output && props.tool.output.length > 0);
const canExpand = computed(() => hasOutput.value);
const open = ref(props.tool.defaultExpanded === true && canExpand.value);

function toggle(): void {
  if (canExpand.value) open.value = !open.value;
}

watch(
  () => [props.tool.defaultExpanded, props.tool.output?.length, props.tool.status, props.tool.name] as const,
  () => {
    if (props.tool.defaultExpanded === true && canExpand.value) open.value = true;
  },
);

const chip = computed(() =>
  toolChip({
    name: props.tool.name,
    arg: props.tool.arg,
    output: props.tool.output,
    // ADR-7 / US3.8: a running call ticks in the chip slot; once settled,
    // tool.timing (the server duration) freezes it.
    timing: liveTime.value ?? props.tool.timing,
    status: props.tool.status,
  }),
);

// The footer is parsed only after the call settles (SDR-001「时机」): a
// running call is still streaming, so nothing is settled to group yet.
const parsed = computed(() => {
  if (props.tool.status === 'running') return null;
  const text = (props.tool.output ?? []).join('\n');
  if (!text) return null;
  const { body, readMeta } = splitFileIoMeta(text);
  return readMeta ? { body, readMeta } : null;
});

// 批次级未完 (spec 决策摘要 2): k = 参数文件数 − items 数. A legacy argument
// without a reads[] carries no parameter file count to subtract from, so
// the badge is omitted rather than guessed.
const batchBadge = computed(() => {
  const p = parsed.value;
  if (!p || p.readMeta.batchComplete) return '';
  const d = parseArg(props.tool.arg);
  const reads = d && Array.isArray(d.reads) ? d.reads : undefined;
  if (!reads) return '';
  const k = reads.length - p.readMeta.items.length;
  return k > 0 ? t('tools.read.batchIncomplete', { count: k }) : '';
});

// --- expanded body: per-file grouping --------------------------------------

/** One rendered body line: numbered lines keep their line-number column,
    bare lines (error text) render as-is. */
interface ReadBodyLine {
  no?: string;
  text: string;
}

interface ReadGroup {
  key: string;
  head: string;
  failed: boolean;
  lines: ReadBodyLine[];
}

// The engine writes each file as `--- {path} ---` followed by `{n}\t{content}`
// lines. A bare empty line is only ever a section separator or the body
// terminator (a real empty file line arrives as `{n}\t`), so they are dropped
// while collecting instead of rendering as noise.
const SECTION_HEADER = /^--- (.+) ---$/;
const NUMBERED_LINE = /^(\d+)\t(.*)$/;

function bodyLine(raw: string): ReadBodyLine {
  const m = NUMBERED_LINE.exec(raw);
  return m && m[1] !== undefined ? { no: m[1], text: m[2] ?? '' } : { text: raw };
}

/** Delivery status closes three ways (SDR-002): complete; incomplete with a
    continuation (还有更多); incomplete with none — the tail read was cut
    (未完整交付), and the continuation direction is model-facing, not shown. */
function statusText(item: ReadMetaItem): string {
  if (item.complete) return t('tools.read.complete');
  return item.nextFromLine !== null ? t('tools.read.partial') : t('tools.read.incomplete');
}

const groups = computed<{ preamble: ReadBodyLine[]; list: ReadGroup[] } | null>(() => {
  const p = parsed.value;
  if (!p) return null;

  const byPath = new Map(p.readMeta.items.map((it) => [it.path, it]));
  const sections: { path: string; lines: string[] }[] = [];
  const preamble: string[] = [];
  let current: { path: string; lines: string[] } | null = null;
  for (const raw of p.body.split('\n')) {
    const header = SECTION_HEADER.exec(raw);
    const path = header?.[1];
    if (path !== undefined) {
      current = { path, lines: [] };
      sections.push(current);
    } else if (raw !== '') {
      if (current) current.lines.push(raw);
      else preamble.push(raw);
    }
  }

  const seen = new Set<string>();
  const list: ReadGroup[] = [];
  for (const sec of sections) {
    seen.add(sec.path);
    const item = byPath.get(sec.path);
    const range = item ? ` · ${item.fromLine}-${item.toLine}/${item.totalLines} · ${statusText(item)}` : '';
    list.push(
      item
        ? { key: `ok:${sec.path}:${list.length}`, head: `${sec.path}${range}`, failed: false, lines: sec.lines.map(bodyLine) }
        : {
            // A section header with no items[] entry is a failed file: the
            // engine writes its error as the section body (SDR-002 批内失败
            // 文件) — rendered in the error color, never masking the
            // successful deliveries around it.
            key: `err:${sec.path}:${list.length}`,
            head: `${sec.path} · ${t('tools.read.failed')}`,
            failed: true,
            lines: sec.lines.map(bodyLine),
          },
    );
  }
  // A footer item whose section the engine's byte-truncation trimmed still
  // deserves its header — the footer attests the delivery even when the
  // body lines are gone.
  const appended = new Set<string>();
  for (const item of p.readMeta.items) {
    if (seen.has(item.path) || appended.has(item.path)) continue;
    appended.add(item.path);
    list.push({
      key: `meta:${item.path}:${list.length}`,
      head: `${item.path} · ${item.fromLine}-${item.toLine}/${item.totalLines} · ${statusText(item)}`,
      failed: false,
      lines: [],
    });
  }

  return { preamble: preamble.map(bodyLine), list };
});
</script>

<template>
  <ToolRow
    :status="status"
    :icon="glyph"
    :name="label"
    :arg="!open ? summary : ''"
    :tooltip="payload"
    :tooltip-max-width="640"
    :tooltip-lines="4"
    :tooltip-column="true"
    :time="liveTime ?? tool.timing"
    :open="open"
    :expandable="canExpand"
    :stacked="stackPosition !== 'single'"
    :stack-position="stackPosition"
    @toggle="toggle"
  >
    <template #trailing>
      <span v-if="batchBadge" class="batch-badge">{{ batchBadge }}</span>
      <span v-if="chip" class="chip">{{ chip }}</span>
    </template>
    <div v-if="summaryFull" class="bb-summary">{{ summaryFull }}</div>
    <div class="bb-code">
      <div v-if="!hasOutput" class="bb-empty">Waiting for output…</div>
      <template v-else-if="groups">
        <div v-for="(line, i) in groups.preamble" :key="`pre:${i}`" class="ln">
          <span v-if="line.no !== undefined" class="ln-no">{{ line.no }}</span>
          <span class="ln-text">{{ line.text }}</span>
        </div>
        <div v-for="g in groups.list" :key="g.key" class="file-group" :class="{ failed: g.failed }">
          <div class="group-head">{{ g.head }}</div>
          <div v-for="(line, i) in g.lines" :key="i" class="ln">
            <span v-if="line.no !== undefined" class="ln-no">{{ line.no }}</span>
            <span class="ln-text">{{ line.text }}</span>
          </div>
        </div>
      </template>
      <template v-else>
        <div v-for="(line, i) in tool.output ?? []" :key="i">{{ line }}</div>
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
/* 批次未完 (SDR-002): a warning-tone badge next to the chip — the batch is
   the unit the model is still working through, so it reads as "in motion",
   not "failed". */
.batch-badge {
  color: var(--color-warning);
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
.file-group {
  margin-top: 8px;
}
/* No preamble above it → the first group sits flush under the summary;
   with preamble lines the 8px stays, separating group from preamble. */
.file-group:first-child {
  margin-top: 0;
}
.group-head {
  color: var(--color-text-muted);
  font-size: var(--text-xs);
  padding-bottom: 4px;
  margin-bottom: 4px;
  border-bottom: 1px dashed var(--color-line);
  word-break: break-all;
}
/* 批内失败文件 (SDR-002): the failed group reads in the error color — the
   row status stays ok, so the color is the only failure signal. */
.file-group.failed .group-head,
.file-group.failed .ln {
  color: var(--color-danger);
}
.ln {
  display: flex;
  gap: 10px;
}
.ln-no {
  color: var(--color-text-faint);
  flex: none;
  min-width: 3ch;
  text-align: right;
  user-select: none;
}
.ln-text {
  min-width: 0;
  white-space: pre-wrap;
  word-break: break-word;
}
</style>
