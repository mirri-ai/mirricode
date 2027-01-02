# Read 批量读设计（F-ADR-1）

> v0.1 · 2026-12-16 · 与 dsh-ops `ops_read_files` 对齐的 Mirri 投影（扩展 `Read`，不新增平行工具名）。

## 决策摘要（2026-12-16 直觉形状对齐；**模型可见入口已由 SDR-002 换新**）

1. **统一入口（模型可见，SDR-002 起）**：顶栏 `path` + 可选 `offset` / `limit`；每调用单文件。遗留 `reads[]`/`from_line`/`max_lines` 等仅经管线升格，不在 schema 并列暴露。
2. **机读尾**：每次成功结果正文后固定 `<<<read_meta>>>` 块，块内为 **紧凑 JSON**（`serde_json::to_string` 风格，非 pretty-print）；含 `items[].revision`、`next_from_line`、`batch_complete`、`pending_from_index`。尾部计入 `MAX_BYTES` 可见预算，截断时 **body 可缩、meta 块必须完整保留**。
3. **两层截断与续读（输出 meta）**：文件级 `complete` / `next_from_line`；批次级 `pending_from_index`。续读入参使用 `offset = next_from_line` 或 `offset: 1` 翻页（见 [tool-calling-builtin-tools.md](../tool-calling-builtin-tools.md) §1.1）。wire 单文件调用下 meta 多为单 `items` 元素；内部批处理路径仍可能产生多 `items`（回放/测试）。
4. **字节预算**：整批可见输出共享 `MAX_BYTES`（50_000）。
5. **正文分隔**：`--- path ---` + 行号正文。

## 非目标

- 不取消单文件 1000 行 / 100 KiB 整文件闸。
- 不在 read 字符串内嵌 JSON machine block（note 文案契约先行）。

### SDR-001（2026-12-16）：schema 与 wire 遗留形状分层 — **已由 SDR-002 取代**

**状态**：本文档内关于模型可见 `reads[]` 的决策**不再有效**；现行裁决见 SDR-002 与 [tool-calling-builtin-tools.md](../tool-calling-builtin-tools.md) SDR-015。下文本仅作历史归档。

**动机**：模型只应学习一种直觉形状；同时避免旧会话、录制回放里的遗留参数在无迁移时失效。

**决策（历史）**：schema 曾仅 `reads[]`；遗留顶栏在管线前升格。

### SDR-002（2026-12-30）：单文件顶栏 `path`/`offset`/`limit`

**动机**：对齐 Cursor 式 Read；去掉每轮内的多文件 `reads[]` 批形状教学。

**决策**：

- 工具 schema（模型可见）仅声明 `path`（绝对路径）、`offset`、`limit`。
- 遗留 `reads[]`（首项）、`files[]`（首项 path）、`from_line`/`max_lines`、`line_offset`/`n_lines` 在标准管线 schema 校验**之前**升格为 `path`/`offset`/`limit`。
- 多元素 `reads[]` 单次调用拒绝；多文件用并行多次 `Read`。
- 输出 `<<<read_meta>>>` 契约（含 `items[].from_line` 等**结果字段**）不变；权限/敏感文件链仍解析遗留 `reads[]` 路径。

**非目标**：不在 schema 中恢复 `reads[]`。