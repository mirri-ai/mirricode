---
"@mirri-ai/release": minor
---

`Write` accepts an optional `revision` parameter for optimistic concurrency control on existing files, and appends a machine-readable `<<<write_meta>>>` footer with the new revision to successful results. Legacy `expected_revision` wire arguments are still accepted through the normal tool-call pipeline.
