//! [`OpenAIResponsesLlm`] — a [`Llm`] adapter over the
//! OpenAI Responses API (`/v1/responses`).
//!
//! The adapter owns the wire-format translation between the engine's
//! canonical [`Message`]/[`ToolDefinition`] shapes and the Responses API's
//! `input` array of typed items (`message`, `function_call`,
//! `function_call_output`, `reasoning`).
//! [`OpenAIResponsesProvider`] owns the
//! transport and SSE parsing; [`OpenAIResponsesDispatcher`](mirri_kosong::openai_responses::OpenAIResponsesDispatcher) normalizes the
//! streamed SSE events into [`StreamEvent`](mirri_kosong::provider::StreamEvent)s that the shared
//! `spawn_provider_chat` pump forwards as [`LlmEvent`](mirri_core::llm::LlmEvent)s.

use std::sync::Arc;

use mirri_core::error::EngineResult;
use mirri_core::llm::{Llm, LlmChatParams, LlmEventStream, ModelCapability, ProviderErrorInfo};
use mirri_core::message::{
    ContentPart, Message, Role, ThinkCredentialKind, ThinkCredentials, ToolCall,
};
use mirri_core::profile::ThinkingEffort;
use mirri_core::tool::ToolDefinition;
use mirri_core::tools::select_tools::LOAD_RESULT_PREFIX;
use mirri_kosong::OpenAIResponsesProvider;
use serde_json::{Map, Value, json};

use super::convert::spawn_provider_chat;
use super::tool_result_media::{TOOL_RESULT_MEDIA_PROMPT, tool_result_text_content};

/// An [`Llm`] speaking the OpenAI Responses wire format.
///
/// The Responses API uses a flat `input` array of typed items rather than the
/// Chat Completions `messages` array. Key differences:
/// - System prompt → top-level `instructions` field (not an input item).
/// - Tool calls → `{ type: "function_call", call_id, name, arguments }`.
/// - Tool results → `{ type: "function_call_output", call_id, output }`.
/// - Think parts → `{ type: "reasoning", encrypted_content }` when the block
///   carries the serving model's credential, otherwise
///   `{ type: "reasoning", summary: [{ type: "summary_text", text }] }`.
/// - Tools → `{ type: "function", name, description, parameters, strict: false }`.
pub struct OpenAIResponsesLlm {
    /// The underlying HTTP transport, shared with the streaming task.
    provider: Arc<OpenAIResponsesProvider>,
    /// The model serving this adapter (e.g. `"o3"`).
    model: String,
    /// The system prompt, sent as the top-level `instructions` field.
    system_prompt: String,
    /// Reasoning-effort configuration; `None` / `None`-variant omits `reasoning`.
    thinking_effort: Option<ThinkingEffort>,
    /// Model capability flags.
    capability: ModelCapability,
    /// API base URL (no trailing slash) — Kimi/Moonshot Responses endpoints
    /// use a different tools/input dialect than OpenAI (ADR-10 §7).
    base_url: String,
    /// The originating config provider id (O-5, ADR-009) — the attribution
    /// a surfaced auth failure carries so credential-status reporting can
    /// name the provider. `None` marks an unattributed adapter (direct
    /// constructions, test code).
    provider_id: Option<String>,
}

impl OpenAIResponsesLlm {
    /// Construct an adapter for the given API key, base URL (no trailing
    /// slash), model, and system prompt.
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
        system_prompt: impl Into<String>,
        thinking_effort: Option<ThinkingEffort>,
    ) -> Self {
        Self::with_headers(
            api_key,
            base_url,
            model,
            system_prompt,
            thinking_effort,
            Vec::new(),
        )
    }

    /// Construct an adapter that additionally forwards `headers` (the
    /// provider config's `customHeaders`) on every transport request.
    pub fn with_headers(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
        system_prompt: impl Into<String>,
        thinking_effort: Option<ThinkingEffort>,
        headers: Vec<(String, String)>,
    ) -> Self {
        let base_url = base_url.into();
        Self {
            provider: Arc::new(
                OpenAIResponsesProvider::new(api_key.into(), base_url.clone())
                    .with_extra_headers(headers),
            ),
            base_url,
            model: model.into(),
            system_prompt: system_prompt.into(),
            thinking_effort,
            capability: ModelCapability {
                image_in: false,
                video_in: false,
                audio_in: false,
                dynamically_loaded_tools: false,
            },
            provider_id: None,
        }
    }

    /// Set the originating config provider id — the attribution key the
    /// surfaced auth failure carries (O-5, ADR-009).
    pub fn with_provider_id(mut self, provider_id: impl Into<String>) -> Self {
        self.provider_id = Some(provider_id.into());
        self
    }

    /// Merge catalog-resolved media capabilities into the intrinsic set
    /// (multimodal spec US3.1: catalog resolution merges into the intrinsic
    /// set (OR); unresolved capabilities default to unsupported, ADR-003
    /// revision).
    ///
    /// The same OR carries `dynamically_loaded_tools`: the Responses API is a
    /// native disclosure line (ADR-10 §7), so the catalog-declared tier rides
    /// the merge and the engine's native tool projection keys off it.
    pub fn with_media_capability(mut self, resolved: ModelCapability) -> Self {
        self.capability.image_in |= resolved.image_in;
        self.capability.video_in |= resolved.video_in;
        self.capability.audio_in |= resolved.audio_in;
        self.capability.dynamically_loaded_tools |= resolved.dynamically_loaded_tools;
        self
    }

    /// Build the OpenAI Responses API request body for `params`.
    ///
    /// The `input` array is built from the conversation history; the system
    /// prompt is placed in the top-level `instructions` field. Reasoning
    /// effort, when configured, is emitted as `{ reasoning: { effort, summary:
    /// "auto" }, include: ["reasoning.encrypted_content"] }`.
    fn build_request(&self, params: &LlmChatParams) -> EngineResult<Value> {
        let mut request = Map::new();
        request.insert("model".to_string(), Value::String(self.model.clone()));

        let mut input = self.convert_input(params);
        // Tool dialect fork (ADR-10 §7): OpenAI-hosted Responses keeps every
        // deferred row on the `tools` array with `defer_loading: true` (Chat
        // Completions omits those rows instead — see `convert_tools_to_openai`).
        // Kimi/Moonshot Responses nests deferred rows under `namespace` and
        // uses `additional_tools` input items after loads.
        let tools = if moonshot_responses_endpoint(&self.base_url) {
            inject_kimi_additional_tools(&mut input, &params.tools);
            convert_tools_to_kimi_responses(&params.tools)
        } else {
            convert_tools_to_responses(&params.tools)
        };
        request.insert("input".to_string(), Value::Array(input));
        if !tools.is_empty() {
            request.insert("tools".to_string(), Value::Array(tools));
        }

        request.insert("store".to_string(), Value::Bool(false));
        request.insert("stream".to_string(), Value::Bool(true));

        if !self.system_prompt.is_empty() {
            request.insert(
                "instructions".to_string(),
                Value::String(self.system_prompt.clone()),
            );
        }

        // o-series models accept a reasoning effort; the Responses API routes
        // it through the `reasoning` object rather than the Chat Completions
        // `reasoning_effort` string. Model-declared efforts (e.g. "max") pass
        // through verbatim — the kosong openai wire behavior.
        let reasoning_effort = match &self.thinking_effort {
            Some(ThinkingEffort::Low) => Some("low".to_string()),
            Some(ThinkingEffort::Medium) => Some("medium".to_string()),
            Some(ThinkingEffort::High) => Some("high".to_string()),
            Some(ThinkingEffort::Custom(effort)) => Some(effort.clone()),
            Some(ThinkingEffort::None) | None => None,
        };
        if let Some(level) = reasoning_effort {
            request.insert(
                "reasoning".to_string(),
                json!({ "effort": level, "summary": "auto" }),
            );
            request.insert(
                "include".to_string(),
                json!(["reasoning.encrypted_content"]),
            );
        }

        Ok(Value::Object(request))
    }

    /// Translate engine [`Message`]s into the Responses API `input` array of
    /// typed items.
    ///
    /// Mapping rules:
    /// - The adapter's own system prompt is sent as `instructions` (not here);
    ///   inline `System` messages become `{ type: "message", role: "developer" }`.
    /// - `User` messages become `message` items with `input_text`/`input_image`
    ///   content blocks.
    /// - `Assistant` messages become `message` items with `output_text` blocks
    ///   for text content, plus separate `function_call` items for tool calls.
    /// - `Tool` messages become `function_call_output` items.
    /// - Think parts become `reasoning` items — carrying the replayed
    ///   `encrypted_content` when the block's credential was minted by this
    ///   adapter's model, otherwise a `summary_text` entry.
    /// - `partial` messages are dropped — their truncated content would
    ///   corrupt the conversation history.
    fn convert_input(&self, params: &LlmChatParams) -> Vec<Value> {
        let mut items = Vec::new();
        // Tool-result images collected from tool results; `function_call_output`
        // items carry text only, so the images are reattached as a follow-up
        // user message item (mirrors the Chat Completions dialect's reattach
        // strategy).
        let mut pending_tool_result_media: Vec<Value> = Vec::new();
        for message in &params.messages {
            if message.partial {
                continue;
            }
            if message.tool_call_id.is_none() {
                flush_tool_result_media(&mut items, &mut pending_tool_result_media);
            }
            match message.role {
                Role::System => {
                    // The Responses API routes system/developer instructions
                    // through the `developer` role for o-series models. Non-
                    // reasoning models accept `system` — model-aware routing
                    // is deferred until the model catalog is available.
                    items.push(responses_developer_message(message));
                }
                Role::User => {
                    if let Some(tool_call_id) = &message.tool_call_id {
                        // A user message carrying a tool_call_id is treated as
                        // a tool result (mirrors the Chat Completions adapter).
                        items.push(responses_function_call_output(
                            tool_call_id,
                            tool_result_text_content(message),
                        ));
                        pending_tool_result_media.extend(tool_result_image_items(message));
                    } else {
                        items.push(responses_user_message(message));
                    }
                }
                Role::Assistant => {
                    // Process content parts in order, interleaving reasoning
                    // items (from Think parts) and message items (from Text
                    // parts), mirroring the TS adapter's flush-on-think logic.
                    let mut pending_text = String::new();
                    for part in &message.content {
                        match part {
                            ContentPart::Think {
                                text: think_text,
                                credentials,
                            } => {
                                if !pending_text.is_empty() {
                                    items.push(responses_assistant_message(&pending_text));
                                    pending_text.clear();
                                }
                                // An encrypted payload is replayed on its own
                                // (it supersedes the summary text, which may
                                // legitimately be empty).
                                let carries_encrypted =
                                    credentials.as_ref().is_some_and(|credential| {
                                        credential.source_model == self.model
                                    });
                                if !think_text.is_empty() || carries_encrypted {
                                    items.push(responses_reasoning_item(
                                        think_text,
                                        credentials.as_ref(),
                                        &self.model,
                                    ));
                                }
                            }
                            ContentPart::Text { text } => {
                                pending_text.push_str(text);
                            }
                            _ => { /* not representable; skipped */ }
                        }
                    }
                    if !pending_text.is_empty() {
                        items.push(responses_assistant_message(&pending_text));
                    }
                    // Tool calls become function_call items.
                    for call in &message.tool_calls {
                        items.push(responses_function_call(call));
                    }
                }
                Role::Tool => {
                    let Some(tool_call_id) = &message.tool_call_id else {
                        continue;
                    };
                    items.push(responses_function_call_output(
                        tool_call_id,
                        tool_result_text_content(message),
                    ));
                    pending_tool_result_media.extend(tool_result_image_items(message));
                }
            }
        }
        flush_tool_result_media(&mut items, &mut pending_tool_result_media);
        items
    }
}

impl Llm for OpenAIResponsesLlm {
    fn provider_id(&self) -> Option<&str> {
        self.provider_id.as_deref()
    }

    fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn capability(&self) -> &ModelCapability {
        &self.capability
    }

    fn is_retryable_error(&self, error: &ProviderErrorInfo) -> bool {
        // Network/transport failures, throttles, and 5xx statuses are
        // transient; auth and quota exhaustion are not. The shared verdict
        // also recovers the HTTP status from the error text (transport
        // errors carry none).
        error.is_transient_provider_error()
    }

    fn chat(&self, params: LlmChatParams) -> EngineResult<LlmEventStream> {
        let request = self.build_request(&params)?;
        Ok(spawn_provider_chat(
            Arc::clone(&self.provider),
            request,
            self.model.clone(),
            params.cancel,
        ))
    }
}

// --- item constructors ----------------------------------------------------

/// `{ type: "message", role: "developer", content: [{ type: "input_text",
/// text }] }` — the Responses API shape for system/developer messages.
fn responses_developer_message(message: &Message) -> Value {
    json!({
        "type": "message",
        "role": "developer",
        "content": [{ "type": "input_text", "text": message.text_content() }],
    })
}

/// `{ type: "message", role: "user", content: [...] }` — user message with
/// `input_text`/`input_image` content blocks.
fn responses_user_message(message: &Message) -> Value {
    let parts = super::convert::inline_file_attachments(&message.content);
    if let [ContentPart::Text { text }] = parts.as_slice() {
        return json!({
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": text }],
        });
    }

    let mut blocks = Vec::new();
    for part in parts {
        match part {
            ContentPart::Text { text } => {
                if !text.is_empty() {
                    blocks.push(json!({ "type": "input_text", "text": text }));
                }
            }
            ContentPart::ImageUrl { image_url, detail } => {
                let d = detail
                    .clone()
                    .or_else(|| image_url.detail.clone())
                    .unwrap_or_else(|| "auto".to_string());
                blocks.push(json!({
                    "type": "input_image",
                    "detail": d,
                    "image_url": &image_url.url,
                }));
            }
            ContentPart::Think { .. }
            | ContentPart::AudioUrl { .. }
            | ContentPart::VideoUrl { .. }
            | ContentPart::File { .. } => { /* not representable; skipped */ }
        }
    }
    if blocks.is_empty() {
        blocks.push(json!({
            "type": "input_text",
            "text": "[content not representable in the OpenAI Responses API]",
        }));
    }
    json!({ "type": "message", "role": "user", "content": blocks })
}

/// `{ type: "message", role: "assistant", content: [{ type: "output_text",
/// text, annotations: [] }] }` — assistant text output.
fn responses_assistant_message(text: &str) -> Value {
    json!({
        "type": "message",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": text, "annotations": [] }],
    })
}

/// `{ type: "function_call", call_id, name, arguments }` — a tool call
/// issued by the assistant. `arguments` stays a raw JSON string.
fn responses_function_call(call: &ToolCall) -> Value {
    json!({
        "type": "function_call",
        "call_id": &call.id,
        "name": &call.function.name,
        "arguments": &call.function.arguments,
    })
}

/// `{ type: "function_call_output", call_id, output }` — a tool execution
/// result.
fn responses_function_call_output(call_id: &str, output: String) -> Value {
    json!({
        "type": "function_call_output",
        "call_id": call_id,
        "output": output,
    })
}

/// Image parts of a tool result, in the Responses API content-block shape —
/// the media that gets reattached as a follow-up user message item.
fn tool_result_image_items(message: &Message) -> Vec<Value> {
    message
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::ImageUrl { image_url, detail } => {
                let d = detail
                    .clone()
                    .or_else(|| image_url.detail.clone())
                    .unwrap_or_else(|| "auto".to_string());
                Some(json!({
                    "type": "input_image",
                    "detail": d,
                    "image_url": &image_url.url,
                }))
            }
            _ => None,
        })
        .collect()
}

/// Push the pending tool-result media as a follow-up user message item and
/// clear the pending list (mirrors the Chat Completions dialect's reattach
/// strategy; `function_call_output` items carry text only).
fn flush_tool_result_media(items: &mut Vec<Value>, pending: &mut Vec<Value>) {
    if pending.is_empty() {
        return;
    }
    let mut content = vec![json!({ "type": "input_text", "text": TOOL_RESULT_MEDIA_PROMPT })];
    content.append(pending);
    items.push(json!({ "type": "message", "role": "user", "content": content }));
}

/// `{ type: "reasoning", encrypted_content }` when the thinking block carries
/// an encrypted payload minted by this adapter's model, otherwise
/// `{ type: "reasoning", summary: [{ type: "summary_text", text }] }`.
///
/// The encrypted payload is a verbatim replay credential (thinking-replay
/// B.3) — it supersedes the summary text, which the API treats as advisory.
/// `model` is the serving model: a payload minted by another model cannot be
/// decrypted by it, so the item degrades to the summary shape.
fn responses_reasoning_item(
    text: &str,
    credentials: Option<&ThinkCredentials>,
    model: &str,
) -> Value {
    let usable = credentials.filter(|credential| credential.source_model == model);
    if credentials.is_some() && usable.is_none() {
        tracing::debug!(
            target: "mirri::llm",
            source_model = credentials
                .map(|credential| credential.source_model.as_str())
                .unwrap_or_default(),
            serving_model = model,
            "dropping reasoning credential minted by another model",
        );
    }
    match usable.map(|credential| &credential.kind) {
        Some(ThinkCredentialKind::EncryptedContent(encrypted)) => json!({
            "type": "reasoning",
            "encrypted_content": encrypted,
        }),
        _ => json!({
            "type": "reasoning",
            "summary": [{ "type": "summary_text", "text": text }],
        }),
    }
}

fn moonshot_responses_endpoint(base_url: &str) -> bool {
    let host = base_url
        .trim_end_matches('/')
        .split('/')
        .nth(2)
        .unwrap_or(base_url);
    host.contains("moonshot")
        || host.ends_with("kimi.com")
        || host.ends_with("kimi.ai")
        || host.ends_with("mirricode.com")
}

fn responses_flat_function_tool(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "name": &tool.name,
        "description": &tool.description,
        "parameters": &tool.parameters,
        "strict": false,
    })
}

/// Kimi/Moonshot Responses: deferred MCP tools ride a `namespace` entry;
/// active tools stay flat `function` rows. No `tool_search` (context §8.3).
fn convert_tools_to_kimi_responses(tools: &[ToolDefinition]) -> Vec<Value> {
    let (active, deferred): (Vec<&ToolDefinition>, Vec<&ToolDefinition>) =
        tools.iter().partition(|tool| !tool.deferred);
    let mut converted: Vec<Value> = active
        .iter()
        .map(|tool| responses_flat_function_tool(tool))
        .collect();
    if !deferred.is_empty() {
        let inner: Vec<Value> = deferred
            .iter()
            .map(|tool| responses_flat_function_tool(tool))
            .collect();
        converted.push(json!({
            "type": "namespace",
            "name": "mirri_mcp_deferred",
            "description": "Deferred MCP tools discoverable after select_tools loads them",
            "tools": inner,
        }));
    }
    converted
}

/// Append `additional_tools` input items after each `function_call_output`
/// that loaded tools (`Loaded: …`), mirroring Kimi chat's declaration anchor.
fn inject_kimi_additional_tools(input: &mut Vec<Value>, tools: &[ToolDefinition]) {
    let defined: Vec<Value> = tools.iter().map(responses_flat_function_tool).collect();
    let mut declared: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::with_capacity(input.len());
    for item in input.drain(..) {
        out.push(item.clone());
        let Some(output) = item.get("output").and_then(Value::as_str) else {
            continue;
        };
        let Some(loaded) = loaded_tool_names(output) else {
            continue;
        };
        let mut carried: Vec<Value> = Vec::new();
        for name in loaded {
            if declared.iter().any(|seen| seen == name) {
                continue;
            }
            let Some(definition) = defined
                .iter()
                .find(|entry| entry["name"].as_str() == Some(name))
            else {
                continue;
            };
            declared.push(name.to_string());
            carried.push(definition.clone());
        }
        if !carried.is_empty() {
            out.push(json!({
                "type": "additional_tools",
                "role": "developer",
                "tools": carried,
            }));
        }
    }
    *input = out;
}

fn loaded_tool_names(output: &str) -> Option<Vec<&str>> {
    let rest = output.trim().strip_prefix(LOAD_RESULT_PREFIX)?;
    let names: Vec<&str> = rest
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() { None } else { Some(names) }
}

/// Translate [`ToolDefinition`]s into OpenAI-hosted Responses `tools` entries.
///
/// Unloaded MCP rows stay in the array with `defer_loading: true` (not filtered
/// out). When any deferred row is present, appends hosted `{ "type": "tool_search" }`.
///
/// Unlike the Chat Completions format, function tools use a flat shape:
/// `{ type: "function", name, description, parameters, strict: false }` — no
/// nested `function.` wrapper.
fn convert_tools_to_responses(tools: &[ToolDefinition]) -> Vec<Value> {
    let has_deferred = tools.iter().any(|tool| tool.deferred);
    let mut converted: Vec<Value> = tools
        .iter()
        .map(|tool| {
            let mut entry = responses_flat_function_tool(tool);
            if tool.deferred {
                entry
                    .as_object_mut()
                    .expect("function tool entry is an object")
                    .insert("defer_loading".to_string(), json!(true));
            }
            entry
        })
        .collect();
    if has_deferred {
        converted.push(json!({ "type": "tool_search" }));
    }
    converted
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use mirri_core::llm::ProviderErrorInfo;
    use mirri_core::message::{
        ImageUrlData, ThinkCredentialKind, ThinkCredentials, ToolCallFunction,
    };
    use mirri_core::{CancelToken, LlmEvent};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::*};

    use super::*;

    fn chat_params_with(messages: Vec<Message>, tools: Vec<ToolDefinition>) -> LlmChatParams {
        LlmChatParams {
            messages,
            tools,
            cancel: CancelToken::new(),
            request_log_fields: None,
            cache_root_id: None,
            tool_choice: None,
        }
    }

    fn test_llm() -> OpenAIResponsesLlm {
        OpenAIResponsesLlm::new(
            "test-api-key",
            "https://api.openai.com/v1",
            "o3-test",
            "You are a test assistant.",
            None,
        )
    }

    #[test]
    fn should_build_responses_request_when_converting_messages_and_tools() {
        // Given a Responses-backed LLM and a full conversation including an
        // inline system message, a multi-part user message, a tool-using
        // assistant message with a think part, a tool result, and one
        // deferred and one active tool
        let llm = test_llm();
        let params = chat_params_with(
            vec![
                Message::system("Be brief."),
                Message::user("hello"),
                Message {
                    role: Role::User,
                    name: None,
                    content: vec![
                        ContentPart::Text {
                            text: "describe".to_string(),
                        },
                        ContentPart::ImageUrl {
                            image_url: ImageUrlData {
                                url: "https://example.com/cat.png".to_string(),
                                detail: Some("low".to_string()),
                                id: None,
                            },
                            detail: None,
                        },
                    ],
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    partial: false,
                },
                Message {
                    role: Role::Assistant,
                    name: None,
                    content: vec![
                        ContentPart::Think {
                            text: "Let me think.".to_string(),
                            credentials: None,
                        },
                        ContentPart::Text {
                            text: "Let me read it.".to_string(),
                        },
                    ],
                    tool_calls: vec![mirri_core::message::ToolCall {
                        id: "call_1".to_string(),
                        call_type: "function".to_string(),
                        function: ToolCallFunction {
                            name: "Read".to_string(),
                            arguments: r#"{"path":"/tmp"}"#.to_string(),
                        },
                    }],
                    tool_call_id: None,
                    partial: false,
                },
                Message::tool_result("call_1", "file contents"),
            ],
            vec![
                ToolDefinition {
                    name: "Read".to_string(),
                    description: "Read a file".to_string(),
                    parameters: json!({"type": "object"}),
                    deferred: false,
                },
                ToolDefinition {
                    name: "Secret".to_string(),
                    description: "Deferred tool".to_string(),
                    parameters: json!({}),
                    deferred: true,
                },
            ],
        );

        // When the Responses request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then the top-level fields carry the model, store=false, streaming,
        // and the system prompt as instructions
        assert_eq!(request["model"], "o3-test");
        assert_eq!(request["store"], false);
        assert_eq!(request["stream"], true);
        assert_eq!(request["instructions"], "You are a test assistant.");
        assert!(
            request.get("reasoning").is_none(),
            "no reasoning without effort"
        );

        // And the input array carries typed items in conversation order
        let input = request["input"].as_array().expect("input array");
        assert_eq!(
            input[0],
            json!({
                "type": "message",
                "role": "developer",
                "content": [{ "type": "input_text", "text": "Be brief." }]
            })
        );

        // And a single-text user message uses input_text
        assert_eq!(
            input[1],
            json!({
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "hello" }]
            })
        );

        // And a multi-part user message uses input_text + input_image
        let multi = &input[2];
        assert_eq!(multi["role"], "user");
        assert_eq!(multi["content"][0]["type"], "input_text");
        assert_eq!(multi["content"][1]["type"], "input_image");
        assert_eq!(
            multi["content"][1]["image_url"],
            "https://example.com/cat.png"
        );
        assert_eq!(multi["content"][1]["detail"], "low");

        // And the assistant message carries a reasoning item for the think
        // part, an output_text message, and a function_call item
        assert_eq!(
            input[3],
            json!({
                "type": "reasoning",
                "summary": [{ "type": "summary_text", "text": "Let me think." }]
            })
        );
        assert_eq!(
            input[4],
            json!({
                "type": "message",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": "Let me read it.",
                    "annotations": []
                }]
            })
        );
        assert_eq!(
            input[5],
            json!({
                "type": "function_call",
                "call_id": "call_1",
                "name": "Read",
                "arguments": r#"{"path":"/tmp"}"#
            })
        );

        // And the tool result is a function_call_output
        assert_eq!(
            input[6],
            json!({
                "type": "function_call_output",
                "call_id": "call_1",
                "output": "file contents"
            })
        );

        // And deferred tools are retained with defer_loading, plus tool_search
        let tools = request["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 3);
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["name"], "Read");
        assert_eq!(tools[0]["parameters"], json!({"type": "object"}));
        assert_eq!(tools[0]["strict"], false);
        assert_eq!(tools[1]["type"], "function");
        assert_eq!(tools[1]["name"], "Secret");
        assert_eq!(tools[1]["defer_loading"], json!(true));
        assert_eq!(tools[2], json!({ "type": "tool_search" }));
    }

    fn moonshot_test_llm() -> OpenAIResponsesLlm {
        OpenAIResponsesLlm::new(
            "test-api-key",
            "https://api.moonshot.ai/v1",
            "kimi-k3.1-pro",
            "You are Kimi.",
            None,
        )
    }

    #[test]
    fn should_use_kimi_responses_tool_dialect_for_mirricode_coding_proxy_base_url() {
        let llm = OpenAIResponsesLlm::new(
            "test-api-key",
            "https://api.mirricode.com/coding/v1",
            "kimi-for-coding",
            "sys",
            None,
        );
        let params = chat_params_with(
            vec![Message::user("hi")],
            vec![ToolDefinition {
                name: "Deferred".to_string(),
                description: "deferred".to_string(),
                parameters: json!({}),
                deferred: true,
            }],
        );
        let request = llm.build_request(&params).expect("request builds");
        let tools = request["tools"].as_array().expect("tools array");
        assert_eq!(tools[0]["type"], "namespace");
        assert!(
            !tools.iter().any(|tool| tool["type"] == "tool_search"),
            "Mirri Code proxy on Responses uses Kimi dialect, not OpenAI tool_search"
        );
    }

    #[test]
    fn should_use_namespace_tools_without_tool_search_on_moonshot_responses() {
        let llm = moonshot_test_llm();
        let params = chat_params_with(
            vec![Message::user("hi")],
            vec![
                ToolDefinition {
                    name: "Echo".to_string(),
                    description: "echo".to_string(),
                    parameters: json!({}),
                    deferred: false,
                },
                ToolDefinition {
                    name: "Deferred".to_string(),
                    description: "deferred".to_string(),
                    parameters: json!({}),
                    deferred: true,
                },
            ],
        );
        let request = llm.build_request(&params).expect("request builds");
        let tools = request["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["name"], "Echo");
        assert_eq!(tools[1]["type"], "namespace");
        assert_eq!(tools[1]["name"], "mirri_mcp_deferred");
        assert!(
            tools[1]["tools"].as_array().unwrap().len() == 1,
            "deferred tool nests under namespace"
        );
        assert!(
            !tools.iter().any(|tool| tool["type"] == "tool_search"),
            "Kimi Responses does not use tool_search"
        );
    }

    #[test]
    fn should_inject_additional_tools_after_loaded_tool_results_on_moonshot() {
        let llm = moonshot_test_llm();
        let params = chat_params_with(
            vec![
                Message::user("load"),
                Message::tool_result("call_1", "Loaded: mcp__jira__lookup"),
            ],
            vec![ToolDefinition {
                name: "mcp__jira__lookup".to_string(),
                description: "lookup".to_string(),
                parameters: json!({"type": "object"}),
                deferred: true,
            }],
        );
        let request = llm.build_request(&params).expect("request builds");
        let input = request["input"].as_array().expect("input array");
        assert_eq!(input.len(), 3);
        assert_eq!(input[2]["type"], "additional_tools");
        assert_eq!(input[2]["role"], "developer");
        assert_eq!(input[2]["tools"][0]["name"], "mcp__jira__lookup");
    }

    #[test]
    fn should_omit_tool_search_when_no_deferred_tools_are_present() {
        let llm = test_llm();
        let params = chat_params_with(
            vec![Message::user("hi")],
            vec![ToolDefinition {
                name: "Read".to_string(),
                description: "Read".to_string(),
                parameters: json!({}),
                deferred: false,
            }],
        );
        let request = llm.build_request(&params).expect("request builds");
        let tools = request["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "Read");
    }

    // --- thinking-replay: encrypted_content backfill (B.3) ----

    /// A thinking part whose credential came from `source_model`.
    fn think_with_credential(
        text: &str,
        source_model: &str,
        kind: ThinkCredentialKind,
    ) -> ContentPart {
        ContentPart::Think {
            text: text.to_string(),
            credentials: Some(ThinkCredentials {
                source_model: source_model.to_string(),
                kind,
            }),
        }
    }

    fn text_part(text: &str) -> ContentPart {
        ContentPart::Text {
            text: text.to_string(),
        }
    }

    /// The non-message input items (reasoning / function_call / …) of a built
    /// request, in order.
    fn typed_items(request: &Value) -> Vec<Value> {
        request["input"]
            .as_array()
            .expect("input array")
            .iter()
            .filter(|item| item["type"] != "message")
            .cloned()
            .collect()
    }

    #[test]
    fn should_prefer_encrypted_content_over_summary_when_history_think_block_has_credentials() {
        // Given an assistant turn whose reasoning was produced by the very
        // model this adapter serves, with its encrypted payload attached
        let llm = test_llm();
        let params = chat_params_with(
            vec![
                Message::user("why?"),
                Message {
                    role: Role::Assistant,
                    name: None,
                    content: vec![
                        think_with_credential(
                            "t",
                            llm.model_name(),
                            ThinkCredentialKind::EncryptedContent("enc-1".into()),
                        ),
                        text_part("answer"),
                    ],
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    partial: false,
                },
            ],
            vec![],
        );

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then the reasoning item carries the encrypted payload alone — the
        // summary text shape is not emitted alongside it
        assert_eq!(
            typed_items(&request),
            vec![json!({ "type": "reasoning", "encrypted_content": "enc-1" })]
        );
        assert!(typed_items(&request)[0].get("summary").is_none());
    }

    #[test]
    fn should_keep_the_summary_shape_when_credentials_come_from_another_model() {
        // Given a reasoning block whose encrypted payload was minted by a
        // different model — the serving model cannot decrypt it
        let llm = test_llm();
        let params = chat_params_with(
            vec![
                Message::user("why?"),
                Message {
                    role: Role::Assistant,
                    name: None,
                    content: vec![
                        think_with_credential(
                            "thinking text",
                            "other-model",
                            ThinkCredentialKind::EncryptedContent("enc-foreign".into()),
                        ),
                        text_part("answer"),
                    ],
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    partial: false,
                },
            ],
            vec![],
        );

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then the reasoning item degrades to the summary shape, with no
        // foreign encrypted payload leaking onto the wire
        assert_eq!(
            typed_items(&request),
            vec![json!({
                "type": "reasoning",
                "summary": [{ "type": "summary_text", "text": "thinking text" }]
            })]
        );
    }

    #[test]
    fn should_replay_summary_reasoning_before_function_call_when_think_text_is_plain_summary() {
        let llm = test_llm();
        let params = chat_params_with(
            vec![
                Message::user("read /tmp"),
                Message {
                    role: Role::Assistant,
                    name: None,
                    content: vec![
                        ContentPart::Think {
                            text: "I should read it.".to_string(),
                            credentials: None,
                        },
                        text_part("Reading."),
                    ],
                    tool_calls: vec![mirri_core::message::ToolCall {
                        id: "call_read".to_string(),
                        call_type: "function".to_string(),
                        function: ToolCallFunction {
                            name: "Read".to_string(),
                            arguments: r#"{"path":"/tmp"}"#.to_string(),
                        },
                    }],
                    tool_call_id: None,
                    partial: false,
                },
                Message::tool_result("call_read", "ok"),
            ],
            vec![],
        );

        let request = llm.build_request(&params).expect("request builds");
        let items = typed_items(&request);
        assert_eq!(
            items,
            vec![
                json!({
                    "type": "reasoning",
                    "summary": [{ "type": "summary_text", "text": "I should read it." }]
                }),
                json!({
                    "type": "function_call",
                    "call_id": "call_read",
                    "name": "Read",
                    "arguments": r#"{"path":"/tmp"}"#
                }),
                json!({
                    "type": "function_call_output",
                    "call_id": "call_read",
                    "output": "ok"
                }),
            ]
        );
    }

    #[test]
    fn should_replay_reasoning_then_function_call_when_history_assistant_turn_has_tool_calls() {
        // Given a completed tool loop: the assistant reasoned (encrypted),
        // answered, and called a tool; the next turn carries the result
        let llm = test_llm();
        let params = chat_params_with(
            vec![
                Message::user("read /tmp"),
                Message {
                    role: Role::Assistant,
                    name: None,
                    content: vec![
                        think_with_credential(
                            "I should read it",
                            llm.model_name(),
                            ThinkCredentialKind::EncryptedContent("enc-2".into()),
                        ),
                        text_part("Reading."),
                    ],
                    tool_calls: vec![mirri_core::message::ToolCall {
                        id: "call_2".to_string(),
                        call_type: "function".to_string(),
                        function: ToolCallFunction {
                            name: "Read".to_string(),
                            arguments: r#"{"path":"/tmp"}"#.to_string(),
                        },
                    }],
                    tool_call_id: None,
                    partial: false,
                },
                Message::tool_result("call_2", "file contents"),
            ],
            vec![],
        );

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then the reasoning item (encrypted) sits immediately before the
        // function_call item, and the tool result follows — the tool loop
        // replays in its original order
        let items = typed_items(&request);
        assert_eq!(
            items,
            vec![
                json!({ "type": "reasoning", "encrypted_content": "enc-2" }),
                json!({
                    "type": "function_call",
                    "call_id": "call_2",
                    "name": "Read",
                    "arguments": r#"{"path":"/tmp"}"#
                }),
                json!({
                    "type": "function_call_output",
                    "call_id": "call_2",
                    "output": "file contents"
                }),
            ]
        );
    }

    #[test]
    fn should_set_reasoning_field_when_thinking_effort_is_high() {
        // Given a Responses-backed LLM with High reasoning effort
        let llm = OpenAIResponsesLlm::new(
            "test-api-key",
            "https://api.openai.com/v1",
            "o3-test",
            "",
            Some(ThinkingEffort::High),
        );

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")], vec![]))
            .expect("request builds");

        // Then the reasoning field carries the effort and summary=auto
        assert_eq!(
            request["reasoning"],
            json!({ "effort": "high", "summary": "auto" })
        );
        assert_eq!(request["include"], json!(["reasoning.encrypted_content"]));
    }

    #[test]
    fn should_send_model_declared_efforts_verbatim_in_the_reasoning_object() {
        // Given a Responses-backed LLM with a model-declared custom effort
        // (e.g. "max" — a level the canonical enum does not spell)
        let llm = OpenAIResponsesLlm::new(
            "test-api-key",
            "https://api.openai.com/v1",
            "o3-test",
            "",
            Some(ThinkingEffort::Custom("max".to_string())),
        );

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")], vec![]))
            .expect("request builds");

        // Then the effort rides reasoning.effort verbatim
        assert_eq!(request["reasoning"]["effort"], serde_json::json!("max"));
    }

    #[test]
    fn should_omit_reasoning_field_when_thinking_effort_is_none() {
        // Given a Responses-backed LLM with an explicit None effort
        let llm = OpenAIResponsesLlm::new(
            "test-api-key",
            "https://api.openai.com/v1",
            "o3-test",
            "",
            Some(ThinkingEffort::None),
        );

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")], vec![]))
            .expect("request builds");

        // Then no reasoning or include fields are sent
        assert!(request.get("reasoning").is_none());
        assert!(request.get("include").is_none());
    }

    #[test]
    fn should_drop_partial_messages_when_converting_input() {
        // Given a Responses-backed LLM and a conversation with a partial
        // assistant message
        let llm = test_llm();
        let params = chat_params_with(
            vec![
                Message::user("hi"),
                Message {
                    role: Role::Assistant,
                    name: None,
                    content: vec![ContentPart::Text {
                        text: "partial".to_string(),
                    }],
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    partial: true,
                },
            ],
            vec![],
        );

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then only the non-partial user message appears in the input array
        let input = request["input"].as_array().expect("input array");
        assert_eq!(input.len(), 1);
        assert_eq!(input[0]["role"], "user");
    }

    #[test]
    fn should_reattach_tool_result_images_when_converting_tool_messages() {
        // Given a conversation whose tool result carries text and an image part
        let llm = test_llm();
        let params = chat_params_with(
            vec![
                Message::user("describe the image"),
                Message {
                    role: Role::Tool,
                    name: None,
                    content: vec![
                        ContentPart::Text {
                            text: "<image path=\"/tmp/cat.png\">".to_string(),
                        },
                        ContentPart::ImageUrl {
                            image_url: ImageUrlData {
                                url: "data:image/png;base64,iVBORw0KGgo=".to_string(),
                                detail: None,
                                id: None,
                            },
                            detail: None,
                        },
                        ContentPart::Text {
                            text: "</image>".to_string(),
                        },
                    ],
                    tool_calls: Vec::new(),
                    tool_call_id: Some("call_1".to_string()),
                    partial: false,
                },
                Message::user("thanks"),
            ],
            vec![],
        );

        // When the Responses request is built
        let request = llm.build_request(&params).expect("request builds");
        let items = request["input"].as_array().expect("input array");
        assert_eq!(
            items.len(),
            4,
            "user, function_call_output, reattach, thanks"
        );

        // Then the leading user message is unchanged
        assert_eq!(
            items[0],
            json!({
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "describe the image" }],
            })
        );

        // And the function_call_output item keeps only its text content
        assert_eq!(
            items[1],
            json!({
                "type": "function_call_output",
                "call_id": "call_1",
                "output": "<image path=\"/tmp/cat.png\">\n</image>",
            })
        );

        // And the image is reattached as a follow-up user message item
        assert_eq!(
            items[2],
            json!({
                "type": "message",
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "Attached media from tool result:" },
                    {
                        "type": "input_image",
                        "detail": "auto",
                        "image_url": "data:image/png;base64,iVBORw0KGgo="
                    },
                ],
            })
        );

        // And the following user message stays in place after the reattach
        assert_eq!(
            items[3],
            json!({
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "thanks" }],
            })
        );
    }

    #[tokio::test]
    async fn should_stream_text_and_trailing_usage_when_responses_api_returns_sse() {
        // Given a mock OpenAI Responses endpoint streaming text deltas,
        // a completed event, and usage
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\n\
                         data: {\"type\":\"response.output_text.delta\",\"delta\":\" world\"}\n\n\
                         data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":7,\"input_tokens_details\":{\"cached_tokens\":2}}}}\n\n",
                    ),
            )
            .mount(&server)
            .await;

        // And a Responses-backed LLM pointed at the mock
        let llm = OpenAIResponsesLlm::new(
            "test-api-key",
            format!("{}/v1", server.uri()),
            "o3-test",
            "",
            None,
        );

        // When the chat stream is consumed to EOF
        let mut stream = llm
            .chat(chat_params_with(vec![Message::user("hi")], vec![]))
            .expect("chat starts");
        let events = drain(&mut stream).await;

        // Then deltas are forwarded, the accumulated text is flushed as a
        // block-level part, the Done carries the mapped stop reason, and the
        // usage from the completed event is forwarded
        let tags: Vec<String> = events.iter().map(event_tag).collect();
        assert_eq!(
            tags,
            [
                "text_delta:Hello",
                "text_delta: world",
                "text_part:Hello world",
                "done:completed",
                "usage:10:7:2:0",
            ]
        );
    }

    #[tokio::test]
    async fn should_emit_tool_call_parts_and_tool_call_when_responses_streams_tool_use() {
        // Given a mock OpenAI Responses endpoint streaming a tool call
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(
                        "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"id\":\"item_1\",\"call_id\":\"call_1\",\"name\":\"Read\",\"arguments\":\"\"}}\n\n\
                         data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"item_1\",\"delta\":\"{\\\"path\\\":\\\"\"}\n\n\
                         data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"item_1\",\"delta\":\"/tmp\\\"}\"}\n\n\
                         data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"function_call\",\"id\":\"item_1\",\"call_id\":\"call_1\",\"name\":\"Read\",\"arguments\":\"{\\\"path\\\":\\\"/tmp\\\"}\"}],\"usage\":null}}\n\n",
                    ),
            )
            .mount(&server)
            .await;

        // And a Responses-backed LLM pointed at the mock
        let llm = OpenAIResponsesLlm::new(
            "test-api-key",
            format!("{}/v1", server.uri()),
            "o3-test",
            "",
            None,
        );

        // When the chat stream is consumed to EOF
        let mut stream = llm
            .chat(chat_params_with(vec![Message::user("read /tmp")], vec![]))
            .expect("chat starts");
        let events = drain(&mut stream).await;

        // Then argument fragments are surfaced as ToolCallPart events and the
        // assembled call precedes the Done with the completed stop reason
        let tags: Vec<String> = events.iter().map(event_tag).collect();
        assert!(tags[..2].contains(&"tool_call_part:0:{\"path\":\"".to_string()));
        assert!(tags[..2].contains(&"tool_call_part:0:/tmp\"}".to_string()));
        assert!(matches!(
            &events[2],
            LlmEvent::ToolCall {
                tool,
                args,
                call_id,
            } if tool == "Read" && args["path"] == "/tmp" && call_id == "call_1"
        ));
        assert_eq!(tags[3], "done:completed");
    }

    #[tokio::test]
    async fn should_emit_error_event_when_responses_provider_returns_error_status() {
        // Given a mock OpenAI Responses endpoint answering 401
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_string(r#"{"error":{"message":"Invalid API key"}}"#),
            )
            .mount(&server)
            .await;

        // And a Responses-backed LLM pointed at the mock
        let llm = OpenAIResponsesLlm::new(
            "bad-key",
            format!("{}/v1", server.uri()),
            "o3-test",
            "",
            None,
        );

        // When the chat stream is consumed to EOF
        let mut stream = llm
            .chat(chat_params_with(vec![Message::user("hi")], vec![]))
            .expect("chat starts");
        let events = drain(&mut stream).await;

        // Then exactly one error event carrying the status is emitted
        assert!(matches!(&events[..], [LlmEvent::Error { message }] if message.contains("401")));
    }

    // --- helpers ----------------------------------------------------------

    /// Drain the stream to EOF, returning all events in order.
    async fn drain(stream: &mut LlmEventStream) -> Vec<LlmEvent> {
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event);
        }
        events
    }

    /// Render an event into a compact, comparable tag.
    fn event_tag(event: &LlmEvent) -> String {
        match event {
            LlmEvent::TextDelta { text } => format!("text_delta:{text}"),
            LlmEvent::ThinkDelta { text } => format!("think_delta:{text}"),
            LlmEvent::ToolCallPart {
                index,
                arguments_part,
                ..
            } => format!("tool_call_part:{index}:{arguments_part}"),
            LlmEvent::ToolCall {
                tool,
                args,
                call_id,
            } => format!("tool_call:{tool}:{args}:{call_id}"),
            LlmEvent::TextPart { text } => format!("text_part:{text}"),
            LlmEvent::ThinkPart { text } => format!("think_part:{text}"),
            LlmEvent::ThinkCredential { credentials } => format!(
                "think_credential:{}:{:?}",
                credentials.source_model, credentials.kind
            ),
            LlmEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
            } => format!(
                "usage:{input_tokens}:{output_tokens}:{cache_read_tokens}:{cache_creation_tokens}"
            ),
            LlmEvent::Done { stop_reason } => format!("done:{stop_reason}"),
            LlmEvent::Error { message } => format!("error:{message}"),
        }
    }

    #[test]
    fn should_classify_network_and_stream_errors_as_retryable_when_no_status_is_present() {
        let llm = OpenAIResponsesLlm::new("k", "https://example.test", "gpt-x", "sys", None);
        for message in [
            "error sending request: error trying to connect: tcp connect error: Connection refused",
            "error reading SSE stream: error reading a body from connection: connection reset by peer",
            "operation timed out",
        ] {
            assert!(
                llm.is_retryable_error(&ProviderErrorInfo::from_message(message)),
                "'{message}' must be retryable"
            );
        }
    }

    #[test]
    fn should_classify_server_errors_and_throttles_as_retryable_from_text() {
        let llm = OpenAIResponsesLlm::new("k", "https://example.test", "gpt-x", "sys", None);
        assert!(llm.is_retryable_error(&ProviderErrorInfo::from_message(
            "OpenAI Responses API error 503 Service Unavailable: x"
        )));
        assert!(llm.is_retryable_error(&ProviderErrorInfo::from_message(
            "429 Too Many Requests: slow down"
        )));
    }

    #[test]
    fn should_report_dynamically_loaded_tools_when_catalog_declares_it() {
        // Given a Responses adapter on its constructed-default capability
        // and a catalog-resolved capability declaring the native deferred
        // tool tier
        let llm = OpenAIResponsesLlm::new("k", "https://example.test", "gpt-x", "sys", None);
        assert!(
            !llm.capability().dynamically_loaded_tools,
            "intrinsic capability stays false without catalog input"
        );

        // When the resolved capability is merged in
        let llm = llm.with_media_capability(ModelCapability {
            dynamically_loaded_tools: true,
            ..Default::default()
        });

        // Then the merge carries the native disclosure tier through, while
        // the modality flags stay untouched by this flag alone
        assert!(llm.capability().dynamically_loaded_tools);
        assert!(!llm.capability().image_in);
        assert!(!llm.capability().video_in);
        assert!(!llm.capability().audio_in);
    }
}
