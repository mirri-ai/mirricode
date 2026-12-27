---
"@mirri-ai/release": minor
---

web: Show tool-definition byte usage in the session stats bar when the engine reports it.

Support Kimi/Moonshot Responses progressive tool disclosure via `namespace` tools and `additional_tools` input items when using `type = "openai_responses"`.

Seed `dynamically_loaded_tools` on representative models in the bundled models.dev snapshot.

Import models.dev v2 catalogs alongside v1: map per-wire `tools.search` to the `provider_tool_search` model capability (config-projectable for custom providers).