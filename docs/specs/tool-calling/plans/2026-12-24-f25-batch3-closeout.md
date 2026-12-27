# F-25 批次 3 收尾（Anthropic tool search + 落地提交 + 用户文档）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 闭合 F-25 批次 3：把已在工作区的原生档核心（7a/10/11）可重复地提交；补上 Anthropic 线与 Vercel AI SDK / 官方文档对等的 `tool_search_tool_bm25`；同步 zh/en 用户文档与 changeset/ROADMAP。

**Architecture:** 延续 ADR-10——表投影在 `mirri-core`（`projected_tools` + `turn_step`），wire 在 `mirri-embedded` 的 `convert_tools_to_*` / `build_request`。Anthropic 与 Responses 对称：存在 `ToolDefinition.deferred` 行时，除 function + `defer_loading` 外，再注入服务商规定的 **search 工具条目**（Responses 已有 `{ "type": "tool_search" }`；Anthropic 本计划补 BM25）。不引入 SDK 式 `toolSearch()` 应用 API；引擎 `select_tools` 执行门控不变（SDR-014）。

**Tech Stack:** Rust（`mirri-core`、`mirri-embedded`）；Vitest 不适用本批；文档 VitePress（`docs/zh`、`docs/en`）；门禁 `pnpm gate` / `pnpm gate:rust`（`scripts/gate.mjs`）；changeset 锚 `@mirri-ai/release`。

**Spec:** `docs/specs/tool-calling-requirements.md` §6 + SDR-014 · `docs/specs/tool-calling-architecture.md` §7 + ADR-10 · `docs/specs/tool-calling-context.md` §8.3 · 登记：`docs/specs/tool-calling-ROADMAP.md` F-25 · 前置主计划：`docs/specs/tool-calling/plans/2026-12-22-dynamic-tool-disclosure.md`。

## Global Constraints

- 引擎唯一落地目标：`rust/crates/`；kosong 传输层不新增 defer/search 语义。
- 披露开关：`[progressive-disclosure] enabled`（默认 true）；原生档门控：`ModelCapability.dynamically_loaded_tools`（`model_catalog` / `[models.<alias>].capabilities` 含 `dynamically_loaded_tools`）。
- 测试命名 Given-When-Then：`should ... when ...`；Rust 模块头 `// layer: T0`（provider 单测与 `tool_registry` 同文件 `mod tests`）。
- 本地门禁：`pnpm gate` → 改 rust 后 `pnpm gate:rust`；`rust-doc` 5 处红为 KNOWN（F-25 开放项），不在本批修。
- changeset：用户可感知 → `minor` 写 `@mirri-ai/release`；`major` 须用户确认；读 `.agents/skills/gen-changesets/SKILL.md`。
- 提交 Conventional Commit、无 co-author；merge/push 由用户裁决。
- 用户文档：zh/en 镜像路径；Kimi 平台 URL 遵守 `docs/AGENTS.md` Kimi platform rules。

## File map（本计划触及）

| 文件 | 职责 |
| --- | --- |
| `rust/crates/mirri-embedded/src/providers/anthropic.rs` | `build_request` 组装 tools；`convert_tools_to_anthropic`；Anthropic search 注入 |
| `rust/crates/mirri-core/src/tool_registry/mod.rs` | `projected_tools`（已落地，Task 1 仅验证） |
| `rust/crates/mirri-core/src/loop_engine/turn_step.rs` | 原生投影门控（已落地，Task 1 仅验证） |
| `rust/crates/mirri-embedded/src/providers/openai_responses.rs` | Responses defer + tool_search（已落地，Task 1 仅验证） |
| `docs/zh/configuration/config-files.md` | `progressive-disclosure` 节补原生档说明 |
| `docs/en/configuration/config-files.md` | 英文镜像 |
| `docs/specs/tool-calling/plans/2026-12-22-dynamic-tool-disclosure.md` | Task 10 补充 search 子步骤勾选 |
| `docs/specs/tool-calling-ROADMAP.md` | F-25 Anthropic search 闭合登记 |
| `.changeset/native-disclosure-batch3.md` | 已有；Task 4 可追加一句 Anthropic search |
| `.changeset/` | 若拆分提交可新建 `anthropic-tool-search.md` patch（可选，见 Task 4） |

**明确不在本计划：** Kimi Responses `additional_tools`、Responses `namespace`、Gemini 批次 4、SDK 式 `toolSearch()` 核心工厂、DeepSeek-flash 样例（Task 12，单独排期）。

---

### Task 1: 落地并提交「批次 3 核心」（7a + Responses 10/11）

> 工作区在计划编写时已有未提交改动：投影、`turn_step`、Anthropic `defer_loading`、Responses `tool_search`。本任务只做验证 + 提交，不重写逻辑。

**Files:**
- Verify: `rust/crates/mirri-core/src/tool_registry/mod.rs`
- Verify: `rust/crates/mirri-core/src/loop_engine/turn_step.rs`
- Verify: `rust/crates/mirri-embedded/src/providers/anthropic.rs`
- Verify: `rust/crates/mirri-embedded/src/providers/openai_responses.rs`
- Verify: `docs/specs/tool-calling-requirements.md`（SDR-014）
- Verify: `.changeset/native-disclosure-batch3.md`

**Interfaces:**
- Produces: Git commit(s) on `feat/dynamic-tool-call`；changeset 入树。

- [ ] **Step 1: 确认工作树**

Run:

```bash
cd ~/workspace/opensource/mirricode && git status && git diff --stat
```

Expected: 修改集中在上述 rust/docs 路径；无 `HANDOFF*` / scratch html。

- [ ] **Step 2: 跑针对性测试**

Run:

```bash
cd ~/workspace/opensource/mirricode/rust && \
cargo test -p mirri-core --lib native_projection && \
cargo test -p mirri-core --lib should_offer_deferred && \
cargo test -p mirri-embedded --lib defer_loading && \
cargo test -p mirri-embedded --lib tool_search
```

Expected: 全部 `ok`.

- [ ] **Step 3: 快档门禁**

Run: `cd ~/workspace/opensource/mirricode && pnpm gate`  
Expected: `gate: PASS — all 7 stage(s) green`.

- [ ] **Step 4: Clippy 门禁**

Run: `cd ~/workspace/opensource/mirricode && pnpm gate:rust`  
Expected: `rust-clippy` ok；`rust-doc` 可失败（已知债）— 不阻塞本批合入决策时记入 PR 说明。

- [ ] **Step 5: Commit（用户授权后）**

建议 **一条** commit（squash 语义）：

```bash
cd ~/workspace/opensource/mirricode && git add \
  rust/crates/mirri-core/src/tool_registry/mod.rs \
  rust/crates/mirri-core/src/loop_engine/turn_step.rs \
  rust/crates/mirri-embedded/src/providers/anthropic.rs \
  rust/crates/mirri-embedded/src/providers/openai_responses.rs \
  docs/specs/tool-calling-requirements.md \
  docs/specs/tool-calling-ROADMAP.md \
  docs/specs/tool-calling/plans/2026-12-22-dynamic-tool-disclosure.md \
  .changeset/native-disclosure-batch3.md

git commit -m "$(cat <<'EOF'
feat(disclosure): native-tier projection and provider defer_loading (batch 3)

Wire OpenAI Responses tool_search + Anthropic defer_loading; core projected_tools
gated by dynamically_loaded_tools. SDR-014 and user-facing changeset included.
Anthropic hosted tool search lands in the follow-up commit.
EOF
)"
```

---

### Task 2: Anthropic `tool_search_tool_bm25`（对齐 AI SDK / context §8.3）

**Files:**
- Modify: `rust/crates/mirri-embedded/src/providers/anthropic.rs`（`build_request` 在 `convert_tools_to_anthropic` 之后、`cache_control` 之前注入 search）
- Test: 同文件 `mod tests`（`should_map_deferred_tools_to_defer_loading_...` 邻域新增）

**Interfaces:**
- Consumes: `params.tools[].deferred`（来自 `projected_tools(true)`）。
- Produces: 当任一 converted function 带 `defer_loading: true` 时，请求 `tools` 数组额外含 Anthropic BM25 search 工具；`cache_control` 仍只打在最后一个 **非** `defer_loading` 的 function 上（search 条目不得被打断点）。

Wire 形状（与 Vercel `@ai-sdk/anthropic` `anthropic-prepare-tools.ts` 一致）：

```json
{
  "type": "tool_search_tool_bm25_20251119",
  "name": "tool_search_tool_bm25"
}
```

- [ ] **Step 1: 写失败测试**

在 `anthropic.rs` 的 `tests` 模块追加：

```rust
#[test]
fn should_append_bm25_tool_search_when_any_function_tool_is_deferred() {
    let llm = test_llm();
    let params = chat_params_with(
        vec![Message::user("hi")],
        vec![
            ToolDefinition {
                name: "Echo".to_string(),
                description: "Echo".to_string(),
                parameters: json!({"type": "object"}),
                deferred: false,
            },
            ToolDefinition {
                name: "Read".to_string(),
                description: "Read".to_string(),
                parameters: json!({"type": "object"}),
                deferred: true,
            },
        ],
    );

    let request = llm.build_request(&params).expect("request builds");
    let tools = request["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 3, "two functions plus bm25 search");
    assert!(
        tools.iter().any(|t| {
            t.get("type") == Some(&json!("tool_search_tool_bm25_20251119"))
                && t.get("name") == Some(&json!("tool_search_tool_bm25"))
        }),
        "bm25 search tool must be present: {tools:?}"
    );
    assert_eq!(tools[1]["defer_loading"], json!(true));
    assert!(
        tools[2].get("cache_control").is_none(),
        "search tool must not carry cache_control"
    );
}
```

Adjust index assertions if your implementation **prepends** search instead of appending — document chosen order in code comment; prefer **prepend** (match SDK doc examples: search before deferred functions).

- [ ] **Step 2: 跑测试确认失败**

Run:

```bash
cd ~/workspace/opensource/mirricode/rust && \
cargo test -p mirri-embedded --lib should_append_bm25_tool_search_when_any_function_tool_is_deferred
```

Expected: FAIL（tools.len() == 2 或缺少 search type）.

- [ ] **Step 3: 最小实现**

在 `anthropic.rs` 中：

1. 添加常量 + 辅助函数（`convert_tools_to_anthropic` 附近）：

```rust
fn anthropic_bm25_tool_search_entry() -> Value {
    json!({
        "type": "tool_search_tool_bm25_20251119",
        "name": "tool_search_tool_bm25",
    })
}

fn inject_anthropic_tool_search_if_deferred(tools: &mut Vec<Value>) {
    let has_deferred = tools
        .iter()
        .any(|tool| tool.get("defer_loading") == Some(&json!(true)));
    if has_deferred {
        tools.insert(0, anthropic_bm25_tool_search_entry());
    }
}
```

2. 在 `AnthropicLlm::build_request` 内，`let mut tools = convert_tools_to_anthropic(...)` 之后：

```rust
inject_anthropic_tool_search_if_deferred(&mut tools);
```

（保持其后已有的 `last_non_deferred` / `set_cache_control` 逻辑不变。）

3. 更新 `should_build_anthropic_request_when_converting_messages_and_tools`：deferred 场景下 `tools.len() == 3` 且含 search type（若该测试仍用 Secret deferred）。

- [ ] **Step 4: 跑测试确认通过**

Run:

```bash
cd ~/workspace/opensource/mirricode/rust && \
cargo test -p mirri-embedded --lib anthropic::tests::
```

Expected: 全部 ok（含 cache_control 回归测试）.

- [ ] **Step 5: 快档 + clippy**

Run: `pnpm gate` then `pnpm gate:rust`（同 Task 1）.

- [ ] **Step 6: Commit（用户授权后）**

```bash
git add rust/crates/mirri-embedded/src/providers/anthropic.rs
git commit -m "$(cat <<'EOF'
feat(providers): anthropic bm25 tool search when deferred MCP tools are present

Pair defer_loading function tools with tool_search_tool_bm25_20251119 per
Anthropic progressive disclosure wire format (AI SDK parity).
EOF
)"
```

---

### Task 3: 用户文档（zh/en 原生档）

**Files:**
- Modify: `docs/zh/configuration/config-files.md`（`## progressive-disclosure` 节，Kimi tip 之后）
- Modify: `docs/en/configuration/config-files.md`（镜像段落）

**Interfaces:**
- Consumes: 产品事实（SDR-014、三档：回退 / Kimi chat / 原生 Anthropic+Responses）。

- [ ] **Step 1: 撰写中文 `::: tip 原生延迟加载档` 块**

插入位置：`docs/zh/configuration/config-files.md` 中 `::: tip Kimi 传输线的行为` 之后、`## experimental` 之前。

内容要点（完整写入文档，勿留占位）：

- 适用：`type = "anthropic"` 或 `type = "openai_responses"`，且模型具备原生动态工具能力（目录或 `[models.<alias>].capabilities` 含 `dynamically_loaded_tools`；models.dev 快照可能缺该键，可手写 capabilities）。
- 行为：披露开启时，未加载 MCP 工具定义随请求发送（服务商 `defer_loading` / 检索）；**调用执行仍须** `select_tools` 加载（与回退档相同拦截）。
- OpenAI Responses：请求含 `tool_search`；Anthropic：含 BM25 检索工具 + `defer_loading`。
- 与回退档对比：回退档仅已加载工具进顶层 tools；Kimi chat 走声明消息机制，**不属于**本 tip。

- [ ] **Step 2: 镜像英文**

对 `docs/en/configuration/config-files.md` 做相同结构与事实的英文段落（sentence case 标题规则见 `docs/AGENTS.md`）。

- [ ] **Step 3: 本地 docs 构建（可选烟测）**

Run:

```bash
cd ~/workspace/opensource/mirricode/docs && npm run build
```

Expected: 构建成功，无 VitePress 断裂链接。

- [ ] **Step 4: Commit（用户授权后）**

```bash
git add docs/zh/configuration/config-files.md docs/en/configuration/config-files.md
git commit -m "$(cat <<'EOF'
docs: describe native progressive disclosure for Anthropic and Responses

Explain dynamically_loaded_tools, defer_loading wire behavior, and select_tools
execution gate in zh/en config reference.
EOF
)"
```

---

### Task 4: 规格登记与 changeset 收口

**Files:**
- Modify: `docs/specs/tool-calling/plans/2026-12-22-dynamic-tool-disclosure.md`（Task 10 下增 Task 10b 勾选块）
- Modify: `docs/specs/tool-calling-ROADMAP.md`（F-25：Anthropic search ✅）
- Modify: `.changeset/native-disclosure-batch3.md`（英文条目不提内部 crate；补一句 Anthropic search 与 Responses 对称）

**Interfaces:**
- Produces: F-25 批次 3 **完全闭合**（余量仍登记：Task 12 DeepSeek、Kimi Responses 线）。

- [ ] **Step 1: 在主计划 Task 10 后追加并勾选**

```markdown
### Task 10b: Anthropic `tool_search_tool_bm25`（2026-12-24 补记）

- [x] 当存在 `defer_loading` function 时注入 `tool_search_tool_bm25_20251119`；测试钉住；与 Responses `tool_search` 对称。
```

- [ ] **Step 2: ROADMAP F-25 批次 3 核心一句改为含 Anthropic BM25**

- [ ] **Step 3: 更新 changeset body**（保持 `minor`）示例追加句：

`Anthropic deferred MCP tools are paired with the provider BM25 tool-search tool, matching OpenAI Responses tool_search behavior.`

- [ ] **Step 4: Commit（可与 Task 2 或 Task 3 合并，或单独 `docs:` commit）**

---

### Task 5: 批次 3 终验收（本计划出口）

- [ ] **Step 1:** `pnpm gate` 绿  
- [ ] **Step 2:** `cargo test -p mirri-core --lib projected_tools` + `cargo test -p mirri-embedded --lib anthropic::tests::` + `openai_responses::tests::should_omit_tool_search` 绿  
- [ ] **Step 3:** `git status` 干净  
- [ ] **Step 4:** 更新 `docs/specs/tool-calling/plans/2026-12-24-f25-batch3-closeout.md` 各 Task 勾选（执行者）  
- [ ] **Step 5:** 不在本计划跑 `pnpm gate:full`（留给 Task 14 / 批次 4 收尾）

---

## Self-review（计划作者已完成）

| 规格/requirement | 任务 |
| --- | --- |
| SDR-014 原生/回退分档 | Task 1 已写入 specs；Task 3 用户文档 |
| context §8.3 Anthropic defer + BM25 | Task 2 |
| context §8.3 Responses tool_search | Task 1 验证 |
| US6.4 回退档行为不变 | Task 1 回归测试 |
| 不对齐 SDK 应用 API | Global Constraints 明确不做 |
| Task 12 DeepSeek | 标为计划外 |
| Kimi Responses | 标为计划外 |

Placeholder 扫描：无 TBD 实现步骤；测试与命令均具体。

---

## 批次 4 指针（本计划不执行）

- 余量已在分支 **`feat/dynamic-tool-call-s2`** 推进，见 [2026-12-24-f25-s2-remaining.md](2026-12-24-f25-s2-remaining.md)。  
- Task 13 Gemini `added_tools` 核验 → `docs/specs/tool-calling/plans/2026-12-22-dynamic-tool-disclosure.md` 批次 4 节  
- Task 14 测量 + `pnpm gate:full`