---
"@mirri-ai/release": minor
---

Rename skill context injection tags from legacy `kimi-*` to `mirri-*` (for example `mirri-skill-loaded`). When you activate a skill, its package directory is added to the session sandbox so tools can read files under that skill folder. Skill bodies now expand `${MIRRI_SKILL_DIR}`, session id, and `$ARGUMENTS` placeholders when loading a skill.