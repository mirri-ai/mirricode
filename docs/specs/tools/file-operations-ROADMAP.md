# File operations (batch read, edit CAS) — ROADMAP

> 规格正文：`file-batch-read-design.md`、`edit-cas-design.md`、`write-cas-design.md`；现状盘点：`file-operations-context.md`（快照 2026-12-16）。

| ID | 优先级 | 项 | 状态 |
| --- | --- | --- | --- |
| F-1 | P0 | `Read` 支持 `files[]`（1–32、有序、批次字节预算、pending note） | ✅ 已落地（rust `read.rs`） |
| F-2 | P0 | `Read` note 返回 `File revision (sha256)` | ✅ 已落地 |
| F-3 | P0 | `Edit`：`revision` + `changes[]`（≤100 原子 hunks）+ `dry_run` | ✅ 已落地（rust `edit.rs`；wire 遗留经规范化升格，见两设计文档 SDR-001） |
| F-4 | P1 | 回写 `tool-calling-builtin-tools.md` §Read/§Edit 契约 | ✅ 已落地（§0.2/§0.6/§1.1/§1.3 按现形重写，SDR-012） |
| F-4b | P0 | `reads[]` + `<<<read_meta>>>` + `changes[]`/`revision` + `<<<edit_meta>>>`（schema 仅 canonical；wire 遗留经管线规范化） | ✅ 已落地 |
| F-5 | P1 | BM-01 类字节/轮次基准（诚实记录，非硬性 40%） | 开放 |
| F-6 | P1 | deferred 文档 reader（`SelectTools`） | 开放 |
| F-7 | P2 | `Write` + `revision` CAS + `<<<write_meta>>>`（schema 仅 canonical；wire 遗留 `expected_revision` 经管线规范化，见 `write-cas-design.md` SDR-001） | ✅ 已落地（rust `write.rs`） |
| F-8 | P2 | 审计保留路径组件 | 开放 |
| F-9 | P2 | Bash 描述中 shell 惯用语翻译行仍教 `Read` 旧参数名（`'line_offset': A, 'n_lines': B-A+1`，bash.rs 描述原文）——wire 层仍可用，但与 canonical `reads[]` 口径不一致，需随措辞统一裁决 | ✅ 已落地（Bash + PowerShell + Read notes + reference tools；wire legacy unchanged） |
| F-10 | P0 | Read/Write/Edit 前端展示重设计（尾块解析层 + Read 专用卡片 + Edit diff 恢复 + Write 操作种类 + 冲突结构化；设计见 [file-operations-ui-design.md](file-operations-ui-design.md)（含 SDR-004），提案 P-032） | ✅ 已落地（web 尾块解析层 + ReadTool/ConflictBlock 组件群；F-10a/b/c 一批交付） |