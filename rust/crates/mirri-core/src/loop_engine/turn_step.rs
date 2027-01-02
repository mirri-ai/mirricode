//! `execute_loop_step` — a single provider step within the agent loop.
//!
//! The step:
//! 1. Runs the `before_step` hook (can block the step).
//! 2. Resolves tools and builds messages (with media-fallback selection).
//! 3. Calls `chat_with_retry` (with media-fallback chain on failure).
//! 4. Records block-level events into `ContextMemory`.
//! 5. Executes tool calls (if `ToolUse`) or records them as unexecuted.
//! 6. Runs the `after_step` hook (can force `EndTurn`).
//! 7. Returns a [`StepResult`].

use crate::loop_engine::tool_call_batch::ExecuteToolCallsInputs;
use std::sync::{Arc, Mutex};

use mirri_proto::WireOp;
use uuid::Uuid;

use crate::cancel::CancelToken;
use crate::context_memory::{ContextMemory, LoopEvent};
use crate::error::{EngineError, EngineResult};
use crate::hooks::{AfterStepContext, BeforeStepContext, LoopHooks};
use crate::llm::{ChatInjectionStyle, Llm, LlmChatParams, ToolChoice};
use crate::loop_engine::events::{LiveEvent, LiveEventCallback};
use crate::loop_engine::retry::{ChatResult, chat_with_retry};
use crate::loop_engine::run_turn::ToolsSnapshotLog;
use crate::loop_engine::tool_call_batch::{
    ToolCallIdRegistry, derive_step_stop_reason, execute_tool_calls, record_unexecuted_tool_calls,
};
use crate::loop_engine::{
    MessageBuilders, RecordStepUsageFn, StepResult, StepStopReason, TurnAbortGuard, WireOpRecorder,
};
use crate::message_pipeline::{MediaCapabilityAdapter, MessagePipeline, VideoReferenceResolver};
use crate::system_reminder_wire::record_system_reminders;
use crate::tool_registry::{ToolManager, ValidatorCache};
use crate::turn_flow::wait_registry::{WaitKind, WaitSubject};

/// Dependencies for executing a single loop step.
///
/// All references are borrowed for the duration of the step. The lifetime
/// parameter `'a` ties all references to the caller's scope.
pub struct TurnStepDeps<'a> {
    /// The LLM adapter.
    pub llm: &'a dyn Llm,
    /// Host hooks (before_step, after_step, etc.).
    pub hooks: &'a dyn LoopHooks,
    /// The tool registry.
    pub tools: &'a ToolManager,
    /// The registry the TURN runs on, when it is not the agent-wide one
    /// (see `RunTurnInputs::turn_registry`): handed to the batch so a
    /// turn-scoped tool (`select_tools`) writes the view this turn resolves
    /// against.
    pub turn_registry: Option<crate::turn_flow::TurnToolHandles>,
    /// Argument validators (mutated — caches validators per tool).
    pub validators: &'a mut ValidatorCache,
    /// The canonical context memory (shared via `Arc<Mutex<>>` — records events).
    ///
    /// The lock is held only for short synchronous critical sections, never
    /// across `.await` points. This allows the host hooks to also hold a
    /// clone of the same `Arc<Mutex<>>` and modify memory independently.
    pub memory: Arc<Mutex<ContextMemory>>,
    /// Cancellation token.
    pub cancel: &'a CancelToken,
    /// Turn ID.
    pub turn_id: &'a str,
    /// Step number (1-based).
    pub step: u32,
    /// Message builders for different projections.
    pub message_builders: &'a MessageBuilders,
    /// Whether media-degraded projection is active (sticky from prior steps).
    pub media_degraded_active: bool,
    /// Whether media-stripped projection is active (sticky from prior steps).
    pub media_stripped_active: bool,
    /// Maximum retry attempts for `chat_with_retry`.
    pub max_retry_attempts: u32,
    /// Optional callback for live events (deltas, retries).
    pub live_callback: Option<&'a LiveEventCallback>,
    /// Optional callback for recording step usage (host can stop the turn).
    pub record_step_usage: Option<&'a RecordStepUsageFn>,
    /// Optional wire-op recorder: loop events and step usage are persisted
    /// through it (e.g. to the session's `wire.jsonl`). `None` disables
    /// recording (unit tests, replay).
    pub wire_recorder: Option<&'a dyn WireOpRecorder>,
    /// The model ALIAS (M1) this step was resolved from, when the resolver
    /// reports one — the per-request attribution key for the wire
    /// `usage.record` op's model field (spec 11 A13, TS parity: the TS
    /// kernel records under `config.model`). `None` (resolvers with no
    /// alias notion — fixed-instance resolvers, test doubles) falls back
    /// to the LLM's raw upstream name (`llm.model_name()`, M2).
    pub model_alias: Option<String>,
    /// The turn-abort guard (session-consistency invariant 2, spec §2.2
    /// ③): polled immediately before the step's tool batch dispatches.
    /// A `false` return fails the step with `EngineError::Aborted`, which
    /// the turn loop folds into the 方式 B append-only closure. `None`
    /// (every existing caller) is a no-op.
    pub turn_abort_guard: Option<TurnAbortGuard>,
    /// The fork chain's cache root id (the provider prompt-cache routing
    /// key), threaded from the turn flow. Rides every step's
    /// [`LlmChatParams`] so the provider's
    /// request carries the session's cache lineage. `None` omits it.
    pub cache_root_id: Option<String>,
    /// The turn's ADR-006 wait registry: the step's await points register
    /// into it — `WaitingProvider` around the model-stream collection
    /// (inside `chat_with_retry`) and `WaitingTool` around the tool batch.
    /// `None` (standalone tests, non-flow callers) registers nothing.
    pub wait_registry: Option<std::sync::Arc<crate::turn_flow::WaitRegistry>>,
    /// The turn's tool-call id registry: shared across every step of the
    /// run so a provider-reused or empty id is minted unique before it
    /// reaches preflight (and everything downstream — live events, memory,
    /// the wire log — keys on the normalized id). Owned by `run_turn`.
    pub seen_tool_call_ids: &'a mut ToolCallIdRegistry,
    /// The turn's tool-table snapshot cache (US6.6 第 2 条). After the step
    /// assembles its request, a table that differs from the previous step's
    /// is published as the `llm.tools_snapshot` wire op. Owned by `run_turn`
    /// so the cache spans every step (and every step-level retry) of a turn.
    pub tools_snapshot: &'a mut ToolsSnapshotLog,
    /// Whether this turn is the session's first — the right-hand side of the
    /// first-turn tool-choice gate. Owned by the turn flow, which counts the
    /// turns it has run.
    pub first_turn: bool,
    /// Optional usage sink for tool-context byte proxy (US6.6).
    pub usage_sink: Option<std::sync::Arc<std::sync::Mutex<crate::usage::AgentUsageService>>>,
}

/// The model-visible interrupted anchor appended to a partially-delivered
/// assistant step when the stream is cancelled mid-flight (方式 B 取消闭合).
/// Deterministic, byte-stable text so the next request keeps the delivered
/// prefix and marks where the output was cut.
pub const INTERRUPTED_ANCHOR: &str = "[Request interrupted]";
/// The anchor wording for user-initiated cancellations.
pub const INTERRUPTED_ANCHOR_USER: &str = "[Request interrupted by user]";

/// Pick the interrupted anchor text for the current cancellation state.
fn interrupted_anchor_text(cancel: &CancelToken) -> &'static str {
    if cancel.is_user_cancelled() {
        INTERRUPTED_ANCHOR_USER
    } else {
        INTERRUPTED_ANCHOR
    }
}

/// Check if an error message indicates a 413 / too-large error.
fn is_too_large_error(msg: &str) -> bool {
    msg.contains("413")
        || msg.contains("too large")
        || msg.contains("Too Large")
        || msg.contains("payload too large")
        || msg.contains("request too large")
}

/// Check if an error message indicates an image format/unsupported error.
fn is_image_format_error(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("image") && (lower.contains("format") || lower.contains("unsupported"))
}

/// Check if an error message indicates a 400 / structure error.
fn is_structure_error(msg: &str) -> bool {
    msg.contains("400")
        && (msg.contains("structure")
            || msg.contains("invalid")
            || msg.contains("adjacent")
            || msg.contains("alternating"))
}

/// Build `LlmChatParams` from messages, tools, cancel token, the fork
/// chain's cache root id (the provider prompt-cache routing key — `None`
/// omits the provider's cache-routing field), and the request's tool choice.
fn build_chat_params(
    messages: Vec<crate::message::Message>,
    tools: &[crate::tool::ToolDefinition],
    cancel: &CancelToken,
    cache_root_id: Option<&str>,
    tool_choice: Option<ToolChoice>,
) -> LlmChatParams {
    LlmChatParams {
        messages,
        tools: tools.to_vec(),
        cancel: cancel.clone(),
        request_log_fields: None,
        cache_root_id: cache_root_id.map(|s| s.to_string()),
        tool_choice,
    }
}

/// The tool choice a step's request carries (ADR-10-R3).
///
/// A `TrailingSystem` transport (Kimi) can only be handed a tool that was
/// loaded through `select_tools`, so a disclosure session whose table offers
/// that entry point opens with one forced call: the model retrieves the tools
/// it cannot yet see before it does anything else. Every other combination
/// leaves the provider default — including the later steps and turns, whose
/// unchanged requests are what the prefix cache is keyed on.
///
/// `has_disclosure_entry` is the table anchor, not a directory count: the
/// entry point (`select_tools` or the unified façade's `GetDynamicTools`) is
/// in the table exactly when something can be retrieved through it (the
/// registry pins it only while MCP tools exist / loadable tools exist), so a
/// session whose MCP servers are all resident may have nothing to retrieve
/// and must not be forced to fake a call against tools it can already see.
fn first_turn_tool_choice(
    style: ChatInjectionStyle,
    disclosure_enabled: bool,
    has_disclosure_entry: bool,
    first_turn: bool,
    step: usize,
) -> Option<ToolChoice> {
    let forced = style == ChatInjectionStyle::TrailingSystem
        && disclosure_enabled
        && has_disclosure_entry
        && first_turn
        && step == 0;
    forced.then_some(ToolChoice::Required)
}

/// Select the message builder based on sticky media flags.
///
/// - If `media_degraded_active` → use `media_degraded` builder (if available).
/// - Else if `media_stripped_active` → use `media_stripped` builder (if available).
/// - Else → use `normal` builder.
fn select_message_builder(
    message_builders: &MessageBuilders,
    media_degraded_active: bool,
    media_stripped_active: bool,
) -> EngineResult<Vec<crate::message::Message>> {
    if media_degraded_active && let Some(ref builder) = message_builders.media_degraded {
        return builder();
    }
    if media_stripped_active && let Some(ref builder) = message_builders.media_stripped {
        return builder();
    }
    (message_builders.normal)()
}

/// Build the per-step post-projection media adaptation pipeline (multimodal
/// spec §5), bound to this LLM's capabilities. Rebuilt per use so a mid-turn
/// model switch takes effect on the very next request.
///
/// Every request assembly passes through it — the step's main request AND
/// every in-step fallback retry — so no request shape can hand provider
/// media to a model that does not support the modality (ROADMAP §3).
fn media_pipeline(llm: &dyn Llm) -> MessagePipeline {
    let mut pipeline = MessagePipeline::new();
    // ADR-003 revision: an undeclared capability is unsupported — every
    // model without video_in gets the video → text pre-replacement.
    pipeline.register(Box::new(VideoReferenceResolver::for_capability(
        llm.capability(),
    )));
    pipeline.register(Box::new(MediaCapabilityAdapter::new(
        llm.capability().clone(),
    )));
    pipeline
}

/// Execute a single loop step.
///
/// See module-level documentation for the full sequence.
pub async fn execute_loop_step(deps: TurnStepDeps<'_>) -> EngineResult<StepResult> {
    let TurnStepDeps {
        llm,
        hooks,
        tools,
        validators,
        memory,
        cancel,
        turn_id,
        step,
        message_builders,
        media_degraded_active,
        media_stripped_active,
        max_retry_attempts,
        live_callback,
        record_step_usage,
        wire_recorder,
        model_alias,
        turn_abort_guard,
        cache_root_id,
        wait_registry,
        seen_tool_call_ids,
        tools_snapshot,
        turn_registry,
        first_turn,
        usage_sink,
    } = deps;

    // The model this step's usage is attributed to: the alias (M1) the
    // resolver resolved the step's LLM from, falling back to the LLM's
    // raw upstream name (M2) when the resolver reports no alias (spec 11
    // A13 — both the wire `usage.record` model field and the in-memory
    // `by_model` key use the alias).
    let usage_model = model_alias.as_deref().unwrap_or(llm.model_name());

    // --- 1. before_step hook ---
    let before_ctx = BeforeStepContext {
        turn_id: turn_id.to_string(),
        step,
        cancel: cancel.clone(),
    };
    let before_result = hooks.before_step(before_ctx).await?;
    if before_result.block {
        return Err(EngineError::HookBlocked(
            before_result
                .block_reason
                .unwrap_or_else(|| "Step blocked by before_step hook".to_string()),
        ));
    }

    // --- 2. Cancel check ---
    cancel.check()?;

    // --- 3. Resolve tools ---
    let native_projection = llm.capability().dynamically_loaded_tools;
    let mut step_tools = tools.projected_tools(native_projection);
    // Multimodal spec US4.3 (ADR-003 revision: undefined is unsupported):
    // a model that does not declare image or video input is not offered
    // the media-reading tool (it would only set up a doomed call), mirroring
    // the TS registration rule (image_in || video_in). Evaluated per step
    // so a mid-turn model switch takes effect immediately.
    {
        let caps = llm.capability();
        if !caps.image_in && !caps.video_in {
            step_tools.retain(|tool| tool.name != "ReadMediaFile");
        }
    }

    // --- 4. Build messages (with sticky media selection) ---
    let messages = select_message_builder(
        message_builders,
        media_degraded_active,
        media_stripped_active,
    )?;

    // --- 4b. Post-projection media adaptation (multimodal spec §5) ---
    // The pipeline is rebuilt per step so a mid-turn model switch takes
    // effect on the very next step; the capability-gap injection stays
    // sticky to the turn-start model (known, accepted limitation).
    // Applies to every request shape (normal / degraded / stripped /
    // strict) — adaptation happens before protocol encoding (§5.1). The
    // in-step fallback retries go through the same pipeline (see
    // [`try_media_fallback`]) so no request assembly bypasses it.
    let projection_label = if media_stripped_active {
        "media_stripped"
    } else if media_degraded_active {
        "media_degraded"
    } else {
        "normal"
    };
    let messages = media_pipeline(llm).run(projection_label, messages);

    // --- 5. Cancel check ---
    cancel.check()?;

    // --- 6. Generate step UUID ---
    let step_id = Uuid::new_v4().to_string();

    // --- 7. Dispatch StepBegin ---
    let step_begin = LoopEvent::StepBegin {
        step_id: step_id.clone(),
        entry_seq: None,
    };
    memory
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .append_loop_event(step_begin.clone());
    record_loop_event_wire(wire_recorder, &step_begin).await;

    // --- 8. Build LlmChatParams ---
    // The tool choice is decided here, per step: only a TrailingSystem
    // transport's opening request of the session's first turn forces a
    // tool call (see [`first_turn_tool_choice`]). The anchor is the table
    // actually sent: a forced call is only meaningful when `select_tools`
    // rides it, which is exactly when something is still retrievable.
    let has_disclosure_entry = step_tools.iter().any(|tool| {
        tool.name == crate::tool_registry::SELECT_TOOLS_NAME
            || tool.name == crate::tool_registry::GET_DYNAMIC_TOOLS_NAME
    });
    let tool_choice = first_turn_tool_choice(
        llm.chat_injection_style(),
        tools.disclosure_enabled(),
        has_disclosure_entry,
        first_turn,
        step.saturating_sub(1) as usize,
    );
    let params = build_chat_params(
        messages,
        &step_tools,
        cancel,
        cache_root_id.as_deref(),
        tool_choice,
    );

    // --- 8b. Publish the tool table this request carries (US6.6 第 2 条) ---
    // `step_tools` is the exact view the model is handed — the fallback-tier
    // projection `loop_tools()` serves, post capability filtering — so the
    // hash and per-tool byte counts measure what is actually sent, not the
    // registry's raw membership. A step whose table matches the previous
    // step's publishes nothing (the turn-level cache in `ToolsSnapshotLog`).
    if let Some((hash, tools)) = tools_snapshot.observe(&step_tools) {
        if let Some(recorder) = wire_recorder {
            recorder
                .record_op(WireOp::LlmToolsSnapshot { hash, tools })
                .await;
        }
        if let Some(sink) = &usage_sink {
            let bytes = super::run_turn::tool_table_context_bytes(&step_tools);
            sink.lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_tool_context_bytes(bytes);
        }
    }

    // --- 9. pre_llm_request hook (fire-and-forget observer) ---
    hooks.pre_llm_request(&params);

    // --- 10. chat_with_retry ---
    let chat_result = match chat_with_retry(
        llm,
        params,
        max_retry_attempts,
        live_callback,
        turn_id,
        step,
        wait_registry.as_ref(),
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            // --- 11. Media fallback chain ---
            match try_media_fallback(MediaFallbackInputs {
                llm,
                _tools: tools,
                step_tools: &step_tools,
                cancel,
                message_builders,
                max_retry_attempts,
                live_callback,
                turn_id,
                step,
                original_error: &error,
                cache_root_id: cache_root_id.as_deref(),
                wait_registry: wait_registry.as_ref(),
                tool_choice,
            })
            .await
            {
                Some((result, degraded, stripped)) => {
                    // The fallback projection changed the request envelope:
                    // record the explicit prefix-drift marker (P8a-4) so the
                    // change is auditable on the wire log.
                    if degraded || stripped {
                        let reason = if degraded {
                            "media_projection_degraded"
                        } else {
                            "media_projection_stripped"
                        };
                        if let Some(recorder) = wire_recorder {
                            recorder
                                .record_op(WireOp::RequestHeaderChanged {
                                    reason: reason.to_string(),
                                })
                                .await;
                        }
                    }
                    // Return early with media fallback flags.
                    return finalize_step(FinalizeStepInputs {
                        chat_result: result,
                        step_id,
                        step,
                        turn_id,
                        memory: memory.clone(),
                        cancel,
                        hooks,
                        validators,
                        tools,
                        step_tools: &step_tools,
                        turn_registry: turn_registry.clone(),
                        live_callback,
                        record_step_usage,
                        wire_recorder,
                        model_name: usage_model,
                        media_degraded_used: degraded,
                        media_stripped_used: stripped,
                        turn_abort_guard: turn_abort_guard.as_ref(),
                        wait_registry: wait_registry.as_ref(),
                        seen_tool_call_ids,
                    })
                    .await;
                }
                None => return Err(error),
            }
        }
    };

    // --- 12-21. Finalize step (no media fallback used) ---
    finalize_step(FinalizeStepInputs {
        chat_result,
        step_id,
        step,
        turn_id,
        memory,
        cancel,
        hooks,
        validators,
        tools,
        step_tools: &step_tools,
        turn_registry: turn_registry.clone(),
        live_callback,
        record_step_usage,
        wire_recorder,
        model_name: usage_model,
        media_degraded_used: false,
        media_stripped_used: false,
        turn_abort_guard: turn_abort_guard.as_ref(),
        wait_registry: wait_registry.as_ref(),
        seen_tool_call_ids,
    })
    .await
}

/// Parameter object for `try_media_fallback` — one argument instead of 12.
struct MediaFallbackInputs<'a> {
    pub llm: &'a dyn Llm,
    pub _tools: &'a ToolManager,
    pub step_tools: &'a [crate::tool::ToolDefinition],
    pub cancel: &'a CancelToken,
    pub message_builders: &'a MessageBuilders,
    pub max_retry_attempts: u32,
    pub live_callback: Option<&'a LiveEventCallback>,
    pub turn_id: &'a str,
    pub step: u32,
    pub original_error: &'a EngineError,
    pub cache_root_id: Option<&'a str>,
    pub wait_registry: Option<&'a std::sync::Arc<crate::turn_flow::WaitRegistry>>,
    /// The tool choice the step's request carries — the fallback retries are
    /// the same logical request, so they keep it.
    pub tool_choice: Option<ToolChoice>,
}

/// Try media fallback projections when `chat_with_retry` fails.
///
/// Implements a true **chain**: if one fallback fails, the next is tried.
///
/// - 413 / too large → `media_degraded` → (if still 413) → `media_stripped` → (if still 413) → `strict`
/// - image format error → `media_stripped` → `strict`  (skips degraded — not a size issue)
/// - 400 / structure error → `strict`
///
/// Returns `Some((ChatResult, media_degraded_used, media_stripped_used))` if a
/// fallback succeeded, or `None` if no fallback was applicable.
async fn try_media_fallback(inputs: MediaFallbackInputs<'_>) -> Option<(ChatResult, bool, bool)> {
    let MediaFallbackInputs {
        llm,
        _tools,
        step_tools,
        cancel,
        message_builders,
        max_retry_attempts,
        live_callback,
        turn_id,
        step,
        original_error,
        cache_root_id,
        wait_registry,
        tool_choice,
    } = inputs;
    let error_msg = original_error.to_string();

    // Determine the fallback sequence based on the error type.
    let sequence = if is_too_large_error(&error_msg) {
        // 413: try degraded → stripped → strict. The stripped placeholders
        // keep the size-limit copy (US6.1) — the flag stays clear.
        FallbackLevel::Degraded
    } else if is_image_format_error(&error_msg) {
        // Image format: skip degraded (not a size issue), go straight to
        // stripped. Set the sticky flag FIRST so the stripped retry (and
        // every sticky stripped replay for the rest of the turn) builds
        // format-rejected placeholders carrying the conversion guidance
        // (US6.2) instead of the size-limit copy.
        message_builders
            .format_rejected_flag
            .store(true, std::sync::atomic::Ordering::SeqCst);
        FallbackLevel::Stripped
    } else if is_structure_error(&error_msg) {
        // 400 structure: only try strict.
        FallbackLevel::Strict
    } else {
        // Error type not eligible for media fallback.
        return None;
    };

    // Walk the chain from the starting level.
    let mut level = sequence;
    loop {
        let (builder, degraded_used, stripped_used, next_level) = match level {
            FallbackLevel::Degraded => (
                message_builders.media_degraded.as_ref(),
                true,
                false,
                Some(FallbackLevel::Stripped),
            ),
            FallbackLevel::Stripped => (
                message_builders.media_stripped.as_ref(),
                false,
                true,
                Some(FallbackLevel::Strict),
            ),
            FallbackLevel::Strict => (message_builders.strict.as_ref(), false, false, None),
        };

        if let Some(builder) = builder {
            let level_label = match level {
                FallbackLevel::Degraded => "media-degraded",
                FallbackLevel::Stripped => "media-stripped",
                FallbackLevel::Strict => "strict",
            };
            tracing::info!(
                turn_id = %turn_id,
                step = %step,
                "Retrying with {} projection (fallback chain)",
                level_label
            );

            match builder() {
                Ok(alt_messages) => {
                    // 4b parity: the fallback retry is a request assembly
                    // too — run it through the same media adaptation
                    // pipeline before protocol encoding, so a strict
                    // projection rebuilt straight from context memory
                    // cannot hand provider media to a model known not to
                    // support the modality (ROADMAP §3, plan constraint:
                    // every request shape, including retries/fallbacks).
                    let pipeline = media_pipeline(llm);
                    let alt_messages = pipeline.run(level_label, alt_messages);
                    let alt_params = build_chat_params(
                        alt_messages,
                        step_tools,
                        cancel,
                        cache_root_id,
                        tool_choice,
                    );
                    match chat_with_retry(
                        llm,
                        alt_params,
                        max_retry_attempts,
                        live_callback,
                        turn_id,
                        step,
                        wait_registry,
                    )
                    .await
                    {
                        Ok(result) => {
                            return Some((result, degraded_used, stripped_used));
                        }
                        Err(fallback_error) => {
                            tracing::info!(
                                turn_id = %turn_id,
                                step = %step,
                                error = %fallback_error,
                                "{} fallback failed, continuing chain",
                                level_label
                            );
                        }
                    }
                }
                Err(build_error) => {
                    tracing::warn!(
                        turn_id = %turn_id,
                        step = %step,
                        error = %build_error,
                        "{} builder failed, continuing chain",
                        level_label
                    );
                }
            }
        }

        // Move to the next level in the chain, or stop.
        match next_level {
            Some(next) => level = next,
            None => return None,
        }
    }
}

/// The level of media fallback to attempt.
#[derive(Clone, Copy)]
enum FallbackLevel {
    /// Replace media with text placeholders (first level for 413).
    Degraded,
    /// Strip all media entirely (second level for 413, first for image errors).
    Stripped,
    /// Strict wire projection (final level for 413/structure errors).
    Strict,
}

/// Parameter object for `finalize_step` — one argument instead of 17.
struct FinalizeStepInputs<'a> {
    pub chat_result: ChatResult,
    pub step_id: String,
    pub step: u32,
    pub turn_id: &'a str,
    pub memory: Arc<Mutex<ContextMemory>>,
    pub cancel: &'a CancelToken,
    pub hooks: &'a dyn LoopHooks,
    pub validators: &'a mut ValidatorCache,
    pub tools: &'a ToolManager,
    /// The exact tool list this step's request carried (post capability
    /// filtering) — what tool resolution is answered from, so a call names
    /// a tool the model was actually shown.
    pub step_tools: &'a [crate::tool::ToolDefinition],
    /// The turn's registry (see [`TurnStepDeps::turn_registry`]).
    pub turn_registry: Option<crate::turn_flow::TurnToolHandles>,
    pub live_callback: Option<&'a LiveEventCallback>,
    pub record_step_usage: Option<&'a RecordStepUsageFn>,
    pub wire_recorder: Option<&'a dyn WireOpRecorder>,
    pub model_name: &'a str,
    pub media_degraded_used: bool,
    pub media_stripped_used: bool,
    pub turn_abort_guard: Option<&'a TurnAbortGuard>,
    pub wait_registry: Option<&'a std::sync::Arc<crate::turn_flow::WaitRegistry>>,
    /// The turn's id registry — normalizes the response's tool-call ids
    /// before anything consumes them (see [`ToolCallIdRegistry`]).
    pub seen_tool_call_ids: &'a mut ToolCallIdRegistry,
}

/// Finalize the step: record events, execute tools, run hooks, return result.
///
/// This is the shared tail of `execute_loop_step` for both the normal path
/// and the media-fallback path.
///
/// Memory is accessed via `Arc<Mutex<ContextMemory>>`. Each access locks the
/// mutex for a short synchronous critical section, never across `.await`
/// points.
async fn finalize_step(inputs: FinalizeStepInputs<'_>) -> EngineResult<StepResult> {
    let FinalizeStepInputs {
        chat_result,
        step_id,
        step,
        turn_id,
        memory,
        cancel,
        hooks,
        validators,
        tools,
        step_tools,
        turn_registry,
        live_callback,
        record_step_usage,
        wire_recorder,
        model_name,
        media_degraded_used,
        media_stripped_used,
        turn_abort_guard,
        wait_registry,
        seen_tool_call_ids,
    } = inputs;
    let ChatResult {
        response,
        think_text,
        think_blocks,
        interrupted,
    } = chat_result;
    let mut response = response;
    // --- 11b. Tool-call id normalization (the id-uniqueness gate) ---
    // Every consumer keys on the tool-call id — the memory's result
    // pairing, the live `ToolCallStarted` events, the wire log's replay,
    // approvals and detach — so a provider that reuses an id (or sends an
    // empty one) collapses distinct calls onto one identity. Rewrite the
    // batch's ids against the run's registry BEFORE anything consumes
    // them: first-seen non-empty ids pass through byte-identical (the
    // normal-provider path is untouched), duplicates and empties are
    // minted `call-<uuid>`.
    if !response.tool_calls.is_empty() {
        response.tool_calls = seen_tool_call_ids.normalize_batch(response.tool_calls);
    }
    let usage = response.usage.clone();
    let has_tool_calls = !response.tool_calls.is_empty();

    // --- 12. Record usage (host callback) ---
    // The response's NATURAL stop reason rides the callback (before any
    // forced stop is applied): the hard-budget grace decision in the
    // turn-flow closure needs to distinguish "the model ended the step in
    // tool calls" (grace step so it can write a final message) from a
    // natural end (stop immediately). Same for the 1-based step number —
    // the grace is only granted while the turn's step budget has room.
    let natural_stop = derive_step_stop_reason(&response.stop_reason, has_tool_calls);
    let mut stop_turn_after_usage = false;
    if let Some(cb) = record_step_usage {
        let result = cb(usage.clone(), natural_stop.clone(), step as usize).await?;
        if result == Some(true) {
            stop_turn_after_usage = true;
        }
    }

    // --- 12b. Persist step usage to the wire log (best-effort) ---
    // The model field carries the step's ALIAS (M1) when the resolver
    // reported one — TS parity (the TS kernel records under
    // `config.model`); the raw upstream name only serves resolvers with
    // no alias notion (spec 11 A13).
    if let Some(recorder) = wire_recorder {
        recorder
            .record_op(WireOp::UsageRecord {
                model: model_name.to_string(),
                usage: serde_json::json!({
                    "inputTokens": usage.input_tokens,
                    "outputTokens": usage.output_tokens,
                    "cacheReadTokens": usage.cache_read_tokens,
                    "cacheCreationTokens": usage.cache_creation_tokens,
                }),
                usage_scope: None,
            })
            .await;
    }

    // --- 13. Derive step stop reason ---
    let stop_reason = natural_stop;

    // --- 14. post_llm_request hook (fire-and-forget observer) ---
    hooks.post_llm_request(&response);

    // --- 14b. Empty-response guard (turn-scheduling US1.4 / SDR-002 /
    // ADR-002) ---
    // A step that delivered NOTHING (no text, no thinking, no tool calls)
    // under any stop shape that settles as "completed" on the wire — every
    // non-tool-use, non-filtered stop reason (EndTurn, Unknown, MaxTokens,
    // Paused all render "completed" in `turn_stop_reason_wire`) — is
    // anomalous and never a legitimate turn completion. Surface it as the
    // dedicated error so the step-level retry service re-enqueues the step;
    // a drained budget fails the turn explicitly (with the wire-visible
    // marker appended by `run_turn`) instead of silently completing it.
    // Cancellation is excluded — an interrupted stream takes the abort path
    // (its delivered-partial-output closure is 方式 B); a cancel that races
    // past the `interrupted` read is caught by the step-end cancel check.
    // Filtered is excluded — the provider already said content was removed,
    // and the turn settles "filtered", not "completed". The empty attempt
    // appends nothing to memory, so a retry reuses the identical request
    // prefix and the provider's prefix cache still hits. The guard runs
    // AFTER post_llm_request so response observers see every attempt.
    let empty_settling_as_completed = !interrupted
        && matches!(
            stop_reason,
            StepStopReason::EndTurn
                | StepStopReason::Unknown
                | StepStopReason::MaxTokens
                | StepStopReason::Paused
        )
        && response.text.is_empty()
        && think_text.is_empty()
        && response.tool_calls.is_empty();
    if empty_settling_as_completed {
        tracing::warn!(
            turn_id = turn_id,
            step = step,
            stop_reason = ?stop_reason,
            "empty LLM response (no text, no thinking, no tool calls); \
             surfacing as a step error for step-level retry"
        );
        return Err(EngineError::EmptyLlmResponse);
    }

    // --- 15. Dispatch recorded events from ChatResult. Loop events are
    // folded into memory under the lock, then persisted to the wire log
    // after it is released (recording is async) — order is preserved.
    let step_events = {
        let mut mem = memory.lock().unwrap_or_else(|e| e.into_inner());
        let mut events = Vec::new();
        // Think first, then text: the streaming providers send reasoning
        // before content (OpenAI/DeepSeek convention), and the live
        // projector renders parts in arrival order — the wire record must
        // preserve that order or a re-rendered session shows the thinking
        // block after the answer (the wire replay equivalence invariant).
        let has_delivered_output = !response.text.is_empty() || !think_text.is_empty();
        // One `ThinkPart` event per thinking block, in arrival order
        // (thinking-replay ADR-006: block granularity, so each block keeps its
        // own credential; a credential-only block rides an empty text).
        for block in think_blocks {
            let event = LoopEvent::ThinkPart {
                step_id: step_id.clone(),
                text: block.text,
                credentials: block.credentials,
            };
            mem.append_loop_event(event.clone());
            events.push(event);
        }
        if !response.text.is_empty() {
            let event = LoopEvent::ContentPart {
                step_id: step_id.clone(),
                text: response.text.clone(),
            };
            mem.append_loop_event(event.clone());
            events.push(event);
        }
        if interrupted && has_delivered_output {
            // 方式 B 取消闭合（方式 B cancellation closure): the stream was
            // cancelled after the user already saw (and we just recorded) a
            // partial answer. Append the interrupted anchor so the next
            // request keeps the delivered prefix and marks where it was cut,
            // instead of silently presenting the partial text as complete.
            let event = LoopEvent::ContentPart {
                step_id: step_id.clone(),
                text: interrupted_anchor_text(cancel).to_string(),
            };
            mem.append_loop_event(event.clone());
            events.push(event);
        }
        // (Tool calls are NOT recorded here: their `LoopEvent::ToolCall` and
        // the live `ToolCallStarted` carry the final — possibly
        // hook-rewritten — arguments, which are only known after the
        // prepare hooks adjudicate. The dispatch closure below records
        // them in provider order as each call settles. TS parity:
        // `dispatchToolCall` fires from `prepareToolCall`, not from the
        // response handling.)
        events
    };
    for event in &step_events {
        record_loop_event_wire(wire_recorder, event).await;
    }

    // --- 16-17. Tool call batch + effective stop reason ---
    let mut effective = stop_reason.clone();

    // If record_step_usage says stop, force EndTurn.
    if stop_turn_after_usage && effective == StepStopReason::ToolUse {
        effective = StepStopReason::EndTurn;
    }

    let mut stop_turn_from_tools = false;

    if effective == StepStopReason::ToolUse {
        // Mid-turn tool-batch guard (session-consistency invariant 2, spec
        // §2.2 ③): the LAST check before the batch's tool calls start
        // running — the exact boundary the spec names ("下个工具批前").
        // A tripped guard fails the step with `EngineError::Aborted`,
        // which the turn loop's `is_abort` branch folds into the 方式 B
        // append-only closure (the step's own content events are already
        // recorded above — the partial work stays durable). `None`
        // (every existing caller) is a no-op.
        if turn_abort_guard.is_some_and(|guard| !guard()) {
            tracing::warn!(
                turn_id = %turn_id,
                step = step,
                "turn-abort guard tripped before the tool batch; aborting the turn"
            );
            return Err(EngineError::Aborted(
                crate::loop_engine::shared::TURN_ABORTED_BY_GUARD_MESSAGE.to_string(),
            ));
        }

        // Dispatch: record each settled tool call — after preflight and the
        // prepare hooks (PreToolUse rewriting, authorization) have decided
        // its final arguments — into context memory, the wire log queue, and
        // the live event stream. The UI and the replayed session therefore
        // see the arguments the call actually runs with (TS parity:
        // `dispatchToolCall` publishes `tool.call.started` and records the
        // loop event with the effective args).
        let mut tool_call_events: Vec<LoopEvent> = Vec::new();
        // ADR-7: dispatch→result window per tool call (epoch-ms). Local to this
        // step: the map is written by the dispatch closure and read by the
        // completion arm below; ids are unique within a step (same lifecycle
        // assumption as the `names` map).
        let tool_start_ms: Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>> =
            Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let starts = Arc::clone(&tool_start_ms);
        let mut dispatch_tool_call = |record: &crate::tool_registry::DispatchedToolCall<'_>| {
            let event = LoopEvent::ToolCall {
                step_id: step_id.clone(),
                tool_call_id: record.tool_call_id.to_string(),
                tool_name: record.tool_name.to_string(),
                args: record.args.clone(),
            };
            memory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .append_loop_event(event.clone());
            tool_call_events.push(event);
            if let Some(cb) = live_callback {
                let now = crate::session::gates::now_ms();
                starts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(record.tool_call_id.to_string(), now);
                cb(LiveEvent::ToolCallStarted {
                    tool_name: record.tool_name.to_string(),
                    tool_call_id: record.tool_call_id.to_string(),
                    args: record.args.clone(),
                    started_at: now,
                });
            }
        };

        // Execute tool calls — under the ADR-006 `WaitingTool`
        // registration: one entry per batch, the tool's own deadline as
        // the owner fact (a bounded tool's timeout is the fact source;
        // an unbounded silent tool rides existence-liveness — the kind
        // window still applies, the best available fact for the class).
        let _tool_wait = wait_registry.as_ref().map(|registry| {
            registry.enter(WaitKind::WaitingTool, WaitSubject::Tool { deadline: None })
        });
        // Resolution runs against the table this request carried, not the
        // live registry: a tool that landed after the request went out is
        // not something the model could have called from it, and answering
        // such a call would credit the model with a reach it never had.
        let resolved_tools = tools.clone().with_frozen_table(step_tools.to_vec());
        let tool_results = execute_tool_calls(ExecuteToolCallsInputs {
            tool_calls: &response.tool_calls,
            tools: &resolved_tools,
            validators,
            turn_id,
            step,
            cancel,
            live_callback,
            hooks,
            dispatch: &mut dispatch_tool_call,
            wait_registry,
            turn_registry,
        })
        .await;

        // Persist the dispatched tool-call events (the memory appends
        // already happened inside the dispatch closure; the wire records
        // follow them, and precede the tool results below — the wire replay
        // equivalence invariant).
        for event in &tool_call_events {
            record_loop_event_wire(wire_recorder, event).await;
        }

        // Record tool results in memory, then persist them (order kept).
        let (tool_result_events, tool_injected_reminders) = {
            let mut mem = memory.lock().unwrap_or_else(|e| e.into_inner());
            let mut events = Vec::new();
            let mut injected_reminders = Vec::new();
            // Resolve each call id back to its tool name so the live
            // completion event can carry it (the wire `tool.result` name —
            // a consumer that missed the started event still attributes
            // the result to its tool). Unknown ids (orphaned results)
            // degrade to an empty name.
            let names: std::collections::HashMap<&str, &str> = response
                .tool_calls
                .iter()
                .map(|tc| (tc.id.as_str(), tc.name.as_str()))
                .collect();
            for (tool_call_id, result) in &tool_results {
                let event = LoopEvent::ToolResult {
                    tool_call_id: tool_call_id.clone(),
                    output: result.output.clone(),
                    is_error: result.is_error,
                    note: result.note.clone(),
                    entry_seq: None,
                };
                mem.append_loop_event(event.clone());
                events.push(event);
                if result.stop_turn {
                    stop_turn_from_tools = true;
                }
                // 当工具返回了注入内容时 (如 SkillTool), 以系统提醒的形式
                // 追加到上下文记忆中, 使模型能在下一步看到 skill 指令。
                // The reminder is ALSO collected for the wire record below —
                // a session restored from the wire log must see the same
                // reminder the live session appended (the wire replay
                // equivalence invariant, ADR-009). (When several results
                // are pending the memory append defers to the exchange
                // close; the record follows the append, so the common
                // single-result case replays at the identical position.)
                if let Some(ref injection) = result.injection {
                    mem.append_system_reminder(injection.clone());
                    injected_reminders.push(injection.clone());
                }
                // Emit live event so the UI can show "tool completed".
                if let Some(cb) = live_callback {
                    let started = starts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(tool_call_id.as_str())
                        .unwrap_or_else(crate::session::gates::now_ms);
                    cb(LiveEvent::ToolCallCompleted {
                        tool_call_id: tool_call_id.clone(),
                        tool_name: names
                            .get(tool_call_id.as_str())
                            .copied()
                            .unwrap_or_default()
                            .to_string(),
                        is_error: result.is_error,
                        output: result.output.clone(),
                        duration_ms: crate::session::gates::now_ms().saturating_sub(started),
                    });
                }
            }
            (events, injected_reminders)
        };
        // Arm the latch: this batch is banked. A settle arm that took the
        // turn's close over waits for it before confessing, so a result that
        // WAS produced can never be re-worded as "outcome unknown". Set
        // here (after the append, on a step that had tool calls) — never
        // earlier and never on a step without a batch.
        memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mark_tool_batch_banked();
        for event in &tool_result_events {
            record_loop_event_wire(wire_recorder, event).await;
        }
        record_system_reminders(wire_recorder, &tool_injected_reminders).await;

        if stop_turn_from_tools {
            effective = StepStopReason::EndTurn;
        }
    } else if matches!(
        effective,
        StepStopReason::Paused | StepStopReason::Unknown | StepStopReason::MaxTokens
    ) && has_tool_calls
    {
        // Model stopped before tool execution could begin — record
        // unexecuted synthetic results. The events are returned so they can
        // be persisted after the memory lock is released.
        let unexecuted_events = {
            let mut mem = memory.lock().unwrap_or_else(|e| e.into_inner());
            record_unexecuted_tool_calls(&response.tool_calls, &step_id, &mut mem)
        };
        for event in &unexecuted_events {
            record_loop_event_wire(wire_recorder, event).await;
        }
    }

    // --- 18. Dispatch StepEnd ---
    let step_end = LoopEvent::StepEnd {
        step_id: step_id.clone(),
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_creation_tokens: usage.cache_creation_tokens,
    };
    memory
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .append_loop_event(step_end.clone());
    record_loop_event_wire(wire_recorder, &step_end).await;

    // --- 19. after_step hook ---
    let after_ctx = AfterStepContext {
        turn_id: turn_id.to_string(),
        step,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_creation_tokens: usage.cache_creation_tokens,
        stop_reason: format!("{:?}", effective),
    };
    let after_result = hooks.after_step(after_ctx).await?;
    let stop_turn_after_step = after_result.stop_turn;

    // --- 20. Cancel check ---
    cancel.check()?;

    // --- 21. Return StepResult ---
    let final_stop_reason = if stop_turn_after_step && effective == StepStopReason::ToolUse {
        StepStopReason::EndTurn
    } else {
        effective
    };

    Ok(StepResult {
        usage,
        stop_reason: final_stop_reason,
        media_degraded_resend_used: media_degraded_used,
        media_stripped_resend_used: media_stripped_used,
    })
}

/// Persist a loop event to the wire log as a `context.append_loop_event` op.
///
/// No-op when no recorder is installed; failures are swallowed by the
/// recorder (best-effort persistence never fails the engine loop).
pub(crate) async fn record_loop_event_wire(
    wire_recorder: Option<&dyn WireOpRecorder>,
    event: &LoopEvent,
) {
    if let Some(recorder) = wire_recorder {
        recorder
            .record_op(WireOp::ContextAppendLoopEvent {
                event: event.to_wire_value(),
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    // layer: T0
    use super::*;
    use crate::hooks::NoopHooks;
    use crate::llm::{LlmEvent, LlmEventStream, ModelCapability};
    use crate::message::ContentPart;
    use crate::tool::{ExecutionPlan, Tool, ToolExecution, ToolInputDisplay, ToolResult};
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    /// An LLM stub that replays scripted event batches in FIFO order, one
    /// per `chat()` call — the same shape `retry.rs`'s tests use.
    struct ScriptedLlm {
        outcomes: Mutex<Vec<Vec<LlmEvent>>>,
        chat_calls: AtomicU32,
    }

    impl ScriptedLlm {
        fn new(outcomes: Vec<Vec<LlmEvent>>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes),
                chat_calls: AtomicU32::new(0),
            }
        }
    }

    impl Llm for ScriptedLlm {
        fn system_prompt(&self) -> &str {
            ""
        }
        fn model_name(&self) -> &str {
            "scripted"
        }
        fn capability(&self) -> &ModelCapability {
            static CAP: std::sync::OnceLock<ModelCapability> = std::sync::OnceLock::new();
            CAP.get_or_init(ModelCapability::default)
        }
        fn chat(&self, _params: LlmChatParams) -> EngineResult<LlmEventStream> {
            self.chat_calls.fetch_add(1, Ordering::SeqCst);
            let mut queue = self.outcomes.lock().unwrap();
            let events = queue.remove(0);
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }

    /// A tool that succeeds immediately and echoes its `message` argument —
    /// the minimal `Tool` impl the batch can dispatch.
    struct EchoTool;

    impl Tool for EchoTool {
        fn name(&self) -> &str {
            "Echo"
        }
        fn description(&self) -> &str {
            "Echoes back the input"
        }
        fn parameters(&self) -> &Value {
            static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
            SCHEMA.get_or_init(|| {
                json!({
                    "type": "object",
                    "properties": { "message": { "type": "string" } },
                    "required": ["message"]
                })
            })
        }
        fn resolve_execution(&self, input: Value) -> EngineResult<ToolExecution> {
            let msg = input
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("no message")
                .to_string();
            Ok(ToolExecution::Runnable {
                plan: ExecutionPlan {
                    accesses: Vec::new(),
                    display: ToolInputDisplay::Generic {
                        summary: crate::session::approval_payload::NonEmptyString::new(format!(
                            "Echo: {msg}"
                        ))
                        .expect("summary carries a literal prefix"),
                    },
                    approval_rule: "Echo".to_string(),
                    stop_batch_after_this: false,
                },
                execute: Box::new(move |_ctx| Box::pin(async move { ToolResult::success(msg) })),
            })
        }
    }

    /// Records tool names from each chat request — used to assert native-tier
    /// table projection at the step boundary.
    #[derive(Default)]
    struct RecordingToolsLlm {
        sent_tool_names: Mutex<Vec<Vec<String>>>,
        native_tier: bool,
    }

    impl RecordingToolsLlm {
        fn sent_tool_names(&self) -> Vec<Vec<String>> {
            self.sent_tool_names.lock().unwrap().clone()
        }
    }

    impl Llm for RecordingToolsLlm {
        fn system_prompt(&self) -> &str {
            ""
        }
        fn model_name(&self) -> &str {
            "recording-tools"
        }
        fn capability(&self) -> &ModelCapability {
            static CAP_FALSE: std::sync::OnceLock<ModelCapability> = std::sync::OnceLock::new();
            static CAP_TRUE: std::sync::OnceLock<ModelCapability> = std::sync::OnceLock::new();
            if self.native_tier {
                CAP_TRUE.get_or_init(|| ModelCapability {
                    dynamically_loaded_tools: true,
                    ..ModelCapability::default()
                })
            } else {
                CAP_FALSE.get_or_init(ModelCapability::default)
            }
        }
        fn chat(&self, params: LlmChatParams) -> EngineResult<LlmEventStream> {
            self.sent_tool_names
                .lock()
                .unwrap()
                .push(params.tools.iter().map(|tool| tool.name.clone()).collect());
            Ok(Box::pin(futures::stream::iter(vec![
                LlmEvent::TextPart {
                    text: "done".to_string(),
                },
                LlmEvent::Done {
                    stop_reason: "completed".to_string(),
                },
            ])))
        }
    }

    /// An LLM stub that reports the Kimi injection style — the transport
    /// anchor the first-turn gate keys on — and records the tool choice of
    /// every request it is handed.
    #[derive(Default)]
    struct TrailingSystemLlm {
        sent_choices: Mutex<Vec<Option<crate::llm::ToolChoice>>>,
    }

    impl TrailingSystemLlm {
        fn sent_choices(&self) -> Vec<Option<crate::llm::ToolChoice>> {
            self.sent_choices.lock().unwrap().clone()
        }
    }

    impl Llm for TrailingSystemLlm {
        fn system_prompt(&self) -> &str {
            ""
        }
        fn model_name(&self) -> &str {
            "kimi-trailing"
        }
        fn capability(&self) -> &ModelCapability {
            static CAP: std::sync::OnceLock<ModelCapability> = std::sync::OnceLock::new();
            CAP.get_or_init(ModelCapability::default)
        }
        fn chat_injection_style(&self) -> crate::llm::ChatInjectionStyle {
            crate::llm::ChatInjectionStyle::TrailingSystem
        }
        fn chat(&self, params: LlmChatParams) -> EngineResult<LlmEventStream> {
            self.sent_choices.lock().unwrap().push(params.tool_choice);
            Ok(Box::pin(futures::stream::iter(vec![
                LlmEvent::TextPart {
                    text: "done".to_string(),
                },
                LlmEvent::Done {
                    stop_reason: "completed".to_string(),
                },
            ])))
        }
    }

    fn tool_use_stream(calls: &[(&str, &str, &str)]) -> Vec<LlmEvent> {
        let mut events = Vec::new();
        for (name, message, call_id) in calls {
            events.push(LlmEvent::ToolCall {
                tool: name.to_string(),
                args: json!({ "message": message }),
                call_id: call_id.to_string(),
            });
        }
        events.push(LlmEvent::Done {
            stop_reason: "tool_calls".to_string(),
        });
        events
    }

    /// The tool-call ids recorded into memory across the whole turn —
    /// `LoopEvent::ToolCall` appends, in happening order.
    fn recorded_tool_call_ids(memory: &ContextMemory) -> Vec<String> {
        memory
            .history()
            .iter()
            .flat_map(|row| row.message.tool_calls.iter().map(|tc| tc.id.clone()))
            .collect()
    }

    /// The tool-call ids observed on the live stream (what the web's
    /// subagent panel keys its step cards by).
    fn live_started_ids(events: &[LiveEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                LiveEvent::ToolCallStarted { tool_call_id, .. } => Some(tool_call_id.clone()),
                _ => None,
            })
            .collect()
    }

    struct StepHarness {
        memory: Arc<Mutex<ContextMemory>>,
        tools: ToolManager,
        live_events: Arc<Mutex<Vec<LiveEvent>>>,
    }

    impl StepHarness {
        fn new() -> Self {
            let mut tools = ToolManager::new();
            tools.register_builtin(Arc::new(EchoTool));
            // The harness stands for an agent whose registry hands its
            // builtins to the model: without an active set the table is empty
            // and the step's table gate (the turn's resolution view) refuses
            // every call before the tool runs.
            tools.enable_all_registered();
            let live_events = Arc::new(Mutex::new(Vec::new()));
            Self {
                memory: Arc::new(Mutex::new(ContextMemory::new())),
                tools,
                live_events,
            }
        }

        fn live_callback(&self) -> LiveEventCallback {
            let sink = Arc::clone(&self.live_events);
            Arc::new(move |event: LiveEvent| {
                sink.lock().unwrap().push(event);
            })
        }

        async fn run_step(&self, llm: &dyn Llm, seen_ids: &mut ToolCallIdRegistry, step: u32) {
            self.run_step_with_first_turn(llm, seen_ids, step, false)
                .await;
        }

        /// Run one step, choosing whether it belongs to the session's first
        /// turn — the input the first-turn tool-choice gate reads.
        async fn run_step_with_first_turn(
            &self,
            llm: &dyn Llm,
            seen_ids: &mut ToolCallIdRegistry,
            step: u32,
            first_turn: bool,
        ) {
            let mut validators = ValidatorCache::new();
            let hooks = NoopHooks;
            let cancel = crate::cancel::CancelToken::new();
            let message_builders = MessageBuilders::from_shared_memory(Arc::clone(&self.memory));
            let live_callback = self.live_callback();
            let _result = execute_loop_step(TurnStepDeps {
                llm,
                hooks: &hooks,
                tools: &self.tools,
                validators: &mut validators,
                memory: Arc::clone(&self.memory),
                cancel: &cancel,
                turn_id: "turn-id-norm",
                step,
                message_builders: &message_builders,
                media_degraded_active: false,
                media_stripped_active: false,
                max_retry_attempts: 3,
                live_callback: Some(&live_callback),
                record_step_usage: None,
                wire_recorder: None,
                model_alias: None,
                turn_abort_guard: None,
                cache_root_id: None,
                wait_registry: None,
                seen_tool_call_ids: seen_ids,
                tools_snapshot: &mut ToolsSnapshotLog::default(),
                turn_registry: None,
                first_turn,
                usage_sink: None,
            })
            .await
            .expect("the scripted step must succeed");
        }
    }

    // -- first-turn tool choice (ADR-10-R3) --------------------------------

    #[test]
    fn should_force_a_tool_call_when_trailing_system_disclosure_meets_the_first_turn() {
        // Given the TrailingSystem transport line, disclosure on, a table that
        // carries the `select_tools` entry point, the session's first turn and
        // its opening step
        // When the gate decides the tool choice
        let choice = first_turn_tool_choice(
            crate::llm::ChatInjectionStyle::TrailingSystem,
            true,
            true,
            true,
            0,
        );

        // Then the model is forced to call a tool — it must retrieve the
        // tools it cannot see before doing anything else
        assert_eq!(choice, Some(crate::llm::ToolChoice::Required));
    }

    #[test]
    fn should_not_force_a_tool_call_when_the_transport_is_append_only() {
        // Given every other Chat Completions line (no declaration anchor)
        let choice = first_turn_tool_choice(
            crate::llm::ChatInjectionStyle::AppendOnly,
            true,
            true,
            true,
            0,
        );

        // Then nothing is forced — the fallback tier is unchanged behaviour
        assert_eq!(choice, None);
    }

    #[test]
    fn should_not_force_a_tool_call_when_disclosure_is_off() {
        // Given the disclosure switch off: every MCP tool is already visible
        // and the entry point is not in the table
        let choice = first_turn_tool_choice(
            crate::llm::ChatInjectionStyle::TrailingSystem,
            false,
            true,
            true,
            0,
        );

        // Then nothing is forced — there is no directory to retrieve
        assert_eq!(choice, None);
    }

    #[test]
    fn should_not_force_a_tool_call_when_the_table_has_no_select_tools_entry_point() {
        // Given disclosure on with only RESIDENT MCP servers: every MCP tool
        // is already in the table, so the registry pins no entry point
        let choice = first_turn_tool_choice(
            crate::llm::ChatInjectionStyle::TrailingSystem,
            true,
            false,
            true,
            0,
        );

        // Then nothing is forced — there is nothing to retrieve, and a
        // required call would make the model fake one against tools it can
        // already see
        assert_eq!(choice, None);
    }

    #[test]
    fn should_not_force_a_tool_call_when_the_turn_is_not_the_first() {
        // Given a later turn of the same session
        let choice = first_turn_tool_choice(
            crate::llm::ChatInjectionStyle::TrailingSystem,
            true,
            true,
            false,
            0,
        );

        // Then nothing is forced — the first turn already retrieved
        assert_eq!(choice, None);
    }

    #[test]
    fn should_not_force_a_tool_call_when_the_step_is_not_the_opening_one() {
        // Given the first turn's second step (index 1)
        let choice = first_turn_tool_choice(
            crate::llm::ChatInjectionStyle::TrailingSystem,
            true,
            true,
            true,
            1,
        );

        // Then nothing is forced — forcing every step of the turn would
        // break the model's ability to answer without a tool
        assert_eq!(choice, None);
    }

    #[tokio::test]
    async fn should_offer_deferred_mcp_tools_only_when_the_model_declares_a_native_disclosure_tier()
    {
        let mut harness = StepHarness::new();
        harness.tools.register_mcp_tool(
            "s".to_string(),
            Arc::new(crate::tool::RpcTool::new(
                "Read",
                "Deferred MCP tool",
                json!({ "type": "object", "properties": {} }),
                crate::reverse_rpc::ReverseRpcSlot::new(std::sync::RwLock::new(None)),
            )),
        );
        harness.tools.set_disclosure(true);
        harness.tools.enable_all_registered();

        let fallback = RecordingToolsLlm::default();
        harness
            .run_step(&fallback, &mut ToolCallIdRegistry::default(), 1)
            .await;
        assert_eq!(
            fallback.sent_tool_names(),
            vec![vec!["Echo".to_string()]],
            "fallback tier omits unloaded MCP tools"
        );

        let native = RecordingToolsLlm {
            native_tier: true,
            ..RecordingToolsLlm::default()
        };
        harness
            .run_step(&native, &mut ToolCallIdRegistry::default(), 1)
            .await;
        assert_eq!(
            native.sent_tool_names(),
            vec![vec!["Echo".to_string(), "Read".to_string()]],
            "native tier includes every eligible MCP row"
        );
    }

    #[tokio::test]
    async fn should_force_a_tool_call_on_the_first_step_when_the_session_opens_with_a_trailing_line()
     {
        // Given a step harness whose registry runs in disclosure mode with a
        // loadable MCP tool and the real `select_tools` entry point (the
        // production shape — the registry pins the entry point only for a
        // tool it can actually load), and a TrailingSystem adapter
        let mut harness = StepHarness::new();
        harness.tools.register_mcp_tool(
            "mcp-x".to_string(),
            Arc::new(crate::tool::RpcTool::new(
                "mcp__x__y",
                "A loadable MCP tool",
                json!({ "type": "object", "properties": {} }),
                crate::reverse_rpc::ReverseRpcSlot::new(std::sync::RwLock::new(None)),
            )),
        );
        harness
            .tools
            .register_builtin(Arc::new(crate::tools::SelectToolsTool::new(
                std::sync::Weak::new(),
                Arc::new(std::sync::Mutex::new(
                    crate::tool_select::ToolSelectService::new(),
                )),
            )));
        harness.tools.set_disclosure(true);
        harness.tools.enable_all_registered();
        let llm = TrailingSystemLlm::default();
        let mut seen_ids = ToolCallIdRegistry::default();

        // When the first turn's opening step runs
        harness
            .run_step_with_first_turn(&llm, &mut seen_ids, 1, true)
            .await;

        // Then the request it sent forced a tool call
        let sent = llm.sent_choices();
        assert_eq!(sent, vec![Some(crate::llm::ToolChoice::Required)]);
    }

    #[tokio::test]
    async fn should_leave_the_tool_choice_unset_when_only_resident_servers_are_configured() {
        // Given a step harness in disclosure mode whose only MCP server is
        // resident — its tool is a table member, nothing is loadable, and so
        // the registry pins no `select_tools` entry point
        let mut harness = StepHarness::new();
        harness
            .tools
            .register_mcp_tool("mcp-resident".to_string(), Arc::new(EchoTool));
        harness.tools.set_disclosure(true);
        harness
            .tools
            .set_resident_servers(vec!["mcp-resident".to_string()]);
        let llm = TrailingSystemLlm::default();
        let mut seen_ids = ToolCallIdRegistry::default();

        // When the first turn's opening step runs
        harness
            .run_step_with_first_turn(&llm, &mut seen_ids, 1, true)
            .await;

        // Then the request carries no tool-choice field: with nothing to
        // retrieve, forcing a call would only make the model fake one
        assert_eq!(llm.sent_choices(), vec![None]);
    }

    #[tokio::test]
    async fn should_leave_the_tool_choice_unset_on_the_second_step_of_the_first_turn() {
        // Given the same first turn, now on its second step
        let mut harness = StepHarness::new();
        harness
            .tools
            .register_mcp_tool("mcp-x".to_string(), Arc::new(EchoTool));
        harness.tools.set_disclosure(true);
        let llm = TrailingSystemLlm::default();
        let mut seen_ids = ToolCallIdRegistry::default();

        harness
            .run_step_with_first_turn(&llm, &mut seen_ids, 2, true)
            .await;

        // Then the request carries no tool-choice field at all
        assert_eq!(llm.sent_choices(), vec![None]);
    }

    #[tokio::test]
    async fn should_leave_the_tool_choice_unset_on_a_later_turn_when_the_transport_is_trailing() {
        // Given a second turn of the session (the first already retrieved)
        let mut harness = StepHarness::new();
        harness
            .tools
            .register_mcp_tool("mcp-x".to_string(), Arc::new(EchoTool));
        harness.tools.set_disclosure(true);
        let llm = TrailingSystemLlm::default();
        let mut seen_ids = ToolCallIdRegistry::default();

        harness
            .run_step_with_first_turn(&llm, &mut seen_ids, 1, false)
            .await;

        // Then nothing is forced — the cached prefix stays untouched
        assert_eq!(llm.sent_choices(), vec![None]);
    }

    #[tokio::test]
    async fn should_assign_distinct_ids_when_the_provider_reuses_one_across_steps() {
        // Given a provider that reuses the SAME call id for two tool calls
        // in consecutive steps (the e2e fake provider's `call_<tool>` shape)
        let llm = ScriptedLlm::new(vec![
            tool_use_stream(&[("Echo", "first", "call_Echo")]),
            tool_use_stream(&[("Echo", "second", "call_Echo")]),
            vec![
                LlmEvent::TextPart {
                    text: "done".to_string(),
                },
                LlmEvent::Done {
                    stop_reason: "completed".to_string(),
                },
            ],
        ]);
        let harness = StepHarness::new();
        let mut seen_ids = ToolCallIdRegistry::default();

        // When the steps run against the same per-run registry
        harness.run_step(&llm, &mut seen_ids, 1).await;
        harness.run_step(&llm, &mut seen_ids, 2).await;

        // Then the two calls carry DISTINCT ids in memory (two cards, not
        // one card refreshed in place), the first keeps the provider's id,
        // and the second is minted by the engine.
        let ids = recorded_tool_call_ids(&harness.memory.lock().unwrap());
        assert_eq!(ids.len(), 2, "two tool calls must record two entries");
        assert_eq!(
            ids[0], "call_Echo",
            "the first use of a provider id passes through unchanged"
        );
        assert_ne!(
            ids[1], ids[0],
            "the reused id must be minted to a distinct one"
        );
        assert!(
            seen_ids.contains(&ids[1]),
            "the minted id must be registered as seen"
        );
    }

    #[tokio::test]
    async fn should_assign_distinct_ids_when_the_provider_reuses_one_within_a_batch() {
        // Given a provider that reuses the same id TWICE in one response
        let llm = ScriptedLlm::new(vec![tool_use_stream(&[
            ("Echo", "first", "call_dup"),
            ("Echo", "second", "call_dup"),
        ])]);
        let harness = StepHarness::new();
        let mut seen_ids = ToolCallIdRegistry::default();

        harness.run_step(&llm, &mut seen_ids, 1).await;

        // Then both calls carry distinct ids — the batch's dedup pairing
        // (result → call) keys by id, so a within-response duplicate would
        // otherwise collapse the second call onto the first.
        let ids = recorded_tool_call_ids(&harness.memory.lock().unwrap());
        assert_eq!(ids.len(), 2, "two tool calls must record two entries");
        assert_eq!(ids[0], "call_dup");
        assert_ne!(ids[1], ids[0]);
    }

    #[tokio::test]
    async fn should_mint_an_id_when_the_provider_sends_an_empty_one() {
        // Given a provider whose tool call carries an empty id (a malformed
        // or permissive gateway)
        let llm = ScriptedLlm::new(vec![tool_use_stream(&[("Echo", "hello", "")])]);
        let harness = StepHarness::new();
        let mut seen_ids = ToolCallIdRegistry::default();

        harness.run_step(&llm, &mut seen_ids, 1).await;

        // Then the empty id is replaced by an engine-minted non-empty id
        let ids = recorded_tool_call_ids(&harness.memory.lock().unwrap());
        assert_eq!(ids.len(), 1);
        assert!(!ids[0].is_empty(), "an empty provider id must be minted");
    }

    #[tokio::test]
    async fn should_pass_a_unique_provider_id_through_unchanged() {
        // Given a well-behaved provider that mints unique ids per call
        let llm = ScriptedLlm::new(vec![tool_use_stream(&[("Echo", "hello", "call_abc123")])]);
        let harness = StepHarness::new();
        let mut seen_ids = ToolCallIdRegistry::default();

        harness.run_step(&llm, &mut seen_ids, 1).await;

        // Then the id rides through the engine verbatim — the normal path
        // is untouched.
        let ids = recorded_tool_call_ids(&harness.memory.lock().unwrap());
        assert_eq!(ids, vec!["call_abc123".to_string()]);
    }

    #[tokio::test]
    async fn should_emit_the_normalized_ids_on_the_live_stream() {
        // Given a provider that reuses an id across two steps, and a live
        // consumer (the web subagent panel keys its step cards by this id)
        let llm = ScriptedLlm::new(vec![
            tool_use_stream(&[("Echo", "first", "call_Echo")]),
            tool_use_stream(&[("Echo", "second", "call_Echo")]),
        ]);
        let harness = StepHarness::new();
        let mut seen_ids = ToolCallIdRegistry::default();

        harness.run_step(&llm, &mut seen_ids, 1).await;
        harness.run_step(&llm, &mut seen_ids, 2).await;

        // Then the live ToolCallStarted events carry the SAME normalized
        // ids memory recorded — the id is the cross-face identity, so the
        // UI's fold and the journal stay joinable call-for-call.
        let live = harness.live_events.lock().unwrap().clone();
        let live_ids = live_started_ids(&live);
        let memory_ids = recorded_tool_call_ids(&harness.memory.lock().unwrap());
        assert_eq!(live_ids.len(), 2, "two started events must fire");
        assert_eq!(live_ids, memory_ids, "live and memory ids must agree");
    }

    #[tokio::test]
    async fn should_pair_each_result_with_its_own_call_when_ids_were_minted() {
        // Given a provider that reuses an id for two calls in one batch
        let llm = ScriptedLlm::new(vec![tool_use_stream(&[
            ("Echo", "first", "call_dup"),
            ("Echo", "second", "call_dup"),
        ])]);
        let harness = StepHarness::new();
        let mut seen_ids = ToolCallIdRegistry::default();

        harness.run_step(&llm, &mut seen_ids, 1).await;

        // Then every ToolCallCompleted lands on its own call: the memory
        // holds exactly two tool-result messages (one per call), not one
        // result silently dropped because a duplicate id was already
        // pending.
        let memory = harness.memory.lock().unwrap();
        let tool_result_rows = memory
            .history()
            .iter()
            .filter(|row| row.message.role == crate::message::Role::Tool)
            .collect::<Vec<_>>();
        assert_eq!(
            tool_result_rows.len(),
            2,
            "both duplicated-id calls must bank their own result"
        );
        let texts: Vec<String> = tool_result_rows
            .iter()
            .flat_map(|row| {
                row.message.content.iter().filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.clone()),
                    _ => None,
                })
            })
            .collect();
        assert!(texts.contains(&"first".to_string()), "texts were {texts:?}");
        assert!(
            texts.contains(&"second".to_string()),
            "texts were {texts:?}"
        );
    }
}
