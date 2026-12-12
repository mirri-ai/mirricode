---
"@mirri-ai/release": minor
---

Add an opt-in OS-level command fence (macOS): Bash foreground commands can run with file writes confined to the workspace's authorized directories (root + granted additional dirs), enforced by the operating system rather than command-text inspection. Off by default; enable with the `MIRRI_COMMAND_FENCE` environment variable. In yolo and manual permission modes, outside writes fail; in auto mode they are allowed. This is the M0 prototype batch of the adjudicated sandbox proposal — approval prompts, background commands, PowerShell, and other platforms arrive in later batches.
