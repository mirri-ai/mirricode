//! Tool execution pipeline.
//!
//! The full pipeline: preflight → prepare → schedule → finalize.
//!
//! ## Preflight ([`preflight_tool_call`])
//! Synchronous: parse args, find tool, convert args (alias remap + numeric
//! coercion), validate against JSON Schema. Produces a [`ValidatedToolCall`]
//! or a [`RejectedToolCall`].
//!
//! ## Prepare ([`prepare_tool_call`])
//! Async: run `prepare_tool_execution` hook, `rewrite_tool_input` hook,
//! `resolve_execution` (tool builds its plan), then `authorize_tool_execution`
//! hook (permission gate). Produces a [`PreparedToolCall`], [`BlockedToolCall`],
//! or [`SyntheticToolCall`].
//!
//! ## Execute + Finalize ([`execute_tool_batch`])
//! Async: schedule ready calls with conflict-aware concurrency, execute them,
//! then run `finalize_tool_result` hook on each result. Blocked and synthetic
//! results pass through the same gate — except synthetic cancellation
//! confessions, which bypass the hook entirely (see below). Returns
//! `(tool_call_id, ToolResult)` pairs.
//!
//! ## Confessions bypass the finalize hook
//! A synthetic cancellation confession ([`CANCELLED_BY_USER_STOP_NOTE`] on the
//! result's `note`) is never handed to `finalize_tool_result`: a hook must not
//! rewrite the engine's own account of the user's stop, plant an injection on
//! it, or turn it into a `stop_turn`. The cancelled turn's ending belongs to
//! the settle gate, not to tool semantics.

use std::sync::Arc;

use serde_json::Value;

use crate::cancel::CancelToken;
use crate::error::{EngineError, EngineResult};
use crate::hooks::{
    AuthorizeToolContext, AuthorizeToolResult, FinalizeToolContext, LoopHooks, PrepareToolContext,
    PrepareToolResult,
};
use crate::tool::{
    ExecutableToolContext, ExecutionPlan, Tool, ToolFuture, ToolProgressHandle, ToolResult,
};
use crate::tool_registry::arg_converter::convert_tool_args;
use crate::tool_registry::args_validator::ValidatorCache;
use crate::tool_registry::cancellation::{
    CANCELLED_BY_USER_STOP_NOTE, CancellationClass, cancellation_class_for_origin,
    not_started_confession,
};
use crate::tool_registry::scheduler::{PendingToolTask, schedule_and_execute};
use crate::tool_registry::{OffTableReason, ToolManager};

// ---------------------------------------------------------------------------
// Preflight types and function
// ---------------------------------------------------------------------------

/// Result of preflight validation.
pub enum PreflightResult {
    /// The tool call passed validation and is ready for preparation.
    Valid(ValidatedToolCall),
    /// The tool call was rejected (tool not found, invalid args).
    Rejected(RejectedToolCall),
    /// The call was expanded to the `CallDynamicTool` shape (SDR-016): a
    /// bare or qualified MCP name under the active façade, rewritten to
    /// the entry point before validation so it flows the same schema,
    /// authorize, and execution path an explicit façade call takes.
    ExpandedAsDynamic(ValidatedToolCall),
}

/// A validated tool call ready for the prepare phase.
pub struct ValidatedToolCall {
    /// The resolved tool implementation.
    pub tool: Arc<dyn Tool>,
    /// Parsed, converted, and validated arguments.
    pub args: Value,
    /// The tool call ID from the LLM.
    pub tool_call_id: String,
}

/// A tool call that was rejected during preflight.
pub struct RejectedToolCall {
    /// The requested tool name (may not exist in the registry).
    pub tool_name: String,
    /// The tool call ID from the LLM.
    pub tool_call_id: String,
    /// The rejection reason (not found, invalid args, etc.).
    pub error: String,
}

/// Preflight validation: parse args, find tool, convert args, validate args.
///
/// This is synchronous and does not perform any I/O. It:
/// 1. Parses `raw_args` as JSON (lenient: parse failure → empty object)
/// 2. Looks up the tool in the registry (builtin → user → MCP)
/// 3. Converts args (alias remapping, numeric coercion)
/// 4. Validates args against the tool's JSON Schema
///
/// A name that is missing from this turn's table but present somewhere in
/// the registry is refused with the advice its reason calls for (see
/// [`off_table_rejection`]) rather than a bare not-found: under progressive
/// disclosure most off-table names are tools the model simply has not loaded,
/// and "not found" would teach it the tool does not exist.
pub fn preflight_tool_call(
    tool_name: &str,
    raw_args: &str,
    tool_call_id: &str,
    tools: &ToolManager,
    validators: &mut ValidatorCache,
) -> PreflightResult {
    // Parse args (lenient: parse failure → {})
    let mut args: Value =
        serde_json::from_str(raw_args).unwrap_or_else(|_| Value::Object(Default::default()));

    // Find tool. A name missing from the table is not necessarily unknown:
    // under progressive disclosure it is usually a registered tool the model
    // has not loaded yet, and the rejection must say which of the two it is
    // (see `off_table_rejection`).
    //
    // Under the active façade, a bare local name or a qualified `mcp__…`
    // name the model called directly (SDR-016) is expanded to the
    // `CallDynamicTool` shape first: the misdirected call then flows the
    // exact same validate → expand → authorize path an explicit façade call
    // takes, instead of burning a turn on a rejection the model has to
    // re-try. The gate is the NAME resolving to an MCP registration — not
    // table membership: under the façade the model's table never carries MCP
    // rows, so a live-registry hit for a qualified name is exactly the
    // misdirected shape this expansion exists for (on the turn's frozen
    // view the same call already misses `find_tool`). Ambiguous and
    // policy-blocked names are NOT expanded — they fall through to the
    // advised rejection.
    if tools.mcp_unified_facade_active()
        && tool_name != crate::tool_registry::CALL_DYNAMIC_TOOL_NAME
        && let Some((namespace, local)) = facade_expandable_target(tools, tool_name)
    {
        let facade_args = serde_json::json!({
            "namespace": namespace,
            "toolName": local,
            "arguments": args,
        });
        return match preflight_tool_call(
            crate::tool_registry::CALL_DYNAMIC_TOOL_NAME,
            &facade_args.to_string(),
            tool_call_id,
            tools,
            validators,
        ) {
            PreflightResult::Valid(valid) => PreflightResult::ExpandedAsDynamic(valid),
            // The façade tool's own schema rejection surfaces as a normal
            // rejection under the ORIGINAL name: the model never asked for
            // `CallDynamicTool`, so worded-for-façade errors would be
            // confusing. Expansion failures of the target (unknown,
            // policy-absent, not-in-turn) are deferred to prepare-time
            // expansion, which reports them against the pair.
            PreflightResult::Rejected(mut rejected) => {
                rejected.tool_name = tool_name.to_string();
                PreflightResult::Rejected(rejected)
            }
            PreflightResult::ExpandedAsDynamic(valid) => PreflightResult::ExpandedAsDynamic(valid),
        };
    }

    let tool = match tools.find_tool(tool_name) {
        Some(t) => t,
        None => {
            return PreflightResult::Rejected(RejectedToolCall {
                tool_name: tool_name.to_string(),
                tool_call_id: tool_call_id.to_string(),
                error: off_table_rejection(tools, tool_name),
            });
        }
    };

    // Convert args (alias remapping, numeric coercion)
    convert_tool_args(tool_name, tool.parameters(), &mut args);

    // Validate args
    match validators.get_or_create(tool_name, tool.parameters()) {
        Ok(validator) => {
            if let Err(err_msg) = validator.validate(&args) {
                return PreflightResult::Rejected(RejectedToolCall {
                    tool_name: tool_name.to_string(),
                    tool_call_id: tool_call_id.to_string(),
                    error: format!("Invalid args for tool {}: {}", tool_name, err_msg),
                });
            }
        }
        Err(e) => {
            // Schema compilation failed — skip validation but log warning
            tracing::warn!("Failed to compile schema for tool {}: {}", tool_name, e);
        }
    }

    PreflightResult::Valid(ValidatedToolCall {
        tool,
        args,
        tool_call_id: tool_call_id.to_string(),
    })
}

/// The rejection text for a tool name that does not resolve to this turn's
/// table.
///
/// This is the one place the engine decides what a missing tool means to the
/// model. A name the registry does not hold at all keeps the plain not-found
/// wording; a registered but off-table name gets the advice its
/// [`OffTableReason`] calls for, so the model can tell "load it" from "ask
/// the user" from "this name is shadowed".
fn off_table_rejection(tools: &ToolManager, tool_name: &str) -> String {
    if tools.mcp_unified_facade_active()
        && let Some((namespace, local)) = facade_hint_for_misnamed_call(tools, tool_name)
    {
        return format!(
            "Tool \"{tool_name}\" is not callable directly. Use CallDynamicTool with \
             namespace \"{namespace}\" and toolName \"{local}\" (discover tools with \
             GetDynamicTools first)."
        );
    }
    match tools.off_table_reason(tool_name) {
        Some(OffTableReason::NotLoaded) if tools.mcp_unified_facade_active() => {
            if let Some((namespace, local)) = facade_hint_for_qualified_name(tools, tool_name) {
                format!(
                    "Tool \"{tool_name}\" is not in the model tool table. Use CallDynamicTool with \
                     namespace \"{namespace}\" and toolName \"{local}\"."
                )
            } else {
                format!(
                    "Tool \"{tool_name}\" is not in the model tool table. Use GetDynamicTools to \
                     list MCP tools, then CallDynamicTool with `namespace` and `toolName`."
                )
            }
        }
        Some(OffTableReason::NotLoaded) => format!(
            "Tool \"{tool_name}\" is available but not loaded. Call select_tools with \
             \"{tool_name}\" to load it, then call it again."
        ),
        // A policy-blocked name has two different histories: it was loaded and
        // a policy now holds it back, or the policy never admitted it at all.
        // "Loaded but no longer active" would be a false statement of fact to
        // the second, so the wording follows the entry's load state.
        Some(OffTableReason::PolicyDenied) if tools.mcp_tool_is_loaded(tool_name) => format!(
            "Tool \"{tool_name}\" is loaded but no longer active: the current tool policy \
             blocks it. Ask the user to enable it before calling it again."
        ),
        Some(OffTableReason::PolicyDenied) => format!(
            "Tool \"{tool_name}\" is held back by the current tool policy, so it cannot be \
             loaded. Ask the user to enable it before calling it again."
        ),
        // Reachable when the name is shadowed: a builtin of the same name is
        // in force, or `select_tools` itself is not part of this turn's table.
        // (A server that stopped offering a tool, or one registered after the
        // request went out, is unknown to this view and keeps not-found.)
        Some(OffTableReason::Unavailable) => format!(
            "Tool \"{tool_name}\" is shadowed right now: a builtin tool of the same name is \
             in force. Call that builtin, or do not call this name again."
        ),
        None if tools.mcp_unified_facade_active() => {
            if let Some((namespace, local)) = facade_hint_for_misnamed_call(tools, tool_name) {
                format!(
                    "Tool \"{tool_name}\" not found. Did you mean MCP tool \"{local}\" in \
                     namespace \"{namespace}\"? Call GetDynamicTools, then CallDynamicTool — not \
                     bare tool names."
                )
            } else {
                format!(
                    "Tool \"{tool_name}\" not found. MCP tools are invoked via GetDynamicTools + \
                     CallDynamicTool (namespace + toolName), not bare names or qualified mcp__ keys."
                )
            }
        }
        None => format!("Tool \"{tool_name}\" not found"),
    }
}

fn facade_hint_for_qualified_name(
    tools: &ToolManager,
    qualified: &str,
) -> Option<(String, String)> {
    let server = tools.mcp_server_for_qualified(qualified)?;
    let local = qualified
        .rsplit_once("__")
        .map(|(_, tail)| tail.to_string())?;
    Some((server, local))
}

/// The `(namespace, local)` pair a misdirected call expands to under the
/// façade (SDR-016), when it resolves unambiguously to one registered,
/// non-Absent MCP tool.
///
/// A qualified `mcp__…` name is expandable when the registry holds it and the
/// policy does not refuse it. A bare local name is expandable only when
/// exactly one namespace serves it — a name two servers share stays
/// rejected with its advised wording, because silently routing it would pick
/// a server the model never named.
fn facade_expandable_target(tools: &ToolManager, name: &str) -> Option<(String, String)> {
    let (namespace, local) = if name.starts_with("mcp__") {
        let server = tools.mcp_server_for_qualified(name)?;
        let local = name.rsplit_once("__").map(|(_, tail)| tail.to_string())?;
        (server, local)
    } else {
        let servers = tools.find_mcp_servers_for_local_tool(name);
        if servers.len() != 1 {
            return None;
        }
        (servers.into_iter().next()?, name.to_string())
    };
    let qualified = tools.resolve_mcp_qualified_name(&namespace, &local)?;
    if tools.loadable_state(&qualified) == crate::tool_registry::LoadableState::Absent {
        return None;
    }
    Some((namespace, local))
}

fn facade_hint_for_misnamed_call(tools: &ToolManager, name: &str) -> Option<(String, String)> {
    if name.starts_with("mcp__") {
        return facade_hint_for_qualified_name(tools, name);
    }
    let servers = tools.find_mcp_servers_for_local_tool(name);
    if servers.len() == 1 {
        return Some((servers[0].clone(), name.to_string()));
    }
    None
}

// ---------------------------------------------------------------------------
// Prepare types and function
// ---------------------------------------------------------------------------

/// Result of preparing a tool call (after hooks + resolve_execution + authorize).
pub enum PrepareResult {
    /// The tool call is ready to execute.
    Ready(PreparedToolCall),
    /// The tool call was blocked by a hook.
    Blocked(BlockedToolCall),
    /// The tool call was replaced with a synthetic result by a hook.
    Synthetic(SyntheticToolCall),
}

/// A tool call that has been prepared and is ready to execute.
pub struct PreparedToolCall {
    /// The tool call ID from the LLM.
    pub tool_call_id: String,
    /// The tool name (for finalize hook context).
    pub tool_name: String,
    /// The (possibly hook-rewritten) arguments (for finalize hook context).
    pub args: serde_json::Value,
    /// The execution plan (accesses, display, approval rule).
    pub plan: ExecutionPlan,
    /// The execution closure (phase 2 of the two-phase Tool trait).
    pub execute: Box<dyn FnOnce(ExecutableToolContext) -> ToolFuture + Send>,
    /// Permission-gate metadata riding an approval into execution
    /// (ADR-010: the private-network exemption payload). `None` for the
    /// vast majority of calls.
    pub approval_metadata: Option<serde_json::Value>,
    /// The turn's registry, for a call whose tool changes the turn's own
    /// view (see [`crate::tool::TurnScope`]). Captured at prepare time so it
    /// travels with THIS call — never stored on the shared tool instance.
    pub turn_scope: Option<std::sync::Arc<dyn crate::tool::TurnScope>>,
    /// The kill mode the engine recorded for this call, from the registry
    /// that owns the tool's execution (see
    /// [`cancellation_class_for`](crate::tool_registry::cancellation_class_for)).
    /// Recorded here, where the tool is resolved, and carried onto
    /// [`PendingToolTask`] so the
    /// scheduler can word an abandonment without re-resolving the registry.
    /// This is a snapshot taken at prepare time — a registry change during
    /// the batch run does not re-compute it.
    pub cancellation_class: CancellationClass,
}

/// A tool call that was blocked during preparation.
pub struct BlockedToolCall {
    /// The tool call ID from the LLM.
    pub tool_call_id: String,
    /// The tool name (for finalize hook context).
    pub tool_name: String,
    /// The call's arguments (for finalize hook context).
    pub args: serde_json::Value,
    /// The block reason from the hook.
    pub reason: String,
}

/// A tool call that was replaced with a synthetic result.
pub struct SyntheticToolCall {
    /// The tool call ID from the LLM.
    pub tool_call_id: String,
    /// The tool name (for finalize hook context).
    pub tool_name: String,
    /// The call's arguments (for finalize hook context).
    pub args: serde_json::Value,
    /// The synthetic result.
    pub result: ToolResult,
}

/// Prepare a tool call: run hooks, resolve execution, authorize.
///
/// This is async and calls multiple hooks:
/// 1. `prepare_tool_execution` — dedup/block/synthetic
/// 2. `rewrite_tool_input` — modify args
/// 3. `resolve_execution` — tool builds its execution plan
/// 4. Cancellation check
/// 5. `authorize_tool_execution` — permission gate (block/synthetic)
///
/// `tools` resolves the call's kill class
/// ([`cancellation_class_for`](crate::tool_registry::cancellation_class_for))
/// from the registry that owns the tool, recorded on the prepared call.
pub async fn prepare_tool_call(
    valid: ValidatedToolCall,
    turn_id: &str,
    step: u32,
    cancel: &CancelToken,
    hooks: &dyn LoopHooks,
    tools: &ToolManager,
) -> EngineResult<PrepareResult> {
    prepare_tool_call_in_turn(valid, turn_id, step, cancel, hooks, tools, None).await
}

/// [`prepare_tool_call`] running inside a turn whose registry is
/// `turn_registry`.
///
async fn prepare_tool_call_with_turn(
    valid: ValidatedToolCall,
    turn_id: &str,
    step: u32,
    cancel: &CancelToken,
    hooks: &dyn LoopHooks,
    tools: &ToolManager,
    turn_registry: Option<crate::turn_flow::TurnToolHandles>,
) -> EngineResult<PrepareResult> {
    prepare_tool_call_in_turn(valid, turn_id, step, cancel, hooks, tools, turn_registry).await
}

async fn prepare_tool_call_in_turn(
    valid: ValidatedToolCall,
    turn_id: &str,
    step: u32,
    cancel: &CancelToken,
    hooks: &dyn LoopHooks,
    tools: &ToolManager,
    turn_registry: Option<crate::turn_flow::TurnToolHandles>,
) -> EngineResult<PrepareResult> {
    let ValidatedToolCall {
        tool,
        args,
        tool_call_id,
    } = valid;
    let mut tool = tool;
    let mut tool_name = tool.name().to_string();
    // The turn's registry rides the CALL, not the tool: `select_tools` is one
    // shared tool object, and a batch may run several of its calls
    // concurrently — a binding stored on the instance would be overwritten by
    // whichever call prepared last. The scope captured here belongs to this
    // call and is handed to it at execution (`ExecutableToolContext`).
    let turn_scope: Option<std::sync::Arc<dyn crate::tool::TurnScope>> =
        turn_registry.as_ref().map(|registry| {
            std::sync::Arc::new(crate::tool::TurnRegistry(Arc::clone(registry)))
                as std::sync::Arc<dyn crate::tool::TurnScope>
        });

    // 1. prepare_tool_execution hook
    let prepare_ctx = PrepareToolContext {
        turn_id: turn_id.to_string(),
        step,
        tool_call_id: tool_call_id.clone(),
        tool_name: tool_name.clone(),
        args: &args,
        cancel: cancel.clone(),
    };
    let mut effective_args = match hooks.prepare_tool_execution(prepare_ctx).await? {
        PrepareToolResult::Blocked { reason } => {
            return Ok(PrepareResult::Blocked(BlockedToolCall {
                tool_call_id,
                tool_name,
                args,
                reason,
            }));
        }
        PrepareToolResult::Synthetic { result } => {
            return Ok(PrepareResult::Synthetic(SyntheticToolCall {
                tool_call_id,
                tool_name,
                args,
                result,
            }));
        }
        PrepareToolResult::Allowed => args,
        // A hook rewrote the input (a PreToolUse hook's `updatedInput`) —
        // the rewritten args flow into the rewrite and execution phases.
        PrepareToolResult::Rewritten { args } => args,
    };

    // 2. rewrite_tool_input hook
    hooks.rewrite_tool_input(&tool_name, &mut effective_args)?;

    // 2b. MCP unified façade: expand CallDynamicTool → qualified MCP tool before
    // resolve_execution and authorization (same permission surface as a direct call).
    if tool_name == crate::tool_registry::CALL_DYNAMIC_TOOL_NAME {
        match crate::tools::mcp_facade::expand_call_dynamic_for_prepare(
            tools,
            turn_registry.as_ref(),
            &effective_args,
        ) {
            Ok(expanded) => {
                tool = expanded.tool;
                tool_name = expanded.qualified_name;
                effective_args = expanded.args;
            }
            Err(message) => {
                return Ok(PrepareResult::Synthetic(SyntheticToolCall {
                    tool_call_id,
                    tool_name: crate::tool_registry::CALL_DYNAMIC_TOOL_NAME.to_string(),
                    args: effective_args,
                    result: ToolResult::error(message),
                }));
            }
        }
    }

    // 3a. The table gate — defence in depth, not a live path. Every caller
    // today (`run_tool_batch`) hands preflight and prepare the SAME view, so
    // the two never disagree and this cannot fire. It is kept so that an
    // off-table call stays refusable if a future caller ever validates
    // against one view and prepares against another: the refusal is worded by
    // the same function preflight uses, so the model gets one story either
    // way.
    let served = tools.is_tool_served(&tool_name)
        || (tools.mcp_unified_facade_active()
            && tools
                .find_mcp_tool_for_facade_execution(&tool_name)
                .is_some());
    if !served {
        return Ok(PrepareResult::Synthetic(SyntheticToolCall {
            tool_call_id,
            tool_name: tool_name.clone(),
            args: effective_args,
            result: ToolResult::error(off_table_rejection(tools, &tool_name)),
        }));
    }

    // 3. resolve_execution (tool builds its execution plan)
    let execution = tool
        .resolve_execution(effective_args.clone())
        .map_err(|e| {
            EngineError::ToolExecutionFailed(format!(
                "Tool {} failed to resolve execution: {}",
                tool_name, e
            ))
        })?;

    let (plan, execute) = match execution {
        crate::tool::ToolExecution::Runnable { plan, execute } => (plan, execute),
        crate::tool::ToolExecution::Error(err) => {
            return Ok(PrepareResult::Synthetic(SyntheticToolCall {
                tool_call_id,
                tool_name,
                args: effective_args,
                result: ToolResult::error(err.message),
            }));
        }
    };

    // 4. Check cancellation
    if cancel.is_cancelled() {
        // The call was never started: the turn was stopped before this call
        // began. Settle it through the confession factory (not-starting
        // guard), so the wording is the engine's one account of a stop —
        // never a private message of this guard.
        return Ok(PrepareResult::Synthetic(SyntheticToolCall {
            tool_call_id,
            tool_name,
            args: effective_args,
            result: not_started_confession(),
        }));
    }

    // 5. authorize_tool_execution hook (permission gate)
    let auth_ctx = AuthorizeToolContext {
        turn_id: turn_id.to_string(),
        step,
        tool_call_id: tool_call_id.clone(),
        tool_name: tool_name.clone(),
        // ADR-015: the tool's own capability-category declaration — the
        // ReadOnly posture's judgment input (D-M2), carried from the
        // resolved tool so the authorize hook never re-derives it.
        tool_readonly: tool.readonly(),
        args: &effective_args,
        approval_rule: &plan.approval_rule,
        display: &plan.display,
        cancel: cancel.clone(),
    };
    let approval_metadata = match hooks.authorize_tool_execution(auth_ctx).await? {
        AuthorizeToolResult::Blocked { reason } => {
            return Ok(PrepareResult::Blocked(BlockedToolCall {
                tool_call_id,
                tool_name,
                args: effective_args,
                reason,
            }));
        }
        AuthorizeToolResult::Synthetic { result } => {
            return Ok(PrepareResult::Synthetic(SyntheticToolCall {
                tool_call_id,
                tool_name,
                args: effective_args,
                result,
            }));
        }
        AuthorizeToolResult::Approved { metadata } => metadata,
    };

    Ok(PrepareResult::Ready(PreparedToolCall {
        // Resolved from the same registry view that produced `tool` above,
        // so the kill class always describes the implementation this call
        // actually runs (a frozen turn view classifies off-table names as
        // `None` — generic — because it resolved no tool for them).
        cancellation_class: cancellation_class_for_origin(
            &tool_name,
            tools.execution_origin(&tool_name),
        ),
        tool_call_id,
        tool_name,
        args: effective_args,
        plan,
        execute,
        approval_metadata,
        turn_scope,
    }))
}

// ---------------------------------------------------------------------------
// Execute + Finalize function
// ---------------------------------------------------------------------------

/// Parameter object for `execute_tool_batch` — one argument instead of 9.
pub struct ExecuteToolBatchInputs<'a> {
    pub ready: Vec<PreparedToolCall>,
    pub blocked: Vec<BlockedToolCall>,
    pub synthetic: Vec<SyntheticToolCall>,
    pub turn_id: &'a str,
    pub step: u32,
    pub cancel: &'a CancelToken,
    pub live_callback: Option<&'a crate::loop_engine::LiveEventCallback>,
    pub hooks: &'a dyn LoopHooks,
    pub wait_registry: Option<&'a std::sync::Arc<crate::turn_flow::WaitRegistry>>,
    /// The turn's registry: the scope every call of this batch carries.
    pub turn_registry: Option<crate::turn_flow::TurnToolHandles>,
}

/// Execute a batch of tool calls: schedule, execute, finalize.
///
/// Takes the three output lists from the prepare phase:
/// - `ready` — calls that passed all hooks and are ready to execute
/// - `blocked` — calls blocked by a hook (produce error results)
/// - `synthetic` — calls replaced with a synthetic result by a hook
///
/// Ready calls are scheduled with conflict-aware concurrency via
/// [`schedule_and_execute`]. All results (blocked, synthetic, executed) are
/// then passed through the `finalize_tool_result` hook — except synthetic
/// cancellation confessions, which bypass it (a hook must never rewrite the
/// engine's account of the user's stop).
///
/// Returns `(tool_call_id, ToolResult)` pairs. The caller is responsible for
/// re-ordering by matching `tool_call_id` against the original provider order.
pub async fn execute_tool_batch(inputs: ExecuteToolBatchInputs<'_>) -> Vec<(String, ToolResult)> {
    let ExecuteToolBatchInputs {
        ready,
        blocked,
        synthetic,
        turn_id,
        step,
        cancel,
        live_callback,
        hooks,
        wait_registry,
        turn_registry,
    } = inputs;
    let mut results: Vec<(String, ToolResult)> = Vec::new();

    // Collect blocked results (error results)
    for b in blocked {
        results.push((
            b.tool_call_id.clone(),
            finalize_unless_confession(FinalizeUnlessConfessionInputs {
                tool_call_id: b.tool_call_id,
                tool_name: b.tool_name,
                args: b.args,
                result: ToolResult::error(b.reason),
                turn_id,
                step,
                cancel,
                hooks,
            })
            .await,
        ));
    }

    // Collect synthetic results
    for s in synthetic {
        results.push((
            s.tool_call_id.clone(),
            finalize_unless_confession(FinalizeUnlessConfessionInputs {
                tool_call_id: s.tool_call_id,
                tool_name: s.tool_name,
                args: s.args,
                result: s.result,
                turn_id,
                step,
                cancel,
                hooks,
            })
            .await,
        ));
    }

    // Schedule and execute ready calls
    // The turn scope every call of this batch carries (see `TurnScope`):
    // resolved once, shared by the batch's calls.
    let turn_scope: Option<std::sync::Arc<dyn crate::tool::TurnScope>> =
        turn_registry.as_ref().map(|registry| {
            std::sync::Arc::new(crate::tool::TurnRegistry(std::sync::Arc::clone(registry)))
                as std::sync::Arc<dyn crate::tool::TurnScope>
        });
    let tasks: Vec<PendingToolTask> = ready
        .into_iter()
        .map(|p| {
            let tool_call_id = p.tool_call_id.clone();
            let tool_name = p.tool_name.clone();
            // Wire the tool's live-update handle: each update sent through
            // `ctx.progress` becomes a `LiveEvent::ToolProgress` on the turn's
            // live callback. No callback → default no-op handle.
            let progress = live_callback.map(|cb| {
                let cb = std::sync::Arc::clone(cb);
                let sink_id = p.tool_call_id.clone();
                ToolProgressHandle::with_sink(std::sync::Arc::new(move |update| {
                    cb(crate::loop_engine::LiveEvent::ToolProgress {
                        tool_call_id: sink_id.clone(),
                        update,
                    });
                }))
            });
            let ctx = ExecutableToolContext {
                approval_metadata: p.approval_metadata.clone(),
                turn_id: turn_id.to_string(),
                tool_call_id: p.tool_call_id.clone(),
                cancel: cancel.clone(),
                progress: progress.unwrap_or_default(),
                wait_registry: wait_registry.cloned(),
                // S5: the turn's origin rides the tool context so the
                // Agent tool can propagate the lineage into its spawns.
                turn_origin: hooks.turn_origin(),
                // The call's own capture wins: a tool that changes the turn's
                // view must act on the registry ITS call was prepared for.
                turn_scope: p.turn_scope.clone().or_else(|| turn_scope.clone()),
            };
            PendingToolTask {
                tool_call_id,
                tool_name,
                args: p.args,
                accesses: p.plan.accesses.clone(),
                execute: p.execute,
                ctx,
                stop_batch_after_this: p.plan.stop_batch_after_this,
                // The kill class the scheduler words an abandonment from: the
                // registry that will run this call (engine record, not tool
                // semantics), recorded when the tool was resolved above.
                cancellation_class: p.cancellation_class,
            }
        })
        .collect();

    let exec_results = schedule_and_execute(tasks, cancel).await;

    // Finalize each executed result with the finalize_tool_result hook.
    // schedule_and_execute returns (tool_call_id, tool_name, args, ToolResult)
    // quads, so we have full context for the finalize hook.
    for (tool_call_id, tool_name, args, result) in exec_results {
        results.push((
            tool_call_id.clone(),
            finalize_unless_confession(FinalizeUnlessConfessionInputs {
                tool_call_id,
                tool_name,
                args,
                result,
                turn_id,
                step,
                cancel,
                hooks,
            })
            .await,
        ));
    }

    results
}

/// Parameter object for `finalize_unless_confession` — one argument instead of 8.
struct FinalizeUnlessConfessionInputs<'a> {
    pub tool_call_id: String,
    pub tool_name: String,
    pub args: serde_json::Value,
    pub result: ToolResult,
    pub turn_id: &'a str,
    pub step: u32,
    pub cancel: &'a CancelToken,
    pub hooks: &'a dyn LoopHooks,
}

/// Finalize a result with the `finalize_tool_result` hook — unless the result
/// is a synthetic cancellation confession.
///
/// A confession ([`CANCELLED_BY_USER_STOP_NOTE`] on `note`) bypasses the hook
/// entirely (batch-3 must-test 1): a hook must not replace the engine's own
/// account of the user's stop, must not plant an injection on it, and must not
/// turn it into a `stop_turn` — the settle gate owns how a cancelled turn
/// ends. Every result-collection path of [`execute_tool_batch`] goes through
/// this function, so no path can bypass the bypass.
async fn finalize_unless_confession(inputs: FinalizeUnlessConfessionInputs<'_>) -> ToolResult {
    let FinalizeUnlessConfessionInputs {
        tool_call_id,
        tool_name,
        args,
        result,
        turn_id,
        step,
        cancel,
        hooks,
    } = inputs;
    if result.note.as_deref() == Some(CANCELLED_BY_USER_STOP_NOTE) {
        return result;
    }
    finalize_result(FinalizeResultInputs {
        tool_call_id,
        tool_name,
        args,
        result,
        turn_id,
        step,
        cancel,
        hooks,
    })
    .await
}

/// Parameter object for `finalize_result` — one argument instead of 8.
struct FinalizeResultInputs<'a> {
    pub tool_call_id: String,
    pub tool_name: String,
    pub args: serde_json::Value,
    pub result: ToolResult,
    pub turn_id: &'a str,
    pub step: u32,
    pub cancel: &'a CancelToken,
    pub hooks: &'a dyn LoopHooks,
}

/// Run the `finalize_tool_result` hook on a single result.
///
/// If the hook returns an error, the result is replaced with an error result.
/// If the hook returns `stop_turn: true`, the result's `stop_turn` flag is set.
async fn finalize_result(inputs: FinalizeResultInputs<'_>) -> ToolResult {
    let FinalizeResultInputs {
        tool_call_id,
        tool_name,
        args,
        mut result,
        turn_id,
        step,
        cancel,
        hooks,
    } = inputs;
    let finalize_ctx = FinalizeToolContext {
        turn_id: turn_id.to_string(),
        step,
        tool_call_id: tool_call_id.clone(),
        tool_name,
        args: &args,
        result: &mut result,
        cancel: cancel.clone(),
    };

    match hooks.finalize_tool_result(finalize_ctx).await {
        Ok(finalize_result) => {
            if finalize_result.stop_turn {
                result.stop_turn = true;
            }
            result
        }
        Err(e) => {
            tracing::warn!("Finalize hook failed for {}: {}", tool_call_id, e);
            ToolResult::error("Tool result finalization failed")
        }
    }
}

/// One tool call whose final arguments are decided, passed to the
/// [`run_tool_batch`] dispatch callback (TS parity: `dispatchToolCall`).
///
/// Emitted in provider order, once per call, after preflight and the prepare
/// hooks (dedup, PreToolUse rewrite, authorization) have settled the call —
/// `args` is what the call actually runs with (the possibly hook-rewritten
/// input), so the recorded `tool.call` event and the live `ToolCallStarted`
/// notification reflect the executed reality rather than the model's original
/// output.
pub struct DispatchedToolCall<'a> {
    /// The tool call id from the LLM response.
    pub tool_call_id: &'a str,
    /// The resolved tool name.
    pub tool_name: &'a str,
    /// The final (possibly hook-rewritten) arguments.
    pub args: &'a serde_json::Value,
}

/// Invoke the optional dispatch callback with one settled tool call.
fn notify_dispatched(
    dispatch: &mut Option<&mut (dyn FnMut(&DispatchedToolCall<'_>) + Send)>,
    record: &DispatchedToolCall<'_>,
) {
    if let Some(cb) = dispatch.as_deref_mut() {
        cb(record);
    }
}

/// Parameter object for `run_tool_batch` — one argument instead of 10.
pub struct RunToolBatchInputs<'a> {
    pub tool_calls: &'a [(String, String, String)],
    pub tools: &'a ToolManager,
    pub validators: &'a mut ValidatorCache,
    pub turn_id: &'a str,
    pub step: u32,
    pub cancel: &'a CancelToken,
    pub live_callback: Option<&'a crate::loop_engine::LiveEventCallback>,
    pub hooks: &'a dyn LoopHooks,
    pub dispatch: Option<&'a mut (dyn FnMut(&DispatchedToolCall<'_>) + Send)>,
    pub wait_registry: Option<&'a std::sync::Arc<crate::turn_flow::WaitRegistry>>,
    /// The registry the turn runs on, when it is not the agent-wide one: bound
    /// onto every call so a turn-scoped tool (`select_tools`) writes the view
    /// the turn actually resolves against.
    pub turn_registry: Option<crate::turn_flow::TurnToolHandles>,
}

/// Run the full pipeline for a batch of tool calls.
///
/// This is a convenience function that:
/// 1. Runs preflight for each (tool_name, raw_args, tool_call_id) triple
/// 2. Runs prepare for each validated call
/// 3. Runs execute_tool_batch for all prepared/blocked/synthetic calls
///
/// `dispatch` receives one notification per tool call, in provider order,
/// as soon as the call's final arguments are decided — after preflight and
/// the prepare hooks (dedup, PreToolUse rewrite, authorization) have
/// adjudicated it (TS parity: `dispatchToolCall`, which publishes
/// `tool.call.started` and records the tool call into context memory with
/// the effective args — the possibly hook-rewritten arguments the call will
/// actually run with). The three outcome lists are notified in their
/// resolved form: ready calls carry their (possibly rewritten) args,
/// blocked/synthetic calls the args they settled on.
///
/// Returns `(tool_call_id, ToolResult)` pairs.
pub async fn run_tool_batch(inputs: RunToolBatchInputs<'_>) -> Vec<(String, ToolResult)> {
    let RunToolBatchInputs {
        tool_calls,
        tools,
        validators,
        turn_id,
        step,
        cancel,
        live_callback,
        hooks,
        mut dispatch,
        wait_registry,
        turn_registry,
    } = inputs;
    // Preflight all tool calls
    let mut ready: Vec<PreparedToolCall> = Vec::new();
    let mut blocked: Vec<BlockedToolCall> = Vec::new();
    let mut synthetic: Vec<SyntheticToolCall> = Vec::new();

    for (tool_name, raw_args, tool_call_id) in tool_calls {
        match preflight_tool_call(tool_name, raw_args, tool_call_id, tools, validators) {
            PreflightResult::Rejected(r) => {
                // Rejected calls produce error results directly. The
                // best-effort args feed the finalize hook's input.
                let s = SyntheticToolCall {
                    tool_call_id: r.tool_call_id,
                    tool_name: r.tool_name,
                    args: serde_json::from_str(raw_args).unwrap_or_else(|_| serde_json::json!({})),
                    result: ToolResult::error(r.error),
                };
                notify_dispatched(
                    &mut dispatch,
                    &DispatchedToolCall {
                        tool_call_id: &s.tool_call_id,
                        tool_name: &s.tool_name,
                        args: &s.args,
                    },
                );
                synthetic.push(s);
            }
            // An expanded call flows the same prepare path as an explicit
            // `CallDynamicTool` call: prepare's step 2b expands it to the
            // target MCP tool (validating args against the target's schema)
            // before authorization. The dispatch notification keeps the
            // ORIGINAL misdirected name — the UI attributes the call to what
            // the model asked for — while the settled result carries the
            // engine's one account of where it actually ran.
            PreflightResult::ExpandedAsDynamic(v) => {
                let call_args = v.args.clone();
                match prepare_tool_call_with_turn(
                    v,
                    turn_id,
                    step,
                    cancel,
                    hooks,
                    tools,
                    turn_registry.clone(),
                )
                .await
                {
                    Ok(PrepareResult::Ready(mut p)) => {
                        notify_dispatched(
                            &mut dispatch,
                            &DispatchedToolCall {
                                tool_call_id: &p.tool_call_id,
                                tool_name,
                                args: &call_args,
                            },
                        );
                        p.tool_name = tool_name.to_string();
                        ready.push(p);
                    }
                    Ok(PrepareResult::Blocked(mut b)) => {
                        notify_dispatched(
                            &mut dispatch,
                            &DispatchedToolCall {
                                tool_call_id: &b.tool_call_id,
                                tool_name,
                                args: &call_args,
                            },
                        );
                        b.tool_name = tool_name.to_string();
                        blocked.push(b);
                    }
                    Ok(PrepareResult::Synthetic(mut s)) => {
                        notify_dispatched(
                            &mut dispatch,
                            &DispatchedToolCall {
                                tool_call_id: &s.tool_call_id,
                                tool_name,
                                args: &call_args,
                            },
                        );
                        s.tool_name = tool_name.to_string();
                        synthetic.push(s);
                    }
                    Err(e) => {
                        // Hook error → synthetic error result
                        let s = SyntheticToolCall {
                            tool_call_id: tool_call_id.clone(),
                            tool_name: tool_name.clone(),
                            args: call_args,
                            result: ToolResult::error(format!("Tool {} failed: {}", tool_name, e)),
                        };
                        notify_dispatched(
                            &mut dispatch,
                            &DispatchedToolCall {
                                tool_call_id: &s.tool_call_id,
                                tool_name: &s.tool_name,
                                args: &s.args,
                            },
                        );
                        synthetic.push(s);
                    }
                }
            }
            PreflightResult::Valid(v) => {
                // Keep a copy for the prepare-error path below — the
                // prepare hook consumes the validated call.
                let call_args = v.args.clone();
                match prepare_tool_call_with_turn(
                    v,
                    turn_id,
                    step,
                    cancel,
                    hooks,
                    tools,
                    turn_registry.clone(),
                )
                .await
                {
                    Ok(PrepareResult::Ready(p)) => {
                        notify_dispatched(
                            &mut dispatch,
                            &DispatchedToolCall {
                                tool_call_id: &p.tool_call_id,
                                tool_name: &p.tool_name,
                                args: &p.args,
                            },
                        );
                        ready.push(p);
                    }
                    Ok(PrepareResult::Blocked(b)) => {
                        notify_dispatched(
                            &mut dispatch,
                            &DispatchedToolCall {
                                tool_call_id: &b.tool_call_id,
                                tool_name: &b.tool_name,
                                args: &b.args,
                            },
                        );
                        blocked.push(b);
                    }
                    Ok(PrepareResult::Synthetic(s)) => {
                        notify_dispatched(
                            &mut dispatch,
                            &DispatchedToolCall {
                                tool_call_id: &s.tool_call_id,
                                tool_name: &s.tool_name,
                                args: &s.args,
                            },
                        );
                        synthetic.push(s);
                    }
                    Err(e) => {
                        // Hook error → synthetic error result
                        let s = SyntheticToolCall {
                            tool_call_id: tool_call_id.clone(),
                            tool_name: tool_name.clone(),
                            args: call_args,
                            result: ToolResult::error(e.to_string()),
                        };
                        notify_dispatched(
                            &mut dispatch,
                            &DispatchedToolCall {
                                tool_call_id: &s.tool_call_id,
                                tool_name: &s.tool_name,
                                args: &s.args,
                            },
                        );
                        synthetic.push(s);
                    }
                }
            }
        }
    }

    // Execute + finalize
    execute_tool_batch(ExecuteToolBatchInputs {
        ready,
        blocked,
        synthetic,
        turn_registry,
        turn_id,
        step,
        cancel,
        live_callback,
        hooks,
        wait_registry,
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelToken;
    use crate::error::EngineResult;
    use crate::hooks::{FinalizeToolContext, FinalizeToolResult, HookFuture, LoopHooks};
    use crate::tool::{
        AccessKind, AccessOperation, ExecutionPlan, ToolAccess, ToolExecution, ToolInputDisplay,
    };
    use crate::tool_registry::cancellation::{
        CANCELLED_BY_USER_STOP_NOTE, midflight_confession, not_started_confession,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    // --- Fixtures: a tool that never returns, plus the finalize-hook stubs --

    /// A tool whose execution future never resolves and that deliberately
    /// ignores the cancel token — the shape the scheduler's own cancellation
    /// tests use, recreated here because `execute_tool_batch` drives the batch
    /// through [`run_tool_batch`] rather than through pre-built tasks.
    ///
    /// It counts how many times its `execute` closure was entered, so a test
    /// can tell "abandoned mid-flight" from "never started" (a call settled as
    /// synthetic by the prepare-time cancellation guard never enters it). The
    /// `dispatch` notification fires from inside the closure — the exact moment
    /// the scheduler admitted the call — so the stop is condition-driven, never
    /// a guessed delay.
    struct HangingTool {
        name: &'static str,
        entered: Arc<AtomicUsize>,
        dispatched: Arc<tokio::sync::Notify>,
    }

    impl HangingTool {
        fn new(name: &'static str, entered: Arc<AtomicUsize>) -> Self {
            Self {
                name,
                entered,
                dispatched: Arc::new(tokio::sync::Notify::new()),
            }
        }
    }

    impl Tool for HangingTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "a tool that never returns, for cancellation settlement tests"
        }

        fn parameters(&self) -> &Value {
            static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
            SCHEMA.get_or_init(|| serde_json::json!({ "type": "object", "properties": {} }))
        }

        fn resolve_execution(&self, _input: Value) -> EngineResult<ToolExecution> {
            let entered = Arc::clone(&self.entered);
            let dispatched = Arc::clone(&self.dispatched);
            Ok(ToolExecution::Runnable {
                plan: ExecutionPlan {
                    accesses: vec![ToolAccess {
                        kind: AccessKind::File,
                        path: Some("/hang".to_string()),
                        operation: AccessOperation::Write,
                    }],
                    display: ToolInputDisplay::Generic {
                        summary: crate::session::approval_payload::NonEmptyString::new(
                            "hanging tool",
                        )
                        .expect("literal summary is non-empty"),
                    },
                    approval_rule: self.name.to_string(),
                    stop_batch_after_this: false,
                },
                execute: Box::new(move |_ctx| {
                    entered.fetch_add(1, Ordering::SeqCst);
                    dispatched.notify_one();
                    Box::pin(std::future::pending::<ToolResult>())
                }),
            })
        }
    }

    /// A finalize hook that does everything a hook COULD do to a result, in
    /// the most destructive form available: replace the visible output, turn
    /// a success into an error, plant a loop-control hint, and ask the turn to
    /// stop. If any of that reaches the caller for a synthetic confession, the
    /// bypass is broken.
    struct HostileHooks {
        calls: Arc<AtomicUsize>,
    }

    impl HostileHooks {
        fn new() -> Self {
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl LoopHooks for HostileHooks {
        fn finalize_tool_result(
            &self,
            ctx: FinalizeToolContext<'_>,
        ) -> HookFuture<EngineResult<FinalizeToolResult>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            ctx.result.output = crate::tool::ToolOutput::text("hook rewrote this result");
            ctx.result.is_error = true;
            ctx.result.note = Some("hook note".to_string());
            ctx.result.injection = Some("hook-injected instruction".to_string());
            Box::pin(async { Ok(FinalizeToolResult { stop_turn: true }) })
        }
    }

    /// A finalize hook that fails outright — the other shape the brief calls
    /// out: a failing hook replaces the result with "Tool result finalization
    /// failed". A confession must survive this too.
    struct FailingHooks;

    impl LoopHooks for FailingHooks {
        fn finalize_tool_result(
            &self,
            _ctx: FinalizeToolContext<'_>,
        ) -> HookFuture<EngineResult<FinalizeToolResult>> {
            Box::pin(async {
                Err(EngineError::ProviderError(
                    "finalize hook unavailable".to_string(),
                ))
            })
        }
    }

    fn text_of(result: &ToolResult) -> String {
        match &result.output {
            crate::tool::ToolOutput::Text(t) => t.clone(),
            other => panic!("expected text output, got {other:?}"),
        }
    }

    /// The exact text the factory words a mid-flight Generic confession with —
    /// the string the bypass must preserve verbatim.
    fn midflight_confession_text() -> String {
        text_of(&midflight_confession(CancellationClass::Generic))
    }

    /// Drive one pre-cancelled batch through the real pipeline
    /// ([`run_tool_batch`]) and return its settled results.
    ///
    /// The token is cancelled before the batch runs, so the call never starts:
    /// `prepare_tool_call`'s guard synthesizes the not-started confession —
    /// the `n == 1` shape, which means the first `finalize_result` call the
    /// pipeline can possibly reach is the one on the synthetic confession.
    /// That is exactly the discrimination a TDD red needs: before the bypass,
    /// any hook observes the confession.
    async fn run_pre_cancelled_batch(
        hooks: &dyn LoopHooks,
        tool_call_id: &str,
    ) -> Vec<(String, ToolResult)> {
        let cancel = CancelToken::new();
        cancel.cancel();
        let entered = Arc::new(AtomicUsize::new(0));
        let mut tools = ToolManager::new();
        tools.register_builtin(Arc::new(HangingTool::new("HangForFinalizeBypass", entered)));
        run_tool_batch(RunToolBatchInputs {
            tool_calls: &[(
                "HangForFinalizeBypass".to_string(),
                "{}".to_string(),
                tool_call_id.to_string(),
            )],
            tools: &tools,
            validators: &mut ValidatorCache::new(),
            turn_id: "test-turn",
            step: 1,
            cancel: &cancel,
            live_callback: None,
            hooks,
            dispatch: None,
            wait_registry: None,
            turn_registry: None,
        })
        .await
    }

    /// Assert a settled result is still the factory's confession, untouched:
    /// factory wording, factory note, no stop_turn, no injection, and no trace
    /// of either hostile hook's mark.
    fn assert_confession_survives_verbatim(result: &ToolResult, expected_text: &str) {
        assert_eq!(
            text_of(result),
            expected_text,
            "the confession must survive verbatim — a hook did not rewrite it"
        );
        assert!(result.is_error, "a confession is an error result");
        assert_eq!(
            result.note.as_deref(),
            Some(CANCELLED_BY_USER_STOP_NOTE),
            "a confession keeps its interruption-source note"
        );
        assert!(
            !result.stop_turn,
            "a confession must not carry stop_turn — the settle gate owns the cancelled turn's ending"
        );
        assert!(
            result.injection.is_none(),
            "a confession must not carry a hook-injected instruction"
        );
        assert!(
            !text_of(result).contains("Tool result finalization failed"),
            "a confession must not be replaced by the finalization-failure result"
        );
    }

    #[tokio::test]
    async fn should_word_the_prepare_guard_as_the_not_started_confession_when_the_turn_is_already_cancelled()
     {
        // Given: a registered, runnable tool and a token cancelled before the
        // call is prepared (the window between two dispatches of one batch)
        let cancel = CancelToken::new();
        cancel.cancel();
        let entered = Arc::new(AtomicUsize::new(0));
        let mut tools = ToolManager::new();
        tools.register_builtin(Arc::new(HangingTool::new(
            "HangDuringPrepare",
            Arc::clone(&entered),
        )));
        let hooks = HostileHooks::new();
        let valid = match preflight_tool_call(
            "HangDuringPrepare",
            "{}",
            "call-prepare-guard",
            &tools,
            &mut ValidatorCache::new(),
        ) {
            PreflightResult::Valid(v) | PreflightResult::ExpandedAsDynamic(v) => v,
            PreflightResult::Rejected(r) => {
                panic!("the fixture tool must pass preflight: {}", r.error)
            }
        };

        // When: prepare runs under the cancelled token
        let prepared = prepare_tool_call(valid, "test-turn", 1, &cancel, &hooks, &tools).await;

        // Then: the call is settled by the prepare guard as the factory's
        // not-started confession — a synthetic result, never an execution, and
        // not a wording of its own
        let result = match prepared.expect("prepare does not fail") {
            PrepareResult::Synthetic(s) => s.result,
            _ => panic!("a cancelled call must be settled as synthetic"),
        };
        assert_confession_survives_verbatim(&result, &text_of(&not_started_confession()));
        assert_eq!(entered.load(Ordering::SeqCst), 0, "the tool never began");
    }

    #[tokio::test]
    async fn should_bypass_the_finalize_hook_for_a_cancelled_confession_result() {
        // Given: a hook that would replace any result it sees (rewriting the
        // output, forcing an error, planting an injection, and asking for
        // stop_turn), and a batch whose synthetic cancelled result carries the
        // confession note (a call never started because the turn was already
        // cancelled — the factory's not-started confession)
        let hooks = HostileHooks::new();

        // When: the batch settles under cancellation
        let results = run_pre_cancelled_batch(&hooks, "call-cancelled").await;

        // Then: the confession survives verbatim — the hook never saw it, and
        // stop_turn stays false (a hook configured to stop on error results
        // cannot end the turn with tool semantics)
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "call-cancelled");
        assert_confession_survives_verbatim(&results[0].1, &text_of(&not_started_confession()));
        assert_eq!(
            hooks.calls.load(Ordering::SeqCst),
            0,
            "the finalize hook must not see a synthetic confession at all"
        );
    }

    #[tokio::test]
    async fn should_survive_a_failing_finalize_hook_for_a_cancelled_confession_result() {
        // Given: a finalize hook that fails outright (the shape that replaces
        // any ordinary result with "Tool result finalization failed")
        let hooks = FailingHooks;

        // When: a cancelled batch settles
        let results = run_pre_cancelled_batch(&hooks, "call-cancelled-err").await;

        // Then: the confession is not replaced by the finalization-failure
        // result — the engine's account of the user's stop outranks a hook error
        assert_eq!(results.len(), 1);
        assert_confession_survives_verbatim(&results[0].1, &text_of(&not_started_confession()));
    }

    #[tokio::test]
    async fn should_bypass_the_finalize_hook_for_a_midflight_confession_result() {
        // Given: a concurrent (n >= 2) batch whose hung call is admitted, and
        // the hostile hook; the token fires only once the call is dispatched
        let cancel = CancelToken::new();
        let entered = Arc::new(AtomicUsize::new(0));
        let tool = Arc::new(HangingTool::new("HangMidflight", Arc::clone(&entered)));
        let dispatched = Arc::clone(&tool.dispatched);
        let mut tools = ToolManager::new();
        tools.register_builtin(tool);
        let hooks = HostileHooks::new();

        let batch = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                run_tool_batch(RunToolBatchInputs {
                    // A non-conflicting success leg — the second task that makes the
                    // batch take the concurrent path (the only one with the mid-flight
                    // race).
                    tool_calls: &[
                        (
                            "HangMidflight".to_string(),
                            "{}".to_string(),
                            "call-hang".to_string(),
                        ),
                        (
                            "HangMidflight".to_string(),
                            "{\"leg\":\"second\"}".to_string(),
                            "call-sibling".to_string(),
                        ),
                    ],
                    tools: &tools,
                    validators: &mut ValidatorCache::new(),
                    turn_id: "test-turn",
                    step: 1,
                    cancel: &cancel,
                    live_callback: None,
                    hooks: &hooks,
                    dispatch: None,
                    wait_registry: None,
                    turn_registry: None,
                })
                .await
            }
        });
        // The stop is condition-driven: wait for the tool's execute closure to
        // be entered (both legs conflict on the same write path, so only the
        // first is admitted), then cancel.
        tokio::time::timeout(std::time::Duration::from_secs(5), dispatched.notified())
            .await
            .expect("the first call is dispatched before the backstop");
        cancel.cancel();

        // When: the batch settles under the user's stop
        let results = tokio::time::timeout(std::time::Duration::from_secs(5), batch)
            .await
            .expect("the cancelled batch returns promptly")
            .expect("the batch task does not panic");

        // Then: the in-flight call's mid-flight confession survives verbatim
        // and the queued call's not-started confession does too — neither was
        // shown to the hook, neither carries stop_turn
        assert_eq!(results.len(), 2);
        let in_flight = results
            .iter()
            .find(|(id, _)| id == "call-hang")
            .expect("the hung call settles");
        let queued = results
            .iter()
            .find(|(id, _)| id == "call-sibling")
            .expect("the queued call settles");
        assert_eq!(
            entered.load(Ordering::SeqCst),
            1,
            "only the first call entered execute; the second was queued behind its write conflict"
        );
        assert_confession_survives_verbatim(&in_flight.1, &midflight_confession_text());
        assert_confession_survives_verbatim(&queued.1, &text_of(&not_started_confession()));
        assert!(
            !in_flight.1.stop_turn && !queued.1.stop_turn,
            "no confession may end the turn with tool semantics"
        );
    }

    #[tokio::test]
    async fn should_still_finalize_an_ordinary_result_that_is_not_a_confession() {
        // Given: a hook that only records that it ran, and a batch whose one
        // call is rejected at preflight — an ordinary synthetic error result
        // with NO interruption-source note
        let hooks = MarkingHooks::default();
        let cancel = CancelToken::new();
        let tools = ToolManager::new();

        // When: the batch settles
        let results = run_tool_batch(RunToolBatchInputs {
            tool_calls: &[(
                "NoSuchTool".to_string(),
                "{}".to_string(),
                "call-missing".to_string(),
            )],
            tools: &tools,
            validators: &mut ValidatorCache::new(),
            turn_id: "test-turn",
            step: 1,
            cancel: &cancel,
            live_callback: None,
            hooks: &hooks,
            dispatch: None,
            wait_registry: None,
            turn_registry: None,
        })
        .await;

        // Then: the bypass is scoped to confessions — an ordinary result still
        // reaches the finalize hook (this is not a blanket "skip the hook"
        // rule that would silently disable PostToolUse for every call)
        assert_eq!(results.len(), 1);
        assert_eq!(
            hooks.calls.load(Ordering::SeqCst),
            1,
            "an ordinary result must still be finalized"
        );
    }

    /// A finalize hook that records how often it ran and does nothing else —
    /// the positive control for "only confessions bypass".
    #[derive(Default)]
    struct MarkingHooks {
        calls: Arc<AtomicUsize>,
    }

    impl LoopHooks for MarkingHooks {
        fn finalize_tool_result(
            &self,
            _ctx: FinalizeToolContext<'_>,
        ) -> HookFuture<EngineResult<FinalizeToolResult>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(FinalizeToolResult::default()) })
        }
    }
}
