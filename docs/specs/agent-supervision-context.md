# 多 Agent 督导域 — 现状盘点（Context）

> 快照日期：2026-12-09（§13 新增；§1–§12 为 2026-09-14 至 2026-11-01 的历史快照，保留原样）。本文只描述现状与差距，不含目标与决策（决策见 requirements/architecture 的 SDR/ADR；排期见 ROADMAP）。
> 数据源：web 端（apps/mirri-web）与 rust 端（rust/crates）源码通读；真实会话 `session-6778695f-9c00-4247-93a7-dde1be76fdea` 的落盘数据实证；外部产品调研报告的分拣结论。

## 1. 域起源：真实用户反馈

本域源于一次真实交互（2026-09-14，会话 `session-6778695f`，蜂群委托两个成员 scaffold/tests 创建 TypeScript Hello World 项目）：

- **实时渲染**时，AgentSwarm 卡片在主会话消息区**自动展开**，成员的工具调用记录、流式输出直接进入对话区视野——用户反馈"这会污染主会话区域展示的整洁性；不是所有用户都对 sub-agent 的 activity 感兴趣"。
- **刷新后**，同样的内容消失、卡片收起——用户反馈刷新后的显示反而符合预期。

即：**实时与回看两种观感不一致，且实时观感是用户不接受的那种**。这构成本域 SDR-002（对话区零过程细节）与 US1.1（实时与回看观感一致）的直接动机。

## 2. 呈现层现状：两套并行演化的委托卡片

### 2.1 单个 `Agent` 委托（已接近目标形态）

`apps/mirri-web/src/components/chat/tool-calls/AgentTool.vue`：

- 主区一行收起（状态 · 摘要 · "Sub Agent" 徽章 · 型号徽章 · 耗时）；
- "打开详情"按钮（`tasks.openDetail`）跳右侧面板；无可看管任务时按钮自动隐藏（`canOpenAgent` 守卫，:80-88）——即需求 US1.3 的入口显隐判定雏形；
- 展开态显示任务原文与最终结果输出，无过程细节。

右侧详情：`apps/mirri-web/src/components/chat/AgentDetailPanel.vue`（单成员）——身份（类型/型号/阶段徽章）、任务原文、实时输出（流式）、进度区（"Calling X" 分组 + 输出折叠：阈值 8 行、头 5 尾 2 + "…N more"）、结果、跟随底部滚动（用户上翻即停）。即目标 L1/L2 的可用基线。

### 2.2 `AgentSwarm` 委托（偏离形态）

`apps/mirri-web/src/components/chat/tool-calls/SwarmTool.vue`：

- **运行时自动展开**（:124-127 注释自述 "Running swarms start expanded so live progress is visible without a click"；`open = ref(status==='running' || inProgress>0)`）——即 §1 用户反馈的直接根因；
- 展开态内嵌：phase 总览条（N/M 大数字 + 分段条 + 图例）+ 成员手风琴（状态点/名字/型号/当前活动一行/阶段，行内再展开全量输出 `row.body`）；
- `openAgent` 事件已声明（:40）但模板未使用——右侧面板接线半成品；
- 落定/刷新后 `status !== 'running'`，默认收起——解释了刷新后观感反而"干净"。

### 2.3 优点对照（统一设计的输入）

| 能力 | 单 Agent 路径 | Swarm 路径 |
|---|---|---|
| 主区收起 + 面板路由 | ✅ | ❌（自动展开内嵌） |
| 深挖叙事（调用分组/折叠/跟随滚动） | ✅（面板内） | ❌（成员体为裸文本） |
| 入口守卫（无数据即隐藏） | ✅ | ❌ |
| 聚合一眼总览（N/M + 分布） | —（N=1 不需要） | ✅（但位置在展开态，应上移 head） |
| 成员当前活动一行 | ❌ | ✅ |
| 成员身份行（名/型号/阶段） | — | ✅ |
| 刷新后成员名单（来自结果解析） | ❌（面板空） | ✅（`buildSwarmCardRows` 合并 live 成员与解析结果） |

### 2.4 入口与面板接线现状

- `openAgent` 事件链已全线贯通：`ToolCall.vue` → `ToolGroup.vue` → `ChatPane.vue` → `App.vue` `openAgentPanel` → 右侧共享槽位；
- `useDetailPanel.ts` `resolveSubagentId`（:135-145）：按任务 id 或 `parentToolCallId` 解析，蜂群场景只会命中**第一个成员**——无成员选择器（N>1 缺口）；
- 底部任务坞（TasksPane）成员行可点入面板；
- 右侧槽位与文件预览/思考面板互斥共享（布局规则已符合 ADR-001）。

## 3. 数据链路现状

### 3.1 实时（live）

- rust 侧：子代理宿主把成员的 `turn.step.*` / `assistant.delta` / `tool.*` 帧发布到共享会话事件通道（`rust/crates/mirri-core/src/subagent/host.rs:783-791`），投影层逐帧标注 `agentId`（`session/event_projection.rs`，主代理为 `"main"`）；契约测试钉死该语义（`mirri-server/tests/e2e_mock_test.rs:534`）。
- web 侧：`apps/mirri-web/src/api/daemon/agentEventProjector.ts` 以 `MAIN_AGENT_TRANSCRIPT_FRAMES` 白名单 + `agentId !== 'main'` 判定（:43-62, :634-661）将成员帧从转录路径剥离，改投 `projectSubagentProgress` → `taskCreated`/`taskProgress` → 任务卡片/坞/面板。**转录零污染的架构已就位**（本域要解决的是卡片层的呈现，不是事件层）。
- **过程信号为合成字符串**：`subagentProgressText`（:224-249）把成员事件转成 "Calling Read: path" 类文本行，`AgentDetailPanel.groupProgress`（:39-57）再按 `Calling ` 前缀**启发式解析**重建结构——即架构 §4.1 指出的 N6 违例现状（双向文本化，有损且脆弱）。

### 3.2 刷新/回看（snapshot）

- `message.list` / `session.snapshot` 只读**主代理**的上下文历史（`rust/crates/mirri-server/src/rpc.rs:2040`，`resolve_session_agent(session, None)`）——主转录含 AgentSwarm 工具卡（输入 + 最终聚合结果），成员过程不进主历史；
- 成员数据**已完整落盘**（事件溯源是既成事实）：会话目录下 `agents/<agentId>/wire.jsonl` 独立记录每个成员的全过程。`session-6778695f` 实证：两个成员 journal 各含 13/10 组 `tool.call`+`tool.result`、41/65 个 `content.part`、8 个 `think.part`；
- 但**读面缺失**：快照 `subagents` 名册服务端硬编码空数组、web 端也硬编码 `[]`（conversation-rendering 域差距矩阵 G3/G10，其 context 有 file:line 锚点）；web 侧 `keepLiveSubagents`/`mergeSnapshotSubagents`（`lib/taskMerge.ts`）已为名册合并预留逻辑，名册来即活；
- 结果侧部分恢复：Swarm 卡片刷新后成员名单/终态来自解析 `<agent_swarm_result>` 文本（`lib/parseSwarmResult.ts`）——又是文本解析通道（N6 违例）。

### 3.3 面板叙事区渲染现状（2026-10-18 快照，ADR-009 的动机证据）

- 成员聚焦视图（`apps/mirri-web/src/components/chat/MemberFocus.vue`）全部为纯文本插值渲染：任务原文、流式输出、工具进度行（`Calling …` 合成文本）、结果摘要无富文本/卡片结构，与主会话的内容块渲染组件族（富文本、推理块、工具卡）零复用。
- 回看侧存在文本压平归一层（`lib/memberHistory.ts`）：成员 journal 读面（`message.list` + `agentId` 参数，与主会话消息同构）被压成 `kind + text` 扁平事件，工具名/参数/结果/成败状态（`isError`）丢失，且调用行格式与实时路不一致。
- 事件与读面的结构已足以支撑富渲染（实时帧携带完整工具事件字段、journal 读面与主会话消息同构），缺口在呈现层消费方式，不在引擎契约。

## 4. 能力三轴现状

| 轴 | 现状 | 缺口 |
|---|---|---|
| 观测（实时） | 事件流、agentId 路由、单成员面板深挖、蜂群行内总览（位置错误） | 成员选择器、四分类、diff 链接、稳定色、虚拟滚动、结构化事件（现为字符串） |
| 观测（回看） | 主转录的工具卡 + 结果；成员 journal 落盘完整 | 名册与过程读面（G3/G10）、面板刷新后为空 |
| 可控 | 停止（TaskStop，任务坞/任务视图工具可达）、审批门、蜂群启动前审批（collaboration US8.3）、swarm 成员经 TaskManager 注册可被 `task.cancel` 单独停止；面板/任务坞的停止按钮按行键（agent id）发起，引擎侧 `resolve_agent_task_id` 把它解析到 `task-<uuid>`（前台蜂群成员无 started 事件、快照名册重建的行都不带该链接，故解析必须放在引擎） | 暂停/恢复（引擎无能力）；运行中定向指令 |
| 干预 | 事后续作（`resume(agent_id)`，引擎已具备）、BTW 侧聊（SideChatPanel，UI 先例） | 运行中定向指令（in-flight steering，引擎无能力）、面板指令落位 |

协作模式伏笔：wire 协议已预留 `collaboration_mode` 字段（`apps/mirri-web/src/api/daemon/wire.ts:248` 一带；`agent.status.updated` 透传 `collaborationMode` 开关，`agentEventProjector.ts:966-968`）；rust 侧 7 个 `Collaboration*` 工具注册但默认隐藏（collaboration SDR-003）。S7 升格的协议前提已铺。

## 5. 与相邻域差距矩阵的衔接

- conversation-rendering 域：G3（快照名册恒空）、G10（身份分片记录流/子代理对话零持久化读面）——本域 §3.2/架构 §4.2 的数据侧落点；
- subagent 域：US7.2（生命周期事件界面呈现）、E12（后台任务面板、US12.5 web 对等呈现）——本域是其呈现侧的分层化重构；该域 context 差距矩阵 G1–G36 中的呈现类条目以本域为承接面；
- collaboration 域：E5（团队观测）、P-1（结构化回流）、P-2（成员阶段汇报）——与架构 §4.1 同通道；E8（蜂群基线）的界面呈现以 SDR-002 为上位约束。

## 6. 外部产品调研结论摘要（2026-09-14 收到的研究报告）

调研对象：Devin（左右分栏双心智）、Manus（渐进披露/任务指派心智）、Swarm-IDE（流式拓扑/扁平介入/LLM history 消黑箱）、Hermes Studio（多 Agent Crew）、AgentHUD、ClawProwl。

分拣结论（裁决见 SDR/ADR，此处只列事实性要点）：

- 双心智分层、渐进披露、透明建信任、可中断性四条原则与本域根需求一致，吸收为设计原则；
- Layer 2（聚焦层）内容设计（调用卡片化、diff 入口、事件四分类、干预输入位）被 S2/S3/§3 吸收；
- 全景仪表盘形态（进度百分比 + ETA + 成员卡墙常驻）被 SDR-003/004 分期化改造（百分比/ETA 拒绝；卡墙归协作模式升格）；
- 拓扑图/时间线泳道归 apps/vis（SDR-005）；
- 暂停/恢复与扁平介入为引擎侧前置项（SDR-006）；
- 该报告的技术选型建议（React Flow/D3/Canvas/Zustand 等）基于 React 生态假设，与本仓库 Vue 3 + composable 架构不适用；其"事件溯源"数据模型建议与引擎既成事实一致（每 agent 独立 journal）。

## 7. 待核实项

- [x] 审批请求事件是否携带发起成员标识（wire 契约层面）——已核实并落地：引擎审批请求携带发起成员身份，web 审批卡渲染 `sub agent · <name>` 徽章（P2-T3 实现，browser e2e 验证主代理审批无徽章 / 成员审批有徽章）
- [ ] `agent.status.updated` 是否对成员帧逐成员发出（影响 L0 活动行的数据源选择：事件 vs 任务状态轮询）
- [ ] 终端端（TUI）委托呈现现状基线（N5 端点对等需要该基线，属 subagent 域 US12.5 的侦察范围）

## 8. 已知问题（2026-09-15 真实使用验收发现）

- **成员工具事件泄漏到主会话转录（违反 SDR-002，P0）**：swarm 运行期间，成员的实时工具调用（写文件、跑命令）作为工具行渲染进了主会话消息区；刷新后消失（主 journal 干净，重渲染只读主 journal——与域起源反馈"实时出现、刷新消失"同型，是修掉 Swarm 监控台通道后的残留通道）。实证会话：`wd_tx1` 下 `session-5dc984e0`（主 journal 仅 SetSessionTitle / AgentSwarm / 总结；泄漏的 5 行工具调用分属两个成员 journal）。定性：引擎数据面正确、右侧面板正确；web 转录构建层（实时事件 → 消息列表）未按发起成员过滤工具事件。验收盲区：Phase 1/2 清单只断言了卡片与面板的正向形态，缺"主转录不出现成员工具行"的否定断言。修复：引擎 tool.call.started / tool.result / tool.progress 帧携带 agentId，web 既有按 agent 路由生效（成员事件只进成员行）；in-flight shadow 同步过滤到主代理；e2e 补否定断言。
- **（关联）主会话区委托块粒度**：当前整批收敛为一张一行卡片，批次内各成员的状态在对话区不可见（须点开面板）；用户裁决改为按实际启动成员数显示收起成员行。已落地（P2+2，见 SDR-007 与 ROADMAP 增补批次）。

## 9. 成员状态信号失真（2026-09-16 快照：rust 核心 + web 蜂群会话）

真实使用暴露"成员仍在工作/等待审批，界面显示失败"的复合缺陷（需求动机见 SDR-008；引擎侧设计承接见 subagent 域 ADR-011）：

- **等待审批无状态信号**：引擎侧成员挂起语义只有限流退避一种（`rust/crates/mirri-core/src/subagent/swarm_batch.rs:56` 的 `RATE_LIMIT_SUSPENDED_REASON`；`subagent/mod.rs:627` 注释自述仅限流语境）；审批等待发生在 turn 执行前的权限钩子内（`rust/crates/mirri-core/src/turn_flow/hooks.rs:929-986` 的反向 RPC/gate 竞速），期间不发任何生命周期事件。web 侧成员阶段词汇与投影（`apps/mirri-web/src/api/daemon/agentEventProjector.ts:1131-1139` 的 `subagent.suspended` → suspended）均只有限流语义；`approvalsBySession` 虽已携带成员身份（supervision B1 落地），但成员行/卡片/选择区均不做关联渲染——等待审批的成员对外恒呈"运行中"。
- **等待时间计入时长预算**：成员 attempt 的时长闸门为挂钟计时（`swarm_batch.rs:577-591` `wrap_attempt`；缺省 2 小时，`mirri-core/src/config/mod.rs:744` `resolve_subagent_timeout`），审批等待期间不停表——长审批必然演变为 "Subagent timed out" 假失败（`registry.tasks.fail` → web `taskCompleted(status:'failed')` → 成员行显示失败，而用户视角是"还在工作/等我审批"）。
- **状态双行分叉**：rust 引擎把蜂群成员注册进任务管理面（`swarm_batch.rs:135-139` `SwarmTaskRegistry`，US5.1——"task.list 可观测"），REST 任务行以任务 id 为键；web 实时行以 agent id 为键，fold 依赖 `backgroundTaskId`（`apps/mirri-web/src/lib/taskMerge.ts:8-20`），而前台蜂群成员无该字段——该处注释"REST /tasks 永不返回前台 swarm 成员"是 TS 引擎时代假设，rust 引擎下已过时。`phaseForTask`（`apps/mirri-web/src/composables/swarmGroups.ts:27-35`）令 REST 行的 failed/cancelled 权威覆盖 `subagentPhase` 且终态粘滞、cancelled 混入 failed 档。**停止路径已不再依赖该链接**（2026-11-05）：面板/任务坞按行键（agent id）发起 `task.cancel` / `task.stop`，引擎侧 `TaskManager::resolve_agent_task_id` 把它解析到 `task-<uuid>`，故前台成员与名册重建行同样可停；`mergeSnapshotSubagents` 同时保留 live 行的 `backgroundTaskId`。残余缺口只剩**终态输出回填**（`useTaskPoller` 仍以 agent id 调 `task.output` 并吞掉 404）与折合键本身。
- **审批通道与连接耦合**：WS 断开时 pending 反向 RPC 被清空（`rust/crates/mirri-server/src/ws_rpc.rs:1819`），审批请求按"用户已取消"收尾（`hooks.rs:1029-1064`：投递失败 → gate withdraw + `Timeout` → "cancelled by user" 否决工具调用）——用户从未表态，审批卡随断连消失（subagent 域 ADR-009 修订记录登记的后续项 Q3）。

## 10. 成员状态双字段分叉与幽灵行（2026-10-23 快照）

真实使用（2026-10，桌面端双成员并行委托）暴露两类互相矛盾的成员状态显示：已交回报告的成员仍显示呼吸灯（无完成标记）；仍在执行的成员却先出现完成标记、摘要行仍写"进行中"。诊断结论：缺陷在 web 读侧状态收敛模型，引擎正常路径时序自洽（事件闭合性由 subagent 域 US7.1 保证；其双终态通道与"内容先于状态"时序只放大读侧丢事件风险）。

**双字段双读端双写端**：

- 成员行（web 任务存储）携带两个状态字段：`status`（任务终态）与 `subagentPhase`（成员阶段）。
- 读端优先级相反：状态点/完成标记经 `phaseForTask`（`apps/mirri-web/src/composables/swarmGroups.ts:38-48`）**终态优先、阶段回退**；成员徽标/实时流经 `toAgentMember`（`apps/mirri-web/src/composables/messagesToTurns.ts:246-249`，phase = `subagentPhase ?? (status 推导)`）**阶段优先**；实时流开关直读 `status`（`apps/mirri-web/src/components/chat/MemberFocus.vue:58` `isLive`）。
- 写端不对称（分叉土壤，四条路径只有一条对称）：
  - 投影 `subagent.completed/failed`（`apps/mirri-web/src/api/daemon/agentEventProjector.ts:1679-1715`）两字段同写——唯一对称路径；
  - reducer `taskCompleted`（`apps/mirri-web/src/api/daemon/eventReducer.ts:962-1003`）按 `t.id`/`backgroundTaskId`/`agentId` 三键联查**只写 `status`**，`subagentPhase` 保持旧值；
  - REST 折合 `keepLiveSubagents`（`apps/mirri-web/src/lib/taskMerge.ts:32-78`）按任务标识/成员标识 join，仅 `restCompletesLiveRow`（live running 且 rest 非运行）条件下同步 `subagentPhase`——join 键碰撞（多成员并发时）可将一个成员的终态盖到另一仍运行成员的行上；
  - 用户停止的本地乐观写（`apps/mirri-web/src/composables/client/useWorkspaceState.ts` `cancelTask`）只写 `status:'cancelled'`，不动 `subagentPhase`；
  - 快照名册合并 `mergeSnapshotSubagents`（`apps/mirri-web/src/lib/taskMerge.ts:86-109`）以名册行展开写入 `status`，`subagentPhase` 回退保留 live 值（名册行不携带阶段）——另一条不对称写路径。

**两症状的机理**：

- 症状 A（报告已出仍呼吸灯）：终态事件丢失（WS 断连/序列间隙）后行停留 `running + working`；且 `keepLiveSubagents` 保留 REST 已不列出的 live 行（`taskMerge.ts:34-48`）——前台批次成员在回合结束后从服务端任务面注销，REST 快照消失后无任何路径能纠正该行 → 永久幽灵。§9 已录"前台蜂群成员 REST 行以任务 id 为键、web 实时行以 agent id 为键、fold 依赖 `backgroundTaskId` 而前台成员无该字段"的 join 断层，本节是其状态后果面。
- 症状 B（运行中却完成标记 + "进行中"文字）：完成标记读 `subagentPhase:'completed'`（status 仍 running 时阶段回退命中），摘要行/实时流读 `status:'running'` → 同一行两种信号并存。

**另一分叉源（迟到中间态复活）**：投影 `subagent.suspended` 分支同时回写 `status:'running'`（`agentEventProjector.ts:1670-1674`）——重连重放/乱序下迟到的挂起事件可把已完成行拉回 running + awaiting。

**为什么并行多成员时更明显**：引擎侧每成员的终态事件（成员完成事件）与后台任务终态事件是两条独立通道，内容先于状态送达（`rust/crates/mirri-core/src/subagent/mod.rs:552-676`，先 append_output 再 settle）；两成员并发时竞态窗口打到不同成员，即出现一个症状 A + 一个症状 B 的组合。

裁决：需求 SDR-009 / 架构 ADR-010（终态-阶段原子化 + 终态粘滞 + 统一派生点 + 对账闭环）；引擎侧通道合并不在该批（读侧自愈后残余为有界暂态，另行评估）。

**已知边界（2026-10-23 Phase 5 落地时记档）**：对账的父调用定局判定基于会话转录中该 toolResult 是否已在前端消息存储内。首次打开会话时转录只装最新一页——若父调用的 toolResult 落在更早分页之外且终态事件已丢失，定局会被误判为否、幽灵行收敛为已中止。触发需三重条件叠加（丢终态事件 + 超一页后续对话 + REST 已注销该成员），概率极低；toolResult 天然位于转录尾部进一步收窄。修复方向：转录按需回取父调用所在页或以服务端回合状态为定局信号（P5-4 引擎侧评估时一并考虑）。

## 11. live 叙事三桶结构与渲染抖动（2026-10-31 快照）

**问题现象**（桌面端真实使用报告，sub agent 面板）：
1. 面板底部叙事区反复重绘/闪动，观感"莫名其妙"；
2. 工具调用聚合成单个巨型「N tool calls · running/done」折叠块，与真实执行时间线不符。

**数据层事实（live 路三桶结构）**：
- 投影层（`apps/mirri-web/src/api/daemon/agentEventProjector.ts`）为每个 live 成员维护三个互不排序的累积桶：
  - `thinking`：所有 `thinking.delta` 拼接成单一字符串（`:632-655`，经 `taskProgress kind:'thinking'` 由 reducer 拼接进 `AppTask.thinking`）；
  - `text`：所有 `assistant.delta` 拼接成单一字符串（`:661-689`，同上拼进 `AppTask.text`）；
  - `subagentSteps`：`Map<agentId, AgentStep[]>`，工具步骤数组（`startStep`/`appendStepLine`/`finishStep`，`:402-446`），结构化但无与文本段的相对顺序信息。
- 归一化层（`apps/mirri-web/src/lib/memberBlocks.ts:157-179` `memberBlocksFromLive`）把三桶硬编码为固定顺序 `[thinking 块][tool×N][text 块]`——文档自述为 ADR-009 开放项 a 的已知降级："live text renders AFTER the tool cards rather than interleaved"。
- 渲染计划（`apps/mirri-web/src/components/chatTurnRendering.ts:63-107` `renderBlocksFromBlocks`）把连续 tool 块折叠为 `tool-stack`；三桶固定顺序使工具串天然连续不被打断 → 巨型折叠块。主会话无此问题，因为主转录的文本/思考与工具按真实 content 顺序穿插，工具串被自然切开。

**渲染层抖动的三个叠加源（重绘机制清单）**：
- **流式标记翻转**（`apps/mirri-web/src/components/chat/MemberFocus.vue:93-101`）：`streamingLastText` 以「最后一块是否 text」判定流式；live 期每新增一个工具块，文本块从末位跌落 → `streaming` true→false，下一次文本 delta 到达又追加回末位 → false→true。每次翻转驱动 `Markdown.vue` 在流式降级渲染器与完整渲染器间整体切换（`lib/markdownPerformance.ts:45-48` 自述"turn end one remount is the accepted trade-off"——live 期被放大为每工具至少 3 次翻转 × 数十次）。同理 `ThinkingBlock` 非流式分支套用 2 行高滚动窗（`ThinkingBlock.vue` `.tc` 的 `max-height: 2 行`），被下方增长的工具栈挤压 + 每 delta `scrollTop=scrollHeight`（`lib/scrollFollow.ts`）→ 顶部小块乱跳。
- **每秒轮询全量写回**（`apps/mirri-web/src/composables/client/useTaskPoller.ts`）：活跃任务存在时 1Hz 轮询，`keepLiveSubagents`（`apps/mirri-web/src/lib/taskMerge.ts:45-121`）为每个 live 成员 `{...live, ...}` 生成新对象引用 → 即使无任何事件，成员对象每秒换引用，`agentPanelMember` → `liveBlocks` → `renderBlocks` 的 computed 链全量重算重 diff。
- **整链重算**：投影层每个流 delta 先发 `taskCreated`（整 task 替换）再发 `taskProgress`（再替换），reducer（`apps/mirri-web/src/api/daemon/eventReducer.ts:1027-1095`）每次 `[...list]` 数组替换 + `writeMapIfChanged` 写回；rAF 合批（`eventBatcher.ts`）上限 60Hz。computed 链 `activeAppTasks → swarmMembersByToolCallId（每次重 new Map）→ agentPanelMember（toAgentMember 新对象）→ liveBlocks/renderBlocks（每事件重建）`逐级失效。

**步边界信号（2026-10-31 评审修正）**：投影层已把引擎步边界帧转译为 `subagentStepBoundary` AppEvent（`agentEventProjector.ts:560-569`，retry 区分），reducer 已有截断/记账/一次性尾守卫（`eventReducer.ts:1098-1176`，ADR-015）。但真实引擎抓包证实：步边界四帧此前不带 `agentId`（`events.rs` `TurnStepStarted { turn_id, step }` 形状，仅 `TurnStarted` 带），子代理的步边界帧进不了投影层的子代理路由——该转译对子代理从未生效。引擎侧补齐 `agentId` 后（见 subagent 域 ADR-015 修订记录），web 侧消费自动生效。

**消费面清单（单字段 text/thinking 的既有读者）**：
- `AppTask.text`：任务坞/委托卡片成员行的"当前活动单行摘要"（`swarmGroups.ts` 活动行截断）——消费尾部，不消费顺序；
- `AppTask.thinking`：`MemberFocus` 推理块（live 期）；
- dock 的 legacy「Calling …」行（`outputLines`，40 行截断）——活动行回退链。

裁决：架构 ADR-011（live 叙事段 + 归一化单点 + 流式判定不翻转 + 渲染静默性）。

## 12. 委派卡折叠态的活动行替代缺陷（2026-11-01 快照）

ADR-011 落地后的真实环境复现（假 provider 5 回合 4 工具会话 + Playwright 逐帧采样，`\\.tmp/subagent-panel-audit/`）发现：详情面板时间线正确，但主区默认视觉路径的折叠态仍是「单行活动文本」：

- 委派卡成员行 `dc-row-act` = `liveTextTail`（正文段尾部一行）随流式输出每秒替换；工具调用不可见（`DelegationCard.vue` 的 `row.activity`）。
- 思考期 `liveTextTail` 为 undefined → 活动行回落 `outputLines` 尾行（上一次工具的 "Calling X" 合成行）→ 正文流出后跳回正文尾部——来回横跳（`swarmCardRows.ts` 的 `swarmMemberActivity` 回退链）。
- 委派卡标题只有 "Task / 描述"，无工具计数指示；详情面板入口需要三跳（turn 折叠行 → 委派卡 → Open）。
- 活动文本是完整段落原文（数百字符）挤单行 ellipsis。
- dock 任务行（TasksPane）为「名称+状态+时间」，子代理工具不可见（此为 dock 定位，非缺陷）。
- 主区 turn 折叠头 "Working for Xs" 下工具过程整体折叠。

根因：ADR-011 ② 只替换了活动行的数据源（`task.text` → `liveTextTail(task.segments)`），没有审视 SDR-003 时代「一行摘要」骨架在「时间线」预期下的呈现语义缺口。

裁决：架构 ADR-012（成员行轻量时间线）。

## 13. 右侧面板作为 L1 落位的结构性代价（2026-12-09 快照）

> 本节是 SDR-011 / 架构 ADR-013 的动机证据。只列现状事实与代价，不含决策。

### 13.1 槽位宽度与主会话可用宽度互相对立

- 面板宽度下限 `PREVIEW_MIN = 320`，默认取 `(视口宽 − 侧栏宽) / 2`，上限由 `panelMaxWidth(...)` 按"给会话区留出保底宽度"推导（下限常量 `apps/mirri-web/src/composables/useDetailPanel.ts:20`；上限推导 `:44-68`，其中 reserve 传的是该下限常量；推导函数的定义为 `apps/mirri-web/src/composables/useViewportWidth.ts:31-33`）。
- 展开时最右栅格列占用面板宽度（默认 460px，`apps/mirri-web/src/App.vue:1718`、`:1728`）。
- 面板内渲染的是与主会话同量级的内容：`ToolGroup` 的工具卡、`Markdown` 的代码块与表格、`ThinkingBlock` 的推理窗——这些组件在主会话侧按 `--read-max`（760–2600px 的分档，`apps/mirri-web/src/components/chat/ConversationPane.vue:1670`、`:1705-1714`）设计。

### 13.2 两个滚动容器并存

- 主区滚动容器 `.panes`（`apps/mirri-web/src/components/chat/ConversationPane.vue:1716-1724`）：跟随底部、上翻停跟、新消息提示、顶部哨兵分页。
- 面板滚动容器 `.mf-body`（`apps/mirri-web/src/components/chat/MemberFocus.vue:200-207`），自带独立的滚动跟随实例与滚轮/触摸拦截（`apps/mirri-web/src/components/chat/MemberFocus.vue:103-124`）。
- 两者同时存在，各自维护一套"用户是否上翻"的判定。

### 13.3 入口深度

- 卡片详情入口位于回合折叠内；加上找到委派卡片、打开面板，共三跳。该问题已由 ADR-012 登记为有意排除项（ROADMAP 原 O-7a）。

### 13.4 右侧槽位是单槽互斥

- `detailTarget` 为 8 选 1 的枚举：`file | diff | thinking | compaction | agent | toolDiff | btw | terminal`（`apps/mirri-web/src/composables/useFilePreview.ts:14-23`）。打开子代理面板会关闭正在查看的文件预览或终端。

### 13.5 成员工具卡的两个入口当前均无效果

- `write` 类工具卡在面板模式下发出 `openFile`（`apps/mirri-web/src/components/chat/tool-calls/EditTool.vue:73-82`），该事件被 `apps/mirri-web/src/components/chat/ToolCall.vue:37` 与 `apps/mirri-web/src/components/chat/ToolGroup.vue:83` 正确透传，但成员视图只绑定了差异入口、未绑定文件入口（`apps/mirri-web/src/components/chat/MemberFocus.vue:168-190` 与 `:43-50` 的 emits 声明），事件在成员视图处被丢弃。
- `edit` 类走 `openToolDiff`，而该函数只在主转录中按 id 查找（`apps/mirri-web/src/composables/useDetailPanel.ts:288-302`）；成员的工具调用不在主转录中，守卫直接返回。
- 净效果：成员的工具卡无论新建写入还是局部修改，点击"查看改动"都没有任何反应。此缺口已由 ADR-009 的开放项 b 登记为已知守卫策略，尚未关闭。

### 13.6 已有的可复用资产

- 成员叙事区已复用主会话的内容块组件族（`ThinkingBlock` / `Markdown` / `ToolGroup` / `ToolCall`），经同一份渲染计划生成（`apps/mirri-web/src/components/chat/MemberFocus.vue:26-30`、`:168-190`；`apps/mirri-web/src/components/chatTurnRendering.ts:63-107`）。
- 数据侧已归一化到同一内容块流（`apps/mirri-web/src/lib/memberBlocks.ts:91-141`、`:155-210`）。
- 主会话的转录块循环位于 `apps/mirri-web/src/components/chat/ChatPane.vue:956-980`。

### 13.7 两段块循环的差异矩阵

| 维度 | 主会话（`ChatPane.vue:956-980`） | 成员视图（`MemberFocus.vue:168-190`） |
|---|---|---|
| 块种类 | 6 种：thinking / text / tool-stack / tool / notification / userSteer | 4 种：thinking / text / tool-stack / tool |
| 流式判定 | `isStreamingRenderBlock(turn, blk)`——按轮次标识与块序号（`ChatPane.vue:740-743`） | `streamingBlockIsOpen(blk)`——闭包，来自 live 流式视图（`MemberFocus.vue:93-95`） |
| 文件引用入口 | 绑定 | **未绑定**（事件被丢弃，见 §13.5） |
| 媒体入口 / 分离后台任务 / 再进一层委托 | 绑定 | 未绑定 |
| 推理块的展开回调与耗时 | 绑定 | 未绑定 |
| `Markdown` 的文件引用回调 | 绑定 | 未绑定 |

## 14. 常驻顶部标签条的结构性问题（2026-12-22 快照）

> 本节为 SDR-013/ADR-015 的动机证据。快照时点：ADR-013/014 已落地，按需化未开始。

### 14.1 标签条随批次数线性变长

- 标签条渲染在会话区标题栏下方，横向铺开、溢出时横向滚动（`apps/mirri-web/src/components/chat/SurfaceTabs.vue:176-193` 容器 `overflow-x: auto`，`:194-213` 单标签 `max-width: 200px`，无溢出菜单——注释明确否决过 "+N" 菜单）。
- 可见集派生为"候选集 − 关闭集"（`apps/mirri-web/src/lib/agentSurfaces.ts:104-109`；关闭集写入在 `apps/mirri-web/src/composables/useConversationSurfaces.ts:148-152`，复活/清理在 `:90-97`），即每个批次出现即得标签。
- 多批次会话（如多轮蜂群）中标签数随批次累积，标签条过长而不可用（用户报告，2026-12-22）。

### 14.2 关闭后无法主动重开

- 关闭集只在三类状态迁移时被撤销（成员等待用户、批次终态、重新运行：`apps/mirri-web/src/lib/agentSurfaces.ts:125-145` revivedSurfaceIds；接入点 `useConversationSurfaces.ts:90-97`）。
- 任务坞成员行与委托卡片的打开请求经 `resolveSurfaceKey` 解析后直接 `activateSurface`（`apps/mirri-web/src/App.vue:1023-1034`），被关闭集吞掉后标签不出现——点开变成"切回主会话"的无反馈行为。

### 14.3 任务坞子代理列表现状（平铺、不分批次）

- 列表为后台子代理成员平铺（`apps/mirri-web/src/components/chat/ConversationPane.vue:301-303` 过滤 `kind === 'subagent' && runInBackground`；渲染 `apps/mirri-web/src/components/chat/TasksPane.vue:82-134`），成员多时分不清属于哪次委托。
- 已完成任务行保留在会话任务存储中不消失（`apps/mirri-web/src/composables/client/useTaskPoller.ts:288-293` terminalHistory 保留逻辑），"列全部批次"有数据基础。
- 批次分组的可复用派生已有：`agentSurfaceCandidates`（按 parentToolCallId 分桶，`agentSurfaces.ts:73-100`）与 `buildSwarmGroups`（`apps/mirri-web/src/composables/swarmGroups.ts:77-80`）。
- dock 浮层现有高度封顶口径：`max-height: min(360px, 50vh)`，列表主体内滚、无条数截断（`apps/mirri-web/src/components/chat/ChatDock.vue:401-405`）。

### 14.4 自动聚焦链从未接线（2026-12-22 终审登记）

- US2.8 第 4 句承诺「主会话空闲时命令直接产生批次 → 直接切到该批次表面」，但实现链路从未通电：`focusSurfaceIfMainIsIdle`（`apps/mirri-web/src/components/chat/ConversationPane.vue`，defineExpose 内）自引入起全库零调用方（`git log -S` 确认 App.vue 历史上从未调用过），其内部的 `maybeAutoActivate` 门控也仅被它调用。
- 本节为 Phase 9 交付后终审登记的已知差距：白名单路由/打开集/批次键数据链均已就绪（Task 5 e2e 验证），缺的只是「命令发身后批次 spawn 时，若主会话空闲则调用该函数」的判别与接线；判别需要引擎侧信号（纯前端 turnActive/working 时序判别有竞态风险），接线时须同步守住 US2.8 第 4 句后半承诺（其余情况不新增标签、不改变当前表面，ADR-013 ⑦ 焦点纪律）。
