# 动态工具披露 · 四批完整落地计划（SDR-011 / ADR-10）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. Batch N+1 的 plan 在批次 N 落地后按实际收敛的接口重写——本文件的任务与签名在跨批次边界处是「契约级」，批内步骤是「执行级」。
> **Execution mode（autonomous-delivery 裁决 2026-12-22）：Subagent-driven**（跨模块多文件）。本轮交付范围：批次 1 + 批次 1b（同一 worktree、同一条 changeset）；批次 2–4 待前批落地后按收敛接口重写再执行（批次 2 已于 2026-12-23 按批次 1 收敛接口重写完毕，依据见批次 2 节首的核验修正）。
> 2026-12-22 双评审修订版：架构侧 file:line 可行性核验 + 需求侧 US6.1–6.6 覆盖矩阵核验，4 处接口错误已修（F1–F4）、4 处验收承载缺口已补（H-1–H-4）。

**Goal:** MCP 工具默认全延迟（分桶公告 + `select_tools` 显式加载 + 表只增不重排），加载后的工具契约按传输线以各家官方最优机制注入请求（Kimi 尾部 system / Anthropic 与 Responses 原生 defer_loading / 其余 append-only 回退档），全程带基线测量。

**Architecture:** 引擎闭环在 `mirri-core`（ToolManager 表状态机 + ToolsDiffInjector 公告 + config 分档）；注入分派在 `mirri-embedded/src/providers/*` 的请求构造层（`convert_tools_to_*` / `build_request`，传输层 kosong 零改动）；分派判别用 `Llm` trait 的注入风格方法（KimiLlm 覆写，不经 provider type 透传）。观测走既有 `llm.tools_snapshot`（补生产发射点，走 wire journal）与 `request.header.changed`。

**Tech Stack:** Rust（`rust/crates/mirri-core`、`mirri-embedded`、`mirri-proto`、`mirri-mcp`）；测试 `#[test]` / `#[tokio::test]` 同文件 `mod tests` + 既有 group 测试文件；无新依赖。

**Spec:** `docs/specs/tool-calling-requirements.md` §6（US6.1–6.6）+ SDR-011 · `docs/specs/tool-calling-architecture.md` §7 + ADR-10 · 现状与竞品证据：`docs/specs/tool-calling-context.md` §8 · 实施登记：`docs/specs/tool-calling-ROADMAP.md` F-25。

## Global Constraints

- **默认全延迟**：MCP 工具默认不进模型请求工具表（未加载、非常驻）；`select_tools` 是披露开启时的常驻内置工具（进稳定核心段）；披露关闭时不进表（`recompute_table` 现状已如此，`tool_registry/mod.rs:181-183`）。
- **两个独立状态轴（四象限）**：①披露开关（config `[progressive-disclosure] enabled`，默认 true）；②注入档位（按传输线：TrailingSystem / 原生 defer_loading / AppendOnly 回退档）。行为表：披露开 + 原生档 = 最优；披露开 + 回退档 = **公告与历史整形照常生效**（US6.4 第 3 条）、顶层 tools append-only；披露关（任意线）= US6.1–6.3 全不生效、全量直接可见（US6.4 第 2 条）。实施者不得把两轴合并为一个布尔。
- **表只增不重排**：稳定核心（内置 + 用户工具，按字典序一次排死）+ 已加载段（按 `loaded_mcp_tools` 加载顺序追加）；`recompute_table` 删除全表 sort+dedup（`tool_registry/mod.rs:202-203` 现状）。append-only 不改变回退档零缓存收益的事实（架构 §7）。
- **过滤先、披露后**：常驻只跳过延迟目录，不绕过 enabledTools/mcp.json disabledTools 过滤（ADR-10 叠加规则；过滤发生在注册前的连接层，常驻判定只影响 deferred 分支）。
- **两轴 × 两视图（表投影）**：披露开关（config）与注入档位（传输线）之外，第三维是**表投影**：回退档 = 稳定核心 + 已加载 MCP（`loop_tools()` 现状语义）；原生档 = 稳定核心 + **全部合格 MCP**（未加载带 `deferred: true` 随请求发送，服务端检索展开——token 从模型上下文省，不从请求载荷省）。投影在 core（`turn_step`，按 `llm.capability()`），线型序列化在 embedded（`convert_tools_to_*`）——分工一句话：**表投影在 core，序列化在 embedded**。
- **重启不保留加载态**（2026-12-22 裁决，外部评审阻塞项③）：会话重启后 `loaded` 清空——与压缩重置同语义；恢复后增量公告以 `<tools_removed>` 自然告知模型，自洽无额外机制；不新增持久化面。
- **压缩边界即加载状态重置点**（US6.3 第 4 条）；压缩后首回合**重发分桶目录**（公告历史已被压缩掉，折叠判定自然回到「未见过公告」分支）。
- **观测**：`llm.tools_snapshot`（hash + 名称列表 + 每工具 schema 字节数）走 `wire_recorder.record_op`（wire journal，非 session 事件，与 `turn_step.rs:359-365` 的 `RequestHeaderChanged` 同形态）；`request.header.changed(reason="tools_changed")` 沿用既有发射点。**事件消费端现状（2026-12-22 核验）**：web（`apps/mirri-web/src/api/daemon/`）与 `packages/protocol` 对 `llm.tools_snapshot` **零消费**（连 `request.header.changed` 也无前端映射）——本四批以 **journal 落盘供测量**为验收面，web/TUI 消费同步登记为 F-25 后续子项（`event_projection.rs` / `mappers.ts` / `packages/protocol` 同步链），**非静默丢弃**。
- **适配器 deferred 过滤共 4 处**：`providers/openai.rs:562`、`anthropic.rs:779`、`openai_responses.rs:495`、`google.rs:562`（批 4 覆盖 google）。
- **config 边界**：新 `ProgressiveDisclosureConfig`（`[progressive-disclosure]` 段，引擎级静态策略，文件级，含 `enabled` 与 `residentServers`）是**披露开关与常驻分档的唯一配置面**；会话内运行时状态（披露开关的会话副本、`loaded` 集合、加载顺序）全部归 `ToolManager`，不再有第二个延迟/加载集合。既有 `ToolSelectService` 只剩**使用历史**（`record_usage` / `shape_history`），不做任何披露判定、不持有任何加载态——那个与注册表并行维护的 deferred/loaded 集合已被删除（两套状态不同步正是「目录里写着却告知不存在」的根因）。两者语义不同、不改名、不合并：`ProgressiveDisclosureConfig` 管「是否披露」，`ToolSelectService` 只管「排序给谁参考」。
- **门禁与 changeset**：每批完成跑一次 `pnpm gate`（快档）→ `pnpm gate:rust`（clippy 含）→ 受影响 crate `cargo test`；批次 4 收尾跑 `pnpm gate:full` 一次（已含全量测试，其后不再重复 cargo test）。每批（含 1b）一条 changeset（`minor`）；纯文档/核验步骤（Task 13 Step 2B）不生成 changeset。
- 测试命名 Given-When-Then（`should ... when ...`）；提交 Conventional Commit、无 co-author。

## Review Focus

1. **已加载工具被 deferred 位误滤**——披露开启时模型加载了工具却调不到（现缝隙：`recompute_table` `mod.rs:209-211` 对 `mcp_tools` 内条目无条件置 deferred，不看 `entry.loaded` × 4 适配器过滤）。测试钉在批次 1 Task 1。
2. **重启/恢复后表序跳变击穿缓存**——注意 `session/manager/tests.rs:1497` 的 `expected.sort()` 正在掩盖恢复顺序 bug（`restore.rs:1501` 用持久化原始顺序回放）。测试钉在批次 1 Task 2（该 `.sort()` 必须删除，否则测试永远绿）。
3. **常驻服务器与 enabledTools 叠加**——常驻被误当绕过过滤。测试钉在批次 1 Task 5。
4. **Kimi 声明注入破坏前缀缓存**——官方要求声明消息原样保留（服务端不记忆）；落地为交换锚定合成：插入位置紧跟 select_tools 交换之后、给定（历史, tools）逐字节确定性合成（2026-12-23 核验修正，ADR-10 R3）；首轮 `tool_choice: "required"`（承载字段 `LlmChatParams.tool_choice`，Task 8 定义）。测试钉在批次 2 Task 8。
5. **压缩后公告重复折叠/丢失**——压缩边界重置后 `ToolsDiffInjector` 幂等性。测试钉在批次 1 Task 3（折叠既有测试模式扩展）。

---

## 批次 1：引擎闭环（mirri-core；全部 P0）

> 落地后：连 MCP 的会话，回退档（Chat Completions 线）请求只带目录公告与已加载工具，默认行为即省 token；原生档（Anthropic/Responses，批次 3）的表投影视图见 Task 7a 与 Global「两轴×两视图」。批次 2–4 的注入机制在此之前对回退档（append-only 到顶层 tools 数组——即现状路径）工作。

### Task 1: `recompute_table` 表状态机修正（deferred 位闭环）

**Files:**
- Modify: `rust/crates/mirri-core/src/tool_registry/mod.rs:165-216`（`recompute_table`；deferred 置位在 `:209-211`）
- Test: 同文件 `mod tests`（`:581` 起）

**Interfaces:**
- Consumes: `McpToolEntry { server, tool, loaded }`（`mod.rs:48-56`）、`ToolDefinition { name, description, parameters, deferred }`（`tool.rs:537-554`）
- Produces: 表内条目的 `deferred` 位恒为「仍在延迟目录且未加载」（供批次 3 原生线引用）；`load_mcp_tool`（`mod.rs:396-404`）签名不变。

- [ ] **Step 1: 写失败测试**（现缝隙：披露开启 + `load_mcp_tool("Read")` 后 `loop_tools()` 中 Read 的 `deferred` 仍为 true——被 4 个适配器滤掉）

```rust
#[test]
fn should_clear_the_deferred_flag_when_an_mcp_tool_is_loaded() {
    let mut tm = ToolManager::new();
    tm.register_builtin(Arc::new(EchoTool));
    tm.register_mcp_tool("server-1".to_string(), Arc::new(ReadTool));
    tm.enable_all_registered();
    tm.set_disclosure(true);
    tm.load_mcp_tool("Read");

    let defs = tm.loop_tools();
    let read_def = defs.iter().find(|d| d.name == "Read").unwrap();
    assert!(!read_def.deferred, "loaded tool must not be deferred (adapters filter deferred)");
}
```

- [ ] **Step 2: 跑测试确认红**——`cargo test -p mirri-core --lib tool_registry`（失败于 `assert!(!read_def.deferred)`）。
- [ ] **Step 3: 修 `recompute_table`**——deferred 置位条件改为 `self.disclosure_enabled && self.mcp_tools.get(name).is_some_and(|e| !e.loaded)`（改 `:209-211` 的条件）。
- [ ] **Step 4: 跑测试确认绿**（含既有 `should_include_only_loaded_mcp_tools_when_disclosure_on` 等不回归）。
- [ ] **Step 5: Commit** `fix(tool-registry): clear deferred flag on loaded MCP tools`

### Task 2: 表只增不重排（顺序稳定性）

**Files:**
- Modify: `rust/crates/mirri-core/src/tool_registry/mod.rs`（`recompute_table`）
- Test: 同文件 `mod tests` + 修正 `rust/crates/mirri-core/tests/tools_scope_group.rs` 与 `rust/crates/mirri-core/src/session/manager/tests.rs` 的顺序断言（见 Step 4 清单）

**Interfaces:**
- Produces: `recompute_table` 不再对全表 sort——表序 = 稳定核心段（内置 + 用户工具，字典序排死一次）+ 已加载段（`loaded_mcp_tools` 加载序追加）。`loop_tools()` 返回序保持该不变量。批次 2 的 Kimi 注入与批次 3 的原生线都消费「表序稳定」承诺。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn should_append_loaded_tools_in_load_order_without_reordering_the_stable_core() {
    let mut tm = ToolManager::new();
    tm.register_builtin(Arc::new(EchoTool));
    tm.register_mcp_tool("s".to_string(), Arc::new(WriteTool));
    tm.register_mcp_tool("s".to_string(), Arc::new(ReadTool));
    tm.enable_all_registered();
    tm.set_disclosure(true);
    let before = tm.loop_tools().iter().map(|d| d.name.clone()).collect::<Vec<_>>();
    tm.load_mcp_tool("Write");
    tm.load_mcp_tool("Read");
    let after = tm.loop_tools().iter().map(|d| d.name.clone()).collect::<Vec<_>>();
    assert_eq!(&after[..before.len()], &before[..]);
    assert_eq!(after[before.len()..], ["Write", "Read"]);
}
```

- [ ] **Step 2: 确认红**（现状 sort 使加载段按字典序混入）。
- [ ] **Step 3: 实现**——稳定核心段排序一次 + `loaded_mcp_tools` 逐项 push（`load_mcp_tool` 的 contains 去重已保证无重复）。
- [ ] **Step 4: 既有断言核销清单**（去 sort 后逐一核对）：① `tests/tools_scope_group.rs:2834-2848`（乱序 whitelist 输入期望字典序——稳定核心仍字典序排死，应仍绿；若红，说明实现把核心段做成了「enabled_tools 原序」，修正实现而非测试）；② `:2863-2864`（注释明写 sorted，同①）；③ `src/session/manager/tests.rs:1497-1498` 的 `expected.sort()` **必须删除**——它掩盖恢复顺序 bug（`restore.rs:1501` 按持久化顺序 `set_active_tools`，改后恢复表序 = 持久化时表序，删除 `.sort()` 后该测试才真实生效）；④ `session/manager/tests.rs` 恢复组全跑。
- [ ] **Step 5: Commit** `feat(tool-registry): stable-core + load-order tool table (no re-sort)`

### Task 3: 分桶公告（US6.2）

**Files:**
- Modify: `rust/crates/mirri-core/src/turn_flow/injection/tools_diff.rs`（`ToolsDiffInjector` 注入逻辑）
- Modify: `rust/crates/mirri-core/src/turn_flow/mod.rs:1978-1991`（装配点：传入分桶数据——策略收在装配点，注入器只消费 `catalog` 参数，与 ADR-3-R2「注入器纯函数、策略在装配点」一致）
- Test: `rust/crates/mirri-core/src/turn_flow/injection/tests.rs`（`:893-1074` 既有组，新用例写进该组）

**Interfaces:**
- Produces: `ToolManager::deferred_catalog_by_server(&self) -> Vec<(String, Vec<String>)>`（每服务器一行：server 名 + 未加载工具名列表；服务器序按注册序、工具名字典序）；`ToolsDiffInjector::new` 携带 `catalog: Vec<(String, Vec<String>)>`。首回合公告 = 分桶目录摘要文本块；回合内增量 = 既有 `<tools_added>`/`<tools_removed>` 语义不变（空集不发布）。公告文本含 `select_tools` 指引句（沿用现尾注）。

- [ ] **Step 1: 写失败测试**——首回合（无历史公告）产出分桶块，**断言具体化**：3 工具服务器与 100 工具服务器两份数据，断言 ① 块数恒为 1（每个服务器一行）；② 公告文本总字节数 ≤ 服务器数 × 每行预算 + 指引句长度（100 工具行的工具名列表**裁剪到前 N 个 + `… (100 tools)` 后缀**，N=20——即「不随工具数线性膨胀」有确定断言值）；③ 文本不含任何工具的 description/parameters。

```rust
#[test]
fn should_emit_one_bucketed_line_per_server_with_tool_names_truncated_at_twenty() {
    // Given a ToolsDiffInjector built with catalog [ ("jira", 100 tool names), ("slack", 3) ]
    //   and empty history (memory built like the existing tools_diff tests build it)
    // When inject(memory) runs
    // Then the text contains exactly 2 catalog lines: "jira: <first 20 names> … (100 tools)"
    //   and "slack: <all 3 names>"; total bytes <= 2 * LINE_BUDGET + guidance length;
    //   and no tool description or parameter text appears
}
```

- [ ] **Step 2: 确认红**（现公告无分桶形态）。
- [ ] **Step 3: 实现**——注入逻辑：历史中已见过首回合公告 → 增量 diff；否则 → 全量分桶块。折叠判定沿用 `tools_diff.rs:41-62` 幂等模式。
- [ ] **Step 4: 确认绿**（既有 `tools_diff` 幂等/增量测试不回归）。
- [ ] **Step 5: Commit** `feat(turn-flow): bucketed per-server tool catalog announcement`
- [ ] **Step 6: 同批更新 `select_tools` 工具描述**（`select_tools.rs:38-49`）——描述现指向 `<tools_added>/<tools_removed>` 折叠；分桶首回合后改为同时指向**分桶目录文案**（「工具名见分桶目录与后续增删公告」），保持模型可发现的入口一致；同时钉住 `select_tools` 在稳定核心段的槽位（**固定槽**：随 `names.push("select_tools")` 在核心段尾部、不参与后续 sort——与 Task 2「核心前缀不变」测试对齐）。

### Task 4: `select_tools` → 表加载桥（断线闭环；ToolManager 单真源裁决）

**Files:**
- Modify: `rust/crates/mirri-core/src/tools/select_tools.rs:25-166`（分类逻辑改查 ToolManager）
- Modify: `rust/crates/mirri-core/src/tools/mod.rs:164-181`（`BuiltinToolServices` 增字段）与 `:508-510`
- Modify: `rust/crates/mirri-core/src/scope/agent_scope.rs:238-270`（字面量组装处——`tool_manager` 在 `:190` 已建，同作用域传入）
- Test: `rust/crates/mirri-core/tests/tools_scope_group.rs`（端到端披露组 `:2195` 附近）

**Interfaces:**
- Consumes: `ToolManager`（`mcp_tools`/`loaded`/常驻判定——单真源）、`ToolSelectService::record_usage`（保留）
- Produces: **裁决（2026-12-22，外部评审阻塞项①）**：`select_tools` 的三分类**改查 ToolManager**，不再查 `ToolSelectService.is_deferred/is_loaded`——判定式：未加载 = `mcp_tools` 含名 && `!loaded` && 非常驻；已在集合 = 表内（`cached_table` 含名）；未知 = 注册表内无。`ToolSelectService` **退化为 usage 历史层**（`record_usage` 保留供未来排序；`is_deferred`/`register_deferred`/`build_announcement` 不再被生产消费——`register_deferred` 现状生产零调用，语义由 `ToolManager.mcp_tools` 承接，无需迁移）。「披露未配置」文案改查 `ToolManager.disclosure_enabled`。`BuiltinToolServices` 新增 `tool_manager: Weak<RwLock<ToolManager>>`（**Weak 防 Arc 环**，与 `agent_scope.rs:193` background_gate 同法）；加载命中时 `tool_manager.upgrade()...load_mcp_tool(name)` + `svc.record_usage(name)`。三类文案与全未命中=失败不变。
- **被否决备选**：双向同步（MCP 注册点逐处 `register_deferred` + 双写 disclosure）——评审发现的病灶正是两套状态漂移，同步方案把漂移风险制度化；单真源后 `ToolSelectService` 无状态可漂移。

- [ ] **Step 1: 写失败测试**（端到端：披露开启、注册真实 MCP 工具（**不经 `register_deferred` 手搓**）→ `select_tools` 该名 → `Loaded:` 且 `loop_tools()` 含该工具非 deferred；全未命中 → error）——仿 `tools_scope_group.rs:2195-2222` 组内模式。 **Step 2: 确认红**（现状查 ToolSelectService → 真实 MCP 名落成 Unknown tool，正是评审阻塞项①）。 **Step 3: 实现**。 **Step 4: 确认绿**。 **Step 5: Commit** `feat(select-tools): tool-manager as single source of truth for disclosure state`

### Task 5: config 分档 + 默认开启 + 档位可见（US6.4/6.5）

**Files:**
- Modify: `rust/crates/mirri-core/src/config/mod.rs`（`[progressive-disclosure]` 段：`enabled` 默认 true + `resident_servers: Vec<String>`；挂 `ServerConfig`，参照 `command_fence` 形态 `:152-155, 620-646`）
- Modify: `rust/crates/mirri-core/src/config/wire.rs:501-537`（`KNOWN_CONFIG_TOP_LEVEL_KEYS` + wire 输出分支 + `to_toml_string` 输出）
- Modify: `rust/crates/mirri-core/src/session/manager/mod.rs:435` 邻域（种子进 scope config，参照 `command_fence_config` 链）
- Modify: `rust/crates/mirri-core/src/scope/agent_scope.rs:190-191`（创建 manager 后：`set_disclosure(cfg.enabled)` + `set_resident_servers(cfg.resident_servers)`——**常驻判定下沉 ToolManager**，embedded 层 5 个 MCP 注册点（`embedded_server/mod.rs:4084/4087/5597/5821/5864`、`session/manager/restore.rs:1942`）**零改动**）
- Modify: `rust/crates/mirri-core/src/tool_registry/mod.rs`（新增 `set_resident_servers(Vec<String>)`；`recompute_table` **两处**判定——① 进表 filter（`:175`）：`entry.loaded || self.resident_servers.contains(&entry.server)`，常驻工具注册即入表（等效 loaded）；② deferred 置位（`:209-211`）：仅当「在延迟目录且未加载且非常驻」才 true——两处合起来才是「常驻档」完整语义，只改 ② 常驻工具会留在目录里不进表）
- Test: `rust/crates/mirri-core/src/config/tests.rs`（解析组）+ `rust/crates/mirri-core/tests/tools_scope_group.rs`（分档组）

**Interfaces:**
- Produces: `ProgressiveDisclosureConfig { enabled: bool /* default true */, resident_servers: Vec<String> }`；`AgentScopeConfig.progressive_disclosure_config: Option<Arc<ProgressiveDisclosureConfig>>`（形态对齐 `command_fence_config`，`scope/config.rs:156`）；`ToolManager::set_resident_servers(&mut self, servers: Vec<String>)`（生产注册路径不感知常驻——判定收敛在表重建内，天然满足「过滤先、披露后」）。
- 档位可见（US6.4 第 4 条 / US6.5 第 2 条）：`mirri config-show` 输出与 wire 会话信息补披露档位字段（`progressiveDisclosure: { enabled, residentServers }`，照既有 config 键的 wire 形态）。

- [ ] **Step 1: 写失败测试**（四组）：①未配置 → `set_disclosure(true)` 被调用（默认开启）；②`enabled = false` → 全量可见、MCP 工具 deferred=false、`select_tools` 不进表、公告不产生；③`resident_servers = ["jira"]` → jira 工具注册即入表（等效 loaded）、其它服务器走延迟目录；常驻不绕过过滤（被 mcp.json disabledTools 挡掉的 jira 工具不出现——过滤在连接层已发生）；④`config-show` 输出含 `progressive-disclosure` 档位与常驻清单。
- [ ] **Step 2: 确认红**。 **Step 3: 实现**（config 结构体 + wire 注册 + toml 输出 + session 种子 + agent_scope 应用 + ToolManager 常驻判定 + config-show 输出）。 **Step 4: 确认绿** + `pnpm gate`（config wire 键清单与往返测试同步）。 **Step 5: Commit** `feat(config): progressive-disclosure section (default on) + resident server tier + tier visibility`
- [ ] **Step 6: 配置文档段**（`docs/zh|en/reference/`：`[progressive-disclosure]` 键位 + 关闭披露的幻觉代价 + 回退档缓存代价——US6.4 第 2 条的产品文档义务在开关引入任务落）。

### Task 6: 观测闭环（`llm.tools_snapshot` 发射 + 计量载荷）

**Files:**
- Modify: `rust/crates/mirri-core/src/loop_engine/turn_step.rs:313-318`（`build_chat_params` 之后、`chat_with_retry`（`:319`）之前；**发射走 `wire_recorder.record_op(WireOp::LlmToolsSnapshot{..})`**——wire journal，与 `:359-365` 的 `RequestHeaderChanged` 同形态，非 session 事件）
- Test: `rust/crates/mirri-core/tests/`（驱动 turn 的既有组文件）

**Interfaces:**
- Consumes: wire 类型 `LlmToolsSnapshot { hash, tools }`（`mirri-proto/src/wire.rs:480-485`，已定义未发射；`journal_route.rs:244` 已有测试夹具可复用）。
- Produces: 每步请求组装完成后，若表 hash 相对上步变化 → 发射一次；`hash` = 表序列化 SHA-256 短前缀；`tools` = JSON 数组，每项 `{ "name", "bytes" }`（**`bytes` = 该工具 schema 序列化字节数**——用量计量据此汇总，US6.6 第 2 条的事件流层承载）。
- 用量 UI 汇总（web 会话用量面渲染 tools 占用与缓存命中）：**登记为 F-25 验收配套后续子项**（web 侧，不进本四批引擎计划）；事件流层「可查」本任务闭环。

- [ ] **Step 1: 写失败测试**——构造两步 turn（第一步 2 工具、第二步加载后 3 工具），断言 wire journal 含两次 snapshot 且 hash 不同、`tools[2].bytes > 0`。
- [ ] **Step 2: 确认红**（发射点缺位）。 **Step 3: 实现**（turn_step 发射点 + turn 级 hash 缓存局部状态）。 **Step 4: 确认绿**。 **Step 5: Commit** `feat(loop-engine): emit llm.tools_snapshot with per-tool byte counts`
- [ ] **Step 6: changeset 生成**（批次 1 + 1b 合并一条 `minor`：MCP 会话默认 token 前缀骤降 + 档位可见 + 观测面）。

---

## 批次 1b：历史整形与拦截（US6.3，P1；可与批次 2 并行）

### Task 6b: 区分性拦截（三分支）+ 压缩重置

**Files:**
- Modify: 工具解析失败路径（`rust/crates/mirri-core/src/turn_flow/` 或 `tool_registry` 的调用解析——实施时定位「模型调用了注册表内工具」的错误出口）
- Modify: 压缩边界钩子（`rust/crates/mirri-core/src/turn_flow/mod.rs:2490` 邻域，compaction 发射点同步清状态）
- Test: `rust/crates/mirri-core/tests/tools_scope_group.rs` 披露组

**Interfaces:**
- Consumes: `ToolManager.mcp_tools`（注册表内）与 `cached_table`（表内）与工具策略（E7 禁用面）。
- Produces: 调用未在表内的 MCP 工具时，**三分支判定与文案**：

| 判定 | 条件 | 文案要点 |
|---|---|---|
| 未加载 | 注册表内、延迟目录内、未被策略禁用 | 「该工具可用但未加载，先调用 select_tools 加载再调用」 |
| 已加载但被策略关闭 | `entry.loaded`（或常驻）但被 E7 策略禁用 | 「已加载但不再活跃，请询问用户启用后再调用」 |
| 未知 | 注册表内不存在 | 现状 not found 文案照旧 |

- 压缩重置：压缩事件后 `ToolSelectService` 与 `ToolManager.loaded_mcp_tools` 清空（压缩边界即重置点，模型可重新搜索）。

- [ ] **Step 1: 写失败测试**（三分支各一条断言：①调未加载 mcp__x__y → 文案含 select_tools 指引；②策略禁用已加载工具 → 文案含「询问用户启用」；③压缩后 select_tools 重新可加载同一工具）。 **Step 2: 确认红**。 **Step 3: 实现**（拦截文案在工具解析层按三分支表；重置挂 compaction 事件既有发射点）。 **Step 4: 确认绿**。 **Step 5: Commit** `feat(tool-registry): three-branch intercept for off-table tools + compaction reset`

### Task 6c: 历史契约剥离（US6.3 第 1 条）

- [ ] **Step 1: 核验并落档**——查实历史 `tool_use` 块在 provider 请求中的实际形态（`select_message_builder` 产物 + 各 `convert_messages`），结论落 `docs/specs/tool-calling-context.md` §8（含 file:line）。
- [ ] **Step 2A（若历史块携带完整契约）**：写失败测试（移出集合的工具，其历史消息中契约被剥离）→ 实现（消息构建层剥离 schema，保留调用记录）→ 绿 → Commit `feat(turn-flow): strip contracts of removed dynamic tools from history`。
- [ ] **Step 2B（若现状本就不携带）**：回写规格——US6.3 第 1 条验收措辞澄清（「参数契约」实际指请求内 tools 定义而非历史块内嵌契约）+ requirements 补一条 SDR 记录该澄清（编号顺延）；Commit `docs(spec): clarify US6.3 history-shaping acceptance against verified wire shape`（无 changeset）。
- [ ] 两个分支都必须落档——不允许「核验了但没写下来」。

---

## 批次 2：Chat 线分派（mirri-core/llm.rs + mirri-embedded/providers；P0）

> 2026-12-23 按批次 1 收敛接口重写（本节原 Task 7/7b/7a/8/9 作废，以本节为准）。两路输入：① Kimi 官方文档实抓核验（2026-12-23，platform.kimi.com：use-dynamic-tool-loading / tool-calling-best-practices / use-tool-choice，结论见下方核验修正与 context §8.3）推翻了原计划的三处设想；② 批次 1 落地后的实际接口（`LlmChatParams` 现无 tool_choice 字段；`Llm` trait 有 `as_any` 缝但无注入风格方法；五份适配器 `with_media_capability` 合并 image/video/audio 时丢弃 `dynamically_loaded_tools` 位；公告经 `append_system_reminder` 以 user 角色 `<system-reminder>` 落历史，消息模型无结构化载荷槽位）。
>
> 落地后：Kimi 会话走官方最优（交换锚定 system 声明 + 首轮 `tool_choice: "required"` + 前缀字节稳定）；DeepSeek/GLM 及一切 openai 兼容线保持回退档（append-only 顶层 tools；分桶公告与历史整形照常生效——它们在引擎层，与注入档位正交）。

### 2026-12-23 核验修正（相对原计划；动工依据）

1. **信封形状**：Kimi 动态声明是 `{"role":"system","tools":[<完整 OpenAI 风格 ToolDefinition>...]}`——`tools` 是消息对象的**兄弟字段**，**禁止携带 content**（带了直接 400，`cannot be used with content`）；声明格式与请求顶层 `tools` 完全一致且必须完整（name/description/parameters）。
2. **顶层 tools 不清空**：官方明示动态工具与顶层全局工具**并存**（「核心工具固定在顶层声明，之后不再改动」）。落地形态：顶层 = 稳定核心段（含 `select_tools`）；声明消息 = 已加载 MCP 工具；同一名字不在顶层重复声明（KimiLlm 构造请求时滤除已声明名）。
3. **声明必须原样保留**（服务端不记忆；不保留则连带破坏其后前缀缓存）。**裁决（ADR-10 R3，随 Task 8 Step 6 落档）：交换锚定合成**——声明消息不写入 ContextMemory（消息模型无结构化载荷、既有注入通道只能产 user 角色文本，均不适配），改由 KimiLlm 请求构造时扫描历史**确定性合成**，插入位置紧跟对应 `select_tools` 交换的工具结果消息之后。历史只追加 → 插入点单调后移 → 插入点之前的前缀逐字节稳定；新加载 schema 只付一次（官方语义内的必要代价）。与压缩重置天然自洽：压缩丢弃历史交换、注册表清空加载，两侧同步；历史残留交换而工具已不在表内 → 扫描自然跳过，无幽灵声明。
4. **tool_choice 用字符串枚举**：首轮 `"required"`，其后省略（缺省即 auto；官方措辞「恢复 auto」）。指定函数形式 `{"type":"function",...}` 与思考模式互斥（400），不使用。修改 tool_choice 不破前缀缓存（官方明示）。
5. **K3+ 专属**：K2 全系 `tokenization failed`（context §8.3 已载）；批次 2 不做模型名门控（配 K2 属配置错误，端点报错如实上抛）。
6. **`search_tools` 非官方内置**（官方明示为应用侧自建）：官方最佳实践里它的角色由既有 `select_tools` 承担（稳定核心段钉位，SDR-013），「目录」角色由分桶公告承担。无新增元工具、无新增顶层工具。

### Task 7: 注入风格判别（`ChatInjectionStyle` trait 默认方法）

**Files:**
- Modify: `rust/crates/mirri-core/src/llm.rs`（`ChatInjectionStyle` 枚举 + `Llm` trait 默认方法，`ModelCapability`（`:354-361`）邻域）
- Modify: `rust/crates/mirri-embedded/src/providers/kimi.rs`（`KimiLlm` 覆写返回 `TrailingSystem`）
- Test: `providers/kimi.rs` `mod tests` + core 侧最小 stub（默认值断言）

**Interfaces:**
- Produces:

```rust
/// How dynamic-tool definitions ride a provider's chat requests (ADR-10 §7).
pub enum ChatInjectionStyle {
    /// Kimi official: mid-history system messages carry loaded tool defs
    /// as a sibling `tools` field, anchored after each load exchange.
    TrailingSystem,
    /// Everything else on the Chat Completions line: append-only top-level.
    AppendOnly,
}
```

- **承载裁决（收束原计划「embedded 枚举 vs downcast 先定一种」的悬置）**：枚举与默认方法进 `mirri-core/src/llm.rs`，默认 `AppendOnly`。理由：消费点在 turn_step（引擎侧 tool_choice 门控）——`OpenAILlm` 同时服务 Kimi 与 DeepSeek/GLM，适配器自身无法区分、过滤必须发生在引擎；core 不能依赖 embedded，downcast 无法从 core 命名 embedded 类型。`KimiLlm` 覆写自报 `TrailingSystem`（不经 provider type 透传——`base` 构造时不带 provider type 的既有约束不变，`kimi.rs:42-49`）。

- [ ] **Step 1: 写失败测试**——`KimiLlm`（任意构造）`chat_injection_style()` == `TrailingSystem`；core 侧未覆写 stub == `AppendOnly`。 **Step 2: 红**。 **Step 3: 实现**。 **Step 4: 绿**。 **Step 5: Commit** `feat(llm): chat injection style via provider self-report (kimi trailing-system)`

### Task 7b: `dynamically_loaded_tools` 能力位贯通（原生线合并修正；为批次 3 铺路）

> 2026-12-23 形状修正：原任务设想「构造 `ModelCapability` 处置 `dynamically_loaded_tools: true`」（intrinsic true）**错误**——Anthropic defer_loading 限 Claude 4.5+（context §8.3），intrinsic true 会让 3.x 系列错误进入批次 3 的原生投影。正确形状：位由模型目录/配置声明驱动（models.dev 导入与 config `capabilities` 已产出该位：`model_catalog.rs:219` 解析、`config_factory.rs:219-220` 调用），缺口在适配器合并——`with_media_capability` 五份拷贝只合并 image/video/audio，**丢弃** `dynamically_loaded_tools`。本任务只修原生线两份（anthropic / openai_responses）的合并；Chat 线（openai/kimi）与 Gemini（google）**保持丢弃**——该位语义是「原生 deferred 工具线」，Kimi 的尾部 system 不属于它（批次 3 投影不得作用于 Kimi 线）。

**Files:**
- Modify: `rust/crates/mirri-embedded/src/providers/anthropic.rs`、`openai_responses.rs`（各自 `with_media_capability` 补 `dynamically_loaded_tools |=` 合并）
- Test: 两文件各自 `mod tests` + `openai.rs`/`kimi.rs` 各一条「保持 false」钉子

**Interfaces:**
- Produces: 原生线适配器对目录声明的 `dynamically_loaded_tools` 透传合并（`with_media_capability(resolved)` 后 `capability().dynamically_loaded_tools` 反映 resolved 值）；Chat 线与 Gemini 恒 false（现状保持，测试钉住）。Task 7a（批次 3）的 `projected_tools(native)` 消费此位。

- [ ] **Step 1: 写失败测试**——anthropic/responses：`with_media_capability(ModelCapability { dynamically_loaded_tools: true, ..default })` → capability 报 true；无目录输入时 intrinsic 保持 false。openai/kimi：目录声明 true 也不合并（钉住 Chat 线不吞该位）。 **Step 2: 红**。 **Step 3: 实现**。 **Step 4: 绿**。 **Step 5: Commit** `feat(providers): merge dynamically_loaded_tools capability on native disclosure lines`

### Task 8: Kimi 交换锚定声明 + 首轮 `tool_choice`（TrailingSystem 档）

**Files:**
- Modify: `rust/crates/mirri-core/src/llm.rs`（`LlmChatParams`（`:363-380`）增 `pub tool_choice: Option<ToolChoice>`；`pub enum ToolChoice { Auto, Required }`（derive Debug/Clone/PartialEq/Eq）——**两变体**，相对原计划四变体的裁剪：指定函数形式与思考互斥（官方 400）不设 Function；None 语义由 `Option` 承担不设变体）
- Modify: `rust/crates/mirri-core/src/loop_engine/turn_step.rs`（门控抽纯函数：`chat_injection_style()==TrailingSystem && tools.disclosure_enabled() && 表锚（step_tools 含 select_tools） && first_turn && 回合首步` → `Some(Required)`，否则 `None`——实施修正（fix round 1）：原式「目录非空」用 `loadable_dynamic_tool_names().is_empty()`，该函数不滤常驻/已加载，仅常驻 MCP 服务器的会话会在表内无 select_tools 时被迫 required；门控改为读实际请求表 `step_tools.iter().any(|t| t.name == "select_tools")`，语义 = 「确有可检索物时才强制一次检索」；`build_chat_params`（`:162-175`）增参；`TurnStepDeps` 增 `first_turn: bool`）
- Modify: `rust/crates/mirri-core/src/turn_flow/mod.rs`（TurnFlow 会话级回合计数——与 `resident_tier` 同层的跨回合状态，`run_turn` 入口判定 first_turn 传入 deps；不新增 session 注册表字段）
- Modify: `rust/crates/mirri-embedded/src/providers/openai.rs`（`build_base_request`（`:160-191`）：`params.tool_choice` Some(Required) → 顶层 `"tool_choice": "required"`；Some(Auto) → `"auto"`；None 省略——OpenAI Chat Completions 官方字段，非 Kimi 专属）
- Modify: `rust/crates/mirri-embedded/src/providers/kimi.rs`（`build_request`（`:119-145`）后处理：①扫描序列化 `request["messages"]` 中 `role=="tool" && content 以 "Loaded: " 开头` 的条目（select_tools 结果文本格式为内部契约，`select_tools.rs:243` 钉死）→ 解析该行工具名 → 从 `params.tools` 取完整定义 → 紧随其后插入 `{"role":"system","tools":[...]}`（**无 content 键**）；②顶层 `request["tools"]` 滤除已声明名；③thinking 覆盖不变）
- Modify: 全仓 `LlmChatParams {` 字面量构造点补 `tool_choice: None`（grep 全清单 ~45 处，编译器逐个强制，机械修改）
- Test: `providers/kimi.rs`、`providers/openai.rs` 各自 `mod tests` + `mirri-core` 侧判定函数单测（披露组或 loop_engine 既有组就近落）

**Interfaces:**
- Consumes: `ChatInjectionStyle::TrailingSystem`（Task 7）；`ToolManager::disclosure_enabled`（`tool_registry/mod.rs:1010`）与 `loadable_dynamic_tool_names`（`:1126`）。
- Produces: TrailingSystem 档请求形态——`messages` 中每个 select_tools 交换的工具结果后紧跟 `{"role":"system","tools":[该交换加载的工具完整定义]}`（无 content 键）；顶层 `tools` = 稳定核心段（已声明名滤除）；首回合首请求 `tool_choice: "required"`、其后省略。声明**确定性合成**：给定（历史, params.tools）输出逐字节稳定——前缀缓存的承载。
- 边界自愈性（实施时以测试钉住）：声明名不在 `params.tools`（加载后被移除/服务器断连/重启清空）→ 该声明跳过、也不进顶层（US6.3-1 语义天然成立）；常驻工具无 "Loaded:" 交换 → 恒在顶层；partial 交换被 convert 跳过 → 无声明（降级为顶层可见，可接受）；压缩/重启后历史交换残留而注册表已清 → 扫描自然跳过，无幽灵声明。

- [ ] **Step 1: 写失败测试**（四组）：
  ①kimi 单元：params 含 [user, assistant(tool_calls: select_tools), tool("Loaded: mcp__x__y"), user]，params.tools 含 mcp__x__y 完整定义与核心工具 → request 的 tool 结果后含 `{"role":"system","tools":[mcp__x__y 定义]}` 且无 content 键；顶层 tools 含核心工具、不含 mcp__x__y；输出剔除声明条目后与既有消息逐项相等（前缀保持断言）。
  ②kimi 单元：`"Loaded: mcp__x__y"` 但 params.tools 无该名 → 无该声明、顶层也无；两个交换各自成声明、顺序随历史；select_tools 之外的工具结果不触发声明。
  ③openai 单元：`tool_choice` Some(Required)/Some(Auto)/None 三态序列化（required / auto / 省略）。
  ④core 判定单测：TrailingSystem + 披露开 + 有可加载工具 + 首回合首步 → Some(Required)；任一条件不满足（AppendOnly 风格 / 披露关 / 目录空 / 非首回合 / 非首步）→ None。
- [ ] **Step 2: 红**。 **Step 3: 实现**。 **Step 4: 绿** + `pnpm gate` + `cargo test -p mirri-embedded -p mirri-core`。 **Step 5: Commit** `feat(providers): kimi exchange-anchored tool declarations + first-turn tool_choice (cache-preserving)`
- [ ] **Step 6: 规格回写**（同批落档）：context §8.3 Kimi chat 行补核验注记（信封兄弟字段禁 content、顶层并存、声明原样保留语义、tool_choice 字符串形、K3+；2026-12-23 实抓）；architecture §7 分派表 Kimi 行同步修正 + ADR-10 补 **R3**（交换锚定合成 + 顶层滤除 + ChatInjectionStyle 落 core 承载）；ROADMAP F-25 批次 2 状态回写。
- [ ] **Step 7: 用户文档**（docs/zh|en，gen-docs 技能）：Kimi 档行为——首轮强制一次工具检索、已加载工具以声明消息随会话保留、K2 不适用。
- [ ] **Step 8: changeset 一条（minor）**：Kimi 会话动态工具走官方尾部声明 + 首轮强制检索；其余 Chat 线不变。

### Task 9: 回退档显式化（AppendOnly 回归钉）

**Files:**
- Modify: `rust/crates/mirri-embedded/src/providers/openai.rs`（`convert_tools_to_openai`（`:559-574`）保持 deferred 过滤现状；注释钉住「不重排、只追加」表序契约与四象限表引用——该档下分桶公告与历史整形照常生效，它们在引擎层与注入档位正交）
- Test: 既有 deferred 过滤测试组（`:737` 邻域）内新增

- [ ] **Step 1: 写回归钉测试**——两份 params（tools 前缀相同、后者尾部多一工具）→ 序列化 tools 数组前者为后者前缀（逐项相等；钉住序列化层不引入排序——表序保证来自批次 1 Task 2）。 **Step 2a: 若红**——现状缺陷，回批次 1 修表序。 **Step 2b: 若绿**——作回归钉。 **Step 3: Commit** `test(providers): pin append-only prefix stability on the chat fallback tier`

---

## 批次 3：原生档（mirri-embedded/providers/{anthropic,openai_responses}.rs；P1）

> 落地后：Claude / OpenAI Responses / Kimi Responses / DeepSeek-flash Responses 会话用各家官方 defer_loading 语义；deferred 工具的定义随请求发送（服务端检索展开）。

### Task 7a: 按传输线的表投影（批次 3 前置；外部评审阻塞项②；2026-12-23 自批次 2 节迁入并按核验修正）

> 批次 1 的 `loop_tools()` 语义（披露开启时未加载 MCP 不进表）与批次 3 原生档需求（未加载工具**必须随请求发送**、带 `defer_loading: true`，供服务端检索）矛盾。本任务把「表」拆为两层：`cached_table`（回退档视图，语义不变）+ 按能力位的**投影视图**（原生档）——表状态机仍为唯一真源，投影不引入第二状态。**2026-12-23 核验补充**：能力位经批次 2 Task 7b 的合并修正后由模型目录/配置声明驱动（Claude 4.5+ / gpt-5.4+ 系在目录声明该位）——未声明模型保持回退档视图，这是 defer_loading 模型门槛的正确承载，不是缺陷。

**Files:**
- Modify: `rust/crates/mirri-core/src/tool_registry/mod.rs`（新增 `pub fn projected_tools(&self, native: bool) -> Vec<ToolDefinition>`——`native=false` 直接返回 `cached_table.clone()`；`native=true` = 稳定核心 + **全部合格 MCP**（未加载 `deferred: true`，已加载 false，常驻 false））
- Modify: `rust/crates/mirri-core/src/loop_engine/turn_step.rs:270-282`（组装点：按 `llm.capability().dynamically_loaded_tools`（批次 2 Task 7b 贯通）选 `projected_tools(native)`——与同块 ReadMediaFile 能力裁剪同一模式与位置，`step_tools` 现取 `loop_tools()` 于 `:271`）
- Test: `rust/crates/mirri-core/tests/tools_scope_group.rs` 披露组

**Interfaces:**
- Consumes: `ModelCapability.dynamically_loaded_tools`（目录/config 声明 → 批次 2 Task 7b 的原生线合并 → `capability()`）。
- Produces: `projected_tools(native: bool) -> Vec<ToolDefinition>`；批次 3 的 `convert_tools_to_anthropic/responses`（Task 10/11）消费的就是投影输出——**不在 provider 里凭空造 deferred 工具**（表状态机为真源的承诺兑现）；回退档与 Kimi 线（TrailingSystem 只注入已加载）继续吃 `native=false` 投影。
- 分工钉死：**表投影在 core（turn_step），线型序列化在 embedded（convert_tools_to_*）**——与架构 §7「分派位置」描述对齐，避免两批实施者各做一半。
- 语义钉死：常驻工具在两个投影视图都在表内且 `deferred=false`（与 US6.5 一致）。

- [x] **Step 1: 写失败测试**——同一 ToolManager（Echo 内置 + Read 未加载 + Write 已加载，披露开启）：`projected_tools(false)` 不含 Read；`projected_tools(true)` 含 Read 且 `deferred == true`、Write `deferred == false`、常驻服务器工具恒 false。turn_step 层：mock llm 能力位 true/false 各断言传给 `build_chat_params` 的 tools 为对应投影。
- [x] **Step 2: 红**。 **Step 3: 实现**。 **Step 4: 绿**（既有回退档路径全部不受影响——`projected_tools(false)` 与现 `loop_tools()` 逐项相等断言）。 **Step 5: Commit** `feat(tool-registry): capability-gated table projection for native disclosure lines`
- 落地后注意：US6.3-1 措辞需二次 SDR（未加载 schema 会随请求发送）——F-25 已登记开放项。

### Task 10: Anthropic defer_loading + cache_control

**Files:**
- Modify: `rust/crates/mirri-embedded/src/providers/anthropic.rs:249-255, 776-788`
- Test: 同文件 `:866-943`（cache_control 断言组）

**Interfaces:**
- Consumes: `ToolDefinition.deferred`（批次 1 语义：未加载 → true）。
- Produces: deferred 工具映射为 `{"name","description","input_schema","defer_loading": true}`（`convert_tools_to_anthropic` **保留** deferred 条目而非过滤）；`cache_control` 断点只打**最后一个非延迟工具**——现状 `set_cache_control(last_tool)`（`:249-252`）在现状下不违规（deferred 已被 `:779` filter），**本任务保留 deferred 后** `last()` 可能落在延迟工具上、才与官方约束冲突，故同批改为跳过 deferred 取 last non-deferred；至少一个工具非延迟由稳定核心内置工具天然满足（测试钉住）。

- [x] **Step 1: 写失败测试**——mixed 表（Echo 非 deferred + Read deferred）：`request["tools"]` 中 Read 带 `defer_loading: true` 且仍在数组中；`cache_control` 在 Echo 上；既有 `count_cache_control == 3` 断言（`:943`）**会因 tools 数变化成为回归**——按新形态更新期望值并在注释说明。 **Step 2: 红**。 **Step 3: 实现**。 **Step 4: 绿**。 **Step 5: Commit** `feat(providers): anthropic defer_loading + cache_control on last non-deferred tool`

### Task 10b: Anthropic `tool_search_tool_bm25`（2026-12-24 闭合）

- [x] 当存在 `defer_loading` function 时于 `tools` 首部注入 `tool_search_tool_bm25_20251119`；`cache_control` 仍只打在最后一个非 deferred function 上；与 Responses `tool_search` 对称。

### Task 11: Responses 线 tool_search / defer_loading（OpenAI / Kimi / DeepSeek-flash）

**Files:**
- Modify: `rust/crates/mirri-embedded/src/providers/openai_responses.rs:129-151, 487-506`
- Test: 同文件 `:520-627` 组

**Interfaces:**
- Produces: `convert_tools_to_responses` 保留 deferred 条目并加 `"defer_loading": true`；存在 deferred 条目时注入 `tool_search` 工具条目（官方 schema）；Kimi Responses 变体（provider config kimi + responses 线）的 `namespace` 工具类型与 `additional_tools` input item——**若官方字段与 OpenAI 主线冲突，按 provider config 拆独立请求构造分支，不共用 convert 函数**。

- [x] **Step 1: 写失败测试**——deferred 表：请求 tools 含 tool_search 条目 + deferred 工具带 defer_loading 且不被过滤；非 deferred 照旧。Kimi Responses 分支：`additional_tools` item 形态断言（**开放**：Responses 线 Kimi 变体未接线，见 F-25 开放项）。 **Step 2: 红**。 **Step 3: 实现**。 **Step 4: 绿**。 **Step 5: Commit** `feat(providers): responses-line tool_search + defer_loading`

### Task 12: DeepSeek-flash 双端点（Responses 兼容；Anthropic 兼容留开放项）

- 范围：DeepSeek-flash 走 `type = "openai_responses"` 端点（provider config 组合，无新适配器）；Anthropic 兼容端点接线**登记为 F-25 开放项**（ROADMAP 已登记，本计划不排）。
- [x] provider config 样例 + 文档（`docs/zh|en/configuration/providers.md`）+ changeset（2026-12-24，`feat/dynamic-tool-call-s2`）。

---

## 批次 4：Gemini 兜底（mirri-embedded/providers/google.rs；P2）

### Task 13: `added_tools` 路径核验 → 实现 or 回退档

- [x] **Step 1: 核验**（2026-12-24）：Interactions API 承载原生 deferred/search；Mirri `generateContent` 无 `added_tools` 中途路径 → context §8.3 + ADR-10-R4。
- [ ] **Step 2A（若通）** — 不适用。
- [x] **Step 2B（若不通）**：回退档已钉（`google.rs` 注释 + 既有 deferred 过滤测试）；`docs(spec)` 回写，无用户可感知 changeset。

### Task 14: 验收测量与收尾（四批共同出口）

- [x] **Step 1**: 代理验收——`session_group` `llm.tools_snapshot` 集成测试 + architecture §7 bytes 口径；大规模 Jira 脚本未入库（登记为运维可选复测）。
- [x] **Step 2**: ROADMAP F-25 四批闭环登记 + `context §8` 落地注记（2026-12-24）。
- [ ] **Step 3**: `pnpm gate:full` **一次**（执行者于合入 `main` 前跑绿）。
- [x] **Step 4**: changeset 齐备（批次 3 `minor` + DeepSeek 文档 `patch`）；`git status` 清场由执行者确认。

---

## 批次依赖与并行性

- **Task 1 → 2**（同文件同函数，串行）；**Task 3、4** 依赖 Task 1/2 的表语义（3、4 之间可并行：不同文件）；**Task 5** 依赖 1，与 3/4 可并行；**Task 6** 依赖 2，可与 3/4/5 并行收尾；批次 1b 依赖 Task 4（加载桥）与 Task 5（开关），与批次 2 可并行。
- 批次 2（2026-12-23 重写版）依赖批次 1 全部；批次 3 依赖批次 2 的 Task 7/7b（注入风格与能力位）+ 本节 Task 7a（表投影）+ 批次 1（deferred 语义）；批次 4 独立于批次 3（可并行）。
- 每批一个 worktree 分支（`parallel-worktree-execution` 流程），批内 commit 常规化，合回主线走 squash（用户已授权的工作流；**merge 由人执行**）。

## 未来方向适配性说明（不在本计划，登记 F-26）

内置工具未来也可能进入延迟目录（ROADMAP F-26）。四批架构对该方向的适配性：

- **可直接承载的部分**：披露状态机（表序/加载/公告/压缩重置）、`select_tools` 加载桥、注入分派（分派只看「表内/表外」，不看工具来源）——均源无关；Cursor 实测目录公告（~26.7K）与 Mirri 当前宽白名单（~64.7K）的差距也印证「目录 vs 摊平」才是主变量，内置/MCP 归属不是。
- **需要扩展的部分**：①「延迟资格」现硬编码为 MCP 来源（`recompute_table` 与 `loadable_dynamic_tool_names` 只扫 `mcp_tools`）——改为注册时逐工具携带延迟标记；②常驻分档语义从「服务器」扩到「工具名」；③`select_tools` 描述里的公告指引文案同步。
- **分叉不采纳**：Cursor 的 GetDynamicTools/CallDynamicTool 两元工具统一入口 = ADR-10 已否决的元工具代理路线（丢失参数强校验，与 E2 冲突）；Cursor 自己的首发目录也仍列 11 个直接工具（与我们内置常驻同理），其动态命名空间主要是为 MCP 与大型子工具集服务。
- **触发条件**（未排期）：内置工具数再增长、或实测某内置工具（如 Task* 三件套、WebSearch）schema 占用显著时立项；前置核验：协作门控（7 个 Collaboration*）与能力门控（ReadMediaFile）与延迟标记的叠加优先级。
