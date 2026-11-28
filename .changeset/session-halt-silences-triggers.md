---
"@mirri-ai/release": minor
---

Stopping a session now silences it until you speak again: while a session is stopped, its own system triggers — a background task finishing, a session timer coming due, a goal's continuation, a subagent picking its work back up — no longer start new turns or make model calls, so a session you walked away from cannot quietly resume spending. The stopped state survives a restart, forking a stopped session starts a fresh one that runs normally, and the session list reports which sessions are stopped. Sending a message, steering the turn, resuming the goal or running a scheduled task by hand brings the session back — and whatever those triggers were holding (a task notification, a timer that came due) is delivered then.
