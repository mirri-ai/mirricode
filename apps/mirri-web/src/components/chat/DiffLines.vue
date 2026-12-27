<!-- apps/mirri-web/src/components/chat/DiffLines.vue -->
<!-- Pure line-by-line diff renderer. Shared by the ~/diff panel (DiffView) and
     inline tool-call edit previews (ToolCall). Owns only the rows + their
     styling; the parent controls the surrounding height / scroll.

     A `type: 'hunk'` row is dual-meaning and discriminated by exact text: a
     real unified-diff header renders verbatim, while the edit card's marker
     rows (lib/toolDiff.ts) render as a bare divider bar (`__HUNK__`, between
     two hunks of a multi-hunk Edit) or a localized replace-all label
     (`__REPLACE_ALL__`, an `all: true` hunk with no line-level diff). -->
<script setup lang="ts">
import { useI18n } from 'vue-i18n';
import type { DiffViewLine } from '../../types';
import { HUNK_DIVIDER, REPLACE_ALL_MARKER } from '../../lib/toolDiff';

defineProps<{
  lines: DiffViewLine[];
}>();

const { t } = useI18n();

function oldGutter(line: DiffViewLine): string {
  return line.oldNo !== undefined ? String(line.oldNo) : '';
}
function newGutter(line: DiffViewLine): string {
  return line.newNo !== undefined ? String(line.newNo) : '';
}
function rowClass(line: DiffViewLine): string {
  if (line.type !== 'hunk') return `dl-${line.type}`;
  // Marker rows keep the hunk type (they own no line numbers) but get their
  // own row skin — never `dl-hunk` alone, which stays the real-header band.
  if (line.text === HUNK_DIVIDER) return 'dl-hunk hunk-divider';
  if (line.text === REPLACE_ALL_MARKER) return 'dl-hunk replace-all';
  return 'dl-hunk';
}
</script>

<template>
  <div class="diff-lines">
    <div v-for="(line, i) in lines" :key="i" class="dl" :class="rowClass(line)">
      <template v-if="line.type === 'hunk'">
        <span v-if="line.text === REPLACE_ALL_MARKER" class="replace-all-label">{{ t('tools.edit.replaceAll') }}</span>
        <!-- The __HUNK__ divider row is the seam itself: an empty row whose
             top border is the hairline — nothing inside to read. -->
        <span v-else-if="line.text !== HUNK_DIVIDER" class="hunk-text">{{ line.text }}</span>
      </template>
      <template v-else>
        <span class="dl-gutter old">{{ oldGutter(line) }}</span>
        <span class="dl-gutter new">{{ newGutter(line) }}</span>
        <span class="dl-sign">{{ line.type === 'add' ? '+' : line.type === 'del' ? '-' : ' ' }}</span>
        <span class="dl-text">{{ line.text }}</span>
      </template>
    </div>
  </div>
</template>

<style scoped>
.diff-lines {
  padding: 4px 0 12px;
  font-size: var(--ui-font-size);
  line-height: 1.5;
  -webkit-overflow-scrolling: touch;
  /* Grow to the longest line so every row can fill one uniform width — this
     keeps add/del backgrounds continuous across the whole horizontal scroll. */
  width: max-content;
  min-width: 100%;
}

.dl {
  display: flex;
  align-items: flex-start;
  min-height: 18px;
  white-space: pre;
  /* Fill the (uniform) width of .diff-lines so the add/del background paints
     end-to-end, even for a short line sitting next to a long one. */
  width: 100%;
}

.dl-gutter {
  flex: none;
  width: 40px;
  padding: 0 6px;
  text-align: right;
  color: var(--faint, #aeb4bc);
  background: var(--panel, #fafbfc);
  user-select: none;
  border-right: 1px solid var(--line2, #eef1f4);
  font-variant-numeric: tabular-nums;
}

.dl-gutter.new { border-right: 1px solid var(--line, #e7eaee); }

.dl-sign {
  flex: none;
  width: 16px;
  text-align: center;
  color: var(--muted);
  user-select: none;
}

.dl-text {
  /* Do not shrink: the container is sized to the longest line (see .diff-lines
     width: max-content), so the text keeps its full width and rows line up. */
  flex: none;
  padding-right: 14px;
  white-space: pre;
  color: var(--color-text);
}

/* Added / removed lines: a faint background plus a left accent bar mark the
   change, while the code TEXT keeps the normal ink colour. Washing the whole
   line in green/red competed with reading the code itself; the sign (+/-) and
   the accent carry the colour so the content stays legible. */
.dl-add {
  background: var(--color-success-soft);
  box-shadow: inset 2px 0 0 color-mix(in srgb, var(--color-success) 55%, transparent);
}
.dl-add .dl-sign {
  color: var(--color-success);
}

.dl-del {
  background: var(--color-danger-soft);
  box-shadow: inset 2px 0 0 color-mix(in srgb, var(--color-danger) 55%, transparent);
}
.dl-del .dl-sign {
  color: var(--color-danger);
}

/* Hunk header — muted band spanning the whole row. */
.dl-hunk {
  background: var(--panel2, #f3f5f8);
}
.dl-hunk .hunk-text {
  flex: 1;
  padding: 1px 12px;
  color: var(--muted, #8b929b);
  font-style: normal;
}

/* Multi-hunk Edit divider (`__HUNK__`): a bare hairline seam between two
   independently diffed hunks — no text, nothing to read. */
.dl-hunk.hunk-divider {
  min-height: 7px;
  background: transparent;
  border-top: 1px solid var(--line2, #eef1f4);
}

/* Replace-all label (`__REPLACE_ALL__`): an `all: true` hunk replaces every
   occurrence, so there is no line-level diff — this quiet chip stands in for
   the whole hunk rather than posing as a header band. */
.dl-hunk.replace-all {
  background: transparent;
  align-items: center;
  min-height: 24px;
}
.dl-hunk.replace-all .replace-all-label {
  margin: 1px 12px;
  padding: 0 7px;
  border: 1px solid var(--line, #e7eaee);
  border-radius: var(--radius-sm);
  color: var(--muted, #8b929b);
  font-size: var(--text-xs);
  line-height: 16px;
  white-space: nowrap;
}

@media (max-width: 640px) {
  .diff-lines {
    overflow-x: auto;
    font-size: var(--ui-font-size);
  }
}
</style>
