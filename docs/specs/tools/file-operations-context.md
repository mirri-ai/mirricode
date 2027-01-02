# File operations — context snapshot

> 快照日期：2026-12-29 · 只述代码事实与差距，不含决策（决策见 `file-batch-read-design.md`、`edit-cas-design.md`）。

## Read / Edit（rust `mirri-core`）

| 能力 | 落点 |
| --- | --- |
| 单文件读 `path`/`offset`/`limit`、遗留 `reads[]` 升格、字节预算、`<<<read_meta>>>` | `rust/crates/mirri-core/src/tools/read.rs`、`file_io_meta.rs`、`tool_registry/arg_converter.rs` |
| `StrReplace` 四参（`Edit` 调用/配置别名）、`<<<edit_meta>>>` | `rust/crates/mirri-core/src/tools/edit.rs`、`tool_registry/mod.rs` |
| 模型上下文截断 | `rust/crates/mirri-core/src/tool_result_truncation.rs`（保留 Read/Edit meta 尾） |
| 进度 | `file-operations-ROADMAP.md` |

## 待对齐文档

- ~~`docs/specs/tool-calling-builtin-tools.md` §Read / §Edit 仍为旧契约（ROADMAP F-4）~~ 已对齐（2026-12-16，SDR-012；§0.2 / §0.6 / §1.1 / §1.3 按本页能力重写）。