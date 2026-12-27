---
"@mirri-ai/release": minor
---

`Glob` and `Grep` now search nested git repositories that live under the gitignored directories of an aggregate workspace, so files in a sibling product repository are found without passing that repository as `path` first. When a search returns nothing and part of its scope was skipped for being ignored, the result now says how many ignored paths were skipped, names up to three of them, and points at passing one of them as `path`.
