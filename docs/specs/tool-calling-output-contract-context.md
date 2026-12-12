# 工具调用 · 前台输出契约调研（Context）

> 快照日期：2026-12-09 · 类型：context（现状盘点，不含裁决）
> 裁决与设计见 [tools/output-contract-design.md](tools/output-contract-design.md)。
> 代码事实以 `rust/crates/` 当前工作区为准，全部 file:line 当场核实。

## 1. 前台命令输出的完整链路（现状）

### 1.1 产出面：任务行注册与全量落盘已经存在

- 前台命令（Bash / PowerShell）以**注册型前台任务**运行：spawn 前注册任务行（`rust/crates/mirri-core/src/tools/bash.rs:986-994`，`register_foreground`），每条前台命令天然持有 task_id。
- 输出经两条 pump（stdout/stderr）按到达顺序送入单一 `MergedOutput`（`bash.rs:1041-1053`）——**Bash 路径**；PowerShell 走共享骨架的**分流累积**（`bash.rs:534-569` 的 `Vec<u8>` 无封顶、`powershell.rs:448-453` 按「stdout 全前」拼接）——既非到达序交错、也无过程内存上限，属 F-22 跟踪的 PowerShell 硬化范围；本设计的视图/句柄作用于共享 formatter 的输入，对 PowerShell 的模型可见面同样覆盖，其过程保护不在本批。Bash 路径的**过程内存上限 1 MiB**：超限丢头保尾并累计 `dropped_bytes`（`bash.rs:796-841`，`MAX_FOREGROUND_OUTPUT_BYTES`）。
- 命令自然完成时：累积输出先**镜像到磁盘日志**（`rust/crates/mirri-core/src/task.rs:1492-1503` 经 `TaskPersistence::append_output` 追加，fsync），再结算任务行 `Completed{exit_code}`（`bash.rs:1163-1177`）。落盘成败信号与日志路径的工具层可达性：`append_output` 返回 `()`、失败仅 `tracing::warn!` 吞掉（`task.rs:1495-1503`）；路径是持久层内部事实（`{session_dir}/tasks/{task_id}/output.log`，`task_persist.rs:93-100`）——句柄语义依赖的两处接口演进登记于设计 §6。
- 后台路径（直接后台启动、前台超时转后台交接、`!` 前缀脱离收尾）同样逐 chunk 落盘（`bash.rs:1228`、`bash.rs:1326`，`hand_over_to_background` 交接循环）。
- **注意**：前台路径落盘的是**已截断的 1 MiB 尾部**（`bash.rs:1174` 追加的是 `merged.text`，丢头已发生）；仅当输出 ≤ 1 MiB 时落盘才是全量。后台路径逐 chunk 追加，日志天然全量。

### 1.2 返回面：模型可见的结果形态

- 自然完成 → `format_external_result`（`bash.rs:894-925`）：捕获文本 + 状态行（非零退出码尾附 `Command failed with exit code: N.`）。**结果不带 task_id、不带日志路径**——模型拿不到留存句柄。PowerShell 共享该 formatter（`powershell.rs:437`、`powershell.rs:442` 两处调用，其中 437 是取消哨兵路径）。
- 超限转后台 → `moved_to_background_output`（`bash.rs:1595-1624`）：元数据块**携带 task_id** 与 `automatic_notification: true`，附「勿以 block=true 空转等待」文案（B-ADR-7 划线）。转后台分支的模型可见输出**上限仍受前台窗口约束**（转后台时刻的 1 MiB 尾部，`bash.rs:1336` 的 `foreground.into_disclosed_text()`）；转后台后的增量由任务行承接。
- 前台取消 → 积累输出落任务行后结算 Stopped（`bash.rs:1100-1111`，US-BH9 取消保全；1146-1161 的 Terminal release arm 是第二条取消形态路径，语义同）。

### 1.3 二级截断器：> 50k 字符的结果落盘 + 预览

- 结果文本超过 50,000 字节时，全文落 `{home_dir}/tool-results/{stem}-{uuid}.txt`，模型只见预览 + 恢复路径（`rust/crates/mirri-core/src/tool_result_truncation.rs:30` `MAX_BYTES`、`:101-155` `truncate_for_model`）。
- **预览保的是前 2,000 字符**（`tool_result_truncation.rs:37` `PREVIEW_CHARS`、`:170-181`）——命令场景下头部通常是构建横幅/命令回显，**失败详情（尾部）恰好不在预览内**。
- 落盘文件长期保留、随会话数据生命周期处置，不设自动清理（ROADMAP F-11 既定裁决）。

### 1.4 读取面：TaskOutput 的分页与坐标

- `TaskOutput` 按任务 id 寻址，非阻塞、全权限模式免审批；`offset_bytes`/`max_bytes` 分页读任意区间（B-ADR-6/13）；快照头部含运行时长、静默时长、总字节数（US-BH7）。
- 有落盘日志时坐标为**日志绝对偏移**；无日志的内存缓冲路径为**缓冲相对**，头部显式声明（B-ADR-18，`rust/crates/mirri-core/src/tools/task_output.rs:18-27`）。
- 截断时的恢复引导文案已存在：「Use the Read tool with this output_path to page through the full log (parameters: path, line_offset, n_lines; read about 300 lines per page): {path}」（`task_output.rs:353-372`）。

### 1.5 描述面：模型被告知什么

- Bash 描述（`bash.rs:172-202`）：只说明超时/后台/环境过滤行为。**未声明**「输出视图有界」「全量落盘」「结果携带恢复句柄」——模型无从得知留存事实，也无法据此规划。
- 描述已含反 idiom 引导：`cat`/`head`/`tail` → `Read`、`sed -n` → `Read`（`bash.rs:188-198`），并有钉住测试（`bash.rs:1980-2007`）。

## 2. 管道截断的失真链（实证缺陷）

模型为控制上下文成本在命令内自行拼接 `| tail -N` / `| head -N` / `2>&1 | ...` 类截断管道时（真实事故：2026-12-09 会话，`gradle test ... 2>&1 | tail -15`——测试失败但失败详情被截掉，只能整轮重跑），产品侧的捕获点位于管道**下游**，发生三类系统性失真：

| # | 失真 | 机制 |
|---|---|---|
| 1 | 失败详情丢失 | 管道在命令内截断；测试框架的失败详情（断言 diff、stack trace）位置在输出中段，尾部窗口（`tail -15`）大概率不含它 |
| 2 | 退出码被遮蔽 | `sh -c` 下管道退出码取**最后一段**（`tail` 退出码 0）；命令失败也返回 exit 0，工具的状态行显示「成功」——**失败信号本身丢失**（`bash.rs:894-916` 以管道退出码判定成败） |
| 3 | 留存即已损 | 落盘日志与任务行捕获的是截断后的 15 行；后台任务/TaskOutput/Read 的全部恢复手段只能回读截断后内容——**下游恢复面无法补救上游截断** |

关键结构性事实：**产品没有任何机制使模型在拼管道前知道「输出已被留存、无需自行截断」**——留存发生在 1.1 的产出面，但返回面（1.2）不披露、描述面（1.5）不声明，模型视角中前台输出就是易失的。

## 3. 相邻机制现状（本设计依赖但不重复定义）

- 静默预警（US-BH8）、后台增量（US-BH4）、取消保全（US-BH9）、分页读取（US-BH7）均已实施（ROADMAP F-22 批次 2）。
- `pipefail`：Unix 前台/后台命令经 `sh -c` 执行（`bash.rs:1011-1012`；Linux 上 `sh` 通常是 dash，不支持 `pipefail`）；Windows 经 Git Bash。**无任何 pipefail 接线**。
- 非交互环境：`NO_COLOR=1`/`TERM=dumb` 等四项覆盖（`bash.rs:1004` `noninteractive_env_with`）。
- `MergedOutput::push` 的单 chunk 超限处理引用 `crate::task::tail_bytes`（`bash.rs:813-814`）；`append_status_line` 的状态行拼装语义（`bash.rs:843-855`）与 TS 时代契约对齐。
- 外部对照：opencode 前台输出「边执行边写文件 + 模型只见尾部」、deepseek-harness「内存尾部 64KB/流 + 超出 spill 文件」（[tool-calling-bash-hardening-context.md](tool-calling-bash-hardening-context.md) §2）——两者均把截断责任收归工具层，模型侧无截断原语。
