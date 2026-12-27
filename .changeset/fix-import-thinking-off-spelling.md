---
"@mirri-ai/release": patch
---

Fix importing a provider from the settings page writing a model's stop-thinking spelling in a form that, after any later settings save, made `config.toml` fail to load with a duplicate-field error. Imports now write the canonical spelling, and settings saves no longer re-emit the old one next to it.
