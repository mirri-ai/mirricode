# 平台与模型

Mirri Code 支持同时接入多家 LLM 平台——用 Mirri Code 托管服务一键登录、用 Anthropic API key 接 Claude、用 OpenAI 兼容协议连接第三方推理服务。每个供应商对应一种 API 协议，模型在供应商之上声明自己的名称、上下文长度和能力。本页介绍如何在 `config.toml` 里配置各种供应商。

## 支持的供应商类型

`providers` 表里的 `type` 字段决定使用哪种协议实现：

| 类型 | 协议 | 典型用途 |
| --- | --- | --- |
| `kimi` | OpenAI 兼容 | Mirri Code 托管服务、Mirri AI Open Platform API 密钥 |
| `anthropic` | Anthropic Messages | Claude 系列模型 |
| `openai` | OpenAI Chat Completions | OpenAI 及兼容服务、DeepSeek、Qwen 等 |
| `openai_responses` | OpenAI Responses API | OpenAI 较新的 Responses 接口 |
| `google-genai` | Google GenAI | Gemini API |
| `vertexai` | Google GenAI on Vertex | 本引擎不支持；界面不提供该选项，已有配置会在建立连接时被拒绝 |

所有供应商默认以流式方式与模型交互。thinking、视觉、工具调用等能力按模型名前缀自动匹配，通常不需要手动声明。

**凭证优先级**：凭证存储（设置 → 供应商 管理）> `[providers.<name>.env]` 子表里该供应商类型惯用的键 > 两者都没有时启动报错。shell 环境变量**不会**被隐式读取。`base_url` 走同样的链路——先 `base_url` 字段，再 `env` 子表里的 `*_BASE_URL` 键——最后一步是该供应商类型的内置默认 URL（仅限一方供应商；其他供应商必须显式配置）。部分类型（如 `vertexai`）没有惯用的键，解析链会提前结束——详见[配置覆盖：供应商凭证](./overrides.md#供应商凭证)。

## `/provider` — 交互式供应商管理

不想手动编辑 TOML？在 TUI 里输入 `/provider` 打开**供应商管理器**，可以以交互方式添加或删除供应商。

管理器按来源把供应商显示为一行行条目。操作方式：

- ↑/↓ 移动光标，←/→ 翻页
- `d` 键删除当前供应商（有 `[y/N]` 确认）
- 在 `[ Add New Platform ]` 行按 Enter 添加新供应商

添加时有两条路径：

- **Known third-party provider**：从 [models.dev](https://models.dev/) 拉取模型目录，选供应商 → 输入 API 密钥 → 选默认模型
- **Custom registry (api.json)**：粘贴自定义 registry 地址和 Bearer token，CLI 自动创建 `providers` / `models` 条目。后续启动时，同一个 registry 地址下的供应商会一起刷新，因此上游新增、删除供应商以及模型元数据变化都会同步。

::: warning
Mirri Code 托管 OAuth 登录已于 2026-10-12 退役。所有供应商与凭证都通过 `/provider` 管理，不再有独立的托管账号入口。
:::

同样的操作也可以在桌面应用和 Web UI 的设置里完成，或直接编辑 `config.toml` 中的 `[providers.*]` 与 `[models.*]` 表。

## `kimi`

用于对接 Mirri AI 的 OpenAI 兼容接口，包括 Mirri Code 托管服务和 Mirri AI Open Platform API 密钥。

- 默认 `base_url`：`https://api.mirricode.com/coding/v1`
- 凭证键名：`MIRRI_API_KEY`、`MIRRI_BASE_URL`
- 额外能力：支持视频上传

```toml
[providers.kimi]
type = "kimi"
base_url = "https://api.mirricode.com/coding/v1"
api_key = "sk-xxxxx"
```

> Mirri Code 托管 OAuth 登录已退役；如使用 Mirri AI Open Platform，请通过 `/provider` 配置 API 密钥。

## `anthropic`

用于对接 Claude API。标准 Claude 模型自动启用视觉、工具调用及 Thinking（如支持）；自定义或未覆盖的模型需在 `[models.<alias>]` 里显式声明 `capabilities`。

- 默认 `base_url`：跟随 Anthropic SDK 默认值
- 凭证键名：`ANTHROPIC_API_KEY`、`ANTHROPIC_BASE_URL`
- 默认 `max_tokens`：按模型自动推断。如需覆盖，在模型别名上设 `max_output_size`

```toml
[providers.anthropic]
type = "anthropic"
api_key = "sk-ant-xxxxx"

[models."claude-opus-4-7"]
provider = "anthropic"
model = "claude-opus-4-7"
max_context_size = 200000
# max_output_size = 32000  # 可选，省略时使用模型推断的默认值
```

## `openai`

用于对接 OpenAI Chat Completions 协议，也可连接任何兼容该协议的第三方服务（覆盖 `base_url` 即可）。

第三方推理模型（DeepSeek、Qwen、One API 等）开箱即用：CLI 自动处理 `reasoning_content` 字段和 `reasoning_effort` 注入。如果你的网关用非标准字段名返回推理内容，在模型别名上设 `reasoning_key` 覆盖。

- 默认 `base_url`：`https://api.openai.com/v1`
- 凭证键名：`OPENAI_API_KEY`、`OPENAI_BASE_URL`

```toml
[providers.openai]
type = "openai"
base_url = "https://api.openai.com/v1"
api_key = "sk-xxxxx"
```

## `openai_responses`

对应 OpenAI 较新的 Responses API，始终以流式方式工作。配置方式与 `openai` 相同。

- 默认 `base_url`：`https://api.openai.com/v1`
- 凭证键名：`OPENAI_API_KEY`、`OPENAI_BASE_URL`

```toml
[providers.openai-responses]
type = "openai_responses"
base_url = "https://api.openai.com/v1"
api_key = "sk-xxxxx"
```

::: tip DeepSeek-flash 与 Responses 原生延迟加载
DeepSeek 官方在 **Responses 兼容端点**（非 Chat Completions）提供 `tool_search` + `defer_loading`，Mirri 通过既有 `openai_responses` 适配器对接：将 `base_url` 指向 DeepSeek API，并对 `deepseek-flash` 在模型配置中声明 `dynamically_loaded_tools`（见 [配置文件](./config-files.md) 的 `progressive-disclosure` 与 `capabilities`）。Chat Completions 线（`type = "openai"` + `api.deepseek.com`）无官方延迟加载，仍走回退档。
:::

```toml
[providers.deepseek-responses]
type = "openai_responses"
base_url = "https://api.deepseek.com/v1"
api_key = "sk-xxxxx"

[models."deepseek-flash"]
provider = "deepseek-responses"
model = "deepseek-flash"

[models."deepseek-flash".capabilities]
dynamically_loaded_tools = true
```

::: info DeepSeek Anthropic 兼容端点（开放登记）
DeepSeek 亦提供 Anthropic Messages 兼容 `base_url`。Mirri 对 DeepSeek 的官方原生延迟加载接线在 **`type = "openai_responses"`**（见上文）；Anthropic 兼容线尚无经核验的 `defer_loading` 矩阵，**暂不作为原生披露线**——请使用 Responses 或 Chat Completions 回退档。
:::

```toml
# 仅形态示例 — 该线在今日构建中未接线原生披露：
[providers.deepseek-anthropic]
type = "anthropic"
base_url = "https://api.deepseek.com/anthropic"
api_key = "sk-xxxxx"
```

## `google-genai`

用于直连 Google Gemini API。thinking、视觉及多模态能力按模型名自动识别。

- 凭证键名：`GOOGLE_API_KEY`

```toml
[providers.gemini]
type = "google-genai"
api_key = "xxxxx"
```

如需经由兼容 Gemini 协议的代理/网关访问，可设置 `base_url`（或 `env` 子表里的 `GOOGLE_GEMINI_BASE_URL` 键）；不填时使用 SDK 默认地址 `https://generativelanguage.googleapis.com`。

> 只填**主机根地址**。Google GenAI SDK 会自行追加 API 版本与路径（如 `/v1beta/models/<model>:generateContent`），所以结尾带 `/v1beta` 会导致路径重复成 `/v1beta/v1beta/…`。

```toml
[providers.gemini]
type = "google-genai"
api_key = "xxxxx"
base_url = "https://your-gateway.example"
```

## `vertexai`

与 `google-genai` 共用实现，`type = "vertexai"` 时切换到 Vertex AI 访问路径。

::: warning 注意
`vertexai` 本引擎不支持——建立连接时会以 "unsupported provider type" 报错拒绝，设置页也不提供该选项。如已存在这样的配置，请改为 `google-genai`。
:::

认证走 Google Cloud 标准 ADC 流程（`gcloud auth application-default login` 或 `GOOGLE_APPLICATION_CREDENTIALS` 服务账号 JSON），这部分与 Mirri Code 无关。**项目 ID 和区域必须写在 `[providers.vertexai.env]` 子表里**——直接在 shell 里 `export GOOGLE_CLOUD_PROJECT` 不会被 CLI 读取。

```toml
[providers.vertexai]
type = "vertexai"

[providers.vertexai.env]
GOOGLE_CLOUD_PROJECT = "my-gcp-project"
GOOGLE_CLOUD_LOCATION = "us-central1"
```

```sh
gcloud auth application-default login   # 一次性完成认证
```

如需让 Vertex 请求走自定义（如代理）端点，可设置 `base_url`（或 `env` 子表里的 `GOOGLE_VERTEX_BASE_URL` 键）；不填时使用 SDK 默认的区域化 `*-aiplatform.googleapis.com` 地址。与 `google-genai` 一样，只填主机根地址——SDK 会自行追加 `/v1beta1/publishers/google/models/…`。

## OAuth 与凭证注入

Mirri Code 托管 OAuth 登录已于 2026-10-12 退役。供应商与凭证通过静态 API 密钥（上文各 `api_key` 字段）配置，入口为 `/provider` 或 `mirri provider`；CLI 不再管理 OAuth 令牌。

## 下一步

- [配置文件](./config-files.md) — `providers` 和 `models` 表的完整字段参考
- [配置覆盖](./overrides.md) — 供应商凭证的解析优先级规则
- [环境变量](./env-vars.md) — 各供应商对应的凭证键名列表
