---
"@mirri-ai/release": minor
---

Stopping a turn now interrupts running tool calls immediately instead of waiting on them: a tool that never returns can no longer hold the turn hostage, and the turn can settle without waiting on it. For MCP tool calls, the engine also tells the server the request was cancelled so it can drop its work, and the connection stays usable for the next call.
