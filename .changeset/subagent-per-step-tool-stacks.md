---
"@mirri-ai/release": patch
---

web: Split a finished subagent's tool calls into one collapsible group per engine step, instead of collapsing the whole run into a single group. A subagent that made many tool calls without narrative in between now shows its timeline the way the main conversation does — each step's batch grouped, batches in execution order.
