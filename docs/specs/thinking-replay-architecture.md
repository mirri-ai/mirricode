# 思考回放（thinking-replay）架构文档

> 状态：v1（建域） · 2026-12-12 ·
> 本文档是思考回放域的技术机制唯一事实源：数据模型、流式采集、持久化、各供应商适配、降级与隔离的接口形状与 ADR。
> 需求形态见 [thinking-replay-requirements.md](thinking-replay-requirements.md)（下称「需求文档」）；代码事实与竞品调研见 [thinking-replay-context.md](thinking-replay-context.md)（下称「context 文档」）。
> 术语以 glossary「TR. 思考回放域」为准（本文为其域内视图）。

## 1. 架构总览

```
供应商 SSE 流
   │  ① 调度器捕获凭证增量（mirri-kosong）
   ▼
StreamEvent 凭证事件（新增变体）
   │  ② 共享泵转发（providers/convert.rs）
   ▼
LlmEvent 凭证事件（新增变体）
   │  ③ 引擎收集（loop_engine/shared.rs → CollectedStream）
   ▼
ChatResult { think_text, think_credentials }
   │  ④ 步落账（turn_step.rs → LoopEvent::ThinkPart 携带凭证）
   ▼
ContextMemory 历史：Think 块伴随凭证（message.rs 扩展）
   │  ⑤ wire 持久化（to_wire_value）+ 会话重放（session/replay.rs 同构还原）
   ▼
投影 → 适配器回填（各 provider 按契约取凭证上 wire；跨模型/不可用 → 丢弃+诊断）
```

六个环节与既有思考**文本**的流水线逐位同构：文本走哪条管道，凭证走哪条管道。新增的只有「凭证」这一载荷，没有新管道。

## 2. 数据模型

### 2.1 凭证载荷（mirri-core `message.rs`）

`ContentPart::Think` 扩展为携带可选凭证（`#[serde(default, skip_serializing_if = "Option::is_none")]`，旧日志反序列化自然得 `None`——C.3 兼容性的机制基础）：

```rust
pub enum ContentPart {
    Text { text: String },
    Think { text: String, credentials: Option<ThinkCredentials> },
    // …
}

/// 一个思考块的回放凭证。原样透传体：构造它的只有调度器，
/// 消费它的只有各适配器，引擎不解码、不校验内容。
pub struct ThinkCredentials {
    /// 凭证来源模型（原始模型名，与 assistant 来源同源）——跨模型隔离的判定键（C.2）。
    pub source_model: String,
    /// 凭证形态载荷，按到达时的供应商原生形态保存。
    pub kind: ThinkCredentialKind,
}

pub enum ThinkCredentialKind {
    /// Anthropic / Kimi-Messages：thinking 块的 signature 字符串。
    Signature(String),
    /// OpenAI Responses：reasoning item 的 encrypted_content。
    EncryptedContent(String),
    /// Anthropic：redacted_thinking 块的 data 字段（遮蔽思考整块即凭证）。
    RedactedData(String),
    /// Gemini：thoughtSignature，挂载位置语义由适配器解释
    /// （思考块上或其相邻的 functionCall 上）。
    ThoughtSignature(String),
}
```

设计要点：

- **单变体单凭证**：一个思考块同一时刻只携带一个凭证（与各供应商「一个 thinking 块一个 signature」的到达形态一致）；多形态并存出现在**消息级**（多个 Think 块各带各的），不在块内。
- `source_model` 放块级而非消息级：分叉/合并后的消息可含多来源块（理论上），块级是最小正确粒度；也使凭证与文本的「同块」关系在类型上显式。
- Gemini 的签名物理上挂在 functionCall part 上（context §2.1）：调度器捕获后归并到**同一步的 Think 块**（`ThoughtSignature`），适配器回填时再挂回 wire 上的 functionCall——引擎内部模型不模仿 wire 挂载位置（D-M3 的体现）。

### 2.2 流式事件（mirri-kosong `provider.rs` → mirri-core `llm.rs`）

`StreamEvent` 与 `LlmEvent` 各新增**块级**凭证变体（增量级不需要——签名增量在调度器内部拼接，见 §3）：

```rust
// 语义：一个思考块的凭证已收齐（在对应 ThinkPart 之前或紧随其后发射）
ThinkCredential { credential: ThinkCredentialKind, source_model: String }
```

到达顺序契约：凭证事件属于其思考块，`ThinkCredential` 与 `ThinkPart` 的相对顺序由泵保持；引擎收集侧按块聚合（见 §2.3 与 §4），凭证与块的配对由泵的块边界冲刷保证——**同一步内多个思考块各自携带自己的凭证，不整步合并**（这是 §2.3 块粒度模型的采集前提）。

### 2.3 收集结果（`loop_engine/retry.rs`）

`ChatResult` 扩展：

```rust
pub struct ChatResult {
    pub response: LlmChatResponse,
    pub think_text: String,
    /// 新增：本步到达的思考块，**块粒度**（保持供应商的块边界，不做整步拼接）。
    /// 每个块携带自己的文本与（若到达的）凭证。
    pub think_blocks: Vec<ThinkBlock>,
    pub interrupted: bool,
}

/// 一个思考块：文本 + 其伴随凭证（若供应商给了）。
pub struct ThinkBlock {
    pub text: String,
    pub credentials: Option<ThinkCredentials>,
}
```

**为什么块粒度而不是整步拼接**：Anthropic 允许同一响应内 `thinking`（带 signature）与 `redacted_thinking`（带 data，无文本）混排，Gemini 可有多 thought part 各带签名——凭证与文本的**块级归属**是供应商契约的一部分，整步 `join("")` 后无法重建（错配回放正是硬校验供应商拒绝请求的形态）。既有 `think_text` 字段保留（由块文本拼接派生，`is_vacuous` 等既有消费不变）。


### 2.4 LoopEvent（`context_memory/mod.rs`）

`ThinkPart` 事件扩展为块粒度发射（每思考块一事件，携带自己的凭证；wire 形态：`part.credentials`，缺省省略）：

```rust
ThinkPart { step_id: String, text: String, credentials: Option<ThinkCredentials> }
```

一步多思考块 = 多个 `ThinkPart` 事件按块边界顺序发射（既有「一步一事件、整步拼接」的形态随之演进为块粒度——泵在思考块停止时冲刷，保留块边界；`ContextMemory` 侧每事件追加一个 Think 块，`think_text` 等整步派生量不变）。`to_wire_value` 与 `session/replay.rs::parse_loop_event` 同步扩展（wire 回放等价不变量，对话渲染域 ADR-009 的本域兑现）。

## 3. 流式采集（mirri-kosong 各调度器）

各调度器新增的捕获点（均为既有流水线丢弃的已到达数据，无新请求；现状丢弃位置的代码事实见 context §1.1）：

| 调度器 | 捕获点 | 产出 |
|---|---|---|
| Anthropic（`streaming.rs`） | `content_block_delta` 的 `signature_delta` 分支：增量拼接进该块状态 | 块停止时发射 `ThinkCredential(Signature)` |
| Anthropic（`streaming.rs`） | `content_block_start` 的 `redacted_thinking` 块类型：记录块状态，其 `data` 字段即凭证 | `ThinkCredential(RedactedData)`；遮蔽块无文本增量，Think 块文本为空串（A.4「有凭证」与「有文本」解耦的极端形态） |
| Google（`google.rs`） | `process_part` 的 functionCall 分支：读取 part 的 `thoughtSignature` 字段 | `ThinkCredential(ThoughtSignature)` |
| Google（`google.rs`） | `process_part` 的 thought 分支：读取 part 的 `thoughtSignature` 字段 | 同上 |
| OpenAI Responses（`openai_responses.rs`） | `response.completed` 的 output 数组：`type: "reasoning"` 项的 `encrypted_content` | `ThinkCredential(EncryptedContent)` |
| OpenAI Chat Completions / Kimi Chat | 无捕获点（契约无输出侧凭证；Kimi 的 `reasoning_content` 是明文文本，已走 ThinkDelta） | — |

`source_model` 的取值：各调度器从响应的模型字段读取（Anthropic `message_start` 已携带 model；Google 与 Responses 的完成事件携带；缺失时回退请求模型名）。

## 4. 引擎收集与步落账（mirri-core）

1. `loop_engine/shared.rs::collect_llm_event`：`LlmEvent::ThinkCredential` → 归入 `collected` 的**当前未闭合思考块**；`LlmEvent::ThinkPart` 闭合当前块（`think_blocks.push`）。
2. `retry.rs::consume_stream`：装配进 `ChatResult.think_blocks`。
3. `turn_step.rs::finalize_step`：落账顺序保持现状（think 块们 → text → 中断锚点）；每个思考块一个 `ThinkPart` 事件，携带该块的文本与凭证。
4. `ContextMemory::append_loop_event` 的 `ThinkPart` 分支：凭证随文本一并写入 `history` 中该 Think 块的 `credentials` 字段——**中断场景零特殊分支**：`close_interrupted` 走既有 `StepEnd` 零用量结算，凭证已在块上，自然满足 A.3（同存亡）。

凭证到达但思考文本为空的窗口（例如签名-only 遮蔽块）：该块的 `ThinkPart` 事件照发（text 为空、credentials 非空）；投影层 `is_vacuous_content_part` 判定扩展为「文本空**且无凭证**才 vacuous」——有凭证的空 Think 块保留（否则遮蔽块立即丢失）。

## 5. 持久化与重放

- wire 记录：`ThinkPart` 的 wire 形态新增 `part.credentials`（`{ sourceModel, kind }`，kind 为带值的 tagged union）。
- 会话重放（`session/replay.rs`）：`think.part` 解析同步识别 `credentials`；旧日志无该字段 → `None`（C.3）。
- 渲染消费面：服务端渲染投影（rpc 层的消息内容投影）只取 Think 文本，凭证不进入渲染数据（C.4）。

## 6. 适配器回填（mirri-embedded 各 provider）

统一入口约定：投影（`context_memory/projector.rs`）是**过滤不是重构**——Think 块（含其凭证字段）原样通过进入 `Vec<Message>`，各适配器从投影后的消息读凭证并按契约回填。

各适配器的回填规则（需求 D-M3 的逐供应商兑现）：

| 适配器 | 回填规则 | 隔离与降级 |
|---|---|---|
| Anthropic（Messages） | 每个 Think 块 → 对应形态的 wire block：`Signature` → `thinking` block（附 signature）；`RedactedData` → 原生 `redacted_thinking` block（data 原样）；块粒度一一对应，保持历史块顺序 | `source_model` ≠ 当前模型 → 丢签名（thinking block 照发，无签名形态——Anthropic 对**无签名**的历史 thinking 容忍度高于错签名；错签名必拒）。**凭证-文本形态不可配对时**（如块混排后形态与文本对不上）→ 整块降级为纯文本回送，丢弃该块凭证 |
| OpenAI Chat Completions | 不回填（D.3：契约无通道） | — |
| Kimi（Chat Completions） | 历史思考文本按官方 Preserved Thinking 契约回送（Think 块文本上 `messages[].reasoning_content`）；无凭证形态，凭证字段不参与 | ——（明文回传即通道本身） |
| OpenAI Responses | 每个 Think 块 → `reasoning` item；块凭证在场且可用时携带 `encrypted_content` 并按官方要求**优先于 summary**（有加密负载不再发明 summary 文本形态）；无凭证时维持现状 summary 形态 | `source_model` 不匹配 → 退 summary 形态 |
| Google | 思考签名按契约挂回：有签名的 Think 块回送时在其相邻 functionCall part 上附 `thoughtSignature`（契约位置）；无函数调用的历史轮不回传签名（官方定位 best-practice，非强制） | `source_model` 不匹配 → 不挂 |

跨模型隔离（C.2）的判定统一在各适配器请求构造时执行（`source_model` vs 当前 `self.model`）——判定所需信息（两边模型名）都在现场，不需要集中层。

## 7. 机制映射表（需求 → 架构）

| 需求 | 机制 | 落点 |
|---|---|---|
| A.1 凭证随思考采集 | 调度器捕获 + 泵转发 + 收集归并 | §3、§4 |
| A.2 凭证持久化 | LoopEvent 扩展 + wire 同构 | §2.4、§5 |
| A.3 中断同存亡 | 凭证挂块 + 既有 StepEnd 结算零改动 | §4 |
| A.4 无凭证不造数 | `Option`/空数组缺省 + 原样透传体类型 | §2.1 |
| B.1 契约回放 | 各适配器回填规则 | §6 |
| B.2 工具循环 | 同一请求构造路径，无特判 | §6 |
| B.3 中断后回放 | 半截思考带凭证在历史，回放路径同 B.1 | §4、§6 |
| B.4/B.5 裁剪跟随 | 凭证在块上，消息删/换即凭证删 | §2.1、§4 |
| C.1 不可用即降级 | 适配器丢弃 + `tracing::debug!` 诊断 | §6 |
| C.2 跨模型隔离 | `source_model` 块级判定 | §2.1、§6 |
| C.3 旧会话兼容 | serde 缺省 None + 重放容缺 | §2.1、§5 |
| C.4 凭证不入敏感面 | 渲染投影不取凭证；诊断不记本体 | §5、§6 |
| D.1–D.4 | 逐供应商回填规则表 | §6 |
| F.1/F.2 | 无新扫描面；块级随消息存储 | §4 |
| F.3 | 降级走 `tracing` | §6 |

## 8. ADR

### ADR-001 凭证挂块（伴随消息），不建独立凭证库（2026-12-12）

- **背景**：思考回放凭证必须与会话历史中的思考块保持严格同生命周期（需求 B.4/B.5、C.2）——压缩、裁剪、分叉、中断闭合都会移动或删除消息。
- **决策**：凭证作为 `ContentPart::Think` 的伴随字段随消息持久化；不建独立存储、不建独立索引。
- **被否决备选**：独立凭证库（以 call id/块 id 键索引）。否决理由：消息的每一次移动都要双写同步（压缩改写、undo、分叉、投影裁剪），孤儿凭证与缺件凭证的风险全部集中在同步层；伴随存储让「同存亡」由数据结构保证而非由流程纪律保证。代价：wire 日志每 think.part 事件稍大（凭证本就是小字符串，KB 级以内）。
- **影响范围**：§2.1、§4、§5；无任何新存储迁移。

### ADR-002 凭证只透传不解释；模型绑定是唯一语义（2026-12-12）

- **背景**：各供应商凭证形态互不通（signature/encrypted/遮蔽块/工具调用挂载），且都要求原样回传。
- **决策**：引擎对凭证只做三件事：存（原样字符串）、判（`source_model` 与目标模型一致性）、传（适配器按契约回填）。不解码、不校验内容、不发明跨供应商转换。
- **被否决备选**：统一凭证中间格式（规范化各形态为内部结构）。否决理由：任何规范化都有丢失原样性的风险，而原样性是凭证唯一的价值；「判模型」这一件事用 `source_model` 字符串即可完成，不需要理解凭证内部。
- **影响范围**：§2.1、§6。

### ADR-003 Gemini 签名内部归并到 Think 块，回填时挂回 functionCall（2026-12-12）

- **背景**：Gemini 的 `thoughtSignature` 在 wire 上挂在 functionCall part（或响应末 part），与「思考块」的直觉位置不同。
- **决策**：引擎内部统一挂在 Think 块的凭证上（`ThinkCredentialKind::ThoughtSignature`）；仅 Google 适配器在回填时把签名挂回 wire 契约位置。
- **被否决备选**：在引擎内为「工具调用凭证」另立第三类凭证挂载点（挂在 ToolCall 上）。否决理由：同一物理数据在 Anthropic 与 Gemini 挂载位置本就不同，引擎内部再模仿 wire 位置会让凭证跟随逻辑分叉成两套；统一 Think 块挂载后，「签名属于这一步的思考」的语义唯一，回填位置差异被隔离在唯一一个适配器里。
- **影响范围**：§2.1、§3、§6。

### ADR-004 降级只在适配器层，引擎不做凭证可用性判定（2026-12-12）

- **背景**：凭证不可用的判定需要「目标模型」（只有请求构造现场知道）与「凭证形态」（只有适配器知道契约位置）。
- **决策**：引擎（收集、落账、持久化层）对凭证零判定——照存照放；可用性判定与丢弃全部发生在各适配器的请求构造里，丢弃时 `tracing::debug!` 一条。
- **被否决备选**：引擎集中降级服务（请求前统一过滤不可用凭证）。否决理由：判定依赖两个只在适配器现场可得的信息，集中层要么重复推导（模型解析链再走一遍）要么扩大接口；且被否决后各适配器的降级规则本来就互不相同（Anthropic 无签名容忍、Google 不挂即降级、Responses 退 summary）。
- **影响范围**：§6；C.1 的诊断痕迹由各适配器产生。

### ADR-006 思考块按块粒度采集与回放，不做整步拼接（2026-12-12）

- **背景**：既有流水线把一步内全部思考文本 `join("")` 成单个 Think 块（泵的 think 缓冲只在文本/工具调用/完成事件时冲刷）。Anthropic 允许同一响应内 `thinking`（带 signature）与 `redacted_thinking`（带 data、无文本）混排，Gemini 可有多 thought part 各带签名——凭证与文本的块级归属是供应商契约的一部分，整步拼接后无法重建。
- **决策**：采集、收集、落账、回放全链路以**思考块**为粒度：泵在思考块边界冲刷（块停止即发射 `ThinkPart`），`ChatResult` 携带块数组而非拼接文本，`LoopEvent::ThinkPart` 每块一事件。既有整步派生量（`think_text` 等）由块文本拼接派生，既有消费面不变。
- **被否决备选**：维持整步拼接、凭证数组挂单事件，适配器按「不可配对即降级」兜底。否决理由：把最常见的供应商形态（多块混排）都推给降级路径，等于本域最高优先场景（硬校验供应商）常态性走安全网——机制的正确性不应由降级兜底维持。
- **影响范围**：§2.2–§2.4、§4、§6；泵的冲刷时机、`think.part` 事件粒度（wire 向后兼容：旧日志单块 = 单事件，新粒度是它的细化）。

### ADR-005 OpenAI Chat Completions 维持丢弃（含 Kimi Chat 的明文例外）（2026-12-12）

- **背景**：OpenAI Chat Completions 官方明确 reasoning items 永不进入上下文（context §2.1）；而 Kimi 走同一 wire 协议但有官方 Preserved Thinking 明文回传契约。
- **决策**：OpenAI CC 适配器对历史思考维持现状丢弃（D.3）；Kimi 适配器按其官方契约回送 `reasoning_content` 明文（属「回送形态按契约」的 D.2 通道，非凭证），凭证字段不参与 Kimi 路径。
- **被否决备选**：Kimi 也回送（与 OpenAI CC 同形走 `_` 丢弃）。否决理由：K3 系列官方将 Preserved Thinking 定为常开且要求原样传回，丢弃即放弃供应商的核心连续性机制；且 Kimi 本就是独立适配器（`kimi.rs` 在 OpenAI base 之上叠层），回送实现为 Kimi 层对 assistant 块的独立处理，不污染 OpenAI CC 适配器。
- **影响范围**：§6 表；Kimi 适配器新增思考文本回送（非凭证）逻辑——Kimi 层需自建 assistant 消息装配路径（OpenAI base 的消息转换内嵌在请求构造里且丢弃 Think，Kimi 层无法从已构建请求恢复思考文本；具体形态：Kimi 层自建 messages 数组，或 base 提供消息转换注入点——实现批裁决）。
