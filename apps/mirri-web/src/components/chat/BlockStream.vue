<!-- apps/mirri-web/src/components/chat/BlockStream.vue -->
<!-- The single content-block render point: the main transcript's assistant
     turns and a supervised member's narrative both render their ordered
     thinking / rich-text / tool-card / notice / steer blocks through this
     component, so the two surfaces can never drift apart (ADR-009 /
     ADR-013 ⑥). A streamed block animates via an injected predicate — the
     caller owns what "streaming" means for its own log.

     Interactive entries open through EXPLICIT props (Vue cannot enumerate a
     parent's bound listeners). A member log enables only the file references
     its rich text carries (ADR-013 ⑥) and the diff panel; the main transcript
     additionally enables agent drill-down and detach, which a member log must
     never offer (a member cannot be talked to, and it has nowhere further to
     delegate to). -->
<script setup lang="ts">
import ThinkingBlock from './ThinkingBlock.vue';
import Markdown from './Markdown.vue';
import ToolGroup from './ToolGroup.vue';
import ToolCall from './ToolCall.vue';
import NotificationNotice from './NotificationNotice.vue';
import UserSteerBubble from './UserSteerBubble.vue';
import { renderBlockKey, type AssistantRenderBlock } from '../chatTurnRendering';
import type { FilePreviewRequest, ToolCall as ToolCallData, ToolMedia, TurnAttachment } from '../../types';

const props = withDefaults(
  defineProps<{
    blocks: AssistantRenderBlock[];
    isStreaming: (block: AssistantRenderBlock) => boolean;
    thinkingDurationMs?: number;
    toolDiffPanel?: boolean;
    mobile?: boolean;
    openFileEnabled?: boolean;
    /** Allow a delegation card to open its agent surface (a member log never
     *  can — it delegates no further). */
    openSurfaceEnabled?: boolean;
    detachEnabled?: boolean;
  }>(),
  {
    toolDiffPanel: false,
    mobile: false,
    openFileEnabled: false,
    openSurfaceEnabled: false,
    detachEnabled: false,
  },
);

const emit = defineEmits<{
  /** The block's ORIGINAL index in the turn's blocks array (sourceIndex) —
   *  what the detail panel resolves against. */
  openThinking: [sourceIndex: number];
  openFile: [target: FilePreviewRequest];
  openMedia: [media: ToolMedia];
  /** User-steer attachments: image/video go to the media viewer, inert files
   *  to the preview — the decision needs ChatPane's whitelist + unsupported
   *  hint, so the bubble's raw attachment is forwarded, not pre-resolved. */
  activateAttachment: [att: TurnAttachment];
  openToolDiff: [tool: ToolCallData];
  openSurface: [batchKey: string, memberId?: string];
  detach: [toolCallId: string];
}>();

// Host extension point: a host may own a block location's content via this
// scoped slot when its own scoped styles must reach the element. Only a
// member log uses it (its `.mf-md` text sizing).
</script>

<template>
  <template v-for="(blk, bi) in props.blocks" :key="renderBlockKey(blk, bi)">
    <!-- ThinkingBlock declares no emits: this binding is inert today and is
         carried over verbatim from the main transcript's original loop. -->
    <ThinkingBlock
      v-if="blk.kind === 'thinking'"
      :text="blk.thinking"
      :mobile="props.mobile"
      :streaming="props.isStreaming(blk)"
      :duration-ms="props.thinkingDurationMs"
      @open="emit('openThinking', blk.sourceIndex)"
    />
    <div v-else-if="blk.kind === 'text' && blk.text" class="msg">
      <Markdown
        :text="blk.text"
        :streaming="props.isStreaming(blk)"
        :open-file="props.openFileEnabled ? (target: FilePreviewRequest) => emit('openFile', target) : undefined"
      />
    </div>
    <ToolGroup
      v-else-if="blk.kind === 'tool-stack'"
      :tools="blk.tools"
      :mobile="props.mobile"
      :tool-diff-panel="props.toolDiffPanel"
      @open-media="emit('openMedia', $event)"
      @open-file="props.openFileEnabled && emit('openFile', $event)"
      @open-tool-diff="emit('openToolDiff', $event)"
      @open-surface="(id: string, mid?: string) => props.openSurfaceEnabled && emit('openSurface', id, mid)"
      @detach="props.detachEnabled && emit('detach', $event)"
    />
    <ToolCall
      v-else-if="blk.kind === 'tool'"
      :tool="blk.tool"
      :mobile="props.mobile"
      :tool-diff-panel="props.toolDiffPanel"
      @open-media="emit('openMedia', $event)"
      @open-file="props.openFileEnabled && emit('openFile', $event)"
      @open-tool-diff="emit('openToolDiff', $event)"
      @open-surface="(id: string, mid?: string) => props.openSurfaceEnabled && emit('openSurface', id, mid)"
      @detach="props.detachEnabled && emit('detach', $event)"
    />
    <NotificationNotice
      v-else-if="blk.kind === 'notification'"
      :text="blk.text"
      :notification="blk.notification"
    />
    <UserSteerBubble
      v-else-if="blk.kind === 'userSteer'"
      :text="blk.text"
      :attachments="blk.attachments"
      :created-at="blk.createdAt"
      @activate-attachment="emit('activateAttachment', $event)"
    />
  </template>
</template>
