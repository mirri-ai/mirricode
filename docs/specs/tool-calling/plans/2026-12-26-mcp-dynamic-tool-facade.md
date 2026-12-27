# MCP 统一 façade（F-27 / SDR-015）

**Goal:** 功能闭环（发现 → 校验 → 执行）+ 模型感知闭环（表内只见两入口、失败可行动）+ Web 卡片闭环。

## Task 1 — 规格（✅）

- US6.7、SDR-015、ADR-10-R5、ROADMAP F-27

## Task 2 — 引擎（✅ 核心）

- `[progressive-disclosure] mcpUnifiedFacade`（默认 true，披露关闭时强制 false）
- `tools/mcp_facade.rs`：`GetDynamicTools`、`CallDynamicTool`
- `ToolManager`：façade 钉表、`mcp_append` 空、解析/拦截文案

## Task 3 — Web 工具卡片（✅）

- `lib/mcpToolDisplay.ts`：分类、摘要、chip
- `McpDynamicTool.vue` + `toolRegistry` 路由
- i18n en/zh；`test/mcp-tool-display.test.ts`

## Task 4 — 验证（✅ 自动化 / ⏳ 手工）

- [x] `pnpm --filter @mirri-ai/mirri-web exec vitest run test/mcp-tool-display.test.ts`
- [x] `cargo test -p mirri-core --lib facade`（表投影 + 注入尾注 + 解析 + prepare 展开/策略/校验）
- [x] `.changeset/mcp-unified-tool-facade.md`（minor）
- [ ] 手工：Jira MCP 会话走 CallDynamicTool，卡片显示 namespace › tool
- [x] `pnpm gate`、`pnpm gate:rust`
- [ ] `pnpm gate:full`（全量测试套件，合入前）

## Task 5 — 跟进（开放）

- Kimi 交换锚定声明在 façade 下从 `select_tools`/`Loaded:` 迁移到 `CallDynamicTool` 语义（原生/Chat 投影一致性）
- builtin-tools 规格补 `GetDynamicTools` / `CallDynamicTool` 契约段落