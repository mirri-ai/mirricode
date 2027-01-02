//! [`KimiLlm`] — a [`Llm`] adapter over the Kimi (Moonshot)
//! API, an OpenAI Chat Completions wire dialect.
//!
//! Kimi speaks the OpenAI wire format except for the thinking intent: instead
//! of OpenAI's `reasoning_effort` string, Kimi expects a top-level `thinking`
//! object (`{ "type": "disabled" }` / `{ "type": "enabled", "effort": ... }`).
//! This adapter therefore delegates all shared OpenAI wire translation
//! (messages, tools, streaming fields) to an inner [`OpenAILlm`] constructed
//! with no thinking effort, and overlays the Kimi thinking dialect on the
//! request; the HTTP transport (`mirri_kosong::OpenAILegacyProvider`) is
//! shared as-is.
//!
//! Mirrors the TypeScript registration in
//! `packages/agent-core-v2/src/kosong/provider/providers/kimi/kimi.contrib.ts`
//! (`(kimi, openai)` over the OpenAI base protocol), scoped to what the rust
//! engine expresses today: the thinking dialect, video input, and the
//! endpoint defaults (`MIRRI_API_KEY` / `MIRRI_BASE_URL`, default
//! `https://api.mirricode.com/coding/v1`, joined with `/chat/completions`).
//! Video file input follows the TS `kimi-files.ts` semantics: the caller
//! uploads through [`KimiFiles`](super::kimi_files::KimiFiles) (the Kimi
//! files API, `POST /v1/files` with `purpose=video`) and places the returned
//! `ms://<id>` reference in the message; this adapter emits it as the
//! nested `video_url` content block the Kimi endpoint expects. Vendor
//! specific behaviors with no rust engine counterpart yet
//! (`max_completion_tokens` ceiling takeover, `$`-prefixed builtin tools,
//! prompt cache keys) are deliberately absent; the quota-exhausted 429
//! classification is NOT a gap — it landed in the shared provider-error
//! layer (`mirri-core/src/llm.rs`, P8b-1).

use std::sync::Arc;

use mirri_core::error::EngineResult;
use mirri_core::llm::{
    ChatInjectionStyle, Llm, LlmChatParams, LlmEventStream, ModelCapability, ProviderErrorInfo,
};
use mirri_core::profile::ThinkingEffort;
use mirri_core::tool::ToolDefinition;
use serde_json::{Value, json};

use super::convert::spawn_provider_chat;
use super::openai::OpenAILlm;

/// An [`Llm`] speaking the Kimi (Moonshot) wire dialect over the OpenAI
/// Chat Completions transport.
pub struct KimiLlm {
    /// The OpenAI-dialect conversion and transport engine this adapter
    /// delegates to. Constructed with no thinking effort — the Kimi
    /// dialect owns the thinking field.
    base: OpenAILlm,
    /// Thinking-intent configuration; `None` omits the `thinking` object.
    thinking_effort: Option<ThinkingEffort>,
}

impl KimiLlm {
    /// Construct an adapter for the given API key, base URL (no trailing
    /// slash, carrying the version segment e.g. `/v1`; `/chat/completions`
    /// is joined onto it), model, and system prompt.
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
        Self {
            // Kimi accepts `video_url` content blocks (the `ms://` files-API
            // references — T7, F-P8-3), so the OpenAI base conversion emits
            // them instead of skipping the parts; and its endpoint accepts
            // preserved thinking, so an assistant turn's think text replays
            // as `reasoning_content` (thinking-replay B.4).
            base: OpenAILlm::with_headers(api_key, base_url, model, system_prompt, None, headers)
                .with_video_url_parts()
                .with_reasoning_content_on_assistant(),
            thinking_effort,
        }
    }

    /// Merge catalog-resolved media capabilities into the intrinsic set
    /// (multimodal spec US3.1: catalog resolution merges into the intrinsic
    /// set (OR); unresolved capabilities default to unsupported, ADR-003
    /// revision). Delegates to the inner OpenAI base, which owns the
    /// capability view this adapter reports — including its deliberate
    /// non-merge of `dynamically_loaded_tools` (Kimi's disclosure anchor is
    /// the trailing system message, not a native deferred-tool tier).
    pub fn with_media_capability(self, resolved: ModelCapability) -> Self {
        Self {
            base: self.base.with_media_capability(resolved),
            thinking_effort: self.thinking_effort,
        }
    }

    /// Set the originating config provider id — the attribution key the
    /// surfaced auth failure carries (O-5, ADR-009). Delegates to the
    /// inner OpenAI base, which owns the attribution this adapter reports.
    pub fn with_provider_id(self, provider_id: impl Into<String>) -> Self {
        Self {
            base: self.base.with_provider_id(provider_id),
            thinking_effort: self.thinking_effort,
        }
    }

    /// Build the Kimi Chat Completions request body for `params`: the shared
    /// OpenAI base request, the exchange-anchored tool declarations, and the
    /// Kimi `thinking` object.
    fn build_request(&self, params: &LlmChatParams) -> EngineResult<Value> {
        let mut request = self.base.build_base_request(params)?;
        declare_loaded_tools(&mut request, &params.tools);
        match &self.thinking_effort {
            Some(ThinkingEffort::None) => {
                insert_thinking(&mut request, json!({ "type": "disabled" }));
            }
            Some(ThinkingEffort::Low) => {
                insert_thinking(&mut request, json!({ "type": "enabled", "effort": "low" }));
            }
            Some(ThinkingEffort::Medium) => {
                insert_thinking(
                    &mut request,
                    json!({ "type": "enabled", "effort": "medium" }),
                );
            }
            Some(ThinkingEffort::High) => {
                insert_thinking(&mut request, json!({ "type": "enabled", "effort": "high" }));
            }
            Some(ThinkingEffort::Custom(effort)) => {
                // Model-declared efforts ride the Kimi thinking object verbatim —
                // the same enabled+effort shape the canonical levels use.
                insert_thinking(&mut request, json!({ "type": "enabled", "effort": effort }));
            }
            None => {}
        }
        Ok(request)
    }
}

/// Insert the Kimi `thinking` object as a top-level request field.
fn insert_thinking(request: &mut Value, thinking: Value) {
    if let Value::Object(map) = request {
        map.insert("thinking".to_string(), thinking);
    }
}

/// The first line of a `select_tools` result that loaded anything — the
/// cross-crate contract `select_tools` writes (`Loaded: a, b`), pinned in
/// `mirri-core` as [`SELECT_TOOLS_LOAD_PREFIX`](mirri_core::tools::select_tools::LOAD_RESULT_PREFIX).
use mirri_core::tools::select_tools::LOAD_RESULT_PREFIX as SELECT_TOOLS_LOAD_PREFIX;

// The declaration scanner keys on the producer's own constant: one spelling,
// two crates, no drift (ADR-10 R3).
const LOAD_RESULT_PREFIX: &str = SELECT_TOOLS_LOAD_PREFIX;

/// Move every loaded tool's definition to where Kimi's cache keys it
/// (ADR-10-R3).
///
/// Kimi serves a tool's definition from a mid-history `system` message whose
/// `tools` field carries it, anchored right after the exchange that loaded
/// it; the server does not remember declarations across requests, so the
/// declaration must be re-sent with every request. The request therefore
/// becomes: the OpenAI base messages unchanged, plus one declaration after
/// each load exchange, plus a top-level `tools` array with the declared names
/// removed (a name may appear in one place only).
///
/// The synthesis is a pure function of (history, `tools`): the same inputs
/// always produce byte-identical output, because the prefix it extends is the
/// prompt cache's key. It is therefore an INSERTION only — the base messages
/// are never rewritten.
///
/// Boundaries the shape handles by construction:
/// - a name the registry no longer holds (server gone, session restarted) has
///   no definition to declare, so it is skipped in both places — no ghost;
/// - a repeat load of a declared name is announced once (the first
///   declaration), never twice — this matters after a compaction keeps the
///   exchange while the registry forgets the load;
/// - a `select_tools` exchange whose result carries no `Loaded:` line (only
///   `Already available:` / `Unknown tool:`) declares nothing.
fn declare_loaded_tools(request: &mut Value, tools: &[ToolDefinition]) {
    let Value::Object(request) = request else {
        return;
    };
    let Some(Value::Array(base_messages)) = request.get("messages") else {
        return;
    };
    // The definitions a declaration can carry, in `tools` order.
    //
    // Built from `tools` directly, NOT from the serialized table:
    // `convert_tools_to_openai` skips deferred tools (the fallback tier's
    // top-level rule), but a declaration exists exactly for a tool that is
    // deferred in the engine and loaded in the conversation — it must be
    // serialized here regardless of the flag.
    let definitions: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": &tool.name,
                    "description": &tool.description,
                    "parameters": &tool.parameters,
                },
            })
        })
        .collect();
    let defined = |name: &str| {
        definitions
            .iter()
            .find(|definition| definition["function"]["name"] == name)
            .cloned()
    };

    let mut declared: Vec<String> = Vec::new();
    let mut messages: Vec<Value> = Vec::with_capacity(base_messages.len());
    for message in base_messages {
        messages.push(message.clone());
        let Some(loaded) = loaded_names(message) else {
            continue;
        };
        let mut carried: Vec<Value> = Vec::new();
        for name in loaded {
            if declared.iter().any(|seen| seen == name) {
                continue;
            }
            let Some(definition) = defined(name) else {
                continue;
            };
            declared.push(name.to_string());
            carried.push(definition);
        }
        if carried.is_empty() {
            continue;
        }
        // A tools-only envelope: `role: "system"` plus a sibling `tools`
        // field, and deliberately NO `content` key — the declaration carries
        // definitions, not words.
        messages.push(json!({ "role": "system", "tools": carried }));
    }

    if declared.is_empty() {
        return;
    }
    request.insert("messages".to_string(), Value::Array(messages));
    if let Some(Value::Array(top_level)) = request.get_mut("tools") {
        top_level.retain(|tool| {
            let name = tool["function"]["name"].as_str().unwrap_or_default();
            !declared.iter().any(|declared| declared == name)
        });
    }
}

/// The tool names a wire message loaded, when it is a `select_tools` result.
///
/// The wire shape is `{"role": "tool", "content": "Loaded: a, b"}`: the load
/// line is the FIRST line of a possibly multi-line result, so only that line
/// is parsed. A result that is not a load returns `None`.
fn loaded_names(message: &Value) -> Option<Vec<&str>> {
    if message["role"] != "tool" {
        return None;
    }
    let first_line = message["content"].as_str()?.lines().next()?;
    let names = first_line.strip_prefix(LOAD_RESULT_PREFIX)?;
    Some(
        names
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect(),
    )
}

impl Llm for KimiLlm {
    fn provider_id(&self) -> Option<&str> {
        self.base.provider_id()
    }

    fn system_prompt(&self) -> &str {
        self.base.system_prompt()
    }

    fn model_name(&self) -> &str {
        self.base.model_name()
    }

    fn capability(&self) -> &ModelCapability {
        self.base.capability()
    }

    /// Kimi's transport accepts loaded tool definitions on a mid-history
    /// `system` message anchored after the load exchange (ADR-10 §7). This is
    /// the one method that does NOT delegate: the wrapped OpenAI base serves
    /// DeepSeek/GLM too and therefore reports the append-only fallback, so the
    /// vendor-specific wrapper is the only place that can declare the anchor.
    fn chat_injection_style(&self) -> ChatInjectionStyle {
        ChatInjectionStyle::TrailingSystem
    }

    fn is_retryable_error(&self, error: &ProviderErrorInfo) -> bool {
        self.base.is_retryable_error(error)
    }

    fn chat(&self, params: LlmChatParams) -> EngineResult<LlmEventStream> {
        let request = self.build_request(&params)?;
        Ok(spawn_provider_chat(
            Arc::clone(self.base.provider()),
            request,
            self.base.model_name().to_string(),
            params.cancel,
        ))
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use mirri_core::llm::ChatInjectionStyle;
    use mirri_core::message::{ContentPart, Message};
    use mirri_core::{CancelToken, LlmEvent};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::*};

    use super::super::kimi_files::{KimiFiles, VideoUploadInput};
    use super::*;

    fn chat_params_with(messages: Vec<Message>) -> LlmChatParams {
        LlmChatParams {
            messages,
            tools: Vec::new(),
            cancel: CancelToken::new(),
            request_log_fields: None,
            cache_root_id: None,
            tool_choice: None,
        }
    }

    fn kimi_llm(thinking_effort: Option<ThinkingEffort>) -> KimiLlm {
        KimiLlm::new(
            "test-api-key",
            "https://api.mirricode.com/coding/v1",
            "kimi-k2-test",
            "You are a test assistant.",
            thinking_effort,
        )
    }

    #[test]
    fn should_report_trailing_system_injection_when_the_kimi_adapter_is_built() {
        // Given a Kimi adapter over any thinking configuration
        let llm = kimi_llm(None);

        // When the adapter self-reports how loaded tool definitions ride its
        // chat requests
        let style = llm.chat_injection_style();

        // Then it is the Kimi trailing-system anchor — the adapter declares it
        // itself, since the shared OpenAI base it wraps cannot tell Kimi from
        // DeepSeek/GLM
        assert_eq!(style, ChatInjectionStyle::TrailingSystem);
    }

    #[test]
    fn should_encode_enabled_thinking_with_effort_when_thinking_effort_is_set() {
        // Given a Kimi adapter with High thinking effort
        let llm = kimi_llm(Some(ThinkingEffort::High));

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")]))
            .expect("request builds");

        // Then the thinking intent travels as the Kimi top-level object
        assert_eq!(
            request["thinking"],
            json!({ "type": "enabled", "effort": "high" })
        );
        // And OpenAI's reasoning_effort is never emitted
        assert!(
            request.get("reasoning_effort").is_none(),
            "kimi must not send reasoning_effort"
        );
    }

    #[test]
    fn should_inject_cache_root_id_as_prompt_cache_key_when_params_carry_cache_root() {
        // Given a Kimi adapter (OpenAI dialect) and params whose cache root
        // id (the fork-chain prompt-cache lineage) is set
        let llm = kimi_llm(None);
        let mut params = chat_params_with(vec![Message::user("hi")]);
        params.cache_root_id = Some("session-root".to_string());

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then the cache root rides the TOP-LEVEL prompt_cache_key — the
        // same wire the shared OpenAI base emits (TS kosong flattens
        // generationKwargs into the body)
        assert_eq!(
            request["prompt_cache_key"],
            serde_json::json!("session-root"),
            "the cache root id must ride the top-level prompt_cache_key, got: {request}"
        );
    }

    #[test]
    fn should_send_model_declared_efforts_verbatim_in_the_thinking_object() {
        // Given a Kimi adapter with a model-declared custom effort
        // (e.g. "max" — a level the canonical enum does not spell)
        let llm = kimi_llm(Some(ThinkingEffort::Custom("max".to_string())));

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")]))
            .expect("request builds");

        // Then the effort rides the Kimi thinking object verbatim
        assert_eq!(
            request["thinking"],
            serde_json::json!({ "type": "enabled", "effort": "max" })
        );
        assert!(
            request.get("reasoning_effort").is_none(),
            "kimi must not send reasoning_effort"
        );
    }

    #[test]
    fn should_encode_disabled_thinking_when_thinking_effort_is_none() {
        // Given a Kimi adapter with an explicit None (off) effort
        let llm = kimi_llm(Some(ThinkingEffort::None));

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")]))
            .expect("request builds");

        // Then the thinking object is explicitly disabled
        assert_eq!(request["thinking"], json!({ "type": "disabled" }));
        assert!(request.get("reasoning_effort").is_none());
    }

    #[test]
    fn should_encode_medium_effort_when_thinking_effort_is_medium() {
        // Given a Kimi adapter with the default Medium effort
        let llm = kimi_llm(Some(ThinkingEffort::Medium));

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")]))
            .expect("request builds");

        // Then the thinking object enables reasoning with the medium effort
        assert_eq!(
            request["thinking"],
            json!({ "type": "enabled", "effort": "medium" })
        );
        assert!(request.get("reasoning_effort").is_none());
    }

    #[test]
    fn should_omit_thinking_when_thinking_effort_is_unconfigured() {
        // Given a Kimi adapter without thinking configuration
        let llm = kimi_llm(None);

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")]))
            .expect("request builds");

        // Then no thinking field is sent
        assert!(
            request.get("thinking").is_none(),
            "unconfigured thinking must be omitted"
        );
        assert!(request.get("reasoning_effort").is_none());
    }

    #[test]
    fn should_reuse_openai_base_fields_when_building_kimi_request() {
        // Given a Kimi adapter with a system prompt and thinking effort
        let llm = kimi_llm(Some(ThinkingEffort::Low));

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![Message::user("hi")]))
            .expect("request builds");

        // Then the shared OpenAI wire fields are present and unchanged
        assert_eq!(request["model"], "kimi-k2-test");
        assert_eq!(request["stream"], true);
        assert_eq!(request["stream_options"], json!({ "include_usage": true }));
        assert_eq!(
            request["messages"][0],
            json!({"role": "system", "content": "You are a test assistant."})
        );
        assert_eq!(
            request["messages"][1],
            json!({"role": "user", "content": "hi"})
        );
        assert_eq!(
            request["thinking"],
            json!({ "type": "enabled", "effort": "low" })
        );
    }

    // -- preserved thinking (thinking-replay B.4) ---------------------------

    #[test]
    fn should_replay_thinking_text_as_reasoning_content_when_history_has_think_blocks() {
        // Given a Kimi adapter and a history whose assistant turn carries the
        // thinking it streamed (no credential — Kimi's channel is plain text)
        // followed by its answer
        let llm = kimi_llm(Some(ThinkingEffort::High));
        let params = chat_params_with(vec![
            Message::user("why?"),
            Message {
                role: mirri_core::message::Role::Assistant,
                name: None,
                content: vec![
                    ContentPart::Think {
                        text: "thought".to_string(),
                        credentials: None,
                    },
                    ContentPart::Text {
                        text: "answer".to_string(),
                    },
                ],
                tool_calls: Vec::new(),
                tool_call_id: None,
                partial: false,
            },
            Message::user("and then?"),
        ]);

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then the thinking replays as `reasoning_content` beside the answer
        // (Kimi's preserved-thinking input field), and never inside `content`
        assert_eq!(
            request["messages"][2],
            json!({
                "role": "assistant",
                "content": "answer",
                "reasoning_content": "thought",
            }),
            "got: {request}"
        );
    }

    #[test]
    fn should_omit_reasoning_content_when_history_has_no_thinking() {
        // Given a Kimi adapter and a plain assistant turn with no thinking
        let llm = kimi_llm(Some(ThinkingEffort::High));
        let params = chat_params_with(vec![
            Message::user("hi"),
            Message {
                role: mirri_core::message::Role::Assistant,
                name: None,
                content: vec![ContentPart::Text {
                    text: "hello".to_string(),
                }],
                tool_calls: Vec::new(),
                tool_call_id: None,
                partial: false,
            },
        ]);

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then the assistant entry is the plain OpenAI shape — no empty
        // reasoning_content field is invented
        assert_eq!(
            request["messages"][2],
            json!({ "role": "assistant", "content": "hello" }),
            "got: {request}"
        );
    }

    // -- T7 (F-P8-3): video input ------------------------------------------

    #[test]
    fn should_emit_the_nested_video_url_block_when_a_message_carries_a_video_reference() {
        // Given a Kimi adapter and a user message referencing an uploaded
        // video by its ms:// files-API URL
        let llm = kimi_llm(None);
        let message = Message {
            role: mirri_core::message::Role::User,
            name: None,
            content: vec![
                ContentPart::Text {
                    text: "describe this clip".to_string(),
                },
                ContentPart::VideoUrl {
                    video_url: "ms://file-abc123".to_string(),
                },
            ],
            tool_calls: Vec::new(),
            tool_call_id: None,
            partial: false,
        };

        // When the request is built
        let request = llm
            .build_request(&chat_params_with(vec![message]))
            .expect("request builds");

        // Then the video reference travels as the nested video_url content
        // block (the TS convertContentPart shape the Kimi endpoint expects)
        let user_content = &request["messages"][1]["content"];
        assert_eq!(
            user_content[0],
            json!({"type": "text", "text": "describe this clip"})
        );
        assert_eq!(
            user_content[1],
            json!({
                "type": "video_url",
                "video_url": { "url": "ms://file-abc123" }
            })
        );
        // And the adapter declares the video input capability
        assert!(llm.capability().video_in, "kimi must accept video input");
    }

    /// The upload-then-chat composition: a video uploaded through
    /// [`KimiFiles`](super::kimi_files::KimiFiles) (the Kimi files API) is
    /// referenced in the chat request by its `ms://` id — the TS
    /// `kimi-files.ts` semantics, over mock transport (a real end-to-end
    /// against the Moonshot backend needs real credentials and stays a
    /// manual verification).
    #[tokio::test]
    async fn should_reference_an_uploaded_video_in_the_chat_request() {
        // Given a mock Kimi backend serving both the files endpoint and the
        // chat completions endpoint
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/files"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "id": "file-video-1", "object": "file" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(
                        "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n\
                         data: [DONE]\n\n",
                    ),
            )
            .mount(&server)
            .await;

        // When a video is uploaded and the returned reference is sent in a
        // chat message
        let files = KimiFiles::new("test-api-key", format!("{}/v1", server.uri()));
        let uploaded = files
            .upload_video(VideoUploadInput::Bytes {
                data: b"\x00\x00\x00\x18ftypmp42fake".as_slice(),
                mime_type: "video/mp4",
                filename: Some("clip.mp4"),
            })
            .await
            .expect("upload succeeds");
        assert_eq!(uploaded.url, "ms://file-video-1");

        let llm = KimiLlm::new(
            "test-api-key",
            format!("{}/v1", server.uri()),
            "kimi-k2-test",
            "",
            Some(ThinkingEffort::Low),
        );
        let mut stream = llm
            .chat(chat_params_with(vec![Message {
                role: mirri_core::message::Role::User,
                name: None,
                content: vec![ContentPart::VideoUrl {
                    video_url: uploaded.url.clone(),
                }],
                tool_calls: Vec::new(),
                tool_call_id: None,
                partial: false,
            }]))
            .expect("chat starts");
        while let Some(event) = stream.next().await {
            if matches!(event, LlmEvent::Done { .. }) {
                break;
            }
        }

        // Then the chat request carried the files-API reference in the
        // nested video_url block (and only the chat request shape — the
        // upload itself went to the files endpoint)
        let requests = server.received_requests().await.expect("requests");
        let chat_request = requests
            .iter()
            .find(|request| request.url.path() == "/v1/chat/completions")
            .expect("chat request recorded");
        let body: serde_json::Value =
            serde_json::from_slice(&chat_request.body).expect("chat body is JSON");
        // (empty system prompt — the user message is the first entry)
        assert_eq!(
            body["messages"][0]["content"][0],
            json!({
                "type": "video_url",
                "video_url": { "url": "ms://file-video-1" }
            })
        );
    }

    #[tokio::test]
    async fn should_stream_text_and_trailing_usage_when_kimi_returns_sse_response() {
        // Given a mock Kimi endpoint streaming text chunks, a finish_reason
        // chunk, and a trailing usage chunk (the OpenAI wire shape Kimi
        // speaks)
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(
                        "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n\
                         data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" world\"},\"finish_reason\":null}]}\n\n\
                         data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                         data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":7}}\n\n\
                         data: [DONE]\n\n",
                    ),
            )
            .mount(&server)
            .await;

        // When the Kimi adapter chats with thinking enabled
        let llm = KimiLlm::new(
            "test-api-key",
            format!("{}/v1", server.uri()),
            "kimi-k2-test",
            "",
            Some(ThinkingEffort::High),
        );
        let mut stream = llm
            .chat(chat_params_with(vec![Message::user("hi")]))
            .expect("chat starts");
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event);
        }

        // Then the stream yields the streamed text, the aggregated usage,
        // and a done event
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                LlmEvent::TextDelta { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hello world");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, LlmEvent::Usage { .. }))
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, LlmEvent::Done { .. }))
        );

        // And the single request carried the Kimi thinking dialect, not
        // OpenAI's reasoning_effort
        let requests = server.received_requests().await.expect("received requests");
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value =
            serde_json::from_slice(&requests[0].body).expect("request body is JSON");
        assert_eq!(
            body["thinking"],
            json!({ "type": "enabled", "effort": "high" })
        );
        assert!(body.get("reasoning_effort").is_none());
    }

    // -- quota-429 billing short-circuit (T5, P8b-1) ----------------------

    #[tokio::test]
    async fn should_emit_a_quota_exhausted_classifiable_error_when_kimi_answers_a_billing_429() {
        // Given a mock Kimi endpoint answering the Moonshot quota body
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(429).set_body_json(serde_json::json!({
                    "error": {
                        "type": "exceeded_current_quota_error",
                        "message": "You exceeded your current token quota, please check your account balance"
                    }
                })),
            )
            .mount(&server)
            .await;

        // When a chat is streamed through the Kimi adapter
        let llm = KimiLlm::new(
            "test-api-key",
            format!("{}/v1", server.uri()),
            "kimi-k2-test",
            "",
            None,
        );
        let mut stream = llm
            .chat(chat_params_with(vec![Message {
                role: mirri_core::message::Role::User,
                name: None,
                content: vec![ContentPart::Text {
                    text: "hi".to_string(),
                }],
                tool_calls: Vec::new(),
                tool_call_id: None,
                partial: false,
            }]))
            .expect("chat starts");
        let mut error_message: Option<String> = None;
        while let Some(event) = stream.next().await {
            if let LlmEvent::Error { message } = event {
                error_message = Some(message);
                break;
            }
        }

        // Then the surfaced error text classifies as quota exhaustion
        // (the engine's classify_provider_error turns this terminal)
        let message = error_message.expect("an error event");
        let info = mirri_core::llm::ProviderErrorInfo::from_message(&message);
        assert!(info.is_quota_exhausted(), "message: {message}");
        assert_eq!(info.provider_domain_code(), "provider.quota_exhausted");
    }

    // -- exchange-anchored tool declarations (ADR-10-R3) -------------------

    /// A core (static-table) tool definition — one that always rides the
    /// top-level `tools` array.
    fn core_tool_definition(name: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: format!("{name} tool"),
            parameters: json!({ "type": "object", "properties": {} }),
            deferred: false,
        }
    }

    /// An MCP tool definition as the engine hands it over: deferred — it
    /// rides no request table until a load flips it.
    fn deferred_tool_definition(name: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: format!("{name} tool"),
            parameters: json!({ "type": "object", "properties": {} }),
            deferred: true,
        }
    }

    /// The OpenAI function-tool entry shape for `name` — what a declaration
    /// message must carry verbatim.
    fn function_entry(name: &str) -> serde_json::Value {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "description": format!("{name} tool"),
                "parameters": { "type": "object", "properties": {} },
            },
        })
    }

    /// A completed `select_tools` exchange: the assistant's call plus the
    /// tool result the engine writes back (`Loaded: <names>` on its first
    /// line — the internal contract `select_tools.rs` pins).
    fn load_exchange(call_id: &str, loaded: &[&str]) -> Vec<Message> {
        vec![
            Message {
                role: mirri_core::message::Role::Assistant,
                name: None,
                // The real wire shape: a turn that calls a tool carries its
                // text beside the calls (an empty-text turn is dropped by the
                // adapter, which would orphan the result).
                content: vec![ContentPart::Text {
                    text: "let me look that up".to_string(),
                }],
                tool_calls: vec![mirri_core::message::ToolCall {
                    id: call_id.to_string(),
                    call_type: "function".to_string(),
                    function: mirri_core::message::ToolCallFunction {
                        name: "select_tools".to_string(),
                        arguments: json!({ "tools": loaded }).to_string(),
                    },
                }],
                tool_call_id: None,
                partial: false,
            },
            Message::tool_result(call_id, format!("Loaded: {}", loaded.join(", "))),
        ]
    }

    #[test]
    fn should_declare_loaded_tools_after_their_exchange_when_kimi_serializes_the_request() {
        // Given a Kimi adapter and a history holding one select_tools
        // exchange that loaded an MCP tool, with both the MCP tool's full
        // definition and a core tool in the request's table
        let llm = kimi_llm(None);
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("find me a tool")];
            messages.extend(load_exchange("call_select", &["mcp__x__y"]));
            messages.push(Message::user("now use it"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__y"),
        ];

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");
        let messages = request["messages"].as_array().expect("messages array");

        // Then the declaration rides immediately AFTER the load exchange's
        // tool result: a system message carrying the full definitions as a
        // sibling `tools` field, and NO content key
        // (0 = system prompt, 1 = user, 2 = assistant call, 3 = tool result)
        let declaration = &messages[4];
        assert_eq!(declaration["role"], "system", "got: {request}");
        assert_eq!(
            declaration["tools"],
            json!([function_entry("mcp__x__y")]),
            "the declaration carries the loaded tool's full definition, got: {request}"
        );
        assert!(
            declaration.get("content").is_none(),
            "the declaration is a tools-only envelope — no content key, got: {request}"
        );
        // And the exchange itself is untouched (the tool result still sits
        // before it, the follow-up user turn after it)
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["content"], "Loaded: mcp__x__y");
        assert_eq!(
            messages[5],
            json!({ "role": "user", "content": "now use it" })
        );

        // And the top-level table drops the declared name but keeps the core
        // tool (it was never declared — it was always visible)
        let top_level = request["tools"].as_array().expect("top-level tools array");
        let names: Vec<&str> = top_level
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect();
        assert_eq!(names, vec!["Read"], "got: {request}");
    }

    #[test]
    fn should_preserve_the_message_prefix_when_kimi_adds_declarations() {
        // Given a Kimi adapter and the same history a plain OpenAI adapter
        // receives (no declarations on that line)
        let kimi = kimi_llm(None);
        let openai = OpenAILlm::new(
            "test-api-key",
            "https://api.mirricode.com/coding/v1",
            "kimi-k2-test",
            "You are a test assistant.",
            None,
        );
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("find me a tool")];
            messages.extend(load_exchange("call_select", &["mcp__x__y"]));
            messages.push(Message::user("now use it"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__y"),
        ];

        // When both build their request
        let kimi_request = kimi.build_request(&params).expect("request builds");
        let openai_request = openai.build_request(&params).expect("request builds");

        // Then stripping the synthesized declarations leaves the OpenAI
        // base messages BYTE-IDENTICAL — the declaration is an insertion,
        // never a rewrite, so the cached prefix survives
        let stripped: Vec<serde_json::Value> = kimi_request["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .filter(|entry| entry["role"] != "system" || entry.get("tools").is_none())
            .cloned()
            .collect();
        assert_eq!(
            serde_json::Value::Array(stripped),
            openai_request["messages"],
            "the Kimi history must be the OpenAI history plus insertions"
        );
    }

    #[test]
    fn should_produce_byte_identical_requests_when_built_twice_from_the_same_history() {
        // Given a Kimi adapter and a history holding two load exchanges
        let llm = kimi_llm(None);
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("start")];
            messages.extend(load_exchange("call_a", &["mcp__x__y"]));
            messages.extend(load_exchange("call_b", &["mcp__x__z", "mcp__x__w"]));
            messages.push(Message::user("go on"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__y"),
            deferred_tool_definition("mcp__x__z"),
            deferred_tool_definition("mcp__x__w"),
        ];

        // When the same params are serialized twice
        let first = llm.build_request(&params).expect("request builds");
        let second = llm.build_request(&params).expect("request builds");

        // Then the requests are byte-identical — the synthesis is a pure
        // function of (history, tools), the property the prefix cache rests on
        assert_eq!(
            serde_json::to_string(&first).expect("serializes"),
            serde_json::to_string(&second).expect("serializes")
        );
    }

    #[test]
    fn should_skip_the_declaration_and_the_table_entry_when_the_loaded_name_is_gone() {
        // Given a history naming an MCP tool the registry no longer holds
        // (server disconnected, session restarted — loads do not persist)
        // plus a second exchange whose tool IS still present
        let llm = kimi_llm(None);
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("start")];
            messages.extend(load_exchange("call_gone", &["mcp__x__gone"]));
            messages.extend(load_exchange("call_live", &["mcp__x__live"]));
            messages.push(Message::user("go on"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__live"),
        ];

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");
        let messages = request["messages"].as_array().expect("messages array");

        // Then no declaration names the vanished tool, and neither declares
        // it at the top level — a ghost definition must not be re-invented
        let declared: Vec<String> = messages
            .iter()
            .filter_map(|entry| entry.get("tools"))
            .flat_map(|tools| tools.as_array().expect("tools array").clone())
            .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
            .collect();
        assert_eq!(declared, vec!["mcp__x__live"], "got: {request}");
        assert!(
            !request.to_string().contains("mcp__x__gone\",{"),
            "the vanished tool has no definition to declare, got: {request}"
        );
        let top_level: Vec<&str> = request["tools"]
            .as_array()
            .expect("top-level tools array")
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect();
        assert_eq!(top_level, vec!["Read"], "got: {request}");
    }

    #[test]
    fn should_anchor_each_declaration_to_its_own_exchange_when_history_has_two_loads() {
        // Given two load exchanges, each loading a different tool
        let llm = kimi_llm(None);
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("start")];
            messages.extend(load_exchange("call_first", &["mcp__x__first"]));
            messages.extend(load_exchange("call_second", &["mcp__x__second"]));
            messages.push(Message::user("go on"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__first"),
            deferred_tool_definition("mcp__x__second"),
        ];

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");
        let messages = request["messages"].as_array().expect("messages array");
        let shape: Vec<(String, Option<String>)> = messages
            .iter()
            .map(|entry| {
                let role = entry["role"].as_str().unwrap_or_default().to_string();
                let declared = entry["tools"].as_array().and_then(|tools| {
                    tools
                        .first()
                        .and_then(|tool| tool["function"]["name"].as_str())
                        .map(str::to_string)
                });
                (role, declared)
            })
            .collect();

        // Then each declaration follows its own exchange, in history order
        assert_eq!(
            shape,
            vec![
                ("system".to_string(), None),
                ("user".to_string(), None),
                ("assistant".to_string(), None),
                ("tool".to_string(), None),
                ("system".to_string(), Some("mcp__x__first".to_string())),
                ("assistant".to_string(), None),
                ("tool".to_string(), None),
                ("system".to_string(), Some("mcp__x__second".to_string())),
                ("user".to_string(), None),
            ],
            "got: {request}"
        );
    }

    #[test]
    fn should_not_declare_anything_when_a_tool_result_does_not_start_with_loaded() {
        // Given an ordinary tool exchange (a `Read` call and its plain-text
        // result) among normal messages, with MCP definitions in the table
        // whose names appear in that result's later lines
        let llm = kimi_llm(None);
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("read the file")];
            messages.push(Message {
                role: mirri_core::message::Role::Assistant,
                name: None,
                content: vec![ContentPart::Text {
                    text: "reading it".to_string(),
                }],
                tool_calls: vec![mirri_core::message::ToolCall {
                    id: "call_read".to_string(),
                    call_type: "function".to_string(),
                    function: mirri_core::message::ToolCallFunction {
                        name: "Read".to_string(),
                        arguments: json!({ "path": "src/main.rs" }).to_string(),
                    },
                }],
                tool_call_id: None,
                partial: false,
            });
            // Not a load: the first line is content, not the load contract.
            // The later line names a declared tool on purpose — only the
            // FIRST line may be parsed.
            messages.push(Message::tool_result("call_read", "fn main() {}\nmcp__x__y"));
            messages.push(Message::user("thanks"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__y"),
        ];

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then no declaration is synthesized anywhere
        assert!(
            request["messages"]
                .as_array()
                .expect("messages array")
                .iter()
                .all(|entry| entry.get("tools").is_none()),
            "an ordinary tool result must not declare anything, got: {request}"
        );
        // And the message sequence is the plain OpenAI one
        assert_eq!(
            request["messages"]
                .as_array()
                .expect("messages array")
                .len(),
            5,
            "got: {request}"
        );
        // And the table is untouched — a deferred tool nobody loaded is not
        // sent at all
        let top_level: Vec<&str> = request["tools"]
            .as_array()
            .expect("top-level tools array")
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect();
        assert_eq!(top_level, vec!["Read"], "got: {request}");
    }

    #[test]
    fn should_not_declare_anything_when_a_select_tools_result_only_reports_already_available() {
        // Given a `select_tools` exchange whose result has no load line at
        // all — every requested name was already in the table, so the engine
        // writes the `Already available:` line only (the real shape for a
        // repeat request, see `select_tools.rs`)
        let llm = kimi_llm(None);
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("start")];
            messages.push(Message {
                role: mirri_core::message::Role::Assistant,
                name: None,
                content: vec![ContentPart::Text {
                    text: "checking".to_string(),
                }],
                tool_calls: vec![mirri_core::message::ToolCall {
                    id: "call_again".to_string(),
                    call_type: "function".to_string(),
                    function: mirri_core::message::ToolCallFunction {
                        name: "select_tools".to_string(),
                        arguments: json!({ "tools": ["mcp__x__y"] }).to_string(),
                    },
                }],
                tool_call_id: None,
                partial: false,
            });
            messages.push(Message::tool_result(
                "call_again",
                "Already available: mcp__x__y",
            ));
            messages.push(Message::user("go on"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__y"),
        ];

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then nothing is declared — no load happened in this exchange
        assert!(
            request["messages"]
                .as_array()
                .expect("messages array")
                .iter()
                .all(|entry| entry.get("tools").is_none()),
            "an `Already available:` result must not declare anything, got: {request}"
        );
        assert_eq!(
            request["messages"]
                .as_array()
                .expect("messages array")
                .len(),
            5,
            "got: {request}"
        );
        // And nothing was moved out of the table either
        let top_level: Vec<&str> = request["tools"]
            .as_array()
            .expect("top-level tools array")
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect();
        assert_eq!(top_level, vec!["Read"], "got: {request}");
    }

    #[test]
    fn should_declare_only_the_first_announcement_when_a_loaded_name_is_announced_again() {
        // Given a history whose second exchange names an already-declared
        // tool beside a new one (a repeated load — `select_tools` loads only
        // an unloaded name, so the repeat rides the error line: `Already
        // available: …`, which never reaches the `Loaded:` prefix)
        let llm = kimi_llm(None);
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("start")];
            messages.extend(load_exchange("call_a", &["mcp__x__y"]));
            messages.extend(load_exchange("call_b", &["mcp__x__y", "mcp__x__z"]));
            messages.push(Message::user("go on"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__y"),
            deferred_tool_definition("mcp__x__z"),
        ];

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");
        let declared: Vec<String> = request["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .filter_map(|entry| entry.get("tools"))
            .flat_map(|tools| tools.as_array().expect("tools array").clone())
            .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
            .collect();

        // Then the name appears in exactly one declaration (at its first
        // exchange) and the new name is declared at its own exchange
        assert_eq!(
            declared,
            vec!["mcp__x__y", "mcp__x__z"],
            "a name must be declared once and only once, got: {request}"
        );
    }

    #[test]
    fn should_carry_the_other_names_of_a_multi_name_load() {
        // Given one exchange that loaded two tools at once
        let llm = kimi_llm(None);
        let mut params = chat_params_with({
            let mut messages = vec![Message::user("start")];
            messages.extend(load_exchange(
                "call_both",
                &["mcp__x__alpha", "mcp__x__beta"],
            ));
            messages.push(Message::user("go on"));
            messages
        });
        params.tools = vec![
            core_tool_definition("Read"),
            deferred_tool_definition("mcp__x__alpha"),
            deferred_tool_definition("mcp__x__beta"),
        ];

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");
        let messages = request["messages"].as_array().expect("messages array");

        // Then a single declaration carries both, in the order the result
        // named them
        assert_eq!(
            messages[4],
            json!({
                "role": "system",
                "tools": [function_entry("mcp__x__alpha"), function_entry("mcp__x__beta")],
            }),
            "got: {request}"
        );
        // And neither remains in the top-level table
        let top_level: Vec<&str> = request["tools"]
            .as_array()
            .expect("top-level tools array")
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect();
        assert_eq!(top_level, vec!["Read"], "got: {request}");
    }

    #[test]
    fn should_not_declare_a_dropped_partial_turn_when_the_model_was_interrupted_mid_call() {
        // Given a partial assistant turn (interrupted mid-stream) whose
        // calls never ran — the adapter drops it, so no result follows
        let llm = kimi_llm(None);
        let params = chat_params_with(vec![
            Message::user("start"),
            Message {
                role: mirri_core::message::Role::Assistant,
                name: None,
                content: vec![ContentPart::Text {
                    text: "let me lo".to_string(),
                }],
                tool_calls: vec![mirri_core::message::ToolCall {
                    id: "call_cut".to_string(),
                    call_type: "function".to_string(),
                    function: mirri_core::message::ToolCallFunction {
                        name: "select_tools".to_string(),
                        arguments: "{}".to_string(),
                    },
                }],
                tool_call_id: None,
                partial: true,
            },
            Message::user("go on"),
        ]);

        // When the request is built
        let request = llm.build_request(&params).expect("request builds");

        // Then the dropped turn produced no declaration — nothing to anchor
        // to, and no table was sent either
        assert!(
            request["messages"]
                .as_array()
                .expect("messages array")
                .iter()
                .all(|entry| entry.get("tools").is_none()),
            "got: {request}"
        );
        assert!(request.get("tools").is_none(), "got: {request}");
    }

    #[test]
    fn should_keep_dynamically_loaded_tools_false_when_catalog_declares_it() {
        // Given the Kimi adapter and a catalog-resolved capability declaring
        // the native deferred tool tier
        let llm = KimiLlm::new("k", "https://api.moonshot.test/v1", "kimi-test", "", None);

        // When the resolved capability is merged in
        let llm = llm.with_media_capability(ModelCapability {
            dynamically_loaded_tools: true,
            ..Default::default()
        });

        // Then the bit stays dropped: Kimi's disclosure anchor is the
        // trailing system message, not a native deferred-tool tier
        assert!(!llm.capability().dynamically_loaded_tools);
    }
}
