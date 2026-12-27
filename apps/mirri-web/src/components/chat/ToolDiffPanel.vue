<!-- apps/mirri-web/src/components/chat/ToolDiffPanel.vue -->
<!-- Right-side detail panel previewing an Edit/Write tool call's change. Opened
     by clicking the tool card; shows the synthesized line diff when it
     accurately represents the operation, otherwise the raw tool output.

     A failed call arrives here with no diff (`toolDiffTargetFrom` nulls `lines`
     on error), so this panel is the MAIN conversation's only sight of the
     failure. 版本冲突 results are the exception: the raw English error line is
     replaced by the same structured ConflictBlock the Edit card renders inline
     (SDR-003 — the human-readable form has to hold on this path too, not just
     in the side chat where cards expand in place). -->
<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import type { ToolDiffTarget } from '../../types';
import { parseRevisionMismatch } from '../../lib/fileIoMeta';
import ConflictBlock from './tool-calls/ConflictBlock.vue';
import DiffLines from './DiffLines.vue';
import PanelHeader from '../ui/PanelHeader.vue';

const props = defineProps<{ target: ToolDiffTarget }>();

const emit = defineEmits<{
  close: [];
}>();

const { t } = useI18n();

/** 版本冲突 (决策摘要 5 / SDR-003). The panel does not know the tool name, and
    does not need it: the two conflict shapes differ only in whether a current
    revision exists, which the parser already answers. A null here (any other
    failure, drifted wording, non-hex payload) keeps the verbatim output lines —
    for every failure but the CAS family the message IS the information. */
const conflict = computed(() => {
  const lines = props.target.output;
  if (!lines || lines.length === 0) return null;
  return parseRevisionMismatch(lines.join('\n'));
});
</script>

<template>
  <div class="tdp">
    <PanelHeader
      :title="target.title"
      :subtitle="target.path"
      :close-label="t('thinking.close')"
      @close="emit('close')"
    />
    <div class="tdp-body">
      <DiffLines v-if="target.lines && target.lines.length > 0" :lines="target.lines" />
      <!-- 版本冲突: the structured block replaces the raw lines, but keeps the
           body's padding so the panel reads the same either way. -->
      <div v-else-if="conflict" class="tdp-output tdp-conflict">
        <ConflictBlock :expected="conflict.expected" :current="conflict.current" />
      </div>
      <div v-else-if="target.output && target.output.length > 0" class="tdp-output">
        <div v-for="(line, i) in target.output" :key="i">{{ line }}</div>
      </div>
      <div v-else class="tdp-empty">{{ t('diff.noDiff') }}</div>
    </div>
  </div>
</template>

<style scoped>
.tdp {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--bg);
}
.tdp-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  font-family: var(--mono);
}
.tdp-output {
  padding: 8px 12px;
  color: var(--dim);
  font-size: var(--text-base);
  line-height: 1.7;
  white-space: pre-wrap;
  word-break: break-word;
}
/* 版本冲突: the block brings its own typography, so the body's mono/`pre-wrap`
   defaults must not leak onto it — the conflict reads as prose plus two chips,
   not as error output. */
.tdp-conflict {
  white-space: normal;
  word-break: normal;
}
.tdp-empty {
  padding: 32px 20px;
  color: var(--muted, #9098a0);
  font-size: var(--ui-font-size);
  text-align: center;
}
</style>
