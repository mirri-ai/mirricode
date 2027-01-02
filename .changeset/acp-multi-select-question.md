---
"@mirri-ai/release": patch
---

Fix multi-select questions losing their checkbox semantics in ACP clients: the ask payload carries the tool's own `multi_select` spelling while the bridge only recognized `multiSelect`, so every multi-select question was presented as single-select and its reply collapsed to one label.
