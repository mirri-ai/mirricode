# 思考回放（thinking-replay）现状盘点

> **快照日期：2026-12-12**。本文是思考回放域的代码事实清单与竞品调研记录，随现状变化更新；不含目标与裁决（设计文档单向引用本文）。
> 文档基线 = [thinking-replay-requirements.md](thinking-replay-requirements.md) + [thinking-replay-architecture.md](thinking-replay-architecture.md)。
> 竞品调研对象：deepseek-harness 仓库本地副本（`../deepseek-harness`）；供应商官方文档于 2026-12-12 实时核对（OpenAI `developers.openai.com`、Moonshot `platform.kimi.ai`、Google `ai.google.dev`）。

## 1. 我们（rust core）的现状

### 1.1 思考内容的采集与持久化（完整）

思考**文本**从流到持久化是全链路保留的；缺的是「回放所需的供应商原生元数据」（签名/加密负载）。

| 事实 | 位置 |
|---|---|
| `ContentPart::Think { text }` 只有文本字段，无签名/加密负载字段 | `rust/crates/mirri-core/src/message.rs:24` |
| 流式事件 `LlmEvent::ThinkDelta` / `LlmEvent::ThinkPart` 均只携带文本 | `rust/crates/mirri-core/src/llm.rs:312`、`rust/crates/mirri-core/src/llm.rs:332` |
| Anthropic SSE 调度：`thinking_delta` → `ThinkDelta`；**`signature_delta` 落入 `_ => Vec::new()` 被丢弃**；`redacted_thinking` 块类型未处理 | `rust/crates/mirri-kosong/src/streaming.rs:394`（thinking_delta）、`rust/crates/mirri-kosong/src/streaming.rs:413`（签名/未识别增量丢弃） |
| OpenAI 兼容 SSE 调度：`reasoning_content` 增量 → `ThinkDelta`（仅出站方向；请求侧无此字段） | `rust/crates/mirri-kosong/src/openai.rs:201` |
| Google SSE 调度：`thought: true` part 的 `text` → `ThinkDelta`；**`thoughtSignature` 字段未读取** | `rust/crates/mirri-kosong/src/google.rs:206`（process_part）、`rust/crates/mirri-kosong/src/google.rs:209`（thought 分支） |
| OpenAI Responses SSE 调度：`response.reasoning.delta` / `response.reasoning_summary_text.delta` → `ThinkDelta`；零 delta 时 `response.reasoning_summary_text.done` / `response.output_item.done`（reasoning 的 `summary`）可 fallback 一次全文；流式 `output_item.done` **不**读 `encrypted_content`，`encrypted_content` 仍仅 `response.completed` 的 `output[]` reasoning 项 | `rust/crates/mirri-kosong/src/openai_responses.rs`（`OpenAIResponsesDispatcher` 路由表） |
| 共享泵：`ThinkDelta` 缓冲、`ThinkPart` 块级发射（顺序保持） | `rust/crates/mirri-embedded/src/providers/convert.rs:107`、`rust/crates/mirri-embedded/src/providers/convert.rs:226` |
| 引擎侧收集：`ThinkPart` 归并进 `think_parts`，`ChatResult.think_text` 整段返回 | `rust/crates/mirri-core/src/loop_engine/shared.rs:281`、`rust/crates/mirri-core/src/loop_engine/retry.rs:154` |
| 步落账：非空 `think_text` 记为 `LoopEvent::ThinkPart`，先于正文记录（顺序：think → text） | `rust/crates/mirri-core/src/loop_engine/turn_step.rs:722` |
| 中断闭合（方式 B）：已收到的思考整体保留（无截断丢弃），`StepEnd` 零用量结算后消息以 `partial: false` 存续 | `rust/crates/mirri-core/src/loop_engine/turn_step.rs:738`（中断锚点）、`rust/crates/mirri-core/src/context_memory/mod.rs:648`（StepEnd 结算 partial） |
| wire 持久化：`think.part` 事件序列化 `{ "type": "think", "text" }`——**无签名字段**；会话重放 `parse_loop_event` 同构还原 | `rust/crates/mirri-core/src/context_memory/mod.rs:130`、`rust/crates/mirri-core/src/session/replay.rs:398` |
| 相邻约束：wire 回放等价不变量（对话渲染域 ADR-009）——wire 日志记录的事件序列必须能重放出与会话一致的状态 | `rust/crates/mirri-core/src/context_memory/mod.rs:111`（to_wire_value 文档注释述及 TS kernel 互操作） |

### 1.2 各适配器的回送行为（发送侧）

| 适配器 | 历史 Think 的处理 | 位置 |
|---|---|---|
| Anthropic（Messages API） | **回送**：`Think` → `thinking` block `{ "type": "thinking", "thinking": text }`——**不带 signature 字段** | `rust/crates/mirri-embedded/src/providers/anthropic.rs:645` |
| OpenAI Chat Completions | **丢弃**：assistant 分支只取 `text_content()`（仅 Text 部分），Think 不上 wire | `rust/crates/mirri-embedded/src/providers/openai.rs:333` |
| Kimi（复用 OpenAI base） | **丢弃**：同上（KimiLlm 在 `build_base_request` 之上只叠 `thinking` 对象） | `rust/crates/mirri-embedded/src/providers/kimi.rs:117`、`rust/crates/mirri-embedded/src/providers/openai.rs:145` |
| OpenAI Responses | **部分回送**：`Think` → `reasoning` item，`summary` 为 `summary_text`（明文摘要）；`encrypted_content` 显式省略（注释自认：`ContentPart::Think` 不携带加密负载） | `rust/crates/mirri-embedded/src/providers/openai_responses.rs:230`、`rust/crates/mirri-embedded/src/providers/openai_responses.rs:430`（`responses_reasoning_item`） |
| Google | **丢弃**：`content_parts` 对 `Think` 显式跳过 | `rust/crates/mirri-embedded/src/providers/google.rs:420` |

请求侧已有的相关配置：Responses 适配器在配置了思考档位时发送 `include: ["reasoning.encrypted_content"]` 且 `store: false`（`rust/crates/mirri-embedded/src/providers/openai_responses.rs:139`、`rust/crates/mirri-embedded/src/providers/openai_responses.rs:165`）——但收下来的 `encrypted_content` 没有任何持久化路径，该 include 形式现已被 OpenAI 官方降级为 legacy。

### 1.3 差距定性（现状 vs 供应商契约）

| 能力 | 现状 | 差距 |
|---|---|---|
| 思考文本的留存与重放 | 全链路完整（采集、持久化、中断保留、重放还原） | 无 |
| Anthropic 签名回传 | 无 signature 字段；回送无签名的 thinking block | 缺（官方 Messages API 要求历史 thinking block 带原 signature） |
| Anthropic redacted thinking | 块类型未识别，落入丢弃分支 | 缺（加密遮蔽块被静默丢弃） |
| Gemini thoughtSignature 回传 | 无捕获、无回传 | 缺（Gemini 3/4 函数调用硬性要求，缺签名 4xx） |
| Kimi Preserved Thinking | 无 `reasoning_content` 回传、无 `thinking.keep` 发送 | 缺（K3 系列官方要求原样传回） |
| OpenAI Responses encrypted_content 往返 | 请求侧带 legacy include；响应侧未捕获 | 缺（官方推荐的无状态回传通道） |

### 1.4 相邻域既有约束（本域设计不可违反）

| 约束 | 出处 |
|---|---|
| 中断闭合 append-only——下一请求是已交付前缀的纯扩展，不得改写既有历史（前缀缓存有效性） | `rust/crates/mirri-core/src/loop_engine/run_turn.rs:307`（close_interrupted_turn 注释） |
| wire 回放等价不变量（对话渲染域 ADR-009）——wire 日志记录的事件序列必须能重放出与会话一致的状态 | `rust/crates/mirri-core/src/context_memory/mod.rs:111`（to_wire_value 注释） |
| 思考方言（TS1）由端点决定、可被模型级覆盖；「关闭」表达与「强度」表达独立 | `rust/crates/mirri-core/src/thinking_dialect.rs:1`、glossary TS 节 |
| 思考部分计入上下文压力估算（text/think 同字符估算法） | `rust/crates/mirri-core/src/context_memory/token_estimator.rs:44` |
| 投影层丢 `partial` 消息、`Think` 块仅在 assistant 消息可回送 | `rust/crates/mirri-core/src/context_memory/projector.rs:287`、各适配器 convert |

## 2. 竞品调研

### 2.1 供应商官方机制（2026-12-12 实时核对；Anthropic 行除外——标注待实测）

核对来源：OpenAI `developers.openai.com`、Moonshot `platform.kimi.ai`、Google `ai.google.dev` 官方文档当日实查；**Anthropic 行未做当日实查**（建域批核对未覆盖），以既有工程认知记录并标注待实测（ROADMAP O-1 跟踪）。

| 供应商 | 机制 | 关键语义 |
|---|---|---|
| OpenAI Responses | `encrypted_content` 回传；或 `store: true` + `previous_response_id` 服务端留存 | 无状态模式：output 里的 reasoning item（含 `encrypted_content`）原样塞回下次 input；官方将 `include: ["reasoning.encrypted_content"]` 降级为 legacy（默认已带）；流式时以 `response.output_item.done` 事件中的完整项为准；推理连续性同系模型内有效（跨系不延续） |
| OpenAI Chat Completions | **无** | 官方原话 "reasoning items are never included in the context of the model"（无状态 API）；`reasoning_content` 不是 OpenAI 文档化的输入/输出字段（仅第三方兼容服务器约定） |
| Anthropic（Messages API） | thinking block `signature` 回传 + `redacted_thinking` 遮蔽块回传 | **[待实测核对]** 本域建域时未做 Anthropic 官方文档的实时核对（核对来源仅 OpenAI/Moonshot/Google 三家）；既有认知：历史 assistant 轮中的 thinking block 按原样回传契约携带 signature；`redacted_thinking` 以加密 data 整块替代思考文本；无签名的历史 thinking 在官方端点的容忍度未验证（ROADMAP O-1） |
| Moonshot / Kimi | `reasoning_content` 明文回传 + `thinking.keep: "all"` | K2.6 需显式开启 keep；K2.7-code / K3 系列 Preserved Thinking 常开（K3 无 thinking 参数，档位走 `reasoning_effort`）；官方要求工具循环与多轮中「把完整 assistant 消息原样传回，包括 reasoning_content」；Chat Completions 端点无签名/加密令牌（Anthropic 兼容 Messages 端点有可选 `signature`，契约未明确要求回传） |
| Google Gemini | `thoughtSignature`（generateContent）/ `signature`（Interactions API） | 加密思考状态表示；**Gemini 3/4 + 函数调用必须回传（缺签名 4xx 验证错）**，2.5 可选；签名只附在首个 functionCall part（并行调用）；校验只针对当前轮（历史轮不校验但建议透传）；无函数调用时签名在最后一个 part，回传是最佳实践非强制；Interactions API 无状态模式要求 thought 块原样回发 |

### 2.2 deepseek-harness 的实现（借鉴来源）

调研对象：`../deepseek-harness` 本地副本（TypeScript monorepo）。

**架构事实**：

| 事实 | 位置 |
|---|---|
| 流式侧连签名增量都捕获：`signature_delta` 事件逐段拼接进 `replay.signature`；签名-only thinking（无文本）也保留 | `packages/llm/llm-deepseek/src/translate.ts:79`（signature_delta 分支）、`packages/llm/llm-deepseek/src/translate.ts:52`（startBlock 携带 signature） |
| **ReplayEnvelope 双层存储**：消息块（durable 内容：text/reasoning/tool-call）与回放元数据（`{ type, signature }` 数组，索引对齐）分离；版本化信封 `{ response: { kind, version, model }, blocks }` | `packages/llm/llm-deepseek/src/replay.ts:7`（ReplayBlock）、`packages/llm/llm-deepseek/src/replay.ts:29`（replayState 信封） |
| 发送侧按索引回填：assistant 块转 `thinking` block 时从 replayState 取回对应索引的 signature 一并上 wire | `packages/llm/llm-deepseek/src/serialize.ts:31` |
| 模型绑定校验：`response.model !== message.source.model` → 抛 `INVALID_REPLAY_STATE`；信封版本/块数/块类型逐一校验 | `packages/llm/llm-deepseek/src/replay.ts:48`（validateReplay） |
| 降级策略：`readReplay` 捕获校验失败 → 丢弃签名（返回 undefined）+ 诊断回调；**从不因回放数据坏掉而失败请求** | `packages/llm/llm-deepseek/src/replay.ts:39`（readReplay） |
| pi-ai 通用路径覆盖更全的元数据字段：`thinkingSignature`（Anthropic）、`thoughtSignature`（Gemini，挂 tool-call 块）、`redacted`（Anthropic 遮蔽块）、`textSignature`、`responseId`、`prefixDigest` | `packages/llm/llm-pi-ai/src/replay.ts:17`（PiAiReplayBlock 类型） |
| 跨模型隔离验证：A→B→A 协议往返测试——发给 B 的请求不含任何签名/加密内容（逐项断言）；切回 A 后 wire 请求与 baseline 完全一致 | `packages/llm/llm-pi-ai/tests/protocol-roundtrip.spec.ts:118`（describe）、`:186`（foreign 请求无签名断言） |
| 流式测试钉住「签名-only thinking 保留 + 截断工具的 replay 条目一并剪除」 | `packages/llm/llm-deepseek/tests/stream.spec.ts:49` |
| replayState 不重复存文本（元数据只存 type + signature，文本归 durable 消息块） | `packages/llm/llm-deepseek/src/replay.ts:1`（模块注释） |

### 2.3 借鉴裁决对照（详见 requirements SDR 与 architecture ADR）

| deepseek-harness 机制 | 本域采纳 | 说明 |
|---|---|---|
| 双层存储（内容块 + 索引对齐回放元数据） | ✅ | 与我们「全量留存、发送端裁剪」的既有分层同构，扩展点在元数据层 |
| 版本化信封（kind + version + 来源模型） | ✅ | 模型绑定校验是签名可移植性判断的最小充分信息 |
| 校验失败 → 丢弃元数据 + 诊断，绝不失败请求 | ✅ | 与本仓「投影层修复而非硬失败」的既有姿态一致 |
| 跨模型不透传签名（A→B 请求无签名） | ✅ | 签名不可跨模型移植，透传反致 4xx |
| pi-ai 的 `prefixDigest`（前缀绑定摘要） | ❌ 本批不借鉴 | 解决的是「历史被压缩后签名是否仍有效」的更复杂场景，我们本批以「压缩丢弃签名」处理（见 ADR） |
| Anthropic 兼容 Messages 端点可选 signature | ⚠️ 实测定夺 | Kimi 官方文档未明确要求回传；作为兼容行为按 Anthropic 契约处理 |

## 3. 中断场景的思考保全链（本域动机的事实基础）

用户中断（终端停止）后，半截思考的现状处理：

| 环节 | 事实 | 位置 |
|---|---|---|
| 中断判定 | `cancel.is_cancelled() && raw_stop_reason.is_none()` → `interrupted: true`；已收 think_parts 全量保留 | `rust/crates/mirri-core/src/loop_engine/retry.rs:135` |
| 落账 | 非空 `think_text` → `ThinkPart` 事件（整段，非切片）；若中断且有已交付输出，追加 `[Request interrupted by user]` 文本锚点 | `rust/crates/mirri-core/src/loop_engine/turn_step.rs:722`、`rust/crates/mirri-core/src/loop_engine/turn_step.rs:738` |
| 结算 | `close_interrupted` → 悬置工具调用补 interrupted 结果 + 开放步骤零用量 `StepEnd`（有内容步骤转正式，空步骤移除） | `rust/crates/mirri-core/src/context_memory/mod.rs:793` |
| 下一轮发送 | 历史里的半截思考按 §1.2 各适配器行为处理（Anthropic 回送无签名 / CC 类丢弃 / Responses 摘要回送） | 同 §1.2 |
