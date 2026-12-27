// apps/mirri-web/src/composables/useNativeToolSearchBannerDismiss.ts
// Per-session dismiss for the native tool-search fallback banner (one notice per session).

import { ref } from 'vue';

const dismissedSessionIds = ref<Set<string>>(new Set());

export function useNativeToolSearchBannerDismiss() {
  function isDismissed(sessionId: string | undefined): boolean {
    if (!sessionId) return true;
    return dismissedSessionIds.value.has(sessionId);
  }

  function dismiss(sessionId: string | undefined): void {
    if (!sessionId) return;
    if (dismissedSessionIds.value.has(sessionId)) return;
    const next = new Set(dismissedSessionIds.value);
    next.add(sessionId);
    dismissedSessionIds.value = next;
  }

  return { isDismissed, dismiss };
}