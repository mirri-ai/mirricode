<!-- apps/mirri-web/src/components/chat/tool-calls/ConflictBlock.vue -->
<!-- 版本冲突 (file-operations 决策摘要 5 / SDR-003): the structured rendering of
     a `revision_mismatch:` result — a plain-language reason plus the expected /
     current revision comparison, instead of the engine's raw English error line.

     Two hosts render this: the Edit card's inline expanded body (side chat) and
     ToolDiffPanel's error branch (the MAIN conversation path, where cards are
     mounted with `tool-diff-panel` and clicking opens the panel rather than
     expanding inline). It lives in one component so the two cannot drift — the
     panel does not know the tool name, so the variant is read purely from
     `current === null` (the missing-file shape), which is also all EditTool
     needs. No retry control: retrying is the model's move (SDR-003). -->
<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';

const props = defineProps<{
  /** The revision the call was issued against. */
  expected: string;
  /** The revision on disk at check time; null for the file-does-not-exist variant. */
  current: string | null;
}>();

const { t } = useI18n();

/** One revision of the comparison. The short form is what the block prints and
    the full value is what `title` carries (决策摘要 5: 短摘要取前 8 位、可复制
    完整值). */
interface ConflictSide {
  key: 'expected' | 'current';
  label: string;
  short: string;
  full: string;
}

/** The comparison rows. The missing-file variant has no current revision — the
    engine never compared one — so the rule "absent means no right-hand side"
    lives here instead of in an empty placeholder in the markup. */
const sides = computed<ConflictSide[]>(() => {
  const list: ConflictSide[] = [
    {
      key: 'expected',
      label: t('tools.conflict.expected'),
      short: props.expected.slice(0, 8),
      full: props.expected,
    },
  ];
  if (props.current !== null) {
    list.push({
      key: 'current',
      label: t('tools.conflict.current'),
      short: props.current.slice(0, 8),
      full: props.current,
    });
  }
  return list;
});

const reason = computed(() =>
  props.current === null ? t('tools.conflict.reasonMissing') : t('tools.conflict.reason'),
);
</script>

<template>
  <div class="conflict">
    <div class="conflict-title">{{ t('tools.conflict.title') }}</div>
    <div class="conflict-reason">{{ reason }}</div>
    <div class="conflict-revs">
      <div v-for="side in sides" :key="side.key" class="conflict-side" :class="side.key">
        <span class="conflict-label">{{ side.label }}</span>
        <code class="conflict-rev" :title="side.full">{{ side.short }}</code>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* Typography carries the structure — a danger-toned headline, a plain reason
   sentence, then the two revisions side by side in monospace. No extra frame:
   each host already owns its panel border, and a second one would read as an
   alarm the conflict does not warrant (it is a concurrency signal, not a user
   mistake — SDR-003 risk note). */
.conflict {
  font-family: var(--font-ui);
  white-space: normal;
}
.conflict-title {
  color: var(--color-danger);
  font-weight: var(--weight-medium);
}
.conflict-reason {
  color: var(--color-text-muted);
  font-size: var(--text-sm);
  margin-top: 2px;
}
.conflict-revs {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 16px;
  margin-top: 8px;
  font-family: var(--font-mono);
  font-size: var(--text-xs);
}
.conflict-side {
  display: inline-flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
}
.conflict-label {
  color: var(--color-text-faint);
}
/* The short form is a summary, not the value: `title` carries the full
   revision, and the help cursor advertises that it is there (决策摘要 5
   可复制完整值). */
.conflict-rev {
  color: var(--color-text);
  background: var(--color-surface);
  border: 1px solid var(--color-line);
  border-radius: var(--radius-sm);
  padding: 0 5px;
  cursor: help;
}
/* The expected side is what the model aimed at; the current side is what it
   hit. The distinction lives in the labels, not in color — neither side is
   "wrong". */
.conflict-side.current .conflict-rev {
  color: var(--color-text-muted);
  border-style: dashed;
}
</style>
