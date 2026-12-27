// apps/mirri-web/src/lib/formatDuration.ts
// Compact elapsed-time text: "420ms", "12.3s", "1m5.0s". Locale-free, so the
// pure derivations (tool timings, dock member timings) can format a span
// without touching vue-i18n. Re-exported by `components/chatTurnRendering.ts`
// for the render-side call sites.
export function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`;
  const m = Math.floor(ms / 60_000);
  const s = ((ms % 60_000) / 1000).toFixed(1);
  return `${m}m${s}s`;
}
