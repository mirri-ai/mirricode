---
"@mirri-ai/release": minor
---

Stopping a running turn now leaves a complete turn record: stopping is normally immediate, and even with a call that never returns the turn ends within a bounded wait (up to a couple of seconds when a call is stuck), so the stopped turn keeps the work it had already finished when you replay or fork it.

Interrupted calls are recorded as what they are. A call the engine had to abandon is marked unknown instead of failed, and an abandoned network call is flagged for verification.
