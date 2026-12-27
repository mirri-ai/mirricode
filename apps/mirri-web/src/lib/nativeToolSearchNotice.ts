// apps/mirri-web/src/lib/nativeToolSearchNotice.ts
// Client-side mirror of engine native tool-search projection (Anthropic /
// OpenAI Responses merge `dynamically_loaded_tools`; Chat / Kimi / Google do not).
// Drives the chat-top one-time banner when the user explicitly opted in but the
// active wire cannot honor it.

import type { AppModel, AppModelAlias, AppProvider } from '../api/types';

export const NATIVE_TOOL_SEARCH_CAPABILITIES = [
  'provider_tool_search',
  'dynamically_loaded_tools',
] as const;

export function declaresNativeToolSearch(capabilities: string[] | undefined): boolean {
  if (!capabilities?.length) return false;
  return capabilities.some((cap) =>
    (NATIVE_TOOL_SEARCH_CAPABILITIES as readonly string[]).includes(cap),
  );
}

/** Wire protocol used for provider capability merge (alias protocol overrides provider type). */
export function resolvedProviderWireType(
  providerType: string,
  protocol: string | undefined,
): string {
  const trimmedProtocol = protocol?.trim();
  if (trimmedProtocol) return trimmedProtocol;
  return providerType.trim();
}

export function wireSupportsNativeToolSearchMerge(wireType: string): boolean {
  const t = wireType.trim().toLowerCase();
  return t === 'anthropic' || t === 'openai_responses';
}

/** Whether the engine would project the dynamic/native tool tier on this turn. */
export function effectiveNativeToolSearchProjection(
  capabilities: string[] | undefined,
  wireType: string,
): boolean {
  if (!declaresNativeToolSearch(capabilities)) return false;
  return wireSupportsNativeToolSearchMerge(wireType);
}

export interface NativeToolSearchBannerInput {
  modelId: string | undefined;
  models: AppModel[] | undefined;
  configModels: Record<string, AppModelAlias> | undefined;
  providers: AppProvider[] | undefined;
}

export function shouldShowNativeToolSearchFallbackBanner(
  input: NativeToolSearchBannerInput,
): boolean {
  const { modelId, models, configModels, providers } = input;
  if (!modelId || !models?.length) return false;
  const model =
    models.find((m) => m.id === modelId) ?? models.find((m) => m.model === modelId);
  if (!model) return false;
  const alias = configModels?.[model.id] ?? configModels?.[modelId];
  if (!alias?.nativeToolSearchUser) return false;
  if (!providers?.length) return false;
  const caps = alias.capabilities?.length ? alias.capabilities : model.capabilities;
  const provider = providers.find((p) => p.id === model.provider);
  if (!provider?.type) return false;
  const wireType = resolvedProviderWireType(provider.type, alias.protocol);
  return !effectiveNativeToolSearchProjection(caps, wireType);
}