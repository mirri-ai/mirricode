---
"@mirri-ai/release": patch
---

Fix a subagent's live activity panel collapsing repeated tool calls into a single card: when a provider reused the same tool-call id, every later call replaced the previous card instead of appearing as its own timeline entry, so only the latest call was visible while the member ran. The engine now mints a unique id per call before it reaches the UI, so the panel shows the full timeline like the main conversation.
