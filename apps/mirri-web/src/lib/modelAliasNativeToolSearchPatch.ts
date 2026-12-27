// apps/mirri-web/src/lib/modelAliasNativeToolSearchPatch.ts
// Pure patch helper for ModelEditForm: flip nativeToolSearchUser only when the
// user changes native-search capability chips — not when catalog-imported tags
// sit unchanged while another alias field is edited.

export const NATIVE_SEARCH_CAPABILITY_TAGS = new Set([
  'dynamically_loaded_tools',
  'provider_tool_search',
]);

function hasNativeSearchCapability(caps: string[] | undefined): boolean {
  return (caps ?? []).some((cap) => NATIVE_SEARCH_CAPABILITY_TAGS.has(cap));
}

/** `true` / `false` to patch the flag; `undefined` = leave config untouched. */
export function nativeToolSearchUserPatchWhenCapabilitiesChange(
  originalCapabilities: string[] | undefined,
  nextCapabilities: string[],
): boolean | undefined {
  const origKey = [...(originalCapabilities ?? [])].sort().join(',');
  const nextKey = [...nextCapabilities].sort().join(',');
  if (origKey === nextKey) return undefined;

  const origHadNativeSearch = hasNativeSearchCapability(originalCapabilities);
  const wantsNativeSearch = hasNativeSearchCapability(nextCapabilities);
  if (wantsNativeSearch && !origHadNativeSearch) return true;
  if (!wantsNativeSearch && origHadNativeSearch) return false;
  return undefined;
}