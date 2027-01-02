# 技能包可读性 + Mirri 上下文标记（mirri-markup）实施计划

> **For agentic workers:** Use subagent-driven-development or native execution per task. Checkboxes track steps.
>
> **Execution mode (this delivery):** Native — sequential PR-sized commits on `skill-improve`, squash-merged at end per autonomous-delivery.

**Goal:** (1) 模型上下文中的技能/插件指令块从 `kimi-*` 更名为 `mirri-*`，过渡期双读旧标签；(2) 技能激活后磁盘技能包目录进入会话沙箱，包内 `references/` / `scripts/` 可被 Read 等工具无额外审批访问（builtin 除外）；(3) 激活渲染展开 `${MIRRI_SKILL_DIR}` / `${MIRRI_SESSION_ID}` 与 `$ARGUMENTS` / `$0` / 命名参数（与用户文档对齐）。

**Architecture:** `mirri-core/src/skill/markup.rs` 集中标签常量与包裹格式化；`mount_skill_package_dir` 在 user-slash / user-inline / `Skill` 工具成功路径调用 `WorkspacePaths::add_additional`；`skill/expand.rs` 纯函数展开占位符，由 `render_*_skill_prompt` 与 `SkillTool` 共用。不在此批：`extra_skill_dirs` 锚点修复、发现 depth 限制、全局 catalog 挂载配置、`includes` frontmatter、嵌套深度门、`type: flow` 门。

**Spec:** 决策记录写本 plan §Decisions；需求语义见 [skills-requirements.md](../../skills-requirements.md)；机制见 [skills-architecture.md](../../skills-architecture.md)。**Out of scope:** 模型 ID、`kimi-file://`、`.kimi-plugin/` manifest 兼容路径、`<plugin_session_start>` 改名。

## Decisions (SDR-012 草案)

| # | 决策 |
|---|------|
| D1 | 写：`mirri-skill-loaded` / `mirri-plugin-instructions`；读：同时识别 `kimi-*` 与 `mirri-*`（Skill 去重描述、测试）≥2 个小版本 |
| D2 | 沙箱：仅 **激活成功时** `add_additional(skill.path)`；不默认挂载整个 skills 父目录；`SkillSource::Builtin` 跳过 |
| D3 | 占位符：优先 `MIRRI_*`；只读 `${MIRRICODE_SKILL_DIR}` / `${MIRRICODE_SESSION_ID}` 别名并展开（G1 收敛） |
| D4 | `<plugin_session_start>` 保持现状 |

## Global Constraints

- 引擎变更只落 `rust/crates/mirri-core`（+ embedded 激活布线）；web 仅当契约变化时改测试。
- 测试 Given-When-Then；优先扩展现有 `skill.rs` / `tools/skill.rs` / `session_handlers` 测试。
- 验证：`cargo test -p mirri-core -p mirri-embedded` 技能相关；`pnpm gate` 收尾。

---

### Task 1: `skill/markup.rs` — 标签常量 + 包裹 + 双读匹配

**Files:** Create `rust/crates/mirri-core/src/skill/markup.rs`; modify `skill.rs` mod.

**Steps:**

- [x] 常量：`SKILL_LOADED_TAG`, `PLUGIN_INSTRUCTIONS_TAG`（`mirri-*`）；`legacy_*` 用于匹配。
- [x] `format_user_skill_loaded` / `format_model_skill_loaded_injection` / `format_plugin_instructions` 集中包裹格式化。
- [x] `conversation_has_skill_loaded(name, text)` 双前缀（函数名与草案略异，语义一致；`args` 不作为去重键）。
- [x] 单元测试（`markup.rs`）。

---

### Task 2: 全库写出路径改用 markup + 更新 `Skill` 工具描述

**Files:** `skill.rs`, `tools/skill.rs`, `turn_flow/injection/plugin_session_start.rs`, embedded tests, server e2e 断言。

**Steps:**

- [x] Rust 写出路径经 `markup::*` 发 `mirri-*`（源码注释仍偶有 `kimi-*` 历史措辞，非运行时输出）。
- [x] `SkillTool::description` 引用 `<mirri-skill-loaded>`（`skill_tool_dedup_phrase`）。
- [x] 测试断言更新为 `mirri-*`；`conversation_has_skill_loaded` 覆盖 legacy `kimi-*` 块。

---

### Task 3: `mount_skill_package_dir` + 三条激活路径布线

**Files:** `skill.rs` 或 `skill/mount.rs`; `session_handlers.rs` (`dispatch_activate_skill`, inline inject); `tools/skill.rs`（`SkillTool::with_workspace_paths`）; `tools/mod.rs` 注册。

**Steps:**

- [x] `pub fn mount_skill_package_dir(paths: Option<&Arc<WorkspacePaths>>, skill: &SkillDef)`（`skill/mount.rs`）。
- [x] User-slash / inline / Skill 工具成功且非 builtin 后调用。
- [x] 单元测试：`additional_dirs` 含包路径 + builtin 不挂载。**未做**：端到端「激活后 Read 工具 Inside」集成夹具（plan 原 Step 3 可选加强项）。

---

### Task 4: `skill/expand.rs` — 占位符展开

**Files:** Create `expand.rs`; wire `render_user_slash_skill_prompt`, `render_user_inline`（空 args）, `SkillTool`（传 args）, `render_skill_prompt` 增加 `ExpandContext`。

**Steps:**

- [x] 分词（引号）；`$ARGUMENTS`, `$0`, `$1`, `$name`（`SkillDef.argument_names`）。
- [x] `${MIRRI_SKILL_DIR}`, `${MIRRI_SESSION_ID}` + MIRRICODE 别名。
- [x] 无占位符有 args → `ARGUMENTS:` 追加。
- [x] XML 转义：属性走 `escape_xml_attr`；正文展开按既有渲染分工。
- [x] 单元测试 + skill tool 相关测试（`expand.rs` / `tools/skill.rs`）。

---

### Task 5: 规格与 ROADMAP + changeset

**Files:** `skills-architecture.md`（标签名）、`tool-calling-builtin-tools.md`（Skill 描述）、`skills-ROADMAP.md` 一行进度、`docs/zh|en/customization/skills.md`（MIRRI 占位符为主）、`.changeset/*.md`。

**Steps:**

- [x] SDR-012 + ADR-015 写入域需求/架构（本交付文档同步）。
- [x] `gen-changesets` → minor `@mirri-ai/release`（`.changeset/skill-package-mirri-markup.md`）。
- [ ] `docs/zh|en/customization/skills.md` 补 MIRRICODE 别名与「激活后包目录可读」一句（用户文档细化，非阻塞 MVP）。

---

## 执行状态

- **状态：** MVP ✅（2026-12-29，分支 `skill-improve`，提交 `c43af38e`）。
- **证据：** `rust/crates/mirri-core/src/skill/{markup,expand,mount}.rs`；embedded 激活与 `SkillTool` 布线；`cargo test -p mirri-core --lib skill` 绿。
- **验证缺口：** 未在本交付跑全量 `pnpm gate:rust` / `mirri-embedded` 技能 e2e 套件；无 Read-tool Inside 集成夹具。

## Deferred (post-07)

- Task A: config `mount_all_discovered_skill_packages`
- Task B: frontmatter `includes` + 资产清单
- Task C: `MAX_SKILL_QUERY_DEPTH`, `type: flow`
- Task D: 发现 hygiene（depth 8, node_modules）
- Task E: `whenToUse` 清单行