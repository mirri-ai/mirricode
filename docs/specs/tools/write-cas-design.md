# Write CAS（`revision`）设计（F-7）

> v0.1 · 2026-12-21

## 决策摘要

1. **`revision`**：与 `read_meta.items[].revision` / Edit 同契约；`revision: "any"` 跳过 CAS（不安全）。
2. **错误**：`revision_mismatch:` 固定前缀，措辞结构与 Edit 一致；文件不存在时提示省略 `revision` 新建。
3. **成功尾**：`<<<write_meta>>>`（紧凑 JSON）含 `path`、`revision`（overwrite 为写后内容哈希；append 由写后重读计算，重读失败时为 `null`，语义=未知，下次变更前应 re-Read）、`bytes_written`。append 的 revision 是基于 CAS 读时刻快照（或写后重读）计算的文件全量哈希——外部并发写入会使其失效，下一次 CAS 会以 revision_mismatch 告警（fail-safe，不会写入错误数据）。
4. **CAS 读在锁内**：前置读取在 `FileMutationGuard` 内、紧贴写入执行；残余 TOCTOU 窗口为纳秒级，与 Edit 取舍一致（`file_mutation_guard.rs` "Known residual gaps"）。
5. **盲写语义**：不带 `revision` 的 overwrite 仍是盲覆盖（不读旧内容）；**append 例外**——为输出成功尾的 revision 需在写后重读全文（已知代价：大文件追加有一次整读 + 内存峰值；换取与 Read/Edit 一致的 revision 契约）。CAS 为 opt-in。

### SDR-001（2026-12-21）：schema 与 wire 遗留形状分层（对齐 edit-cas SDR-001）

**动机**：F-7 原文为「`Write` 同级 `expected_revision`」；落地为 canonical `revision`，与 Read/Edit 的 revision 契约统一。

**决策**：

- 工具 schema 暴露 canonical `revision`（可选 string）；`expected_revision` 仅在标准工具调用管线的参数规范化阶段（`arg_converter`）接受并升格为 `revision`（两者同现时 canonical 胜出）。
- 未经规范化阶段的调用必须使用 canonical 形状，否则拒绝。
- F-7 表述与落地形状的差异以本 SDR 为准。
