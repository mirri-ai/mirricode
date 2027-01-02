---
"@mirri-ai/release": minor
---

Simplify the built-in `Read` tool to a single-file call: `path` plus optional `offset` and `limit` (replacing the `reads[]` batch shape). Read several files by issuing parallel `Read` calls. Legacy argument shapes still normalize through the tool pipeline for older sessions.