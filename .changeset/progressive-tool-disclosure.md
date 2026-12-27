---
"@mirri-ai/release": minor
---

Load MCP tools on demand instead of sending every tool definition with each request. Sessions connected to MCP servers now start with a compact per-server catalog and a new `select_tools` builtin the model uses to load a tool before calling it, cutting the tool-prefix token cost of large MCP setups. Opt out with `[progressive-disclosure] enabled = false`, keep critical servers always in the table via `resident_servers`, and inspect the active tier with `mirri config-show`.
