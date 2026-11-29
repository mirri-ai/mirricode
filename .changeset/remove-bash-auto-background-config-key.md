---
"@mirri-ai/release": patch
---

Remove the non-functional `bash_auto_background_on_timeout` config key. Foreground Bash commands that hit the timeout always continue in the background; the key was accepted but never had any effect.
