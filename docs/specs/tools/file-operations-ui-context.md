# File operations UI — context snapshot

> 快照日期：2026-12-22 · 只述代码事实与差距，不含决策（决策见 [file-operations-ui-design.md](file-operations-ui-design.md)）。
> 引擎侧契约事实（reads[] / changes[] / revision / 机读尾块）不在此重复，见 [file-operations-context.md](file-operations-context.md)（快照 2026-12-16）。

## 1. 前端现状（apps/mirri-web，desktop 复用同一 SPA）

| 能力 | 落点 |
| --- | --- |
| 工具渲染器分发（read → 通用卡） | `apps/mirri-web/src/components/chat/tool-calls/toolRegistry.ts:14-24`（read 无专用渲染器，落 `GenericTool.vue`；edit/write/multi_edit → `EditTool.vue`） |
| Read 折叠摘要（读旧单文件键 `path`/`offset`/`limit`） | `apps/mirri-web/src/lib/toolMeta.ts:231-240`（`case 'read'`；`reads[]` 形态无命中 → `fallback()` 截断 JSON 串，`toolMeta.ts:227`） |
| Write/Edit 摘要 | `toolMeta.ts:241-249`（write → `path 已创建`；edit → `path`；不识别 `changes[]`） |
| Read chip（按输出行数计数，含尾块 3 行） | `toolMeta.ts:324-331`（`case 'read'` chip 分支） |
| Edit/Write chip（正则抓输出文本 `+N −M`） | `toolMeta.ts:332-354` |
| Edit diff（只认 `old_string`/`new_string`，`changes[]` 恒 null） | `apps/mirri-web/src/lib/toolDiff.ts:25-42`（`buildEditDiffLines`；write 一律 null） |
| diff 计算（LCS，前端同步） | `apps/mirri-web/src/lib/diffLines.ts:46-53` |
| 工具事件投影（args 原样透传） | `apps/mirri-web/src/api/daemon/agentEventProjector.ts:1538-1571`（started）、`:1596-1628`（result） |
| 视图模型（arg JSON 序列化） | `apps/mirri-web/src/composables/messagesToTurns.ts:834-870`（`:851` `JSON.stringify(input)`） |
| wire 类型（args/output 均 `unknown`，无 reads[]/meta 类型） | `packages/protocol/src/events.ts:649-708` |
| `display` 元数据（仅审批通道下发；`tool.call.started` 不携带，protocol 类型存在但无生产者） | `rust/crates/mirri-core/src/session/event_projection.rs:397-424`（started 无 display）；审批携带点 `approval_payload.rs`；消费点 `apps/mirri-web/src/lib/approvalDisplay.ts:64-73` |

## 2. 引擎侧锚点（前端消费的契约事实）

| 事实 | 落点 |
| --- | --- |
| 机读尾块分隔符常量（`<<<read_meta>>>` 等） | `rust/crates/mirri-core/src/tools/file_io_meta.rs:5-10` |
| `read_meta` items[] / 批次字段构造 | `file_io_meta.rs:123-149`（`path`/`revision`/`from_line`/`to_line`/`total_lines`/`complete`/`next_from_line` + `batch_complete`/`pending_from_index`） |
| `edit_meta` / `write_meta` 字段构造 | `file_io_meta.rs:151-165`（`path`/`revision`/`hunks_applied`；`path`/`revision`/`bytes_written`） |
| `revision_mismatch:` 错误文案（当前不符变体） | `rust/crates/mirri-core/src/tools/edit.rs:294`、`rust/crates/mirri-core/src/tools/write.rs:238`（`(revision {expected}, current {current})`） |
| `revision_mismatch:` 错误文案（文件不存在变体） | `rust/crates/mirri-core/src/tools/write.rs:220`（`(revision {expected}, file does not exist)`，无 current 值） |
| 批内单文件失败只进正文不进 `items[]` | `rust/crates/mirri-core/src/tools/read.rs:695-702`（错误写段头 + 消息，meta 仅 push 成功项，`read.rs:718-726`） |
| 段头 / 行号格式（`--- {path} ---`、`{lineNo}\t{content}`） | `rust/crates/mirri-core/src/tools/read.rs:684`（段头）、`:305-307`、行号 `:477`/`:493` |
| 预演（dry_run）也追加 edit_meta（revision = 写前值） | `rust/crates/mirri-core/src/tools/edit.rs:353-367` |
| 截断时尾块剥离保全 | `rust/crates/mirri-core/src/tool_result_truncation.rs:178`（`peel_machine_meta_tail`） |
| 批内单文件错误 inline 呈现（不整体失败） | builtin-tools §1.1 输出契约（错误面注） |

## 3. 差距（引擎已供 / 前端未消费）

- `reads[]` 参数形态：前端零解析（`apps/mirri-web/src` 全库无 `arg.reads` / `read_meta` 命中，grep 2026-12-22）→ Read 摘要退化为截断 JSON。
- 三类机读尾块：前端零解析零剥离 → 原样出现在展开体，且污染 Read chip 行数计数。
- `changes[]`：`buildEditDiffLines` 只认旧键 → Edit diff 恒失效（无 diff、无 `+A −B` chip）。
- `revision_mismatch` 冲突：纯文本英文错误码呈现，无结构化形态。
- `display`（`file_io`）：protocol 类型存在（`packages/protocol/src/events.ts:656`）但现网无生产者——只在审批通道下发；工具调用事件不携带（`event_projection.rs:397-424`）。多文件摘要从参数自解析（设计已裁决不消费 display）。
- 回放路径：REST 快照的 `input` 保留 legacy 参数形态（无 `reads[]`）；旧会话降级需回退旧键解析（`toolMeta.ts:231-240` 现行为）。
- 流式路径：运行中结果为增量行数组（`agentEventProjector.ts:1580-1593`），尾块解析只能在终态后进行。
