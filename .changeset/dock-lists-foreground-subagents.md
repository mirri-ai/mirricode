---
"@mirri-ai/release": patch
---

web: Fix the tasks-dock subagent list missing foreground subagents — a session whose delegations ran in the foreground showed no subagent entry in the dock at all, so a closed surface tab could only be reopened from the transcript card. The dock now lists every subagent batch, matching the delegation card's detail entry.
