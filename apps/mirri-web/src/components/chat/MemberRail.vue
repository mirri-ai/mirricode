<!-- apps/mirri-web/src/components/chat/MemberRail.vue -->
<!-- Member selector strip of the agent surface (ADR-013 ⑥). One chip per
     member of the batch, horizontally scrollable so it never grows a vertical
     scroller. Controlled: it holds no selection state, `select` goes upward.

     N = 1 is the parent's call (`v-if="multi"` on AgentSurface): a single
     member needs no selector, so this component never makes that decision
     itself.

     Colors come from `assignMemberColors` over the whole batch, not
     `memberColorFor` — the per-member hash alone collides inside a small
     palette and two members of one batch would wear the same color.

     The status dot speaks `AppSubagentPhase` (eight values), not the surface's
     five-way `SurfacePhase`; the colors below reuse the shared dot vocabulary
     (StatusDot.vue / SurfaceTabs.vue) so the rail, the tab strip and the tool
     rows read the same state the same way. -->
<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import type { SwarmMember } from '../../composables/swarmGroups';
import { assignMemberColors } from '../../lib/memberColor';

const props = defineProps<{ members: SwarmMember[]; selectedId?: string }>();

/** Collision-free colors across the batch (memberColorFor ignores other
 *  members and can repeat); recomputed only when the member list changes. */
const colors = computed(() => assignMemberColors(props.members.map((m) => m.id)));
/** A member waiting on the user is the one action worth a direct jump: the
 *  chip routes straight to the approval instead of trading a click for a
 *  view switch (US5.4). */
const emit = defineEmits<{
  select: [memberId: string];
  focusApproval: [];
}>();

function onChip(member: SwarmMember): void {
  if (member.phase === 'awaiting') {
    emit('select', member.id);
    emit('focusApproval');
    return;
  }
  emit('select', member.id);
}
const { t } = useI18n();
</script>

<template>
  <div class="member-rail" role="tablist" :aria-label="t('surface.membersLabel')">
    <button
      v-for="member in members"
      :key="member.id"
      type="button"
      class="mchip"
      :class="{ 'is-on': member.id === selectedId }"
      role="tab"
      :aria-selected="member.id === selectedId"
      :data-member-id="member.id"
      @click="onChip(member)"
    >
      <span class="idcol" :style="{ background: colors.get(member.id) }" aria-hidden="true" />
      <span class="dot" :class="`dot--${member.phase}`" aria-hidden="true" />
      <span class="m-name">{{ member.name }}</span>
      <span v-if="member.model" class="m-model">{{ member.model }}</span>
      <span v-if="member.phase === 'awaiting'" class="m-badge">{{ t('surface.needsYou') }}</span>
      <span class="m-act">{{ member.text || member.summary || '' }}</span>
    </button>
  </div>
</template>

<style scoped>
.member-rail {
  flex: none;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 8px 14px;
  border-bottom: 1px solid var(--color-line);
  overflow-x: auto;
  overflow-y: hidden;
}
.mchip {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  min-width: min-content;
  max-width: 260px;
  padding: 5px 10px;
  border: 1px solid var(--color-line);
  border-radius: var(--radius-full);
  background: var(--color-bg);
  color: var(--color-text-muted);
  font: var(--text-sm) var(--font-ui);
  cursor: pointer;
  white-space: nowrap;
}
.mchip:hover:not(.is-on) {
  border-color: var(--color-line-strong);
  color: var(--color-text);
}
.mchip.is-on {
  color: var(--color-text);
  border-color: var(--color-line-strong);
}
.mchip:focus-visible {
  outline: none;
  box-shadow: var(--p-focus-ring);
}
.idcol {
  flex: none;
  width: 3px;
  height: 14px;
  border-radius: var(--radius-xs);
}
.m-model { font-size: var(--text-xs); color: var(--color-text-faint); }
.m-badge { font-size: 10px; padding: 0 5px; border-radius: var(--radius-xs); background: var(--color-warning-soft); color: var(--color-warning); }
.m-name {
  font-weight: var(--weight-medium);
}
.m-act {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  color: var(--color-text-faint);
  font-size: var(--text-xs);
}
/* Status dot — same base size and palette as SurfaceTabs.vue / StatusDot.vue.
   `aborted` is a terminal state but not a failure: neutral, never danger. */
.dot {
  flex: none;
  width: 6px;
  height: 6px;
  border-radius: var(--radius-full);
  background: var(--color-text-faint);
}
.dot--working {
  background: var(--color-accent);
  animation: dot-pulse 1.6s var(--ease-out) infinite;
}
.dot--awaiting,
.dot--suspended,
.dot--backoff {
  background: var(--color-warning);
}
.dot--completed {
  background: var(--color-success);
}
.dot--failed {
  background: var(--color-danger);
}
.dot--aborted {
  background: var(--color-text-faint);
}
@keyframes dot-pulse {
  0%,
  100% {
    opacity: 1;
  }
  50% {
    opacity: 0.35;
  }
}
@media (prefers-reduced-motion: reduce) {
  .dot {
    animation: none !important;
  }
}
</style>
