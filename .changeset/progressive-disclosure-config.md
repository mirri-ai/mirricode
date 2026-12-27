---
"@mirri-ai/release": minor
---

MCP tools are now disclosed on demand by default. A session no longer sends every MCP tool definition with every request: the model sees a one-line directory per server plus a `select_tools` tool, and loads the definitions it actually needs. The tool table only grows (loaded tools are appended in load order), so the provider's cached prompt prefix stays valid.

The new `[progressive-disclosure]` section in `config.toml` controls this: `enabled` (default `true`) turns on-demand disclosure on or off, and `resident_servers` names MCP servers whose tools stay loaded from the start. Residency does not bypass `enabledTools` or the MCP server's `disabledTools` filter. `mirri config-show` now reports the effective tier and the resident list, and `config.getAll` exposes it under `progressive-disclosure`.
