---
"@mirri-ai/release": patch
---

Fix closing a terminal leaving its shell alive until its current foreground command finished. Closing a terminal now stops the shell immediately, and terminal shells no longer inherit stray server file descriptors.
