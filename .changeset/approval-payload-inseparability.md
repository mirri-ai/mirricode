---
"@mirri-ai/release": minor
---

Approval requests now carry everything the card needs the moment they are announced, so an approval opened in a second window, restored after a reconnect, or replayed from the session log shows its full content instead of a bare tool name. Shell approvals show the working directory and say when a command is definitely destructive (for example a recursive force-delete outside the workspace or a `sudo` command), and they explain when a URL actually resolves to a private-network address or when an action touches a system-protected folder. The always-allow shortcut has been removed from the approval card: change how often a tool asks from the permission settings instead. The shared protocol contract now describes the approval payload the engine really sends and accepts the honest "no expiry" form of an approval.
