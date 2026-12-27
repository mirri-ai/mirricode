<!-- apps/mirri-web/src/components/chat/SubagentDockPanel.vue -->
<!-- The dock's subagent list, grouped by delegation batch (ADR-015 ④ / US2.9):
     one head per batch — description, done/total, aggregate phase, expand
     switch — and its member rows underneath, carrying status, name, elapsed
     time, the activity summary and a stop entry while the member can be stopped.

     Controlled in the same sense as the app's other routing surfaces: the panel
     owns EXPAND state (pure local UI) and nothing else. Opening a batch or a
     member, and stopping a member, all leave through emits — the route, the
     open set and the task store stay where they already live.

     Scrolling is the dock's, not this component's: ChatDock's `.dock-work-panel`
     caps the height and `.dock-work-body` scrolls, so the panel must not nest a
     second scroll container (ADR-015 ④: 列表主体为唯一滚动容器). -->
<script setup lang="ts">
import { reactive } from 'vue';
import { useI18n } from 'vue-i18n';

import type { DockGroup, DockGroupMember } from '../../lib/subagentDockGroups';
import { isTerminalPhase } from '../../lib/taskStatus';
import Icon from '../ui/Icon.vue';

const props = defineProps<{
  groups: DockGroup[];
  /** Controlled expand state, owned by the host. When absent the panel keeps
   *  its own — the mode this task ships; the prop is the reserved shape for the
   *  collaboration-mode overview, which will control it. */
  expandedIds?: Set<string>;
}>();

const emit = defineEmits<{
  /** A batch head was clicked — open the batch surface, preselect no member.
   *
   *  This single event carries BOTH of the head's jobs (ADR-015 ④): the open,
   *  and — in the uncontrolled mode this task ships — the expand toggle the
   *  panel applies itself. A host that passes `expandedIds` owns the expand
   *  state and therefore must derive the toggle from this same event (flip the
   *  id's membership in the set it passes back); the panel will not do it,
   *  because a controlled panel that mutated its own view would be two owners
   *  of one state. */
  open: [batchKey: string];
  /** A member row was clicked — open the batch and focus that member. */
  openMember: [batchKey: string, memberId: string];
  /** A running member's stop entry was clicked. */
  cancel: [taskId: string];
}>();

const { t } = useI18n();

// ---------------------------------------------------------------------------
// Expand state
// ---------------------------------------------------------------------------
// Manual overrides rather than a snapshot taken at mount: a batch the user never
// touched keeps following its phase default, so a wait arriving later is already
// open instead of landing folded and unnoticed (US2.9). The override records the
// chosen STATE (not a relative flip), so it cannot invert itself when the phase
// default moves underneath it.
const manualOverrides = reactive(new Map<string, boolean>());

/** Batches still worth watching are open; settled ones fold away. */
function defaultExpanded(group: DockGroup): boolean {
  return group.phase === 'attention' || group.phase === 'running';
}

function isExpanded(group: DockGroup): boolean {
  if (props.expandedIds) return props.expandedIds.has(group.id);
  return manualOverrides.get(group.id) ?? defaultExpanded(group);
}

function onHead(group: DockGroup): void {
  // The head's two jobs (ADR-015 ④): unfold/fold the batch, and open its
  // surface. While the host controls the expand state the panel holds none, so
  // only the open is reported.
  if (!props.expandedIds) manualOverrides.set(group.id, !isExpanded(group));
  emit('open', group.id);
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/** A batch head's description; the synthetic batch has none, so it shows the
 *  fixed unclassified identity instead of a fabricated one. */
function labelOf(group: DockGroup): string {
  return group.unclassified ? t('surface.unclassified') : group.label;
}

/** Whether the member can still be stopped: a terminal derived phase means it
 *  is done, and offering "stop" there would be a false affordance (US5.1). A
 *  waiting member is still live, so it keeps the entry. */
function isStoppable(member: DockGroupMember): boolean {
  return !isTerminalPhase(member.phase);
}

/** The member's activity line. The pure layer leaves it empty for a member
 *  waiting on the user (it carries no i18n), so the row supplies the locale
 *  copy — the member's phase, not a guessed activity, is what says "waiting". */
function activityText(member: DockGroupMember): string {
  return member.phase === 'awaiting' ? t('surface.memberAwaiting') : member.activity;
}
</script>

<template>
  <div class="sdg">
    <div
      v-for="group in groups"
      :key="group.id"
      class="sdg-group"
    >
      <button
        type="button"
        class="sdg-head"
        :aria-expanded="isExpanded(group) ? 'true' : 'false'"
        :data-batch-key="group.id"
        @click="onHead(group)"
      >
        <Icon
          class="sdg-chevron"
          :class="{ open: isExpanded(group) }"
          name="chevron-right"
          size="sm"
        />
        <span class="dot" :class="`dot--${group.phase}`" aria-hidden="true" />
        <span class="sdg-label">{{ labelOf(group) }}</span>
        <span class="sdg-count">{{ group.done }}/{{ group.total }}</span>
      </button>
      <!-- v-show, not v-if: a folded batch keeps its rows mounted, so unfolding
           a sibling cannot rebuild this one's subtree. -->
      <div v-show="isExpanded(group)" class="sdg-members">
        <div
          v-for="member in group.members"
          :key="member.id"
          class="sdg-member-row"
        >
          <button
            type="button"
            class="sdg-member"
            :data-member-id="member.id"
            @click="emit('openMember', group.id, member.id)"
          >
            <span class="dot" :class="`dot--${member.phase}`" aria-hidden="true" />
            <span class="sdg-name">{{ member.name }}</span>
            <span v-if="member.timing" class="sdg-time">{{ member.timing }}</span>
            <span v-if="activityText(member)" class="sdg-act">{{ activityText(member) }}</span>
          </button>
          <button
            v-if="isStoppable(member)"
            type="button"
            class="sdg-stop"
            :aria-label="t('tasks.stopMember', { name: member.name })"
            @click.stop="emit('cancel', member.id)"
          >{{ t('tasks.stop') }}</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.sdg {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.sdg-head {
  display: flex;
  align-items: center;
  gap: 7px;
  width: 100%;
  padding: 5px 4px;
  border: 0;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--color-text);
  font: var(--text-sm) var(--font-ui);
  text-align: left;
  cursor: pointer;
}
.sdg-head:hover {
  background: var(--color-surface-sunken);
}
.sdg-head:focus-visible {
  outline: none;
  box-shadow: var(--p-focus-ring);
}
.sdg-chevron {
  flex: none;
  color: var(--color-text-faint);
  transition: transform var(--duration-base) var(--ease-out);
}
.sdg-chevron.open {
  transform: rotate(90deg);
}
.sdg-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: var(--weight-medium);
}
.sdg-count {
  flex: none;
  font: 11px var(--font-mono);
  color: var(--color-text-faint);
}

.sdg-members {
  display: flex;
  flex-direction: column;
  gap: 1px;
  margin-left: 14px;
  padding-left: 8px;
  border-left: 1px solid var(--color-line);
}

.sdg-member-row {
  display: flex;
  align-items: center;
  gap: 6px;
}
.sdg-member {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: baseline;
  gap: 7px;
  padding: 3px 4px;
  border: 0;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--color-text);
  font: var(--text-sm) var(--font-ui);
  text-align: left;
  cursor: pointer;
}
.sdg-member:hover {
  background: var(--color-surface-sunken);
}
.sdg-member:focus-visible {
  outline: none;
  box-shadow: var(--p-focus-ring);
}
.sdg-name {
  flex: none;
  max-width: 40%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sdg-time {
  flex: none;
  font-size: var(--text-xs);
  color: var(--color-text-faint);
}
.sdg-act {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--text-xs);
  color: var(--color-text-faint);
}

.sdg-stop {
  flex: none;
  padding: 1px 8px;
  border: 1px solid color-mix(in srgb, var(--color-danger) 22%, var(--color-bg));
  border-radius: var(--radius-sm);
  background: none;
  color: var(--color-danger);
  font: var(--text-xs) var(--font-ui);
  cursor: pointer;
}
.sdg-stop:hover {
  background: var(--color-surface-sunken);
}
.sdg-stop:focus-visible {
  outline: none;
  box-shadow: var(--p-focus-ring);
}

/* Status dot — the same 6px palette as SurfaceTabs / MemberRail, so a batch
   reads identically on its tab and in the dock. Two vocabularies meet here: the
   head carries a BATCH phase (`running` / `attention` / `ok` / `error` / `idle`)
   while a member row carries a MEMBER phase (`working` / `awaiting` / …). Every
   member phase must have its own entry — a missing one falls through to the
   faint base and a live member silently reads as dead. */
.dot {
  flex: none;
  width: 6px;
  height: 6px;
  border-radius: var(--radius-full);
  background: var(--color-text-faint);
}
/* Live activity: the batch phase `running` and the member phase `working` are
   the same signal at two granularities, so they share the accent pulse. */
.dot--running,
.dot--working {
  background: var(--color-accent);
  animation: dot-pulse 1.6s var(--ease-out) infinite;
}
.dot--attention,
.dot--awaiting,
.dot--suspended,
.dot--backoff {
  background: var(--color-warning);
}
.dot--ok,
.dot--completed {
  background: var(--color-success);
}
.dot--error,
.dot--failed {
  background: var(--color-danger);
}
/* Nothing to report: not started, or ended without an outcome of its own. */
.dot--idle,
.dot--queued,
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

@media (max-width: 640px) {
  .sdg-member {
    flex-wrap: wrap;
    row-gap: 2px;
  }
  .sdg-stop {
    min-height: 32px;
    display: inline-flex;
    align-items: center;
    padding: 4px 12px;
  }
}
</style>
