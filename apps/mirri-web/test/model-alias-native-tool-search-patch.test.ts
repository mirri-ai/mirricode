import { describe, expect, it } from 'vitest';
import { nativeToolSearchUserPatchWhenCapabilitiesChange } from '../src/lib/modelAliasNativeToolSearchPatch';

describe('nativeToolSearchUserPatchWhenCapabilitiesChange', () => {
  it('should return undefined when capabilities are unchanged', () => {
    expect(
      nativeToolSearchUserPatchWhenCapabilitiesChange(
        ['provider_tool_search', 'tool_use'],
        ['tool_use', 'provider_tool_search'],
      ),
    ).toBeUndefined();
  });

  it('should return undefined when only non-capability-related edits would not change caps', () => {
    expect(nativeToolSearchUserPatchWhenCapabilitiesChange(['tool_use'], ['tool_use'])).toBeUndefined();
  });

  it('should set true when the user newly enables a native search capability', () => {
    expect(
      nativeToolSearchUserPatchWhenCapabilitiesChange(['tool_use'], ['tool_use', 'provider_tool_search']),
    ).toBe(true);
  });

  it('should set false when the user removes all native search capabilities', () => {
    expect(
      nativeToolSearchUserPatchWhenCapabilitiesChange(
        ['provider_tool_search', 'tool_use'],
        ['tool_use'],
      ),
    ).toBe(false);
  });

  it('should not set the flag when catalog already had native search and caps are unchanged', () => {
    // Simulates: import wrote provider_tool_search; user saves displayName only —
    // buildPatch must not call this with a cap change (orig === form).
    expect(
      nativeToolSearchUserPatchWhenCapabilitiesChange(['provider_tool_search'], [
        'provider_tool_search',
      ]),
    ).toBeUndefined();
  });
});