<!-- MCP unified façade tool cards: GetDynamicTools, CallDynamicTool, select_tools, qualified mcp__ rows. -->
<script setup lang="ts">
import { computed, inject, ref, watch, type Ref } from 'vue';
import { useI18n } from 'vue-i18n';
import type { ToolCall } from '../../../types';
import {
  isMcpFacadeToolName,
  mcpToolCardKind,
  mcpToolRowChip,
  mcpToolRowSummary,
} from '../../../lib/mcpToolDisplay';
import { toolGlyph, toolLabel } from '../../../lib/toolMeta';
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

const { t } = useI18n();
const tick = inject<Readonly<Ref<number>> | null>('runningToolTick', null);

const kind = computed(() => mcpToolCardKind(props.tool.name));
const status = computed<'running' | 'ok' | 'error'>(() => props.tool.status as 'running' | 'ok' | 'error');
const hasOutput = computed(() => !!props.tool.output && props.tool.output.length > 0);
const canExpand = computed(() => hasOutput.value);
const open = ref(props.tool.defaultExpanded === true && canExpand.value);

const liveTime = computed(() =>
  tick?.value !== undefined && props.tool.status === 'running' && props.tool.startedAtMs !== undefined
    ? formatDuration(Math.max(0, tick.value - props.tool.startedAtMs))
    : undefined,
);

const label = computed(() => {
  const k = kind.value;
  if (k === 'discover') return t('tools.label.mcp_discover');
  if (k === 'invoke') return t('tools.label.mcp_invoke');
  if (k === 'select_tools') return t('tools.label.mcp_select');
  if (k === 'qualified') return t('tools.label.mcp_remote');
  return toolLabel(props.tool.name);
});

const glyph = computed(() => {
  const k = kind.value;
  if (k === 'discover' || k === 'select_tools') return toolGlyph('glob');
  if (k === 'invoke' || k === 'qualified') return toolGlyph('tool');
  return toolGlyph(props.tool.name);
});

const summary = computed(() => mcpToolRowSummary(props.tool.name, props.tool.arg, false));
const summaryFull = computed(() => mcpToolRowSummary(props.tool.name, props.tool.arg, true));
const chip = computed(() =>
  mcpToolRowChip(props.tool.name, props.tool.output, props.tool.status),
);

const hint = computed(() => {
  if (kind.value === 'qualified' && props.tool.status === 'error') {
    return t('tools.mcp.hintUseFacade');
  }
  return '';
});

function toggle(): void {
  if (canExpand.value) open.value = !open.value;
}

watch(
  () => [props.tool.defaultExpanded, props.tool.output?.length, props.tool.status] as const,
  () => {
    if (props.tool.defaultExpanded === true && canExpand.value) open.value = true;
  },
);

// Defensive: registry should not route non-MCP façade names here.
if (!isMcpFacadeToolName(props.tool.name)) {
  // no-op at runtime — keeps tree-shaking friendly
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
    :expandable="canExpand"
    :stacked="stackPosition !== 'single'"
    :stack-position="stackPosition"
    @toggle="toggle"
  >
    <template #trailing>
      <span v-if="chip" class="chip">{{ chip }}</span>
    </template>
    <div v-if="summaryFull" class="bb-summary">{{ summaryFull }}</div>
    <p v-if="hint" class="bb-hint">{{ hint }}</p>
    <div class="bb-code">
      <div v-if="!hasOutput" class="bb-empty">{{ t('tools.mcp.waiting') }}</div>
      <div v-for="(line, i) in tool.output ?? []" :key="i">{{ line }}</div>
    </div>
  </ToolRow>
</template>

<style scoped>
.bb-summary {
  color: var(--color-text);
  border-bottom: 1px dashed var(--color-line);
  padding-bottom: 6px;
  margin-bottom: 6px;
  word-break: break-all;
}
.bb-hint {
  color: var(--color-text-muted);
  font-size: var(--text-xs);
  margin: 0 0 8px;
}
.chip {
  color: var(--color-text-muted);
  font-size: var(--text-xs);
  flex: none;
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
  white-space: pre-wrap;
  word-break: break-word;
}
</style>