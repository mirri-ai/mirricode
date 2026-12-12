---
"@mirri-ai/release": minor
---

Add the foreground output contract to Bash and PowerShell: model-visible output now lands as a bounded head+tail view with an elision notice, and settled results carry the task id + log path so the full output stays retrievable. The tool descriptions now state this contract; the Bash description additionally discourages truncating pipes.
