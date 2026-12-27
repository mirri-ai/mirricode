import { describe, expect, it } from 'vitest';
import {
  effectiveNativeToolSearchProjection,
  shouldShowNativeToolSearchFallbackBanner,
  wireSupportsNativeToolSearchMerge,
} from '../src/lib/nativeToolSearchNotice';

describe('wireSupportsNativeToolSearchMerge', () => {
  it('should return true only for anthropic and openai_responses wires', () => {
    expect(wireSupportsNativeToolSearchMerge('anthropic')).toBe(true);
    expect(wireSupportsNativeToolSearchMerge('openai_responses')).toBe(true);
    expect(wireSupportsNativeToolSearchMerge('openai')).toBe(false);
    expect(wireSupportsNativeToolSearchMerge('google-genai')).toBe(false);
  });
});

describe('effectiveNativeToolSearchProjection', () => {
  it('should return false when capabilities omit native search tags', () => {
    expect(effectiveNativeToolSearchProjection(['tool_use'], 'anthropic')).toBe(false);
  });

  it('should return false when the wire does not merge native search', () => {
    expect(
      effectiveNativeToolSearchProjection(['dynamically_loaded_tools'], 'openai'),
    ).toBe(false);
  });

  it('should return true when capabilities and wire both support native search', () => {
    expect(
      effectiveNativeToolSearchProjection(['provider_tool_search'], 'anthropic'),
    ).toBe(true);
  });
});

describe('shouldShowNativeToolSearchFallbackBanner', () => {
  const models = [
    {
      id: 'sonnet',
      provider: 'anthropic',
      model: 'claude-sonnet',
      maxContextSize: 200_000,
      capabilities: ['tool_use'],
    },
  ];
  const providers = [
    { id: 'anthropic', type: 'openai', hasApiKey: true, status: 'connected' as const },
  ];

  it('should show when the user flag is set but the provider wire cannot merge native search', () => {
    expect(
      shouldShowNativeToolSearchFallbackBanner({
        modelId: 'sonnet',
        models,
        configModels: {
          sonnet: {
            provider: 'anthropic',
            model: 'claude-sonnet',
            maxContextSize: 200_000,
            nativeToolSearchUser: true,
            capabilities: ['dynamically_loaded_tools'],
          },
        },
        providers,
      }),
    ).toBe(true);
  });

  it('should not show when providers are not loaded yet', () => {
    expect(
      shouldShowNativeToolSearchFallbackBanner({
        modelId: 'sonnet',
        models,
        configModels: {
          sonnet: {
            provider: 'my-deepseek',
            model: 'claude-sonnet',
            maxContextSize: 200_000,
            nativeToolSearchUser: true,
            capabilities: ['dynamically_loaded_tools'],
          },
        },
        providers: undefined,
      }),
    ).toBe(false);
  });

  it('should not treat the provider config id as wire type when resolving merge support', () => {
    expect(
      shouldShowNativeToolSearchFallbackBanner({
        modelId: 'sonnet',
        models: [
          {
            id: 'sonnet',
            provider: 'my-deepseek',
            model: 'deepseek-chat',
            maxContextSize: 200_000,
          },
        ],
        configModels: {
          sonnet: {
            provider: 'my-deepseek',
            model: 'deepseek-chat',
            maxContextSize: 200_000,
            nativeToolSearchUser: true,
            capabilities: ['dynamically_loaded_tools'],
          },
        },
        providers: [
          {
            id: 'my-deepseek',
            type: 'openai_responses',
            hasApiKey: true,
            status: 'connected',
          },
        ],
      }),
    ).toBe(false);
  });

  it('should not show when nativeToolSearchUser is unset', () => {
    expect(
      shouldShowNativeToolSearchFallbackBanner({
        modelId: 'sonnet',
        models,
        configModels: {
          sonnet: {
            provider: 'anthropic',
            model: 'claude-sonnet',
            maxContextSize: 200_000,
            capabilities: ['dynamically_loaded_tools'],
          },
        },
        providers: [
          { id: 'anthropic', type: 'anthropic', hasApiKey: true, status: 'connected' as const },
        ],
      }),
    ).toBe(false);
  });
});