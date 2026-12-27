# Read 批量读设计（F-ADR-1）

> v0.1 · 2026-12-16 · 与 dsh-ops `ops_read_files` 对齐的 Mirri 投影（扩展 `Read`，不新增平行工具名）。

## 决策摘要（2026-12-16 直觉形状对齐）

1. **统一入口（模型可见）**：工具定义仅 `reads[]`（单文件 = 长度 1）；每项 `from_line` / `max_lines`（禁止 `from_line: 0`）。不在 schema 中暴露遗留顶栏字段。
2. **机读尾**：每次成功结果正文后固定 `<<<read_meta>>>` 块，块内为 **紧凑 JSON**（`serde_json::to_string` 风格，非 pretty-print）；含 `items[].revision`、`next_from_line`、`batch_complete`、`pending_from_index`。尾部计入 `MAX_BYTES` 可见预算，截断时 **body 可缩、meta 块必须完整保留**。
3. **两层截断与续读**：文件级 `complete` / `next_from_line`；批次级 `pending_from_index`（人话 note 可重复，不作唯一来源）。`batch_complete: false` 时：`items` 中已有该 path 且 `complete: false` → 下轮对该 path 使用 `from_line = items[k].next_from_line`；`pending_from_index` 指向的下标在 `items` 中**无**对应条目（批次字节预算在该文件开始前用尽）→ 下轮 `reads` 从该下标切片，各条目保留原 `from_line` / `max_lines`。
4. **字节预算**：整批可见输出共享 `MAX_BYTES`（50_000）。
5. **正文分隔**：`--- path ---` + 行号正文。

## 非目标

- 不取消单文件 1000 行 / 100 KiB 整文件闸。
- 不在 read 字符串内嵌 JSON machine block（note 文案契约先行）。

### SDR-001（2026-12-16）：schema 与 wire 遗留形状分层

**动机**：模型只应学习一种直觉形状（`reads[]`）；同时避免旧会话、录制回放里的顶栏 `path`/`files` 在无迁移时整批失效。

**决策**：

- 工具 schema（模型可见）仅声明 `reads[]` 及每项内的 `from_line` / `max_lines`。
- 遗留顶栏 `path` / `files` / `line_offset` / `n_lines` 仅在**标准工具调用管线**中、JSON schema 校验**之前**的参数规范化阶段接受，并升格为 `reads[]`。
- 未经该规范化阶段的调用（例如对工具实现的直连执行、未跑同一步骤的回放注入）必须使用已规范化的 `reads[]`；否则按无效参数拒绝。

**非目标**：不在 schema 中并列暴露 `path` 与 `reads[]` 两套顶栏形状。