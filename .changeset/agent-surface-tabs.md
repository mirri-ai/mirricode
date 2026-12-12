---
"@mirri-ai/release": minor
---

Subagent activity now lives on its own surface inside the conversation instead
of a side panel. A tab strip under the header names each delegation batch; a
surface shows the batch's members, the focused member's work log, and the
actions that apply to it, at the same width as the conversation itself.

- A batch keeps a tab across switching away and back, and the reading position
  is restored exactly where it was.
- Closing a tab is remembered for the session; the tab returns only when
  something actually changes for that batch — a member starts waiting on you,
  the batch finishes, or it starts running again — never for routine activity.
- The right-hand detail slot no longer carries subagents, so a member's file
  and diff entries open beside it instead of replacing it.
- Member tool cards now respond: file references open, and diffs resolve
  against the member's own calls rather than the main transcript, which is why
  those entries used to do nothing.
- A member with no delegation record gets its own "unclassified" surface
  instead of disappearing.
