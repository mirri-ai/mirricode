# Providers and models

Mirri Code supports connecting to multiple LLM platforms simultaneously — one-click login via the Mirri Code managed service, connecting Claude with an Anthropic API key, or connecting third-party inference services via the OpenAI-compatible protocol. Each provider corresponds to a specific API protocol; models are declared on top of providers with their own name, context length, and capabilities. This page explains how to configure each type of provider in `config.toml`.

## Supported provider types

The `type` field in the `providers` table determines which protocol implementation to use:

| Type | Protocol | Typical use |
| --- | --- | --- |
| `kimi` | OpenAI-compatible | Mirri Code managed service, Mirri AI Open Platform API key |
| `anthropic` | Anthropic Messages | Claude model family |
| `openai` | OpenAI Chat Completions | OpenAI and compatible services, DeepSeek, Qwen, etc. |
| `openai_responses` | OpenAI Responses API | OpenAI's newer Responses interface |
| `google-genai` | Google GenAI | Gemini API |
| `vertexai` | Google GenAI on Vertex | Not supported by this engine; the UI does not offer it, and an existing config is rejected at connection time |

All providers communicate with models in streaming mode by default. Capabilities such as thinking, vision, and tool use are matched automatically by model name prefix — you typically do not need to declare them manually.

**Credential priority**: the credential store (managed by Settings → Providers) > the provider type's conventional key in the `[providers.<name>.env]` sub-table > if neither is set, startup fails with an error. Shell environment variables are **not** consulted. `base_url` follows the same chain — the `base_url` field, then the `*_BASE_URL` key in the `env` sub-table — ending in the provider type's built-in default URL (first-party providers only; every other provider must configure one explicitly). Some provider types (such as `vertexai`) have no conventional key, so the chain ends earlier for them — see [Config overrides: provider credentials](./overrides.md#provider-credentials).

## `/provider` — interactive provider management

Prefer not to edit TOML by hand? Type `/provider` in the TUI to open the **provider manager**, where you can interactively add or remove providers.

The manager displays providers as a list of entries grouped by source. Navigation:

- ↑/↓ to move the cursor, ←/→ to page
- `d` to delete the current provider (with `[y/N]` confirmation)
- Press Enter on the `[ Add New Platform ]` row to add a new provider

Two paths when adding:

- **Known third-party provider**: fetches the model catalog from [models.dev](https://models.dev/), select a provider → enter an API key → select a default model
- **Custom registry (api.json)**: paste a custom registry URL and Bearer token; the CLI automatically creates the `providers` / `models` entries. On later startup, providers from the same registry URL are refreshed together, so upstream provider additions, removals, and model metadata changes are synced.

::: warning
The Mirri Code managed OAuth login is retired (2026-10-12). All providers and credentials are managed through `/provider`; there is no separate managed-account surface anymore.
:::

The same operations are also available from the Settings view in the desktop app and the web UI, or by editing the `[providers.*]` and `[models.*]` tables in `config.toml` directly.

## `kimi`

For connecting to Mirri AI's OpenAI-compatible interface, including the Mirri Code managed service and Mirri AI Open Platform API keys.

- Default `base_url`: `https://api.mirricode.com/coding/v1`
- Credential key names: `MIRRI_API_KEY`, `MIRRI_BASE_URL`
- Additional capability: supports video upload

```toml
[providers.kimi]
type = "kimi"
base_url = "https://api.mirricode.com/coding/v1"
api_key = "sk-xxxxx"
```

> The Mirri Code managed OAuth login is retired; configure Mirri AI Open Platform with an API key via `/provider` instead.

## `anthropic`

For connecting to the Claude API. Standard Claude models automatically enable vision, tool use, and Thinking (where supported); custom or uncovered models need `capabilities` declared explicitly on `[models.<alias>]`.

- Default `base_url`: follows Anthropic SDK default
- Credential key names: `ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL`
- Default `max_tokens`: inferred per model. To override, set `max_output_size` on the model alias

```toml
[providers.anthropic]
type = "anthropic"
api_key = "sk-ant-xxxxx"

[models."claude-opus-4-7"]
provider = "anthropic"
model = "claude-opus-4-7"
max_context_size = 200000
# max_output_size = 32000  # optional; omit to use the model-inferred default
```

## `openai`

For connecting to the OpenAI Chat Completions protocol, as well as any third-party service compatible with that protocol (override `base_url` as needed).

Third-party reasoning models (DeepSeek, Qwen, One API, etc.) work out of the box: the CLI automatically handles the `reasoning_content` field and `reasoning_effort` injection. If your gateway returns reasoning content under a non-standard field name, set `reasoning_key` on the model alias to override.

- Default `base_url`: `https://api.openai.com/v1`
- Credential key names: `OPENAI_API_KEY`, `OPENAI_BASE_URL`

```toml
[providers.openai]
type = "openai"
base_url = "https://api.openai.com/v1"
api_key = "sk-xxxxx"
```

## `openai_responses`

Corresponds to OpenAI's newer Responses API, always operating in streaming mode. Configuration is the same as `openai`.

- Default `base_url`: `https://api.openai.com/v1`
- Credential key names: `OPENAI_API_KEY`, `OPENAI_BASE_URL`

```toml
[providers.openai-responses]
type = "openai_responses"
base_url = "https://api.openai.com/v1"
api_key = "sk-xxxxx"
```

::: tip DeepSeek-flash and native disclosure on Responses
DeepSeek exposes `tool_search` and `defer_loading` on its **Responses-compatible** endpoint, not on Chat Completions. Mirri reuses the `openai_responses` adapter: point `base_url` at the DeepSeek API and set `dynamically_loaded_tools` on the `deepseek-flash` model (see [Config files](./config-files.md) for `progressive-disclosure` and `capabilities`). The Chat Completions line (`type = "openai"` against `api.deepseek.com`) has no official deferred loading and stays on the fallback tier.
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

::: info DeepSeek Anthropic-compatible endpoint (open)
DeepSeek also publishes an Anthropic Messages-compatible base URL. Mirri’s native deferred-loading path for DeepSeek is **`type = "openai_responses"`** (see above); the Anthropic-compatible line does not yet carry an official `defer_loading` matrix in our context evidence, so treat `type = "anthropic"` against DeepSeek as **unsupported for native disclosure** until re-verified — use Responses or Chat Completions fallback instead.
:::

```toml
# Example shape only — disclosure not wired on this line today:
[providers.deepseek-anthropic]
type = "anthropic"
base_url = "https://api.deepseek.com/anthropic"
api_key = "sk-xxxxx"
```

## `google-genai`

For connecting directly to the Google Gemini API. Thinking, vision, and multimodal capabilities are auto-detected by model name.

- Credential key name: `GOOGLE_API_KEY`

```toml
[providers.gemini]
type = "google-genai"
api_key = "xxxxx"
```

To route through a Gemini-compatible proxy or gateway, set `base_url` (or the `GOOGLE_GEMINI_BASE_URL` key in the provider's `env` sub-table); when omitted, the SDK default `https://generativelanguage.googleapis.com` is used.

> Give the **host root only**. The Google GenAI SDK appends the API version and path itself (e.g. `/v1beta/models/<model>:generateContent`), so a trailing `/v1beta` would produce a doubled `/v1beta/v1beta/…`.

```toml
[providers.gemini]
type = "google-genai"
api_key = "xxxxx"
base_url = "https://your-gateway.example"
```

## `vertexai`

Shares the same implementation as `google-genai`; setting `type = "vertexai"` switches to the Vertex AI access path.

::: warning
`vertexai` is not supported by this engine — it is rejected at connection time with an "unsupported provider type" error. If such a config already exists, switch it to `google-genai`.
:::

Authentication follows the standard Google Cloud ADC flow (`gcloud auth application-default login` or a `GOOGLE_APPLICATION_CREDENTIALS` service account JSON) — this part is unrelated to Mirri Code. **The project ID and region must be written in the `[providers.vertexai.env]` sub-table** — simply `export GOOGLE_CLOUD_PROJECT` in the shell will not be read by the CLI.

```toml
[providers.vertexai]
type = "vertexai"

[providers.vertexai.env]
GOOGLE_CLOUD_PROJECT = "my-gcp-project"
GOOGLE_CLOUD_LOCATION = "us-central1"
```

```sh
gcloud auth application-default login   # one-time authentication
```

To route Vertex requests through a custom (e.g. proxied) endpoint, set `base_url` (or the `GOOGLE_VERTEX_BASE_URL` key in the provider's `env` sub-table); when omitted, the SDK default regional `*-aiplatform.googleapis.com` host is used. As with `google-genai`, give the host root only — the SDK appends `/v1beta1/publishers/google/models/…` itself.

## OAuth and credential injection

The Mirri Code managed OAuth login is retired (2026-10-12). Providers and credentials are configured with static API keys (the `api_key` fields above) through `/provider` or `mirri provider`; the CLI no longer manages OAuth tokens.

## Next steps

- [Configuration files](./config-files.md) — full field reference for the `providers` and `models` tables
- [Config overrides](./overrides.md) — credential resolution priority rules for providers
- [Environment variables](./env-vars.md) — credential key names per provider type
