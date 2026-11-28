# 权限与审批（approval）— 架构与实现机制

> 本文档描述 TS 引擎（以 v2 为主）实现权限与审批的机制、数据流与接口形状。现状代码证据（file:line）见 [approval-context.md](approval-context.md)。动机仅以抽象问题陈述保留，不携带代码事实。

## 1. 总体结构

审批闭环由四层组成，自上而下：

1. **裁决层（Agent 作用域）**：`permissionGate` 监听每次工具执行前的否决事件，运行静态有序的 `permissionPolicy` 策略链，得出 `approve / deny / ask`。
2. **往返层（Agent 作用域）**：`toolApproval` 拥有审批往返——构建请求、发布事件、等待会话级审批中介、记录会话级规则、上报遥测、把拒绝格式化为模型可读的工具结果。
3. **中介层（Session 作用域）**：`interaction` 是与领域无关的「阻塞等待人类输入」内核，持有待决集合；`approval` / `question` 是其上的类型化门面。审批也可以完全不存在中介（无界面宿主）。
4. **呈现层（宿主侧）**：TUI 面板、web 卡片（经 REST/WS）、ACP 权限请求、SDK 处理器、无头自动批准——每类宿主一个适配器。

数据流向：

```
模型发起工具调用
  → toolExecutor 执行前钩子（两遍裁决事件）
    → permissionGate（策略链裁决）
      ├─ approve → 放行（可携带执行元数据）
      ├─ deny/result → 直接否决（拒绝消息回传模型）
      └─ ask → 延迟到「无其他监听者否决」后启动审批往返（toolApproval）
            → session approval 门面 → interaction 内核（park + journal）
            → 宿主呈现（TUI/web/ACP/SDK/headless）
            → 用户决策 respond → 决议折叠回裁决（放行 / 否决+消息 / 延续裁决）
  → 会话级批准 → permissionRules 记录 pattern → 后续同刻面调用被 session-approval-history 策略放行
```

### 设计动机（抽象）

- **两遍裁决**：审批往返是唯一有副作用的裁决（弹 UI、等人），必须保证「另一个监听者本会否决这个调用」时根本不发起审批——否则用户会在一个注定被丢弃的请求上浪费时间。第一遍同步裁决（立即否决/放行），第二遍才逐个调用延迟工厂。
- **内核与门面分离**：审批与问询（以及用户工具交互）共享同一套「挂起-应答-最近已解决」语义；把领域无关的等待语义做成内核，审批/问询只做类型化包装，避免三处各写一份排队与幂等。
- **静态有序策略链**：裁决优先序是产品语义（旁路全禁 > 用户 deny > 模式放行 > 会话记忆 > 用户 ask/allow > 敏感路径 > 兜底问询），以固定顺序的一组小策略表达，每个策略只回答「我是否对此调用表态」。

## 2. 裁决层

### 2.1 permissionGate

- 接口：`data()` 返回当前 `{ mode, rules }`；`authorize(context)` 供非事件路径主动裁决。
- 机制：向 `toolExecutor.onBeforeExecuteTool` 注册监听；对每个调用运行策略链：
  - `ask` → `event.waitUntil(() => requestToolApproval(...))`（注册冷工厂，不立即弹）；
  - `approve` → `event.pass(executionMetadata)`；
  - `deny` / 内联 `result` → 经 `toolApproval.resolvePermissionResolution` 转成否决。
- 每次裁决上报 `permission_policy_decision` 遥测（回合、调用、策略名、工具、模式、决定、原因明细）。

### 2.2 执行前事件的两遍语义（toolExecutor 侧）

- 事件对象提供四种陈述：`veto(result)`（首个否决立即生效）、`allow()`（立即终局放行）、`pass(metadata)`（放行并附元数据）、`waitUntil(factory)`（注册延迟裁决工厂）。
- 发射器两遍执行：第一遍逐监听者同步裁决（veto/allow 先到先得）；仅当第一遍无结论时，第二遍逐个调用 waitUntil 工厂——第一个返回 veto 的决定调用，返回元数据的并入放行痕迹。
- 四种陈述在窗口关闭后调用即抛错（防迟到的否决被静默忽略）。`rewriteArgs` 允许监听者改写参数（与本域无直接关系，属 tool-calling）。

### 2.3 permissionPolicy 策略链（静态有序）

链序即裁决优先序（详表与代码位置见 context）：

| # | 策略 | 表态条件 |
|---|---|---|
| 1 | `deny-all` | opt-in（btw 子代理启用后全禁，支持自定义消息） |
| 2 | `auto-mode-ask-user-question-deny` | auto 模式下的 `AskUserQuestion` → deny + 自行决策指引 |
| 3 | `user-configured-deny` | 用户 deny 规则命中（含 reason 的拒绝消息） |
| 3.5 | `private-network-fetch-deny` | FetchURL 解析到云元数据端点 → deny（含 never-bypass 契约；rust 方言新增，ADR-010） |
| 3.6 | `private-network-fetch-ask` | FetchURL 解析到内网地址段 → ask（任何模式，含 auto/yolo；刻面 `FetchURL(host:<host>)`，ADR-010） |
| 4 | `auto-mode-approve` | auto 模式 → 全放行 |
| 5 | `session-approval-history` | 会话级批准记忆命中 → approve（遥测带匹配策略与是否带参数） |
| 6 | `user-configured-ask` | 用户 ask 规则命中 → ask |
| 7 | `user-configured-allow` | 用户 allow 规则命中 → approve |
| 8 | `sensitive-file-access-ask` | 调用的文件访问涉及敏感文件 → ask |
| 9 | `git-control-path-access-ask` | 路径含 `.git` 组件、或位于 git 工作树控制目录 → ask |
| 10 | `yolo-mode-approve` | yolo 模式 → 放行（注意位置：在用户 ask 与敏感/git 之后，故这些面在 yolo 下仍会问） |
| 11 | `default-tool-approve` | 只读/编排类内建工具名集合 → approve |
| 12 | `git-cwd-write-approve` | posix 且 Write/Edit 全部写路径都在工作区内且 cwd 是 git 工作树 → approve |
| 13 | `fallback-ask` | 兜底 ask |

模式语义要点（由链序导出，详见 requirements US1.1）：

- **auto**：位置 4 全放行，故用户 ask 规则与敏感/git 面在 auto 下不生效；只有 deny 面（1/2/3/3.5）与内网抓取问询（3.6）先于它。
- **yolo**：位置 10 才放行，故用户 ask、敏感文件、git 控制路径在 yolo 下仍问询。
- **manual**：无模式放行，走默认放行（11/12）与兜底 ask（13）。
- **跨模式例外**：内网抓取问询（3.6）与元数据拒绝（3.5）在全部模式下生效（SDR-007/ADR-010）。

### 2.4 permissionMode

- **单一事实源（ADR-004）**：会话实时模式是权限裁决的唯一运行时决策源——裁决链只读取会话持有的实时模式；界面上显示的模式是该状态的镜像（乐观更新、服务端对账，落地失败显式暴露）。会话级真值在 wire 折叠态（`permission.set_mode` Op 还原的会话状态）；各代理侧（主/子代理）的 `PermissionManager` 持有的只是该实时模式的**投影**——靠 `setPermission` 广播、子代理派生继承与 resume 重播维持一致，运行时不存在按字面可寻址的「单点字段」。
- `PermissionMode = 'manual' | 'auto' | 'yolo'`，存为 wire 标量 Model（初始 `manual`），经 `permission.set_mode` Op 变更；`PermissionModeConfiguredModel` 标记「显式设置过」以区分默认值。
- `setMode` 幂等（同值且已显式配置则零动作），实际变化后发 `onDidChangeMode` 事件。
- RPC 面 `setPermission`：更新会话实时模式并向会话内全部存活代理广播（主代理、已存在子代理、蜂群成员）；子代理派生时以会话实时模式为初值（防御派生早于广播的时序窗口），派生后仍受后续广播覆盖。切换上报 `yolo_toggle` / `afk_toggle` 遥测。
- 会话建立路径保证「用户已选定的模式先于首回合首个工具裁决落地」：先选模式后建会话的时序下，建立路径把所选模式作为会话初始模式写入（与 CLI 启动参数同构，ADR-004）。
- `defaultPermissionMode` 配置节（config）：新会话的初始姿态种子与界面初始显示（ADR-004——不参与进行中会话的裁决，不做热覆盖）。
- `permissionModeInjection`：`permission_mode` 上下文注入变体——进入/离开 auto 时注入对应提醒；「上次模式」入 agent 状态；位置感知（被压缩折叠后下次注入重申）。

### 2.5 permissionRules

- 规则模型：`PermissionRule { decision: allow|deny|ask, scope: turn-override|session-runtime|project|user, pattern, reason? }`。
- wire Model `PermissionRulesModel` 持有 `rules` 与去重的 `sessionApprovalRulePatterns` 两个状态：
  - `permission.rules.add`（transient，不持久）：宿主在恢复/运行时注入规则（v1 不持久规则，宿主重进时重给）。
  - `permission.record_approval_result`（persisted）：审批结果入日志；仅「approved + scope=session + 带刻面」时把 pattern 加入去重集合。
- `matchesRule`：pattern 语法 `ToolName` / `ToolName(argPattern)` / `*`——工具名经 picomatch 通配匹配；带 argPattern 时交 `execution.matchesRule(argPattern)`（由工具的审批刻面实现，刻面生成属 tool-calling 域）判定；解析失败（空串/缺括号/空工具名）视为不匹配（配置层另有校验拒绝）。
- config 节 `[permission]`：TOML 的 `deny` / `allow` / `ask` 列表与 `tool`+`match` 简写归一为内部 `rules` 数组；pattern 合法性以解析器校验，非法规则使配置加载失败（不静默忽略）。
- 用户配置面策略只消费 `turn-override` / `project` / `user` 三个 scope；`session-runtime` 由会话记忆策略独占。

### 2.6 特殊裁决面（非策略链内）

- **计划审查**：`ExitPlanModeReview` 拦截携带非空 `plan_review` 展示的 ExitPlanMode 调用，直接走 `toolApproval.requestToolApproval`（origin `exit-plan-mode-review-ask`，**manual/yolo 下弹出；auto 模式下跳过审查**——计划提交在 auto 下直接放行，与目标启动确认的 auto 跳过一致），并把每种审批结局折叠为合成工具结果（批准→退出计划+计划全文+所选变体指令；Revise→保持+反馈；Reject and Exit→退出+终止回合；dismiss→保持）。注意拒绝侧的跨端差异：ACP 与 web 提供显式「Reject and Exit」，TUI 只提供「Reject / Revise」，TUI 侧拒绝走默认分支（保持计划模式+终止回合）。
- **目标启动**：goalService 监听 `CreateGoal` 调用，manual/yolo 且带 `goal_start` 展示时经 `waitUntil` 走审批（auto 跳过）；批准时可按 `selectedLabel` 切换权限模式。
- **蜂群排他**：swarmService 监听执行前事件，同批多个 `AgentSwarm` 或与其余工具混合时直接 veto（经 `formatDenyMessage` 格式化）。
- **旁路问询（btw）**：btw 子代理启用 `deny-all` 策略（自定义消息），一切工具调用拒绝。

## 3. 往返层（toolApproval）

- 接口：`resolvePermissionResolution(result, context, origin)`（把裁决折叠为放行/否决/再往返）；`requestToolApproval(context, askResult, origin)`（发起审批往返）；`formatDenyMessage` / `formatApprovalRejectionMessage`（拒绝文案）。
- `requestToolApproval` 流程：
  1. 组装 `ApprovalRequest { sessionId, agentId, turnId, toolCallId, toolName, action, display }`（display 缺省回退为 generic 形态，action 回退为 `Approve <tool>`）。
  2. 尝试解析会话审批服务（Session 作用域，无宿主界面时可能不存在）——**不存在则直接 auto-approve**（无界面嵌入的缺省）。
  3. 存在则发布 `permission.approval.requested` 事件，`abortable` 等待 `approvalService.request(...)`（回合中止信号联动）；取消类错误原样上抛，其余错误按 error 结局处理（发 resolved 事件、上报遥测、ask 结果的 `resolveError` 延续可自救）。
  4. 决议后发布 `permission.approval.resolved` 事件（含决策或 error）；`rulesService.recordApprovalResult`（approved+session+刻面 → 会话记忆）；上报 `permission_approval_result` 遥测。
  5. ask 结果的 `resolveApproval` 延续（策略/特殊流可把决策折叠为终局裁决，如计划审查的合成结果）；无延续时：approved → 放行（undefined），rejected/cancelled → 否决。
- 拒绝文案：`rejected` 与 `cancelled` 分别有明确措辞（可区分），可附用户反馈；**非主代理（worker）的拒绝/取消消息附加「换方法、别重试、别绕过」指引**。
- 事件契约：`permission.approval.requested / resolved`（resolved 的载荷是 request 上下文 + `ApprovalResponse` 或 `{ decision: 'error', error }`），进 DomainEventMap 供外部钩子与 UI 订阅。
- `ApprovalResponse { decision: approved|rejected|cancelled, scope?: 'session', feedback?, selectedLabel? }`——`selectedLabel` 承载「用户在多个放行变体中选了哪一个」（计划变体、目标启动档位）。

## 4. 中介层（Session 作用域）

### 4.1 interaction 内核

- `ISessionInteractionService`：`request`（阻塞等待应答）/ `enqueue`（不阻塞，经 `onDidResolve` 观察）/ `respond(id, response)` / `listPending(kind?)` / `isRecentlyResolved(id)` / `cancelPendingForTurn(turnId)` / `onDidChangePending` / `onDidResolve`。
- 待决集合存于 session 状态（`interaction.pending` / `interaction.recentlyResolved` / `interaction.nextId`），随会话生灭；id 缺省自动生成 `interaction-N`。
- `cancelPendingForTurn`：回合结束时把该回合挂起的交互以 `{ cancelled: true, reason: 'turn_ended' }` 收尾。
- 最近已解决表：60 秒 TTL、上限 256 条——供 REST 幂等判定（重复 resolve 短窗内可区分「已解决」与「从未存在」）。
- journal：每次请求/应答以 `interaction.request` / `interaction.resolved` Op 写到**发起代理**的 wire（`origin.agentId ?? 'main'`），冷启动转录折叠可重建交互实体；**挂起的 Promise 不从 journal 恢复**——无应答的请求在折叠语义中按取消处理（进程死亡恢复终态）。

### 4.2 approval / question 门面

- `SessionApprovalService`：`request` → interaction `kind: 'approval'`；`enqueue` / `decide(id, response)` / `listPending()`。请求 id 缺省取 `toolCallId`（稳定关联键），再退化为 `toolName:时间戳`。
- `SessionQuestionService`（问询，本域覆盖用户闭环）：`request`（可带中止信号与 agentId）/ `enqueue` / `answer` / `dismiss` / `listPending`；`QuestionResult = null（dismiss）| 扁平答案 Record | { answers, method }`。

## 5. 呈现层（各宿主接入）

### 5.1 嵌入式 SDK（node-sdk）

- 会话级 `setApprovalHandler(handler?)` / `setQuestionHandler(handler?)`：按 sessionId 注册进处理器表；清除即注销。
- 引擎审批 → `requestApproval(request)`：无处理器 → `{ decision: 'cancelled', feedback: 'No approval handler registered.' }`（不默认放行）；处理器抛异常 → cancelled + 错误事件（`SESSION_APPROVAL_HANDLER_ERROR`）+ 「Approval handler failed.」反馈。
- `setPermission(mode)` RPC 透传模式设置。

### 5.2 无头模式（CLI run-prompt）

- 无 TUI 时安装固定处理器：审批一律 `approved`；问询一律 `null`。

### 5.3 ACP 适配器

- 规范三选项（`approve_once` / `approve_always` / `reject`，optionId 不透明、name 回传为 `selectedLabel`）；计划审查特化（`plan_opt_<i>` / `plan_approve` / `plan_revise` / `plan_reject_and_exit` 命名空间；ACP 拒绝侧排序为 Revise → Reject and Exit，与 TUI 的 Reject → Revise 不同——两端拒绝选项集也不同，见 §2.6 跨端差异）。
- 问询桥接：ACP 无专用问询方法，问询复用权限请求面（`q{n}_opt_{i}` / `q{n}_skip` 选项命名空间）；多问题批次降级为只问第一题（遥测 `question_degraded` 记录丢弃数）、多选降级为单选；RPC 失败或未知选项一律返回无作答（null，dismiss 语义），不编造答案。
- 响应映射：`cancelled` outcome → cancelled；approve_once → approved；approve_always → approved+session；reject → rejected；**未知 optionId 一律 rejected（安全缺省）**；兼容旧客户端的 `approve` / `approve_for_session` 旧标识。
- 审批卡片：以 `${turnId}:${rawId}` 前缀 id 关联已渲染的工具卡，diff/file-io 预览与 plan_review 内容置顶，恒附 `Requesting approval to <action>` 摘要。
- 模式档位：ACP 四模式（default/plan/auto/yolo）映射为 `{ plan: bool, permission: manual|auto|yolo }` 两开关；模式列表与默认档在 session/new、session/load 响应中广播。

### 5.4 Web（经 kap-server）

- REST：`GET /sessions/{sid}/approvals?status=pending` 列待决（补 `createdAt` 元数据）；`POST /sessions/{sid}/approvals/{aid}` 提交决策。错误映射：会话不存在 / 审批不存在 / 已解决（60 秒幂等窗，`resolved:false` 信封）/ 校验失败。
- wire 保真缺口（有意为之）：引擎审批不过期，wire schema 要求 `expires_at` → 派生 `created_at + 24h`；`tool_call_id` / `session_id` 缺失时以 interaction id / 路径 id 兜底。
- WS 事件 `awaiting_approval`（会话状态含待决审批）；前端把 `approvalRequested` 事件落进每会话待决表，渲染审批卡片（含计划变体选择、Revise 反馈框、数字快捷键），会话状态机中「等待审批」优先级最高；断线重连经快照/REST 重建待决表。问询同理（questions 路由 + 问询卡片）。
- TUI 的 ACP 之外的本地路径与 web 的差异：TUI 面板内嵌于终端 UI（模态协调器串行 approval/question）；web 卡片为页面内组件、可多会话并存。

### 5.5 TUI（mirri-code）

- `ReverseRpcController`：`show(payload)` 返回 Promise；一次一个、按到达顺序排队；`respond` 解当前并推进；`cancelAll(reason)`（会话切换/重载）把当前+排队全部以 cancel 响应收尾；`autoResolveFor` 钩子实现「session 级批准继承给排队中的同 action 请求」（丢弃 feedback/selectedLabel）。
- `ReverseRpcModalCoordinator`：approval / question 两类模态的互斥与串行（当前接线下两类各自 FIFO 串行、异类互斥先后呈现）。
- 审批适配器：SDK `ApprovalRequest` → 面板数据（标题映射、generic 参数推导预览块、8 种高危命令模式标注、`ToolInputDisplay` 14 形态 → 展示块、选项特化：默认四项 / 计划审查 / goal_start 档位）；面板响应 → SDK `ApprovalResponse`（`approved_for_session` → approved+session）。
- 审批面板组件：块渲染（diff 聚类 3 行上下文、内容高亮 10 行截断、danger 警示）、键盘（↑/↓/数字/回车/Esc/Ctrl+C/Ctrl+D 拒绝/Ctrl+E 预览/Ctrl+O 工具输出）、行内反馈输入、最多 5 块 + brief 去重、提示行。
- 会话接线：切换/重载会话时注销旧 handler、`cancelAll` 并为新会话重装 handler。
- 模式命令：`/auto`、`/yolo`（on/off/toggle，含状态提示文案）、`/permission` 选择器（设置入口可达）；`--auto`/`--yolo` 启动参数；goal/swarm 命令的启动确认对话框（选择后经 `setPermission` 切档，goal 创建失败回滚原档）。

## 6. 外部钩子与遥测

- `PermissionRequest` / `PermissionResult` 钩子事件：fire-and-forget 触发（不阻断审批主流程），载荷为脱壳后的请求/结果上下文，匹配器按工具名过滤。
- 遥测面：`permission_policy_decision`（逐裁决）、`permission_approval_result`（逐往返，含 duration_ms、surface、session_cache_written、has_feedback）、`yolo_toggle` / `afk_toggle`（模式切换）、`plan_submitted` / `plan_resolved`（计划审查）。

## 7. v1 侧（legacy，仅存差异摘要）

- v1 `PermissionManager`：策略链可动态 unshift（`DenyAllPermissionPolicy`）；规则经父代理链共享（子代理继承父的 rules/mode——`parent` 链 + `modeOverride`）；规则不持久（恢复时宿主重给）。
- v1 协议审批中介（daemon 侧）：`IApprovalService` / `IQuestionService` 一次性 broker（request + resolve/dismiss + listPending），经 `event.approval.requested` WS 广播 + REST resolve；协议形态带 daemon 铸造的 ULID `approval_id` 与 **60 秒 `expires_at`**；问询协议面合成 `q_<i>` / `opt_<i>_<j>` 稳定 id、5 态答案联合（single/multi/other/multi_with_other/skipped），回传时把 id 翻译回问题/选项文本（未知 id 原样保留可诊断）、`click` 应答方式在进程内被丢弃。
- v2 的 wire 迁移 `1.1 → 1.2`：旧版会话批准记录无 `sessionApprovalRule` 时按动作描述推导 pattern（`run command → Bash` 等），不可恢复动作（计划模式内命令、后台命令）不推导——宁可恢复后多问。
- v1 与 v2 的裁决面基本同构；v2 差异：策略链静态化、规则/模式入 wire Model、interaction 内核统一审批与问询、审批无过期。

## 8. 架构决策记录

### ADR-001（2026-09-12）审批往返采用「两遍裁决 + 冷工厂」而非同步等待

- **背景与动机**：审批是唯一有副作用的裁决面；若在同步裁决阶段直接弹审批，其他监听者（如计划守卫、外部 PreToolUse 钩子）可能本会否决该调用，用户就在一个注定被丢弃的请求上被打断。
- **决策**：第一遍同步裁决（veto/allow 先到先得），第二遍才逐个调用 `waitUntil` 注册的冷工厂发起审批往返。
- **被否决的备选**：同步阶段直接弹审批（用户被无谓打断）；全部裁决都延迟（放行/拒绝也要两遍，无谓增加往返延迟）。
- **影响范围**：§2.1、§2.2。

### ADR-002（2026-09-12）待决交互「内存态、journal 只做重建」的恢复语义

- **背景与动机**：进程崩溃时可能存在挂起未决的审批/问询；恢复时若重建等待 Promise，会与「用户早已不在那个上下文」的现实冲突，且无人应答会永久悬挂。
- **决策**：挂起语义只存在于内存（随会话生灭）；journal 记录请求与应答仅用于冷折叠重建交互实体；折叠中「有请求无应答」一律按取消终态处理。
- **被否决的备选**：恢复时重建未决审批并重新弹出（用户面对过期的上下文，且新进程的 UI 可能未连接）。
- **影响范围**：§4.1、requirements US10。

### ADR-003（2026-09-12）模式语义的链序设计（yolo 仍保留高危问询，auto 才全放行）

- **背景与动机**：两种「自动」姿态的安全预期不同：yolo 面向「可信批量工作但别动我的敏感文件」；auto 面向「无人值守全放行，连问询都不要」。
- **决策**：`auto-mode-approve` 置于用户 ask 规则与敏感/git 面之前（auto 下这些面不再打断）；`yolo-mode-approve` 置于其后（yolo 下用户 ask、敏感文件、git 控制路径仍问询）；`AskUserQuestion` 仅在 auto 被拒并附「自行决策」指引。
- **被否决的备选**：两档同等全放行（丢失 yolo 的高危防线，与 UI 文案「AI decides which actions need your approval」不符）。
- **影响范围**：§2.3、requirements US1.1。

### ADR-004（2026-09-16）权限模式的单一事实源与会话内全量广播

- **背景与动机**：模式状态存在多个潜在写入面（配置默认值、CLI 启动参数、TUI/web/ACP/SDK 的切换入口、目标/蜂群启动确认的档位选择）。若无唯一的权威持有者与明确的传播规则，不同环节可对同一会话持有不同姿态，产生「界面显示 A、裁决按 B」的认知错位（requirements SDR-004）。
- **决策**：
  1. **唯一事实源**：会话实时模式由会话作用域持有（每会话一份），裁决链只读取它；界面是乐观镜像 + 服务端对账。
  2. **专用变更通道**：模式变更不随消息携带，只经专用设置通道；设置通道承担三件事——更新会话状态、持久化（wire journal）、向会话内全部存活代理广播。
  3. **派生初值 + 广播兜底**：子代理派生时从会话实时模式取初值（防御派生早于广播的时序窗口），派生后的代理仍受后续广播覆盖——两道机制叠加保证无窗口不一致。
  4. **先落地后裁决**：会话建立路径保证用户已选定的模式在首回合首个工具裁决前落地（先选模式后建会话的时序下由建立路径写入初始模式，与 CLI 启动参数同构）。
  5. **种子不参与裁决**：配置默认模式仅为新会话初始姿态与界面初始显示的种子，不参与进行中会话的裁决，不做热覆盖（区别于用户规则热推送——规则是声明式约束的增量集合，模式是会话姿态的单值，语义不同）。
  6. **失败显式暴露**：模式设置未能落地时必须向用户显式暴露，不得静默吞掉（乐观更新回滚并提示）。
- **被否决的备选**：①消息携带模式——与本域既有设计（模式状态只经专用通道）冲突，且引入「同回合内模式漂移」的双写竞态；②子代理派生时快照后不再跟随——存在已存活子代理停留在旧姿态的窗口，违背全量实时生效；③配置变更热推送覆盖会话实时模式——全局配置不应覆盖会话内用户的显式选择。
- **影响范围**：§2.4、§5（各宿主的模式入口）；requirements US1.2 / SDR-004；v3 现状缺口见 context §8。

### ADR-005（2026-09-16）审批展示 wire 契约采用内部标签 `kind` 协议方言

**决策**：Rust 引擎 `ToolInputDisplay` 跨线（`approval.ask` / `session.snapshot` 的 `tool_input_display`）一律序列化为内部标签方言——`{ "kind": "file_io", "path": ..., "operation": ... }`，变体名与字段名以 `rust-core-design/01-protocol-unification.md` 的 `ToolInputDisplay` schema 为准（语义蓝本即本域 14 形态）。serde 侧用 `tag = "kind"` + `rename_all = "snake_case"` + Option 字段 `skip_serializing_if` 实现。

**备选与否决理由**：(a) serde 默认外部标签（`{"FileIo": {...}}`）——任何按 kind 判别的客户端（web/TUI/ACP）都读不出形态，全部降级 generic，正是本 ADR 要修的缺陷；(b) 只发扁平 `summary` 字符串（01-protocol-unification 初稿）——无法渲染 diff/文件内容/目标文本等结构化预览，US3.1/US9.1 不满足。

**后果**：`goal_start` 需携带 objective/completion_criterion（CreateGoal 在 resolve 阶段即有）；`plan_review` 需携带 plan/path/options（ExitPlanMode 从 PlanManager 读取）；`diff` 携带 before/after。`todo_list`/`background_task` 保持无字段单元形态（面板类工具 manual 模式自动放行，不弹审批）。

### ADR-006（2026-10-07）Rust 方言：计划内容经 ExitPlanMode 参数内联提交，而非 v1 的宿主计划文件流

**决策**：rust v3 内核的计划模式中，模型通过 `ExitPlanMode` 的 `plan` 参数直接提交完整计划文本（落 `plan.revision` op 的内联 `planText`，`plan_mode.exit` 前置写入），替代 v1 的宿主托管计划文件流（宿主铸造路径 + Write/Edit 白名单例外 + ExitPlanMode 读盘）。v1 的 `plan_review` 审批展示（plan/path/options）与全部审批结局语义（§2.6）不变；`path` 字段在 rust 方言下保持缺省。

**备选与否决理由**：(a) 宿主计划文件流（TS parity）——需要计划文件路径铸造、注入、守卫路径例外与读盘四段新机制，且现有 rust 宿主（embedded server）从未实现该流（`set_plan_file_path` 生产零调用），为一个无消费者的机制扩权限面不值得；(b) 仅修守卫放行 ExitPlanMode——计划文本无来源，`ExitPlanMode` 必然死在「No plan text found」，闭环仍断。

**后果**：计划文本的唯一权威来源是 `plan.revision` op 的 `planText`（恢复路径已有）；`PlanManager::set_plan_text` 为工具写侧；计划模式指引文本与守卫允许列表（Read/Grep/Glob + AskUserQuestion + EnterPlanMode/ExitPlanMode）完全对齐。

### ADR-007（2026-10-13）问询关闭的回传形态与回合终止机制

**决策**：问询关闭（`QuestionResult = null`）的回传从「无指引的空答案」改为**带强制终止语义的结构化结果**，引擎侧保证回合结束，不依赖模型自觉。

- **回传形态**：关闭时问询工具结果携带三要素——结局（关闭，区别于逐题跳过的部分作答）、行为指令（不要基于猜测继续；结束本轮输出，等待用户主动输入）、可选的用户关闭原因（提供原因输入的接入面才携带）。后台变体（`background: true`）不终止回合：任务以取消定局，取消通知携带同样的行为指令送达发起代理。
- **终止机制**：前台问询关闭 → 工具结果回传 → 引擎在该工具调用所在的回合边界强制终止（复用回合终止既有机制，与「审批拒绝并终止」同构）；同回合其余未决问询以「回合已结束」取消收尾，未决审批不受连带。**递延注记（2026-10-13，落地批次）**：「同批并行问询的兄弟问询取消」尚未实现——同一步内并行发起多个问询且用户仅关闭其一的场景下，被关闭问询的 `stop_turn` 因批次需等待全部 future 而暂不生效；作为后续项挂账（实现方向：回合收尾时撤销该回合仍在挂起的问询 gate 条目），落地前该子句不构成对实现的约束。
- **重问护栏**：同一会话内对刚被关闭的问题原样重问，在工具入参校验层拒绝并回附行为指引（先例：`QUESTION_UNSUPPORTED_FAILURE_MESSAGE` 的「Do NOT call this tool again」模式）。

**备选与否决理由**：(a) 维持现状（空答案 + 一句说明，模型裁量）——SDR-005 已裁决否决（意图不明时不得以猜测继续）；(b) 只改回传文案不强制终止（软指引）——依赖模型自觉，行为不可验收，骚扰循环风险留存；(c) 关闭即中止整个会话——过度反应，关闭只是拒绝这次交互，不是终止协作。

**后果**：`QuestionResult` 的 `null`（dismiss）分支语义变更为携带行为指令的终态。**修订（2026-10-13，落地批次）**：终止语义的 Rust v1 范围收敛为「gate dismiss（用户关闭面板经 `question.dismiss` / gate 通道解析）」——引擎在该路径强制 `stop_turn`。无头缺省（问询一律 null）与 ACP RPC 失败降级路径产生的「无作答」**暂不终止回合**（维持各自降级语义，见 ROADMAP 开放项 10 剩余项），对齐与否作为后续裁决显式挂账，不作为本 ADR 的既成约束。重问护栏的记忆环为**会话内存态**（不随 resume 重建、容量 256 逐字匹配）——「同一会话内」按进程内会话生命周期理解，跨 resume 的原样重问不拦截（诚实边界，如需持久化再立新 ADR）。glossary AP5 同批登记。

### ADR-008（2026-10-24）问询投递的连接韧性：槽位重解析等待环（SLOT-RESOLVE-RETRY）

**背景与动机**：长回合中客户端连接可能中途断开并重连（网页刷新、心跳踢除、客户端进程重启）。现状是投递失败即终局：工具在解析期把回调快照烤进闭包，连接断开后快照永久失效，`question.ask` 立即失败回传模型，用户无感知（现状证据见 context §10；需求裁决见 SDR-006）。

**决策**：`question.ask` 的投递从「单次回调调用、失败即终局」改为**按投递尝试循环 + 通道错误时等待重连**：

- **投递尝试 = 回调槽位当前解析**：`AskUserQuestionTool` 不再在 `resolve_execution` 时一次性快照回调。阻塞与后台两条路径都改为在**每次投递尝试时**从会话共享的回调槽位（`ReverseRpcSlot`）解析当前回调：投递成功 → 进入既有的「gate 双通道收敛」等待；投递返回**通道类错误**（连接关闭/出队失败——回调方以稳定错误签名表达，而非字符串匹配）→ 视为一次「通道不可用」事件，进入等待环。（实现形态，2026-10-24 落地批次：稳定签名 = `reverse_rpc::CHANNEL_ERROR_PREFIX` 常量 + `is_channel_error` 谓词，实现方经该常量构造、消费方经该谓词判定，禁止散落字面匹配。）
- **「从未附着」与「附着后断开」结构性区分**：调用时槽位为空（无头模式、嵌入式未注册处理器）维持既有快速失败语义（SDR-006 范围边界）——等待的前提是用户曾经在场。连接 teardown **不清空槽位**——这是「从未附着 vs 附着后断开」区分的判别前提，属本决策的约束而非偶然现状（若 teardown 清空槽位，所有「附着后断开」将静默退化为「从未附着」快速失败，韧性机制整体失效）；teardown 后槽位仍持有旧回调、投递以其通道类错误判定断开。因此「槽位有回调但投递失败」即「附着后断开」，进入等待；「槽位为空」即「从未附着」，立即按既有无承接方语义收尾（循环中途槽位变空视同通道类错误继续等待，不退出等待环）。
- **gate 注册与 request_id 生命周期**：进入投递循环前一次性向问询门面注册、**全循环复用同一 `request_id`**：每次重试投递的 payload 携带同一 id（客户端去重与卡片锚点）；通道类错误**不撤销** gate 注册（等待期间待决列表可见、`question.answer` 可凭该 id 先行作答——双通道先到先得在等待环内继续成立）；仅在收到响应、用户 dismiss/answer、回合取消或等待上限到期时按各终态收尾/撤销。投递成功后等待作答期间连接再断同样不收尾——gate receiver 仍可经重连后的应答通道解决。
- **等待环 = 限时 + 可取消 + 槽位变更感知**：等待环以固定间隔（500ms）重新解析槽位并重试投递（「错则再等」式重试——不用 `Arc` 身份比较预判，直接以投递结果判定通道是否恢复，语义单一且无需比对语义约定）；退出条件为投递成功（转入 gate 双通道等待）、`ctx.cancel`（用户中止，保持既有取消语义，非错误收尾）、问询 gate 双通道先行解决（等待环让位）、或等待上限到期 → 以可区分的「通道不可用」错误回传模型并附降级指引（纯文本提问或稍后重试），**不触发问询关闭护栏**（护栏只由用户 dismiss 写入）。（上限计时语义，2026-10-24 落地批次：上限只对「通道已断开」的累计等待计时——自首次通道类错误起算、覆盖全部重试间隔；投递在途（通道未判死）与投递成功后的作答等待不受上限约束——作答等待维持既有无限期契约。）**后台路径差异**：后台 detached 问题的 future 无 `ctx.cancel` 可观察（既有结构），其等待环退出条件为投递成功、gate 通道解决或上限到期；后台问题被显式停止（TaskStop）时，其 gate 待决登记随之撤销（SDR-006 范围边界——不依赖上限兜底；实现上经等待环每次 500ms 重试轮询任务状态发现 Stopped——无信号注册使 stop 只翻转状态，轮询是 detached future 唯一可观察停止的面）。
- **重连后的送达**：等待重连的问询经投递循环的重试送达用户眼前（槽位重装后 ≤500ms 内新的 `question.ask`）。问询卡片在客户端侧的重现以此重投递为机制；approval 式的订阅期 `list_pending` 重推不适用于问询（挂账见 ROADMAP 开放项 11e）。
- **范围边界**：无 gate 内核的裸嵌入式路径（`None => callback.call(...)` 直调）保持现状立即失败（该路径无待决事实源，挂起无法被外部解决）；审批的 `approval.ask` 投递路径不在本 ADR 变更范围（见 SDR-006 范围边界）。阻塞路径的等待环位于既有 `drive_ask_with_keepalive` 包裹之内，存活心跳覆盖等待全程（stall watchdog 不误杀）；后台路径不阻塞回合，无 stall 暴露，不需心跳。

**备选与否决理由**：(a) 在传输层（ws_rpc 连接 teardown）把断连缓冲为重连重放——把连接语义埋进传输层，嵌入式/ACP 等其他宿主无法受益，且 teardown 的 fail-fast（防往死 outbox 排队）本身是正确防御，不应削弱；(b) 槽位改为 watch 通道实现精确唤醒——接口形态改动波及所有持有 `ReverseRpcSlot` 的装配点，收益只是把「秒级重试」变「即时」，对分钟级的重连场景不成比例；(c) 问询工具直接持有 SessionManager 引用跨层查询会话状态——工具层依赖会话管理器，层次倒挂。

**后果**：`AskUserQuestionTool` 的 `resolve_execution` 不再捕获回调快照；阻塞路径与后台路径各自内嵌投递循环。回调 trait（`ReverseRpcCallback::call`）的错误约定需补文档化语义（通道类错误 vs 业务类错误），ws_rpc 的 `WsReverseRpcCallback` 与 embedded 的 `ReverseRpcCallbackImpl` 按约定返回通道类错误签名。等待上限为服务级配置（缺省 5 分钟），热更新语义随服务配置既有规则。SDR-006 同批落档。

### ADR-009（2026-10-25）问询事件承载完整载荷：触达通道自足，作答通道不变

**背景与动机**：问询投递有两条线路，职责不同——反向 RPC 是唯一的**作答**通道（引擎等它的回包），`event.question.requested` 是**触达**通道（durable、可游标重放、可跨客户端）。当触达通道只携带第一题的摘要文本时，任何仅凭它建卡的客户端只能渲染出没有选项的降级卡；而客户端为两个来源合成的卡片共用同一个请求 id，去重策略一旦是先到先得，降级卡就会挤掉完整卡，用户直接失去可点选的选项。

**决策**：`event.question.requested` 的载荷同时携带完整问题项（`questions`）与第一题摘要文本（`question`）。

- **职责边界不变**：作答仍只走反向 RPC 与其 `question.answer` 回落；事件不承接任何作答语义。
- **摘要字段保留**：只读摘要的消费者（命令行打印模式、契约镜像）不需要逐项解析，`question` 继续存在，值等于第一题文本。
- **标识符在投影期铸造**：事件本身以工具入参原文承载问题项（无 id）；id 由投影补齐，与快照读面共用 rust 侧的同一实现（`mirri-core` 的 question-items 铸造点），两处各自铸造必然漂移。option 的 id 取 label 本身——引擎把答案串原样回传模型，独立 id 空间会让工具结果不可读。客户端侧另有一步兜底铸造（web 在收到的项缺 id 时补 `q_<idx>`），其方案与 rust 侧一致；它会随 rust 侧已铸 id 一起落在同一命名空间里，不再出现 `q0` / `q_0` 两套。
- **客户端去重改为信息量优先**：同一请求 id 的重复公告中，条目数与选项数更多的卡片胜出，内容相同的重复为无操作。

**备选与否决理由**：(a) 让事件继续只带摘要，由客户端收到后回拉快照——每题多一次往返，且仍要处理与直播卡的合并时序，复杂度更高；(b) 删除触达通道、只留反向 RPC——触达通道的价值恰在反向 RPC 失效的场景（重连、第二客户端），删除等于放弃这些场景；(c) 由客户端按需自行补全选项——客户端无从得知完整选项，不可能。

**后果**：事件环形缓冲中每道问询多存至多 4 题 × 4 选项的内容（低频、有界，且该缓冲本就随进程退出而丢弃；落盘的 `wire.jsonl` 不承载 `SessionEvent`）。`event.question.requested` 的载荷契约变更登记于协议镜像测试；开放项 11e（重连后按快照重推卡片）仍保持独立裁决——本记录只让事件自身自足，不引入新的重推机制。

**已知局限（本记录不修复，需另行裁决）**：作答回落路径 `question.answer` 每个请求只接受一个答案字符串，客户端在没有反向 RPC 应答方时（第二个窗口、重连后的客户端——正是本记录要让它渲染完整卡的那些客户端）取 `answers` 映射的第一项送出，多题卡片中第 2..N 题的答案不会到达模型。改动前这些客户端只看到单题摘要卡（丢 0 题），改动后它们能看到并作答全部题目，因此该局限的暴露面随之扩大。修复方向是把整个答案映射序列化为单个字符串（与反向 RPC 路径的可读性对齐），或给 `question.answer` 增加按题传答案的形态；两者都改动 wire 契约，不在本记录范围。

### ADR-010（2026-10-27）内网地址抓取：策略链问询取代 provider 层硬拒

**背景与动机**：`FetchURL` 在网络层对所有私网/回环/链路本地地址（含 CGNAT 段，也是常见虚拟组网工具的地址段）一律硬拒。该防护的本意是防止模型被诱导去访问用户本机或内网服务（SSRF），但对「用户明确想抓内网内容」的场景（本地开发服务器、Tailscale/内网机器上的文档面板）构成一刀切的不可用：模型只能拿到一句技术性拒绝，用户没有任何批准的通道。把这类低频但真实的合法需求完全堵死，不符合「意图不清晰时询问用户」的域内原则——对私网目标的访问意图不明（可能是模型被诱导，也可能是用户委托），正确动作是**问**，不是**猜**（拒绝也是猜）。技术上，provider 层是全局单例、无请求上下文，在那里做放行判断既拿不到会话身份，也无法发起审批往返，注定只能硬拒或裸配置。

**决策**：私网地址问询从 provider 层上移到权限策略链，provider 层保留为防绕过执行层：

1. **两条新策略，置于 `auto-mode-approve` 之前（§2.3 链序 3.5/3.6）**：`private-network-fetch-deny`——`FetchURL` 目标解析到永久拒绝段（见 2）时直接 `Deny`（含 never-bypass 行为契约文案）；`private-network-fetch-ask`——目标解析到可问询段时返回 `Ask`，问询理由携带域名、解析出的 IP 与段名（如 `loopback`、`RFC1918`、`link-local`、`CGNAT/Tailscale`、`ULA`）。二者绝对优先于两个模式放行策略（`auto-mode-approve`、`yolo-mode-approve`）与默认放行清单——auto/yolo 下抓取内网地址同样弹审批。
2. **地址分级**（本清单为唯一权威枚举，消费端文档与术语表引用此处、不另行枚举）：
   - **可问询段（Ask）**：IPv4 回环 `127.0.0.0/8`、RFC1918 私网、链路本地 `169.254.0.0/16`（**不含** `169.254.169.254`）、CGNAT `100.64.0.0/10`、未指定 `0.0.0.0/8`；IPv6 回环 `::1`、链路本地 `fe80::/10`、唯一本地 `fc00::/7`；`localhost` 与 `*.localhost` 主机名。
   - **永久拒绝段（Deny）**：IPv4 `169.254.169.254` 与 IPv6 `fd00:ec2::254`（云厂商元数据端点）。用户在审批卡上"批准"它几乎必然是被诱导的结果（prompt injection 的经典凭证窃取目标），不提供批准选项。
   - **多地址解析取最严值**：任一地址落入永久拒绝段 → 整次 Deny；否则任一地址落入可问询段 → Ask；全部公网 → 放行。**策略层解析失败 → Pass**（问询策略不表态，交由执行层按既有 DNS 错误收尾——安全兜底仍在 provider 的无豁免即拒）。
   - **归一化与旁路形态**（IPv4-mapped IPv6 `::ffff:a.b.c.d`、NAT64 `64:ff9b::/96` 等）与 IP 字面量/IDN 的 host 刻面形态，随共享分类器的实现清单裁决；分类器实现前 mapped 地址按其映射的 IPv4 分级。
3. **豁免自查（问询策略内部）**：`private-network-fetch-ask` 返回 `Ask` 前先检查 (i) 会话批准记忆中是否存在本次 host 的刻面命中、(ii) 用户规则中是否存在匹配同刻面的 allow 规则——命中任一则 `Pass`（放行交由链上既有的会话记忆/用户 allow 策略完成，避免先于它们短路）；deny/ask 规则对内网目标照常由链序解释。即：**豁免与放行不是本策略的职责，本策略只对「未被记忆/规则覆盖的内网目标」表态**。（实现注记：带参数刻面在 `session-approval-history` / `user-configured-allow` 的既有匹配器下不命中，豁免后的实际放行由 `default-tool-approve` 承接——`FetchURL` 须留在默认放行清单；这是该决策的既有链序事实而非新增耦合。）
4. **防绕过（provider 层语义变更）**：provider 保留解析与逐跳校验作为最终防线，但语义从「命中即拒」改为「请求存在内网豁免权才放行」。豁免权经执行元数据传入（审批批准后由策略结果标记，含批准时刻解析出的地址集合——豁免的是目标域的地址变化，不豁免全新内网目标），与 URL 重定向逐跳校验一致。无豁免权的内网命中维持现状错误（永久拒绝段用 never-bypass 契约文案，其余可区分错误并提示须经用户批准）。
5. **重定向降级问询**：重定向跳向非豁免内网地址时无法中途弹审批（审批发生在调用前），硬拒并附明确指引（附重定向链，建议用户直接 fetch 最终 URL）。
6. **按 host 的会话级记忆与用户规则**：本策略问询的 `Ask` 携带审批刻面 `FetchURL(host:<host>)`（host 归一化：小写、去端口）。「本会话内均批准」后同 host 的后续抓取经决策 3 的豁免自查放行（含端口变化）；跨会话持久放行经用户规则 `[[permission.rules]]` 的 `FetchURL(host:...)` 刻面声明（`allow` / `deny` / `ask`）。会话记忆匹配按刻面精确比较（模式串带参数段时经工具侧 host 刻面匹配器判定）。
7. **无审批承接方时安全缺省拒绝**：无头等无承接方场景下，内网问询**以拒绝收尾**（区别于外网抓取的无头自动批准）——没有用户在场就不能放行内网访问，也不产生任何记忆。问询的「无头拒绝」缺省与普通问询的「无头批准」缺省在策略结果上可区分（内网问询携带「无承接方时拒绝」标记）。
8. **私网目标强制本地执行**：目标分类为可问询段或永久拒绝段时，抓取**不委托云端抓取后端**，直接走本地 provider——内网主机本就只有本地网络可达，云端后端的网络上下文与用户批准语义错配（用户批准的是「我的内网」，云端执行命中的是云侧网络，含云厂商自己的元数据端点）；云端后端自身的 SSRF 防护属云端服务侧责任，不在本域执行层防线内。（执行子集：IP/localhost **字面量**目标在托管前拦截；需 DNS 的内网主机名依赖云端失败后的本地兜底拒绝——fail-safe 方向，残余已记录于 ROADMAP 开放项 12。）

**备选与否决理由**：(a) 纯配置逃生舱（`allowed_private_hosts` 白名单，不动审批流）——默认体验仍是硬拒报错，未解决核心 UX 问题，且不产生审批事件、无观察面，行为静默；(b) 保留 provider 层判断、加查询回调——层次倒挂：provider 是无上下文单例，让它回调会话层权限会引入跨层耦合，等于把策略链机制重造一遍；(c) 所有 fetch 全量按域名走 allow/ask/deny——审批疲劳（每次抓网页都要点一次），公网抓取本就低风险，且改变既有 Manual 模式的默认放行语义，冲击面不成比例；(d) 云元数据端点也走问询——被诱导的"批准"等于凭证泄漏，不可接受；(e) 问询策略放行会话记忆/用户 allow（豁免自查从策略中拿掉，交链序解决）——记忆与 allow 策略在链上位于模式放行之后，对内网目标永不可达，「批一次本会话」与 allow 规则两个承诺直接失效，故豁免自查必须内聚在问询策略里。

**后果**：`FetchURL` 的默认放行语义对**公网地址不变**（Manual 下不弹审批）；provider 错误文案按分级更新（永久拒绝段用 never-bypass 契约文案，其余无豁免内网命中保持可区分错误并提示须经用户批准）；fetch 结果对模型的描述不承诺"绝不抓内网"，改为"内网地址需要用户批准"（云元数据端点标注恒定阻断、无批准通道）；策略链新增两条策略，链序见 §2.3。问询理由中的解析地址与段名在各审批卡（TUI/web/ACP）经问询理由行的通用渲染呈现，不新增预览块形态。元数据端点列表未来扩展 IPv6 `fd00:ec2::254` 之外的形态时，作为独立 ADR 增补。

### ADR-011（2026-11-22）审批展示契约的机器执法：共享样本集 + 三方穷举对拍

**背景与动机**：审批展示词汇表跨三份手工镜像（rust 枚举、TS zod schema、web 呈现映射）以字符串相等同步，无编译期关联。任何一端漂移（新形态漏改、字段名不一致、必填字段与线况不符）都不报错，只在用户面前降级为空审批卡（动机见 requirements SDR-008）。

**决策**：
1. **共享 wire 样本集**：`rust/crates/mirri-core/test-fixtures/tool-input-display.json` 为机器可读的权威样本集——每形态一份规范线况样本（与 rust serde 实际输出逐字节一致）。rust 序列化测试以该样本集为期望值驱动（单一期望源），并钉死「形态穷举 + 无空字符串字段」。
2. **三方对拍测试**：(a) rust：每个 `ToolInputDisplay` 变体序列化结果必须命中样本集；(b) TS：每份样本必须被 `ToolInputDisplaySchema` 解析，schema 形态集合 == 样本集形态集合；(c) web：每份样本经 `buildApprovalBlock` 必须命中声明的目标块形态（声明表内显式声明 generic 降级的除外）。任何一端加形态/改字段而不更新样本集或其他两端，CI 即红。执法边界（诚实声明）：以样本集、TS schema 或 web 映射先行的漂移由对拍机器执法（漏改即 CI 红）；新增 rust 变体方向例外——rust 测试的 `cases` 手工维护、无变体穷举 derive，须按 SDR-008 决策 2 以流程纪律随变体登记样本集（漏登不自动红），此时由 web 端「工具名 + 原始载荷」兜底呈现作优雅降级背板。
3. **语义化行动描述**：`ToolInputDisplay::describe_action(tool_name)` 从展示载荷派生「动词 + 对象」行动文案，审批请求的 `action` 字段统一由它生成（替代无信息的 `execute <tool>` 占位）。文案为英文自由文本、非契约字段，可随呈现层演进。
4. **构造点空展示禁令**：审批快照的 `display` 不允许为空对象（缺展示时构造 generic 形态并携带非空摘要）；`generic` 形态的 `summary` 必须非空，空时回退工具名。
5. **schema 收紧**：`approvalRequestSchema.tool_input_display` 从宽松类型收紧为规范方言 `ToolInputDisplaySchema`；v1 旧方言别名（`shell`/`file_content` 等）的容忍读取仅保留在 web 呈现映射（presentation-layer tolerance），契约层只承认规范方言。

**已知线况修正（对拍暴露的既有漂移，同批修复）**：TS schema 的 `goal_start`（`completionCriterion` → `completion_criterion`，移除引擎从不发送的 `mode`）、`plan_review.options[].description` 改可选、`todo_list`/`background_task` 改单元形态（字段可选）、`task_stop.task_description` 改可选——全部向 rust serde 实际线况（01-protocol-unification.md 的 `ToolInputDisplay` schema）对齐；01 文档 oneOf 同批补 `scheduled_task_create` 形态。

**备选与否决理由**：(a) 代码生成单一 schema（JSON Schema → rust/TS 双端）——为一个十余形态的词汇表引入生成器基建不成比例，且本仓库无既有 codegen 管线；(b) 运行时强校验拒绝非规范载荷——把漂移从「降级卡」变成「整条审批丢失」，故障更重；(c) 只修前端兜底不建对拍——兜底止血但漂移会继续累积，用户仍拿不到结构化内容。

**影响范围**：`mirri-core`（describe_action、样本集对拍测试、空展示禁令）、`packages/protocol`（schema 对齐与收紧）、`mirri-web`（兜底呈现与覆盖对拍）；SDR-008 同批落档。跨语言契约的执法模式沿用 RPC 方法表（TSV ⇄ 注册表 parity test）先例。

### ADR-012（2026-11-27）审批载荷的单一权威类型：内容不可分割，触达通道自足

**背景与动机**：一次审批的可决策信息被拆成两条线路投递——广播事件只携带身份（请求 id、工具名、归属），内容由点对点反向调用补送。这个拆分本身可接受（触达线路要 durable/可重放，应答线路只是信令），但它被实现成了**两份独立的手工拼装**：活体 ask、闸门快照、重连补发、快照读面各自就地拼 JSON，快照结构体的 `display` 还是从活体那份 JSON 里回抄。于是：

1. 「审批已出现、内容尚不可得」成为一个**合法且长期存在**的状态——单点测试无法区分「内容还在路上」与「内容永远不会来」；
2. 广播事件因此**完全逃逸在既有契约校验之外**：协议 schema 描述的其实是点对点 ask 的形状（`tool_input_display`、`expires_at` 必填），广播事件三个字段根本过不了自己的 schema，ADR-011 的三方对拍对它天然失效；
3. 内容缺失时客户端按 SDR-008 的「永不空白」渲染出仅含工具名的卡，把投递失败伪装成正常。

**决策**：

1. **定义唯一的 `ApprovalPayload` 类型**，承载审批的可决策信息全集：请求 id、工具名、语义化行动描述、结构化预览（`ToolInputDisplay`）、影响面说明、允许规则刻面、可授权目录、发起者身份、回合与调用 id。它是「这次审批该显示什么」的唯一真相源。

2. **内容字段非可选**：`display` 在类型上不可为空；`ToolInputDisplay` 的 `generic` 形态其 `summary` 亦不得为空（当前 `describe_action` 里 `if !summary.is_empty()` 的分支说明空摘要是可构造的——用非空字符串类型收口）。**「有审批无内容」在类型层不可表达**，无需运行时检查。

   **附加提示是受限的可选值，不是自由文本**。它由一枚枚举表达，仅两个变体：**解析事实**（参数与实际去向不符，例如域名解析到内网地址、路径落在工作区之外）与**系统保护区域**（动作会触及受操作系统保护的位置，可能触发操作系统授权机制）。该枚举**不接受任意字符串构造**——内部策略标识（策略名、命中哪条规则、`fallback` 之类占位文案）在类型上无法进入界面，只允许流向遥测。这一约束把「提示里混进实现细节」从代码纪律升级为编译期不可表达。

3. **事件的触达线路自足**：`event.approval.requested` 直接承载完整 `ApprovalPayload`。任何客户端——第二个窗口、重连后的客户端、游标重放的客户端——仅凭事件即可渲染完整审批卡。这与 ADR-009 对问询的裁决同构（触达通道自足、作答通道不变），审批此前未跟进。

4. **应答线路只承接应答语义**：反向 RPC `approval.ask` 与 `approval.decide` 继续是作答通道，但**不再承载展示内容**；其载荷收缩为请求 id 加必要上下文。职责边界与 ADR-009 一致：事件不承接任何作答语义，作答通道不承接任何展示语义。

5. **构造点唯一**：`ApprovalPayload` 由工具的 `resolve_execution` 产出的执行计划一次生成；闸门快照、活体 ask、重连补发、快照读面**全部持有同一个值**，不再各自拼装。快照的 `display` 不再从 ask 的 JSON 回抄——依赖方向反转，结构体成为来源而非跟随者。

6. **契约校验覆盖必达性而非仅映射正确性**：ADR-011 的三方对拍校验的是「有载荷时映射对不对」，本记录追加校验「载荷是否必然完整」——任一投递线路构造的载荷缺少最小信息集即测试失败。同时修掉 ADR-011 自陈的执法漏洞：新增 rust 形态靠「流程纪律登记样本集、漏登不自动红」不构成约束，须改为变体穷举驱动（编译期或测试期必红）。

7. **预览词汇须能表达用户关心的有效参数**：`Command` 形态目前只承载命令文本，而执行目录属于「实际会发生什么」的一部分（SDR-009 决策 3），且危险提示在呈现层早有消费方、引擎侧从未产出。本记录要求这两项进入词汇表，否则卡片的既有设计无法实现。

**备选与否决理由**：

- （a）保留双线路，客户端收到瘦事件后回拉快照补齐——每题多一次往返；更关键的是它保留了「审批已出现、内容在路上」这一合法状态，只是缩短了窗口，缺陷类别不消失。
- （b）删除广播事件、只留反向 RPC——广播线路的价值恰在反向 RPC 失效的场景（第二客户端、重连、游标重放），删除等于放弃这些场景（同 ADR-009 否决理由）。
- （c）在应答线路上做校验、拒绝不完整载荷——应答线路本就只覆盖一个客户端，校验它无法阻止广播线路的残缺状态；且把漂移从「降级卡」变成「整条审批丢失」，故障更重（ADR-011 已就此否决过同类方案）。
- （d）保留运行时兜底并加强提示（明示「内容不完整」+ 上报）——这是上一版倾向的方案，本记录明确否决：**一旦给缺陷留了合法出口，它就会一直从那里流出来**。允许残缺状态存在，就等于承认它可以发生。
- （e）把内部策略标识直接呈现给用户（策略名、命中规则的原文）——用户看到的是实现细节而非可判断的事实；这类字段在现有实现里占多数（19 处审批触发点中约 11 处为内部标识），呈现出来只会淹没少数真正有价值的说明。
- （f）在审批卡上提供「去调整规则 / 不再询问」入口——该入口的设计目的是降低审批频率，与安全边界直接冲突：审批卡是决策点，不是配置向导。安全边界的调整只能由用户在设置中主动发起。

**后果**：

- 事件体积增大（每条待批审批携带完整展示载荷）。低频、有界：事件环形缓冲随进程退出丢弃，落盘的 `wire.jsonl` 不承载 `SessionEvent`（同 ADR-009 的存储结论）。
- 多端一致性、重连重建、定时任务类无人值守审批一并解决——它们此前是同一个根因的不同表现。
- 客户端删除「内容缺失仍渲染为正常卡」的路径；SDR-008 的「永不空白」兜底收缩为**未知形态**的兜底（形态不认识，但有完整原始载荷），不再是**内容缺失**的兜底。这是两者性质的关键区分：前者诚实（内容在，渲染器不认识），后者是掩饰（内容不在，装作在）。
- 审批卡会变干净：多数审批只呈现工具与内容，不附带任何解释性文字。少数确实需要说明的情形多一行提示。「有提示」因此成为一个有意义的信号，而不是持续噪音。
- 「修复一次现象」升级为「消灭一类状态」：此后任何投递线路的残缺都表现为构造失败，而非用户面前的一张空白卡。

**落地裁决增补（2026-11-27）**：以下三条是落地过程中对本记录既有决策的裁决、收窄或补充，原文保留不改；冲突时以本段为准。

1. **R2 — 活体 ask / 重连补发保留完整载荷（对本记录决策 4 的裁决）**。本记录决策 4 的字面表述是「`approval.ask` 与 `approval.decide` 不再承载展示内容；其载荷收缩为请求 id 加必要上下文」，而需求文档 SDR-009 决策 5 要求 ask 继续承载完整内容。两处字面冲突，本裁决**站在需求文档一侧**：`approval.ask`、重连补发与快照读面均携带完整载荷（`reason` 一并保留，供遥测与外部钩子消费；客户端不渲染），只有 `approval.decide` 收缩为纯应答信令。

   **裁决依据**：（1）SDR-009 决策 5 是需求侧对「内容与审批同值投递」的正面规定，决策 4 的收缩只是实现取向；（2）辅助论据——ADR-009 对 `question.ask` 的同构先例：触达事件自足，作答通道的请求侧载荷同样保留完整问题项；（3）**嵌入式宿主有事件通道**（`event_relay.rs` 转发全部 `SessionEvent`），所以「SDK 侧拿不到事件、只能靠 ask 拿内容」**不作为论据使用**——理由若是事实错误的，「ask 必须薄」这个推论也就无从谈起。

   **决策 4 的仍然有效部分**：`approval.decide` 收缩为纯应答信令成立；「作答通道不承接展示语义」应收窄读作「作答信令（decide）不承接展示语义」，不是「请求侧（ask）必须剥离内容」。事件线路与 ask 线路上的载荷是**同一个值**（决策 5 的构造点唯一），不存在第二份拼装，也就不存在决策 4 想消灭的漂移风险。

2. **R1 — 审批卡上不提供「始终允许」入口（对决策 6「后果」与备选否决理由 (f) 的落地）**。web 审批卡原有的「始终允许」按钮（点一次把会话级裁决升级为用户级规则）已移除；用户级规则的唯一入口是设置里的权限规则面（`/permission`，`PermissionRulesPanel`）。备选否决理由 (f) 从「设计原则」升级为「已执行」：卡是决策点，不是配置向导。

   **残留待裁决**：`apps/mirri-web/src/composables/useAlwaysAllowConfirm.ts` 与 `apps/mirri-web/src/lib/alwaysAllowUpgrade.ts`（`respondApprovalWithUpgrade`）目前无卡片调用方，成了休眠代码——是复用到设置面（「由这条审批生成规则」的辅助流）还是退役，作为后续决策挂 ROADMAP，不在本记录内裁定。

3. **R7 — 危险事实落在 `Command.danger` 词汇表字段，不设第三提示变体（对决策 2 与决策 7 的收窄）**。命令的确定危险事实（如工作区外的递归强制删除、`sudo`）作为 `ToolInputDisplay::Command.danger` 携带，没有成为提示枚举的第三个变体。判据是 SDR-009 决策 4：提示变体只表达**参数本身看不出来的事实**（解析事实、系统保护区域）；危险事实由命令文本直接可判，属于「实际会发生什么」（决策 3）的呈现词汇——引擎补全的是 `cwd`，危险判定不引入参数之外的新信息，归命令形态自己携带。提示枚举因此保持两变体（`resolved_fact` / `protected_area`），内部策略标识在类型上无法进入界面。
