# Edit / StrReplace 文件替换设计（F-ADR-2）

> v0.2 · 2026-12-29

## 决策摘要（当前终态）

1. **注册名 `StrReplace`**：模型可见 builtin 为单次精确子串替换；参数 `path` + `old_string` + `new_string` + 可选 `replace_all`（默认 `false`）。
2. **唯一性**：`old_string` 须在文件中唯一，除非 `replace_all: true`；`old_string` 与 `new_string` 必须不同且 `old_string` 非空。
3. **`Edit` 遗留别名**：工具调用名、agent profile 白名单、部分权限规则中的 `Edit` 解析为同一 builtin（与 `StrReplace` 等价）；不再接受旧多 hunk `changes[]` wire。
4. **成功尾**：写盘成功后仍附 `<<<edit_meta>>>`（`path` / `revision` / `hunks_applied`，其中 `hunks_applied` 恒为 1）。
5. **并发**：同路径 `file_mutation_guard` 串行 + 写前内容校验（与 F-ADR-2 并发设计一致）；**不再**要求模型传入 `revision` CAS。
6. **文本/binary 边界**：与 Read 一致——含 NUL 或非 UTF-8 内容拒绝写盘（`StrReplace refused '{path}': …`）；非法 UTF-8 在读入阶段由 `read_text` 失败 + 分诊文案处理。

### SDR-003（2026-12-29）：StrReplace 与 Read 同标尺拒绝二进制

**动机**：`read_text` 可成功读入带 NUL 的「合法 UTF-8」字节；若不拦截，StrReplace 会静默改写二进制。

**决策**：读入成功后、匹配前扫描 NUL；文案与 Read 同族。非 UTF-8 沿用读失败路径（`fs_read_error` 分诊）。

**影响范围**：`mirri-core` `text_file_guard` + `edit.rs`；`tool-calling-builtin-tools.md` §1.3 错误面。

### SDR-002（2026-12-29）：StrReplace 形接口取代 changes[] / Edit CAS

**动机**：主流模型训练与 Cursor 类产品均暴露 `StrReplace`（或同名四参）形接口；多 hunk `changes[]` + `revision` CAS 提高模型走错 Bash/sed 的概率，与「专用文件工具」目标相悖。

**决策**（取代 SDR-001 的模型可见部分；SDR-001 全文标记为 **superseded**，仅作历史参考）：

- Schema 仅声明 `path`、`old_string`、`new_string`、可选 `replace_all`；移除 `changes[]`、`revision`、`dry_run`。
- 注册名为 `StrReplace`；`Edit` 作为查找与配置别名保留，不作为 schema 第二名称。
- `revision_mismatch` 与 dry-run 预演不再是 `StrReplace` 契约的一部分；`Write` 仍可使用 `revision`（见 [write-cas-design.md](write-cas-design.md)）。
- 权限规则：`Edit` / `Edit*` / `!Edit` 等与 `StrReplace` 双向等价匹配，避免配置迁移静默失效。

**未采纳**：继续强制 `changes[]` + Read 复制 revision 的 CAS 环（对单 hunk 替换过重）。

**影响范围**：`tool-calling-builtin-tools.md` §1.3、[file-operations-ui-design.md](file-operations-ui-design.md) 中「canonical changes[]」改为历史 transcript 回放；web 主路径以 `old_string`/`new_string` diff 为准。

---

### SDR-001（2026-12-16，**superseded by SDR-002**）：schema 与 wire 遗留形状分层

**动机**：与 Read 对齐——模型只见 `changes[]`，旧 wire 仍可经管线迁移。

**决策**（历史）：

- 工具 schema 使用 `revision`；`changes[]` 为 canonical；顶栏 `old_string` 经管线升格。

已不再适用模型可见契约；实现与文档以 SDR-002 为准。