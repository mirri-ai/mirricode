---
"@mirri-ai/release": minor
---

Register the model-facing file edit tool as `StrReplace` with `path`, `old_string`, `new_string`, and optional `replace_all`. Tool calls and agent profiles may still use `Edit` as a legacy alias. The previous multi-hunk `changes[]` argument shape is no longer accepted.

web: Conversation cards label `StrReplace` / legacy `Edit` calls and render `replace_all` hunks with a replace-all marker.