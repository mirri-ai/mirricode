# 停止与静默（turn-cancellation-and-halt）现状盘点

> **快照日期：2026-11-23**（建域首查；核心事故证据为当日真实会话复盘）。本文是停止与静默域的代码事实清单与事故证据记录，随现状变化更新；不含目标与裁决（设计文档单向引用本文）。
> 文档基线 = [turn-cancellation-and-halt-requirements.md](turn-cancellation-and-halt-requirements.md) + [turn-cancellation-and-halt-architecture.md](turn-cancellation-and-halt-architecture.md)。

## 1. 建域事故证据（2026-11-23，session-a1ba701a-7b56-4fc7-8e77-d4acbd7846bf）

> 触发本域建立的完整事故复盘。日志：`~/.mirri-code/logs/mirri-server.log.2026-11-23`；wire：`~/.mirri-code/v3_sessions/wd_monetize-workspace_2a4271bb2bb5/session-a1ba701a-*/wire.jsonl`。以下为快照时点的代码事实。

### 1.1 时间线

| 时间（UTC） | 事件 |
|---|---|
| 08:24:04 | 新回合开始；08:24:06 一条 steer（插话）入队 |
| 08:24:21 | 引擎最后活动（usage 落盘）——此后回合卡在一个外部工具调用上 |
| 08:24:24 | 用户停止：服务端记录 `cancelled in-flight turn`（取消令牌已触发） |
| 08:24:24 → 08:26:13 | **服务端零日志、零出站帧约 109 秒**——进程活着（能响应信号）但引擎卡死；期间排队的用户消息未被派发 |
| ~08:25:0x | 前端心跳超时（45 秒无帧），客户端主动断连 |
| 08:26:13.857 | 进程收到 SIGTERM（桌面端重启后端），优雅关闭开始 |
| 08:26:13.857–905 | 关闭拆掉外部连接的瞬间，卡住的事件全部 flush 落盘——含「工具调用超时」结果与排队消息的回合开启 |
| 08:26:39 | 新进程重放恢复会话（657 ops） |

### 1.2 卡点事实

- 卡住的是外部工具调用（`mcp__mcp-atlassian__confluence_search`）：两个并发调用，其调用/结果事件全部只在 SIGTERM 瞬间落盘——回合在等待一个既不返回也不可取消的外部调用。
- 被取消回合（turn-b57c1de1）在 wire 日志中**至今没有闭合记录**（无 turn.ended/失败定局）——取消未产生定局。
- 排队消息（"here"）的回合开启记录时间戳 = SIGTERM 后 45ms——锁的释放发生在进程关闭时，而非用户停止时。

### 1.3 客户端行为（正确的部分）

前端按协议在 3 × 心跳间隔（45s）无任何入站帧后主动断连并报错，重连与重订阅机制齐备——事故的客户端行为符合设计，缺陷在服务端停止路径。

## 2. Rust core 侧现状（缺陷结构）

### 2.1 取消模型：纯协作式、无强制执行

| 事实 | 位置 |
|---|---|
| 工具批执行器**完全忽略**取消令牌——参数名带下划线（`_cancel`），不参与任何 select | `rust/crates/mirri-core/src/tool_registry/scheduler.rs:90-93` |
| 执行上下文携带取消令牌与进度句柄，工具**可以**自愿配合（Bash 等内置工具部分配合） | `rust/crates/mirri-core/src/tool.rs:278`（`ExecutableToolContext`）、`rust/crates/mirri-core/src/tool_registry/execution.rs:404-414`（ctx 构造） |
| MCP 桥接工具的执行闭包**不使用**取消上下文（`_ctx`）——直接 await 连接管理器的调用，唯一时限是配置的工具超时 | `rust/crates/mirri-embedded/src/embedded_server/mcp_bridge.rs:105-108` |
| MCP 连接管理器的调用包装只包工具超时（`tokio::time::timeout(tool_timeout, ...)`），不感知取消；超时返回 `McpError::Timeout` | `rust/crates/mirri-mcp/src/connection.rs:612-692`（赛跑包装在 :652） |
| MCP 客户端具备发送通知的能力（`send_notification` 已用于 `notifications/initialized`），但从未发送过取消通知（`notifications/cancelled`） | `rust/crates/mirri-mcp/src/client.rs:301-317` |
| 取消令牌本身设计良好：parent/child 链、三语义来源（user/system/stalled）、可 select、可 check | `rust/crates/mirri-core/src/cancel.rs:34-163` |

### 2.2 回合执行的锁结构（卡死如何放大为全局静默）

| 事实 | 位置 |
|---|---|
| 回合主体跑在 `spawn_blocking` 上，闭包第一步就对回合流拿 std Mutex 并持有整个回合 | `rust/crates/mirri-embedded/src/embedded_server/message_handlers.rs:303-304`（注释明示「blocking lock() queues the fire behind the running turn」） |
| 回合内部用 `block_in_place` + `block_on` 嵌套驱动（为子代理的嵌套阻塞让路） | `message_handlers.rs:416-417`（注释：无它嵌套 block_on 死锁） |
| 文件头注释记载历史前科：「足够多的它们冻结整个 runtime」 | `rust/crates/mirri-embedded/src/embedded_server/message_handlers.rs:370-371`（工具表快照注释；:58 亦有相关 doc 注释） |
| wait-mode 回合在 `message.send` future 上内联运行（fire 任务的 abort 对其无牙） | `message_handlers.rs:1694-1700`（注册处注释） |

### 2.3 停止兜底：只有分钟级看门狗

| 事实 | 位置 |
|---|---|
| 停止的「最后兜底」是回合僵死看门狗，默认 600 秒（本次事故环境配置为 3600 秒） | `rust/crates/mirri-embedded/src/embedded_server/message_handlers.rs:67`（`ENGINE_TURN_STALL_TIMEOUT = 600s`）；事故日志显示 `turnStallTimeoutMs=3600000` |
| 看门狗的两级收尾（协作取消 → 宽限一个窗口 → 硬丢弃）与「用户停止」的时效语义完全错位 | `message_handlers.rs:557-765`（`run_turn_with_stall_deadline` / `settle_or_drop`） |
| 硬丢弃路径存在中断闭合能力（`close_interrupted`），但触发器绑在小时级窗口上 | `rust/crates/mirri-core/src/context_memory/mod.rs:761`；`message_handlers.rs:445-487`（丢弃路径结算） |
| 停止编排（`cancel_in_flight_turns`）只发令牌 + abort fire 任务 + 发布失败事件——**没有等待结算完成的机制** | `message_handlers.rs:2377-2450` |

### 2.4 被取消调用的状态对模型不可见

- 取消路径不产生合成工具结果：被中断调用在上下文中无结果条目，或仅有部分事件——后续回合的模型无从知道「上次那个调用到底成没成功」（wire 日志复核：被取消 turn 的 tool.call 事件悬空，无配对结果）。
- 硬中断侧发布的失败事件携带 `abort.user_cancelled` 错误码，结局投影已修复为 cancelled（回合调度域 ADR-007）——但工具级状态供述完全缺失。

### 2.5 「停止后系统仍可拉起会话」的现状面

| 事实 | 位置 |
|---|---|
| 停止时若目标处于活跃态会置为暂停（防续航）——但仅覆盖目标驱动源 | `message_handlers.rs:2325-2375`（`pauseOnInterrupt` 语义；注释记载「63ms 内被一条残留通知重新拉起」的历史 bug） |
| 任务完成通知、定时注入、中断提醒等触发源**没有**会话级静默检查——会话空闲即自起回合 | 回合调度域契约「忙折入/闲自起」（`docs/specs/turn-scheduling-architecture.md` §5）现状实现即如此 |
| 会话状态模型（活动视图）无 halt/静默维度 | `rust/crates/mirri-core/src/lib.rs:44`（活动视图权威定义：busy/mainTurnActive/挂起交互/最近结局四元组） |
| 无「停止 = 会话静默」的状态载体——停止只作用于回合，不作用于会话 | `cancel_in_flight_turns` 的作用范围（`message_handlers.rs:2377` 起） |

### 2.6 契约测试现状

- 无「挂死工具不能阻止结算」的测试；无「静默会话零模型调用」的概念（后者连状态都不存在）。
- 既有取消相关测试集中在看门狗与结局词汇（回合调度域），不覆盖停止时效与工具强制层。

## 3. 差距定性（现状 vs 需求）

| 能力 | 现状 | 差距 |
|---|---|---|
| 停止即时结算 | 依赖工具自觉 + 600s~1h 看门狗 | 全缺（Epic A / D-M1） |
| 停止强制力 | 调度器忽略取消令牌 | 全缺（需求 D.1 / ADR-001） |
| 如实供述 | 无合成结果机制 | 全缺（Epic B） |
| 会话静默 | 无 halt 状态载体；仅目标域有暂停 | 全缺（Epic C） |
| 不可绕过契约 | 三咽喉点中零个存在 | 全缺（Epic D） |
| 契约测试 | 无 | 全缺（D.4） |
| MCP 取消通知 | 客户端有通知能力、从未用于取消 | 待接线（ADR-006） |
| 问询作废 | 停止时不作废在飞问询 | 缺（A.4） |
| 排队消息停后派发 | 现状即「派发但被锁阻塞到进程关闭」 | 行为语义保留（SDR-004），阻塞缺陷随 Epic A 修复 |

## 4. 与相邻域的现状衔接（引用不重复）

| 相邻域 | 衔接事实 |
|---|---|
| 回合调度域 | 取消令牌、结局词汇、看门狗判据全部在该域（`turn-scheduling-architecture.md` ADR-004/005/006/007）；本域修复不动其词汇表，只补执行层 |
| 审批/问询域 | 审批门/提问门是未决请求登记处（`approval-architecture.md`）；作废语义消费其关闭能力 |
| 会话管理域 | 会话元数据与分叉基建在其域（`session-management-architecture.md`）；halt 落位与分叉排除规则经其接口 |
| 后台任务/子代理域 | 任务注册通道（nursury）已存在（`mirri-core/src/task.rs` 的任务管理器）——游离 spawn 封堵的合法通道复用它 |
| MCP 域 | 连接管理器的调用包装与工具超时（`mcp-architecture.md`）；取消通知发送属本域接线 |
