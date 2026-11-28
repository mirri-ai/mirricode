<!-- apps/mirri-web/src/components/chat/ThinkingBlock.vue -->
<!-- Collapsed by default, one line tall: while the block streams the header
     reads "Thinking"; once the stream ends it becomes "Thought 1s". The chevron
     that says "this opens" stays hidden until hover/focus (always shown on
     touch), so the resting transcript carries no affordance clutter. Opening
     reveals the reasoning in a scrollable ~6-line window — while still
     streaming that window follows the newest line. -->
<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import { iconSvg } from '../../lib/icons';
import { createScrollFollow } from '../../lib/scrollFollow';

const props = withDefaults(
  defineProps<{
    text: string;
    mobile?: boolean;
    streaming?: boolean;
    /** Client-side measured thinking duration (ms) — shown in the header once
     * the stream ends. Absent for snapshot-loaded turns. */
    durationMs?: number;
  }>(),
  { mobile: false, streaming: false },
);

const { t } = useI18n();

/** Whitespace-only reasoning (e.g. an encrypted signature with no readable
 * text) never renders a block, let alone an empty toggle. A live step may hold
 * no text for a moment — the header alone carries that state. */
const hasContent = computed(() => props.text.trim().length > 0);
const visible = computed(() => props.streaming || hasContent.value);

const open = ref(false);
const bodyEl = ref<HTMLElement | null>(null);

const headerLabel = computed(() =>
  props.streaming ? t('thinking.activeLabel') : t('thinking.label'),
);

/** Humanized duration for the header ("3s", "1m 5s", …). */
const durationLabel = computed(() => {
  const ms = props.durationMs;
  if (ms === undefined || ms < 0) return null;
  const totalSeconds = Math.round(ms / 1000);
  if (totalSeconds < 1) return t('thinking.durationSeconds', { s: 1 });
  if (totalSeconds < 60) return t('thinking.durationSeconds', { s: totalSeconds });
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return seconds === 0
    ? t('thinking.durationMinutes', { m: minutes })
    : t('thinking.durationMinutesSeconds', { m: minutes, s: seconds });
});

const iconChevronRight = iconSvg('chevron-right', 'sm');

// Direction-based bottom follow (same convention as the main conversation
// pane): scrolling up stops the follow outright — with a distance-only check
// the next streaming delta would pin the live window back down before the
// user's upward scroll can accumulate.
const follow = createScrollFollow(() => bodyEl.value);

// The body mounts on open, so this is the only place a live window can be
// pinned to its newest line: a fresh open (and every re-open, however the
// follow was left) must start at the end, not at whatever scrollTop the last
// open happened to leave behind.
async function toggle(): Promise<void> {
  open.value = !open.value;
  if (!open.value) return;
  await nextTick();
  if (props.streaming) follow.scrollToBottom();
}

watch(
  () => props.text,
  () => {
    if (!props.streaming) return;
    void follow.onContentGrow();
  },
);

// Wheel/touch arrive BEFORE the browser dispatches `scroll` — stop the follow
// (and cancel any queued pin) so an in-flight streaming delta cannot yank the
// live window back down after the user flicked up. Only upward motion counts.
function onBodyWheel(event: WheelEvent): void {
  if (event.defaultPrevented || event.deltaY >= 0) return;
  follow.onUserIntent('up');
}

function onBodyTouch(): void {
  follow.onUserIntent('up');
}
</script>

<template>
  <div
    v-if="visible"
    class="think"
    :class="{ mob: mobile, 'is-streaming': streaming, 'is-open': open }"
  >
    <button
      class="think-hd"
      type="button"
      :aria-expanded="open"
      :disabled="!hasContent"
      @click="toggle"
    >
      <span class="think-label">{{ headerLabel }}</span>
      <span v-if="durationLabel && !streaming" class="think-dur">{{ durationLabel }}</span>
      <span
        v-if="hasContent"
        class="think-chev"
        :class="{ 'is-open': open }"
        v-html="iconChevronRight"
      />
    </button>
    <pre
      v-if="open"
      ref="bodyEl"
      class="tc"
      @scroll.passive="follow.onScroll"
      @wheel.passive="onBodyWheel"
      @touchstart.passive="onBodyTouch"
    >{{ text }}</pre>
  </div>
</template>

<style scoped>
.think {
  margin: 0;
  /* The two knobs the opened body is measured with: the line-height it resolves
     against, and how many lines the window shows. Mobile only changes the
     line-height token, so every clamp below follows along. */
  --think-leading: var(--leading-relaxed);
  --think-open-lines: 6;
}

/* ---- Header: the whole resting state of the block ---- */
.think-hd {
  display: inline-flex;
  align-items: center;
  gap: 0.35em;
  width: fit-content;
  padding: 0;
  border: none;
  background: none;
  font: var(--text-base)/var(--leading-normal) var(--font-ui);
  color: var(--color-text-muted);
  cursor: pointer;
  user-select: none;
}

/* A streaming step with no text yet is a status line, not a toggle: no pointer
   affordance and no chevron until there is something to reveal. */
.think-hd:disabled {
  cursor: default;
}

.think-dur {
  color: var(--color-text-faint);
}

/* The "this opens" hint: hidden while resting, revealed on hover/focus so the
   affordance appears exactly when the user is looking for one. It rotates 90°
   into the open chevron, so open/close reads as one continuous motion. */
.think-chev {
  display: inline-flex;
  flex: none;
  color: var(--color-text-faint);
  opacity: 0;
  transition:
    opacity var(--duration-fast) var(--ease-out),
    transform var(--duration-fast) var(--ease-out);
}

.think-chev.is-open {
  transform: rotate(90deg);
}

.think-hd:hover .think-chev,
.think-hd:focus-visible .think-chev,
.think.is-open .think-chev {
  opacity: 1;
}

/* Touch has no hover: the chevron is the only signal that the line opens, so
   it stays visible instead of hiding behind an interaction that cannot happen. */
@media (hover: none) {
  .think-chev {
    opacity: 1;
  }
}

/* ---- Opened body: scrollable, clamped to ~6 lines ---- */
.tc {
  font: var(--text-base)/var(--think-leading) var(--font-mono);
  color: var(--color-text-muted);
  white-space: pre-wrap;
  word-break: break-word;
  margin: var(--space-2) 0 0;
  max-height: calc(var(--think-leading) * 1em * var(--think-open-lines));
  overflow-y: auto;
  overflow-anchor: none;
}

/* While the stream is still running the window follows the newest line, so the
   reasoning stays readable without the block pushing the answer off screen. The
   stable scrollbar gutter keeps growth from reflowing the text horizontally
   each time it crosses the clamp. Text also steps one shade darker (muted) for
   readability; the settled presentation keeps the transcript's faint tone. */
.think.is-streaming .tc {
  scrollbar-gutter: stable;
  color: var(--color-text-muted);
}

/* ---- Mobile tweaks ---- */
.mob {
  margin: 0;
  /* Mobile uses the tighter line-height; the clamp above resolves through this
     token, so "6 lines" means the same thing. */
  --think-leading: var(--leading-normal);
}
.mob .tc {
  color: var(--color-text-faint);
}
</style>
