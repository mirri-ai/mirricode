---
"@mirri-ai/release": minor
---

Add unified MCP tool discovery and invocation via `GetDynamicTools` and `CallDynamicTool` (namespace plus tool name) when progressive disclosure is on. MCP tools no longer appear as qualified `mcp__…` rows in the model tool table; the host validates arguments before execution. web: Chat tool cards show dedicated labels and summaries for discover and invoke calls.