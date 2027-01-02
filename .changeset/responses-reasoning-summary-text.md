---
"@mirri-ai/release": patch
---

Fix thinking stream display for OpenAI Responses providers that emit `reasoning_summary_text` events (such as Ra-backed models). Thinking text now appears during turns and is preserved for multi-turn replay on the Responses API.