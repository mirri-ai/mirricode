// apps/mirri-web/src/lib/blockStreamContract.ts
import type { AssistantRenderBlock } from '../components/chatTurnRendering';

/** The block kinds BlockStream knows how to render. The member narrative path
 *  only ever produces thinking / text / tool / tool-stack (ADR-013 ⑥); the
 *  other two exist for the main transcript and are unreachable there. */
export const blockStreamKinds = [
  'thinking',
  'text',
  'tool',
  'tool-stack',
  'notification',
  'userSteer',
] as const satisfies readonly AssistantRenderBlock['kind'][];
