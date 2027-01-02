---
"@mirri-ai/release": patch
---

web: Fix the question card submitting a recommended option the user never chose. When a question was re-announced while the card was open, a stale preselected option could ride along with the user's free-text answer, so the agent received a decision that was never made.
