---
"@mirri-ai/release": patch
---

Fix disabled skills still being advertised to the model in the skill listing: a skill disabled by the user kept appearing in the agent's available-skills list, so the agent kept attempting to invoke it and hitting a disabled error. Disabled skills are now removed from the listing entirely, and re-enabling brings them back on the next session.
