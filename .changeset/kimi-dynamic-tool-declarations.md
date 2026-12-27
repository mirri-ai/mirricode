---
"@mirri-ai/release": minor
---

Kimi sessions now load MCP tools through Moonshot's official dynamic-loading mechanism: a tool loaded via `select_tools` is carried by a declaration message that stays with the conversation (prompt-cache friendly) instead of re-serializing the whole tool table, and the session's opening request forces one tool search with `tool_choice: "required"`. Requires a K3 or newer model; other OpenAI-compatible providers keep the existing append-only behavior.
