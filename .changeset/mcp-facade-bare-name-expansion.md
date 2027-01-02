---
"@mirri-ai/release": patch
---

Expand misdirected MCP tool calls to the unified façade automatically: when the model calls a bare MCP tool name or a `mcp__…` qualified name while the façade is on, the engine rewrites the call to the equivalent `CallDynamicTool` invocation (same validation and permission checks) instead of rejecting it, so a misnamed call no longer burns a turn on an error-and-retry cycle. Ambiguous names shared by two servers and policy-blocked tools are still rejected with guidance.
