---
"@mirri-ai/release": patch
---

StrReplace now refuses binary files (NUL bytes), matching Read, so edits no longer silently corrupt non-text content.