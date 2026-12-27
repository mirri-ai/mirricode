# Edit CAS 与多 hunk 设计（F-ADR-2）

> v0.1 · 2026-12-16

## 决策摘要（2026-12-16 直觉形状对齐）

1. **`revision`**：与 `read_meta.items[].revision` 同键；`revision: "any"` 跳过 CAS（不安全）。
2. **`changes[]`（模型可见）**：`old` / `new` / 可选 `all`；工具 schema 仅暴露 `path` + `changes[]` + 可选 `revision` / `dry_run`（见 SDR-001）。
3. **错误**：`revision_mismatch:` 固定前缀；提示 re-Read + 复制 meta。
4. **成功尾**：`<<<edit_meta>>>`（紧凑 JSON）含 `revision`（成功写盘后为新值，dry run 为当前值）、`hunks_applied`（仅统计实际执行了替换的 change 数，跳过 old==new）。
5. **`dry_run`**：校验 + 计数，不写盘；同样附加 `<<<edit_meta>>>`；CRLF / `file_mutation_guard` 行为不变。

### SDR-001（2026-12-16）：schema 与 wire 遗留形状分层

**动机**：与 Read 对齐——模型只见 `changes[]`，旧 wire 仍可经管线迁移。

**决策**：

- 工具 schema 使用 `revision`（与 `read_meta.items[].revision` 同语义）；不再在 schema 中暴露 `expected_revision`、`edits[]`、顶栏 `old_string` / `new_string`。
- 遗留 `edits` / 顶栏 `old_string` / `new_string` / `expected_revision` 仅在标准工具调用管线的参数规范化阶段接受，并映射为 `changes[]` / `revision`。
- 未经规范化阶段的调用必须使用 canonical 形状，否则拒绝。

**与 F-3 表述**：多 hunk 载体名为 `changes[]`（≤100，原子应用）；`edits[]` 仅作 wire 遗留别名，不作为对外 schema 名称。