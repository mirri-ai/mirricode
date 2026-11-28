# 停止与静默（turn-cancellation-and-halt）ROADMAP

> 状态/开放项唯一源。需求见 [turn-cancellation-and-halt-requirements.md](turn-cancellation-and-halt-requirements.md)；架构见 [turn-cancellation-and-halt-architecture.md](turn-cancellation-and-halt-architecture.md)；现状见 [turn-cancellation-and-halt-context.md](turn-cancellation-and-halt-context.md)。本文只做状态管理，不承载需求或设计。

## 覆盖状态（2026-11-23 建域）

| Epic | 主题 | 状态 |
|---|---|---|
| A | 停止的即时结算（铁律：限时结算门、强制力、排队消息派发/排队回合取消、问询作废、截断流入账、空闲停止） | ✅ 已文档化 |
| B | 如实供述（合成结果五档、措辞红线、持久化、验证提示、中断来源标注） | ✅ 已文档化 |
| C | 会话静默（halt 状态、唯二复活、触发源扣住、后台资产活着、多代理范围、目标暂停、撤销不影响、分叉不继承） | ✅ 已文档化 |
| D | 不可绕过的架构契约（三咽喉点 + 契约测试） | ✅ 已文档化 |
| E | 非功能（结算时限、可观测、供电诚实、无孤儿、平台一致） | ✅ 已文档化 |
| 提案 P-1..P-3 | 超出本批的增强（批量静默、宽限期结果升级重启、停止撤销） | ✅ 已登记（requirements §10） |

## 评审记录

| 轮次 | 评审者 | 范围 | 结论 |
|---|---|---|---|
| 1 | requirements-reviewer（需求完整性 / R1-R9 / 反向幻觉 / 边界场景） | requirements + glossary HC 节 | PASS-WITH-FINDINGS：19 条（F1 T4/A11 与 HC2 定义矛盾 high、F2 排队回合归宿未定义 high、F3 多 agent 停止范围未定义 high、F4 goal 状态处置 medium、F5 问询作废无档 medium、F6 截断流入账 medium、F7 空闲停止 medium、F8 Epic D 机制词残留 medium、F9 HC1 形态含实现机制 medium、F10 复活未警示 medium、F11 边界表缺三域 medium、F12 撤销交互 medium、F13 八条两段式句 medium、F14 验收表漏收 low、F15 现状基准措辞 low、F16 C.3 尾条循环引用 low、F17 SDR 会话号 low、F18 O2 引用错 low、F19 区分载体 low）→ 已全部修复 |
| 1 | architecture-reviewer（机制一致性 / file:line 抽查 / 相邻域冲突） | architecture + context + 映射表 | PASS-WITH-FINDINGS：12 条（F1 排队消息竞态规约缺失 high、F2 被弃回合收尾清理悬空引用 high、F3 映射表/§8 结构损坏 medium、F4 问询 withdraw 无事件投影 medium、F5 三处跨域回写缺失 medium、F6 结算时限无具名参数 medium、F7 回合循环收场不变量缺失 medium、F8-F11 行号/节号修正 low、F12 ADR-005 数字残留 low）→ 已全部修复（F4/F5 转开放项 O-5/O-6） |

修复要点（同批回写）：需求侧新增 A.3b（排队回合停后取消——用户消息活、系统回合死）、A.5（截断流入账）、A.6（空闲停止）、C.4b（多代理停止范围：本回合派生级联、注册资产豁免）、C.4c（目标转暂停、复活不自动恢复）、C.5 第三条（撤销不影响静默）；B.2 补第五档（问询作废）与中断来源标注；Epic D 全面产品语言化（机制词移入架构）；验收表扩至 V1-V17 全覆盖；8 条句式补「当」段；SDR-001 去会话号。架构侧新增 §2.1（队列放行顺序不变量：halt 置位先于放行、放行即复位）、§2.2（被弃现场收尾清理：结算门释放逻辑活动位 + 迟到写入丢弃 + 看门狗兜底衔接）、§2.3（回合循环收场不变量）；§2 结算时限具名（缺省 500ms）；修复 §7/§8 结构损坏（D-M6/D-M7 行与契约测试全文恢复）。glossary 侧 T4/A11 与 HC2 的合成结果矛盾裁决（统一指向 HC2 五档定义）、HC1 形态去机制、复活撞名警示、O2 引用修正。context 侧三处行号/文件修正（17 处抽查 14 处精确）。

## 开放项（需人工/后续裁决）

- **O-1 结算时限的收紧节奏**：目标值已定（收紧目标 500ms、超时即缺陷以此为锚），契约测试先以可稳定通过的上限起步。**当前代码真值**：`SETTLE_DEADLINE_MS` 发货缺省 **2000ms**（`rust/crates/mirri-embedded/src/embedded_server/message_handlers.rs` 常量 + server builder 的 `with_settle_deadline` 测试缝），即 O-1 的**起步值已落地**；收紧到 500ms **待新基线实测**后落地。**联动项**：强制路径另有批次入账等待上限 `BODY_APPEND_WAIT_CAP`（缺省 2000ms，同样 `message_handlers.rs` 常量 + `with_body_append_wait_cap` 测试缝），两窗口分离配置、预算共享——单回合最坏耗时 ≈ 二者之和（当前 ~4s），收紧任一必须同步收紧另一，否则总预算静默超目标（ADR-008）。**前置**：收紧前先落 O-9（否则快路径本来就要等满截止线，收紧无收益）。
- **O-2 halt 的会话元数据落点** — ✅ **已关闭（批 4，2026-11-26）**。落地形态为「pin 三元组」范式：会话元数据行新增独立列（schema v5，expand-only 迁移 + 逐列 pragma 守卫）承载布尔标志；活的运行时真值是会话作用域的零锁原子量（读侧零开销，所有闸门直读它）；行写只经只看 `halted` 一列的补丁（不触碰 `updated_at`/`last_used_at`——停止不是使用），全量快照写入统一走单一构造器（`full_metadata_patch` 刻意不带 `halted`，避免元数据更新把置位写回 un-halted），活会话的快照写入走 `session_metadata_patch`（在其上补 `halted`）；创建补丁 `creation_metadata_patch` **不携带 `halted`**，由存储列缺省值 `0`（= 未静默）兜底，因此分叉天然不继承。重启由元数据行回填作用域；无行的 `state.json` 回退读作未静默。
- **O-3 spawn 用法检查（rust 侧）**：对齐既有 TS 侧 `scripts/check-spawn-usage.mjs` 的 rust 对等物——工具面还是仓库面、检查范围与 CI 接线，实施批设计。
- **O-4 steer 与静默的交互**：静默会话收到 steer（插话）按 C.2 用户消息处理（复活）已定；但「停止瞬间已在回合插话缓冲中的 steer」的存活语义沿回合调度域 US3.2 的既有口径（随回合一并终止），若彼域 ROADMAP O6 的裁决变化需回写本域。
- **O-5 问询作废的事件投影（跨域待办，approval/question 域）**：既有问询撤销不发事件、界面无从同步作废——A.4 的「全部界面同步」依赖该域补投影扩展；本域 ROADMAP 登记依赖，实施批需先去彼域立项。
- **O-6 三处跨域回写（待办，本域跨域回写的唯一登记处）**：turn-scheduling（ADR-006 处补看门狗职责边界引用）、session-management（§6.1 管道补 halt 条目 + 分叉排除规则）、turn-scheduling §3 准入表补静默拦截——落地时各补一行交叉引用，不阻塞本域实施设计。**批 4 追加**：halt 的置位来源已从「用户停止」扩到「目标暂停/取消」（`goal.pause` / `goal.cancel` 走同一停止内核，会话一并进入静默），故 goal-stop-freeze 域的目标生命周期文档与 session-management §6.1 的写入方清单都要记这一来源——同归本项伞下，不另立跨域债务。
- **O-7 结算门 latch 等待的可观察测试** — ✅ **已按测量收束（批 4，2026-11-26）**，结论是「引擎设计缺口」而非「测试缺口」：
  - **结构上不可达**：当前引擎的每一条工具批路径（单调用快路径、串行、并发）都把每次调用的本体与回合取消令牌赛跑。用户停止即让批次**返回**合成结果（在飞调用→中断档、排队调用→未启动档），本体 future 被丢弃，回合自己的结算以 `SettledWireClosed` **先于**门的截止线到达 → 门看到非 `Pending` 即早退，latch 等待这一段在真实停止下走不到。已实测（门在进程仍在跑的每种顺序下都报到 `SettledWireClosed`，从未 `Pending`）。
  - **变异对照修正批 3 的说法**：批 3 注记「移除等待逻辑整套测试仍绿」**不再成立**。本批复测：删除门的 latch 等待会让两条强制路径既有测试变红（`should_keep_the_returned_result_when_the_forced_path_confesses_the_hung_call`、`should_keep_the_bodies_real_results_when_the_gate_and_the_body_race_the_settlement`，各 5/5 红），顺序见证测试保持绿（3/3，确认它确实不经该等待）。即等待的**缺失效应**已被钉住，只是**等待本身**无法被观察为「在等」。
  - **留下的东西**：`rust/crates/mirri-embedded/src/embedded_server/tests/hc_o7_latch_wait_tests.rs` 的 `#[ignore]` 溯源测试把「真正端到端床」的前置条件写成模块文档与断言（需要一条**不依赖本体返回**的强制闭合路径——例如带静默探针的驱动回合，或让本体活过令牌赛跑的引擎改动），显式 `--ignored` 可跑。
  - **本项剩余本质 = 引擎设计缺口**：闭合 O-7 需要引擎先具备上述强制闭合能力，排在 O-9/O-1 之后；与 O-1 收紧一并排期。
- **O-8 `SettledNoWire` 的 shutdown drain 端到端断言（批 3 遗留，结构性预防）**：优雅关停时会等待后台补写句柄排空，但现有测试床上该分支不会真正派出补写任务（`handle.is_finished()` 提前短路），故 drain 属预防性结构、缺端到端测试。需构造「关停瞬间外壳已失败但 wire 括号未写」的可控时序床；独立跟进，不阻塞本域实施。
- **O-9 外壳幂等空跑退出时主动 claim `SettledWireClosed`（批 3 遗留，O-1 收紧的前置）**：空洞在 claim 与落盘同一条路径上：Ok 臂要等 `run_engine_turn` 返回后才 claim，门等不到「仅 claim 不落盘」的信号，空跑会话的停止也要等满 `SETTLE_DEADLINE_MS`。O-9 = 让外壳在幂等退出路径上更早 claim（与落盘解耦），使协作快路径真正快。这直接决定 O-1 从 2000ms 收紧到 500ms 的实际收益（只有快路径真的即时返回，收紧截止线才有意义），故排在 O-1 之前。
- **O-10 串行二次写窗口的读面行为与兜底（待确认）**：外壳 claim `SettledWireClosed` 成功（`message_handlers.rs:2121`）之后、写 `TurnEnded`（`:2137`）之前，要先 `await close_owed_pending_calls`（每条供述一次 `record_op` + fsync，`:2133`）；这段窗口内若外壳被 `handle.abort` 截断，门早已因看到非 `Pending` 而返回 `SettledWireClosed` 并放行（`:2558`），该回合的 wire 括号无人写。并发重复写已被 claim 互斥排除，但**读面对「回合记录已闭合却缺 TurnEnded 括号」以及「恢复扫描/后续路径如何补」的行为没有文档与测试支撑——待确认**。需定：读面聚合规则（重复/缺失 `TurnEnded` 的消费方语义）、兜底归属（恢复域扫描还是门的事后路径）、以及一条可复现的时序测试床。
- **O-11 静默状态的 UI 渲染（批 4 遗留，归外围批）**：批 4 只做了**数据层透出**——会话视图与 web 数据层已携带 `halted`，重启后的恢复亦经既有元数据补丁通道公告一次；但 §6 消费面的渲染（会话列表静默徽标、会话详情静默提示条 +「发消息即恢复」文案、ACP 侧状态映射）**均未实施**。归属：对话渲染域 / web 外围批；本域只保证数据与语义（N3 供电诚实：呈现与真实状态一致）。
- **O-12 cron.trigger 直投的复活裁决需 SDR（批 4 遗留）**：批 4 裁决「手动 run-now 是活人动作，视同用户入口——先复活再跑」，已以代码注释与 requirements SDR-007 记录；但该裁决横跨 cron-scheduling 域的「错过补发 / hold 重投」语义（复活后 hold 是否重投、与 run-now 的即时性承诺如何对齐），需在该域走 SDR 流程正式收编，并在该域 ROADMAP 登记交叉引用。
- **O-13 `mirri-server` 线面缺 `halted`（批 4 遗留，处置待定）**：嵌入式侧会话视图已带 `halted`（web 走该面）；`mirri-server` 的 rpc 会话视图是**平行的另一条线面**，尚未透出该字段——当前可容忍的缺席（该面不是批 4 的消费目标），但一旦该面成为静默状态的消费来源就是 N3 的断点。需定：补字段（与嵌入式同形）还是显式声明该面不支持静默呈现。
- **O-14 静默置位/复位的结构化日志锚点（批 4 遗留，N2 未闭环）**：§1.3 要求「停止受理 → 结算完成 → 静默置位/复位」三个结构化日志锚点，复活时被扣住触发源的处置同留一条。批 4 的闸门只留了 `tracing::debug!` 级的扣住痕迹，置位/复位尚无具名结构化字段（会话标识、时刻、来源入口）。归外围批（与 Epic E 可观测一并）。
- **O-15 静默标识的界面渲染（批 4 终审移交，归对话渲染域）**：需求 V11/A.5 的「界面上会话呈现明确的静默标识」在 web 侧**没有实现**——`halted` 只到达 web 数据层（`eventReducer` / `agentEventProjector` 已有 `halted` 分支），没有任何组件或文案消费它；requirements 的域边界表也把「静默徽标」划给「对话渲染」域。本域已交付数据与语义（N3 的引擎侧），渲染需在对话渲染域立项（与 O-11 合并处理即可）。
- **O-16 触发源与静默置位的落位时序（批 4 终审登记，待裁决）**：`goal.pause` / `goal.cancel` 冻结机器的路径是「先发目标状态事件（pause: `goal.updated`；cancel: `goal.updated` + 目标取消提醒的 `context.append_message`）→「再置位静默（行写 + `session.meta.updated` 补丁）」。这样安排是因为取消提醒需要会话仍存活、且一旦先置位，需求 V12 的「静默期间不写新会话内容」会把这条提醒挡掉；代价是置位公告晚于目标事件一个处理窗口。终审据此提出过「置位前移」的修正，但代码核查显示：web 对 `goal.updated(null)` 只清目标卡（**不删会话行**），会话行的生命周期只由 `session.deleted` / 归档驱动，因此置位补丁本身不会落空——先前「补丁被丢」的判断不成立。待裁决：保持当前时序（推荐，理由如上）还是改为「先置位、提醒改走非内容通道」。

## 实施批建议（plan 拆分输入）

> 下表的 ✅/归批标注随各批实施进展更新（本表只记进度，不承载需求或设计）。

1. **契约测试先行**（D.4）：挂死工具结算测试 + 零调用测试——红着进批 2；
2. **执行口**（Epic A 核心）：调度器取消赛跑 + MCP 桥接接线 + 本地进程两段击杀——✅ 已实施（批 2）；
3. **结算口**（Epic A 收尾 + B）：限时结算门 + 合成结果工厂 + 原子落盘 + 问询作废——✅ 已实施（批 3）<br>・挂死结算契约 5/5 绿（隔离与全量负载下均稳定）<br>・措辞红线绿；供述工厂、hook 旁路、结算门落地（ADR-008）<br>・残留：问询作废归 O-5；latch 等待可观察测试 O-7；shutdown drain 断言 O-8<br>・`SETTLE_DEADLINE_MS` 起步值 2000ms，收紧归 O-1；
4. **会话静默**（Epic C）：halt 状态 + 双层闸 + 消费面呈现——✅ 已实施（批 4）<br>・halt 落会话元数据（schema v5 行列 + 作用域原子量，pin 三元组范式；O-2 关闭）<br>・置位/复活：停止、空闲停止、目标暂停/取消（`goal.pause` / `goal.cancel` 走同一停止内核）置位；用户消息 / 插话 / 目标恢复 / 会话恢复回填 / cron run-now 复活<br>・双层闸：五类驱动入口外层扣住（任务通知、会话定时注入 cron pass、cron hold 重投观察者、静默警告、目标续航）+ `run_turn` 内层硬闸（回合流级探针，用户派发以 None 覆写；子代理宿主的子流亦装同款活读探针）<br>・契约全绿：零调用两测 + 措辞红线一测 + 置位/复活/分叉/撤销/视图透出/cron run-now 全量<br>・O-7 按测量收束（结构不可达，变异对照修正批 3 说法，见 O-7）<br>・已知偶发（非本批接线）：`should_keep_the_fast_tools_real_result_when_the_batch_is_partially_hung` 在全量负载争用时偶红（调度器既有竞态，基线可复现，与本批 halt 接线无关）<br>・残留：UI 渲染 O-11；cron 复活裁决 SDR O-12；平行线面缺字段 O-13；可观测日志 O-14；对话渲染域待接收 O-15；复写落位 O-16
5. **外围**：可观测日志、spawn 检查（O-3）、文档站更新（用户可感知行为变更）。
