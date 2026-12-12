# 思考回放（thinking-replay）ROADMAP

> 状态：建域批 · 2026-12-12 ·
> 本文是思考回放域的**唯一进度源**：批次划分、覆盖状态、开放项。不承载需求与设计（分别归 [thinking-replay-requirements.md](thinking-replay-requirements.md) / [thinking-replay-architecture.md](thinking-replay-architecture.md)）。
> 现状代码事实见 [thinking-replay-context.md](thinking-replay-context.md)。

## 覆盖状态表

| 需求项 | 状态 | 落点（按架构文档章节） | 批次 |
|---|---|---|---|
| A.1 凭证随思考采集 | 未开始 | 架构 §3（kosong 各调度器） | B1 |
| A.2 凭证持久化 | 未开始 | 架构 §2.4、§5（LoopEvent/wire/重放） | B1 |
| A.3 中断同存亡 | 未开始 | 架构 §4（凭证挂块，零特殊分支） | B1（随 A.1/A.2 天然达成） |
| A.4 无凭证不造数 | 未开始 | 架构 §2.1（Option 形态） | B1 |
| A.5 凭证无文本块保留 | 未开始 | 架构 §4（vacuous 判定扩展） | B1 |
| B.1 契约回放（Anthropic） | 未开始 | 架构 §6（signature/redacted 回填） | B2 |
| B.1 契约回放（OpenAI Responses） | 未开始 | 架构 §6（encrypted_content 优先于 summary） | B2 |
| B.1 契约回放（Google） | 未开始 | 架构 §6（thoughtSignature 挂回 functionCall） | B2 |
| B.1 契约回放（Kimi 明文通道） | 未开始 | 架构 §6/ADR-005（reasoning_content 回送） | B2 |
| B.2 工具循环 | 未开始 | 同 B.1 路径（无特判） | B2 |
| B.3 中断后回放 | 未开始 | 同 B.1 路径 | B2 |
| B.4/B.5 裁剪跟随、压缩丢弃 | 未开始 | 架构 §2.1/§4（伴随存储天然满足）；B.5 需验证 | B2（验证项） |
| C.1 不可用即降级 | 未开始 | 架构 §6/ADR-004（适配器层丢弃+诊断） | B2 |
| C.2 跨模型隔离 | 未开始 | 架构 §6（source_model 判定） | B2 |
| C.3 旧会话兼容 | 未开始 | 架构 §2.1/§5（serde 缺省） | B1（随形态扩展天然达成，需测试钉住） |
| C.4 凭证不入敏感面 | 未开始 | 架构 §5/§6（渲染投影不取凭证） | B2（验证项） |
| D.3 CC 维持丢弃 | 已满足（现状即目标态） | 架构 ADR-005 | — |
| F.1–F.3 非功能 | 未开始 | 验证项随批次 | B3 |

## 实施批建议

- **B1 数据层**：`ContentPart`/`StreamEvent`/`LlmEvent`/`ChatResult`（块粒度，ADR-006）/`LoopEvent::ThinkPart` 的凭证扩展 + 泵的块边界冲刷改造 + kosong 四个调度器的捕获 + wire 序列化/重放扩展 + 旧日志兼容测试。落点：mirri-core `message.rs`、`llm.rs`、`context_memory/mod.rs`、`session/replay.rs`、`loop_engine/{shared,retry,turn_step}.rs`；mirri-kosong `streaming.rs`、`google.rs`、`openai_responses.rs`；mirri-embedded `providers/convert.rs`。
- **B2 适配器层**：Anthropic/Google/Responses 回填 + Kimi 明文回送（Kimi 层自建 assistant 装配或 base 转换钩子，ADR-005 影响范围）+ 跨模型隔离与降级 + 各适配器契约级测试（wiremock：签名回传、遮蔽块、Gemini 挂载位置、encrypted_content 优先、source_model 不匹配丢弃、混排块配对）。落点：mirri-embedded `providers/{anthropic,google,openai_responses,kimi}.rs`。
- **B3 验证与端到端**：中断→续聊场景（playwright-product-testing 或 server-e2e 级）、压缩改写后无孤儿凭证、渲染面无凭证泄漏、降级诊断日志在场。

## 开放项

| # | 项 | 说明 |
|---|---|---|
| O-1 | Anthropic 官方端点实测 | 中断后续聊场景下「无签名历史 thinking block」的真实容忍度（决定 ADR-001 中无签名回送形态是否需要进一步降级为完全不回送 thinking）——B2 前完成 |
| O-2 | Kimi Messages 兼容端点 signature 契约 | Kimi 文档未明确要求回传；按 Anthropic 契约处理是否够——B2 中以兼容测试钉住即可，不阻塞 |
| O-3 | 遥测面是否需要回放成功率指标 | F.3 允许从既有遥测观察；若 B2 后发现无法观察再补，不预先设计 |

## 评审记录

- 2026-12-12 建域评审（两个 reviewer subagent：需求完整性/R1-R9 + 架构机制一致性/file:line 抽查）。
  - 需求侧发现（1 high + 9 medium + 2 low）：high = 「硬校验供应商」的 Anthropic 前提未被 context 供应商表背书 → context 补 Anthropic 行并标注待实测、需求 B.2/D.1 收窄为「已核实范围（Google Gemini 3/4）」；medium 全部修复（A.1 改为消费者可感知验收、F.3 待核实项入文、D 系补明文强制通道分类、A.5/V18 凭证无文本块、V15-V17 补齐 D.2/D.4/F 系验收、产品语言与三段式句式逐条改写、边界表补相邻域指名）。
  - 架构侧发现（1 high + 2 medium + 4 low）：high = 一步多思考块的凭证-块配对在整步拼接模型下不可表达 → 新增 ADR-006（块粒度采集与回放），§2.2–§2.4、§4、§6 同步改写；medium 修复（§5/§6 投影取数路径矛盾统一、ADR-009 限定为对话渲染域并修正 context 归属）；low 修复（ADR 补日期、context 行号漂移修正、§3「现…」括注改指向 context、ADR-005 影响范围补 Kimi 装配路径说明）。
