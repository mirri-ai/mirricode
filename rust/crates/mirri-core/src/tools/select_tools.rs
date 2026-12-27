//! `SelectToolsTool` — progressive tool disclosure (the `select_tools` tool).
//!
//! Lets the model load MCP tools it needs by exact name. Every disclosure
//! decision is read from the session's [`ToolManager`] — the single source of
//! truth for which MCP tools exist, which are loaded, and whether disclosure is
//! on. The tool-select service rides along only for its usage history.
//!
//! Why the manager is the only judge: a second, independently maintained set of
//! deferred names drifts from the registry the moment a server connects,
//! disconnects or reconnects, and the drift is invisible — the model is told a
//! tool it can see in the catalog does not exist. Reading the registry removes
//! the possibility instead of reconciling it.
//!
//! The tool holds the manager through a [`Weak`] handle: the manager owns this
//! tool, so a strong handle would close an `Arc` cycle and leak the whole
//! registry per agent (the same shape as `BuiltinToolServices::background_gate`).

use std::sync::{Arc, Mutex, Weak};

use parking_lot::RwLock;

use crate::error::EngineResult;
use crate::tool::{
    ExecutionPlan, Tool, ToolErrorResult, ToolExecution, ToolInputDisplay, ToolResult,
};
use crate::tool_registry::{LoadableState, ToolManager};
use crate::tool_select::ToolSelectService;

/// The first line of a successful load result: `"Loaded: name1, name2"`.
/// The exact spelling is a cross-crate contract — the Kimi adapter's
/// exchange-anchored declarations scan history for this prefix (ADR-10 R3),
/// so a wording change here must land with its consumer in lockstep.
pub const LOAD_RESULT_PREFIX: &str = "Loaded: ";

/// `select_tools` — load one or more MCP tools by name.
pub struct SelectToolsTool {
    /// The session's tool registry — the disclosure verdicts' only source
    /// for a call that runs OUTSIDE a turn. A call inside a turn writes that
    /// turn's registry instead, which rides the call's context
    /// (`ExecutableToolContext::turn_scope`).
    tool_manager: Weak<RwLock<ToolManager>>,
    /// The session-scoped tool-select service. Holds the usage history the
    /// load records into; it makes no disclosure decision.
    tool_select: Arc<Mutex<ToolSelectService>>,
}

impl SelectToolsTool {
    /// Create the tool bound to the session's registry and tool-select
    /// service.
    pub fn new(
        tool_manager: Weak<RwLock<ToolManager>>,
        tool_select: Arc<Mutex<ToolSelectService>>,
    ) -> Self {
        Self {
            tool_manager,
            tool_select,
        }
    }

    /// The LLM-facing description (the same text [`Tool::description`]
    /// serves), exposed so a test can build a stand-in that answers with the
    /// real tool's bytes instead of restating them.
    pub fn description_text() -> &'static str {
        static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        TEXT.get_or_init(|| {
            SelectToolsTool {
                tool_manager: Weak::new(),
                tool_select: Arc::new(Mutex::new(ToolSelectService::new())),
            }
            .description()
            .to_string()
        })
    }
}

impl Tool for SelectToolsTool {
    fn name(&self) -> &str {
        "select_tools"
    }

    fn description(&self) -> &str {
        "Load one or more tools by name so you can call them. The available \
         tool names are listed in the <tools_catalog> catalog and in the \
         <tools_added>/<tools_removed> announcements in the system context — \
         the catalog lists one line per server, and the announcements name \
         later additions and removals. Pass the exact name(s) you need; their \
         full definitions become available immediately, so you can call them \
         directly in your next tool call."
    }

    fn parameters(&self) -> &serde_json::Value {
        static SCHEMA: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
        SCHEMA.get_or_init(|| {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "names": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description": "Exact tool names to load, taken from the latest announced tool list."
                    }
                },
                "required": ["names"],
                "additionalProperties": false
            })
        })
    }

    fn resolve_execution(&self, input: serde_json::Value) -> EngineResult<ToolExecution> {
        let Some(names_arr) = input.get("names").and_then(serde_json::Value::as_array) else {
            return Ok(ToolExecution::Error(ToolErrorResult {
                message: "select_tools requires a 'names' array argument".to_string(),
            }));
        };

        if names_arr.is_empty() {
            return Ok(ToolExecution::Error(ToolErrorResult {
                message: "select_tools 'names' must contain at least one tool name".to_string(),
            }));
        }

        let mut names = Vec::with_capacity(names_arr.len());
        for raw in names_arr {
            let Some(name) = raw.as_str() else {
                return Ok(ToolExecution::Error(ToolErrorResult {
                    message: format!("select_tools: every name must be a string, got {raw}"),
                }));
            };
            names.push(name.to_string());
        }

        let tool_manager = self.tool_manager.clone();
        let tool_select = Arc::clone(&self.tool_select);
        // The literal prefix guarantees non-empty content.
        let display_summary = crate::session::approval_payload::NonEmptyString::new(format!(
            "Loading tools: {}",
            names.join(", ")
        ))
        .expect("summary carries a literal prefix");
        let execution_plan = ExecutionPlan {
            accesses: Vec::new(),
            display: ToolInputDisplay::Generic {
                summary: display_summary,
            },
            approval_rule: "select_tools".to_string(),
            stop_batch_after_this: false,
        };

        Ok(ToolExecution::Runnable {
            plan: execution_plan,
            execute: Box::new(move |ctx| {
                Box::pin(async move {
                    // A load acts on the registry the CALLER resolves calls
                    // against. Inside a turn that is the turn's own registry,
                    // which travels on THIS call's context (captured at prepare
                    // time — never on the shared tool instance, where a
                    // concurrent batch could overwrite it). Outside a turn
                    // (direct execution) the agent-wide handle is the only one
                    // there is.
                    // The turn's registry is a strong handle: the driver owns
                    // it for the turn's whole duration, so there is no
                    // "upgrade failed" case to paper over. Outside a turn the
                    // weak agent-wide handle is all there is, and a dropped one
                    // reads as "disclosure is off" (agent teardown).
                    let turn_registry = ctx
                        .turn_scope
                        .as_ref()
                        .map(|scope| std::sync::Arc::clone(scope.tools()));
                    let manager = match &turn_registry {
                        Some(registry) => std::sync::Arc::clone(registry),
                        None => {
                            let Some(manager) = tool_manager.upgrade() else {
                                return ToolResult::error(
                                    "select_tools is not configured for this agent. \
                                     Progressive tool disclosure is disabled (all tools \
                                     are already available). There is nothing to load.",
                                );
                            };
                            manager
                        }
                    };

                    // If progressive disclosure is not enabled at all, the
                    // tool has nothing to load. Return a clear, actionable
                    // message rather than a generic error.
                    if !manager.read().disclosure_enabled() {
                        return ToolResult::error(
                            "select_tools is not configured for this agent. \
                             Progressive tool disclosure is disabled (all tools \
                             are already available). There is nothing to load.",
                        );
                    }

                    let mut loaded: Vec<String> = Vec::new();
                    let mut already_available: Vec<String> = Vec::new();
                    let mut unknown: Vec<String> = Vec::new();

                    // Classify first, write once: the verdicts are all read
                    // from the same registry state, and each load mutates the
                    // table, so a write guard taken later keeps the loop from
                    // interleaving reads and writes on one lock. Duplicate
                    // names would otherwise be reported (and recorded in the
                    // usage history) once per occurrence.
                    let verdicts: Vec<(&String, LoadableState)> = {
                        let manager = manager.read();
                        names
                            .iter()
                            .map(|name| (name, manager.loadable_state(name)))
                            .collect()
                    };
                    let mut to_load: Vec<&String> = Vec::new();
                    for (name, state) in &verdicts {
                        if *state == LoadableState::Unloaded && !to_load.contains(name) {
                            to_load.push(name);
                        }
                    }
                    if !to_load.is_empty() {
                        let mut manager = manager.write();
                        for name in &to_load {
                            manager.load_mcp_tool(name);
                            loaded.push((*name).clone());
                        }
                    }
                    for (name, state) in verdicts {
                        let bucket = match state {
                            LoadableState::Unloaded => continue,
                            LoadableState::InTable => &mut already_available,
                            LoadableState::Absent => &mut unknown,
                        };
                        if !bucket.contains(name) {
                            bucket.push(name.clone());
                        }
                    }

                    if !loaded.is_empty() {
                        // The usage history is the service's remaining job
                        // (future ordering); the load itself is the registry's.
                        let mut svc = tool_select
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        for name in &loaded {
                            svc.record_usage(name);
                        }
                    }

                    let mut lines = Vec::new();
                    if !loaded.is_empty() {
                        lines.push(format!("{LOAD_RESULT_PREFIX}{}", loaded.join(", ")));
                    }
                    if !already_available.is_empty() {
                        lines.push(format!(
                            "Already available: {}",
                            already_available.join(", ")
                        ));
                    }
                    for name in &unknown {
                        lines.push(format!(
                            "Unknown tool: {name}. Pick from the latest announced tools list."
                        ));
                    }

                    let is_error = loaded.is_empty() && already_available.is_empty();
                    if is_error {
                        ToolResult::error(lines.join("\n"))
                    } else {
                        ToolResult::success(lines.join("\n"))
                    }
                })
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EngineResult;
    use crate::tool::ToolOutput;

    fn output_text(result: &ToolResult) -> String {
        match &result.output {
            ToolOutput::Text(text) => text.clone(),
            ToolOutput::Parts(_) => panic!("expected text output"),
        }
    }

    /// A minimal MCP tool with a qualified name.
    struct McpStub(&'static str);

    impl Tool for McpStub {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "stub MCP tool"
        }
        fn parameters(&self) -> &serde_json::Value {
            static SCHEMA: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
            SCHEMA.get_or_init(|| serde_json::json!({ "type": "object" }))
        }
        fn resolve_execution(&self, _input: serde_json::Value) -> EngineResult<ToolExecution> {
            Ok(ToolExecution::Error(ToolErrorResult {
                message: "never executes".to_string(),
            }))
        }
    }

    /// A minimal builtin tool.
    struct BuiltinStub(&'static str);

    impl Tool for BuiltinStub {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "stub builtin tool"
        }
        fn parameters(&self) -> &serde_json::Value {
            static SCHEMA: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
            SCHEMA.get_or_init(|| serde_json::json!({ "type": "object" }))
        }
        fn resolve_execution(&self, _input: serde_json::Value) -> EngineResult<ToolExecution> {
            Ok(ToolExecution::Error(ToolErrorResult {
                message: "never executes".to_string(),
            }))
        }
    }

    /// A registry with disclosure on, two builtins and two MCP tools.
    fn registry_with_disclosure() -> Arc<RwLock<ToolManager>> {
        let manager = Arc::new(RwLock::new(ToolManager::new()));
        {
            let mut manager = manager.write();
            manager.register_builtin(Arc::new(BuiltinStub("Read")));
            manager.register_builtin(Arc::new(BuiltinStub("Bash")));
            manager.register_mcp_tool("srv".to_string(), Arc::new(McpStub("mcp__srv__search")));
            manager.register_mcp_tool("srv".to_string(), Arc::new(McpStub("mcp__srv__analyze")));
            manager.enable_all_registered();
            manager.set_disclosure(true);
        }
        manager
    }

    fn tool_over(manager: &Arc<RwLock<ToolManager>>) -> SelectToolsTool {
        SelectToolsTool::new(
            Arc::downgrade(manager),
            Arc::new(Mutex::new(ToolSelectService::new())),
        )
    }

    async fn execute_tool(tool: &SelectToolsTool, input: serde_json::Value) -> ToolResult {
        let execution = tool.resolve_execution(input).expect("resolve");
        let ToolExecution::Runnable { execute, .. } = execution else {
            panic!("expected runnable execution");
        };
        let ctx = crate::tool::ExecutableToolContext {
            approval_metadata: None,
            wait_registry: None,
            turn_id: "test-turn".to_string(),
            tool_call_id: "test-call".to_string(),
            cancel: crate::cancel::CancelToken::default(),
            progress: crate::tool::ToolProgressHandle::default(),
            turn_origin: Default::default(),
            turn_scope: None,
        };
        execute(ctx).await
    }

    #[tokio::test]
    async fn should_load_an_mcp_tool_and_expose_its_definition_when_the_registry_holds_it_unloaded()
    {
        // Given: an MCP tool registered by the server's connection, not loaded
        let manager = registry_with_disclosure();
        let tool = tool_over(&manager);

        // When: select_tools names it
        let result =
            execute_tool(&tool, serde_json::json!({ "names": ["mcp__srv__search"] })).await;

        // Then: it is loaded, not unknown
        assert!(!result.is_error, "result: {:?}", result);
        let message = output_text(&result);
        assert!(message.contains("Loaded: mcp__srv__search"), "{message}");
        assert!(!message.contains("Unknown tool"), "{message}");

        // And: the registry is the state that moved — the tool ships whole now
        let manager = manager.read();
        let definition = manager
            .loop_tools()
            .into_iter()
            .find(|definition| definition.name == "mcp__srv__search")
            .expect("loaded MCP tool is a table member");
        assert!(!definition.deferred);
    }

    #[tokio::test]
    async fn should_report_already_available_when_the_mcp_tool_was_loaded_before() {
        // Given: the tool was loaded in an earlier call
        let manager = registry_with_disclosure();
        manager.write().load_mcp_tool("mcp__srv__analyze");
        let tool = tool_over(&manager);

        // When: select_tools names it again
        let result =
            execute_tool(&tool, serde_json::json!({ "names": ["mcp__srv__analyze"] })).await;

        // Then: it is reported as already available rather than unknown
        assert!(!result.is_error);
        assert!(output_text(&result).contains("Already available: mcp__srv__analyze"));
    }

    #[tokio::test]
    async fn should_report_already_available_when_a_builtin_tool_is_named() {
        // Given: a builtin whose definition is in every request
        let manager = registry_with_disclosure();
        let tool = tool_over(&manager);

        // When: select_tools names it
        let result = execute_tool(&tool, serde_json::json!({ "names": ["Read"] })).await;

        // Then: it is not "unknown" — there is nothing to load
        assert!(!result.is_error);
        assert!(output_text(&result).contains("Already available: Read"));
    }

    #[tokio::test]
    async fn should_report_unknown_when_no_registry_holds_the_name() {
        let manager = registry_with_disclosure();
        let tool = tool_over(&manager);

        let result = execute_tool(&tool, serde_json::json!({ "names": ["nonexistent"] })).await;

        assert!(result.is_error);
        assert!(output_text(&result).contains("Unknown tool: nonexistent"));
    }

    #[tokio::test]
    async fn should_handle_mixed_names_when_one_call_names_loaded_visible_and_unknown_tools() {
        // Given: one MCP tool already loaded, plus the state from the registry
        let manager = registry_with_disclosure();
        manager.write().load_mcp_tool("mcp__srv__analyze");
        let tool = tool_over(&manager);

        // When: one call mixes an unloaded MCP tool, a loaded one and a stranger
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "names": ["mcp__srv__search", "mcp__srv__analyze", "unknown_tool"]
            }),
        )
        .await;

        // Then: each name lands in its own bucket
        assert!(!result.is_error);
        let message = output_text(&result);
        assert!(message.contains("Loaded: mcp__srv__search"), "{message}");
        assert!(
            message.contains("Already available: mcp__srv__analyze"),
            "{message}"
        );
        assert!(message.contains("Unknown tool: unknown_tool"), "{message}");
    }

    #[tokio::test]
    async fn should_report_a_repeated_name_once_when_the_same_tool_is_named_twice() {
        // Given: an unloaded MCP tool and a builtin already in the table
        let manager = registry_with_disclosure();
        let tool = tool_over(&manager);

        // When: one call names each of them twice
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "names": ["mcp__srv__search", "mcp__srv__search", "Read", "Read"]
            }),
        )
        .await;

        // Then: each name is reported exactly once — a duplicated echo is not
        // a second load, and would mislead the model into reading it as one
        assert!(!result.is_error, "result: {:?}", result);
        let message = output_text(&result);
        assert_eq!(message.matches("mcp__srv__search").count(), 1, "{message}");
        assert_eq!(message.matches("Read").count(), 1, "{message}");
        assert!(message.contains("Loaded: mcp__srv__search"), "{message}");
        assert!(message.contains("Already available: Read"), "{message}");
    }

    #[tokio::test]
    async fn should_report_unknown_when_a_disabled_builtin_shadows_the_mcp_entry() {
        // Given: a mode-gated builtin (hidden from the table by the host) and
        // an unloaded MCP entry sharing its name
        let manager = Arc::new(RwLock::new(ToolManager::new()));
        {
            let mut manager = manager.write();
            manager.register_builtin(Arc::new(BuiltinStub("Bash")));
            manager.register_mcp_tool("srv".to_string(), Arc::new(McpStub("Bash")));
            manager.enable_all_registered();
            manager.set_builtin_tool_enabled("Bash", false);
            manager.set_disclosure(true);
        }
        let tool = tool_over(&manager);

        // When: select_tools names the shadowed name
        let result = execute_tool(&tool, serde_json::json!({ "names": ["Bash"] })).await;

        // Then: it is not loadable — a load here would put the MCP entry in the
        // table and walk straight past the host's mode gate
        assert!(result.is_error);
        assert!(output_text(&result).contains("Unknown tool: Bash"));
        assert!(
            !manager
                .read()
                .loop_tools()
                .iter()
                .any(|definition| definition.name == "Bash"),
            "the gated name must not re-enter the table"
        );
    }

    #[tokio::test]
    async fn should_return_error_when_disclosure_not_enabled() {
        // Given: a registry with disclosure off (the default)
        let manager = Arc::new(RwLock::new(ToolManager::new()));
        manager.write().enable_all_registered();
        let tool = tool_over(&manager);

        let result = execute_tool(&tool, serde_json::json!({ "names": ["any_tool"] })).await;

        assert!(result.is_error);
        assert!(output_text(&result).contains("not configured"));
    }

    #[tokio::test]
    async fn should_return_unknown_when_a_whitelist_keeps_the_mcp_tool_out_of_the_table() {
        // Given: an explicit whitelist that does not admit the MCP tool — its
        // catalog line never reaches the model, so loading it is not an option
        let manager = Arc::new(RwLock::new(ToolManager::new()));
        {
            let mut manager = manager.write();
            manager.register_mcp_tool("srv".to_string(), Arc::new(McpStub("mcp__srv__search")));
            manager.set_active_tools(vec![]);
            manager.set_disclosure(true);
        }
        let tool = tool_over(&manager);

        // When: select_tools names the excluded tool
        let result =
            execute_tool(&tool, serde_json::json!({ "names": ["mcp__srv__search"] })).await;

        // Then: it is unknown, and no phantom table row appears
        assert!(result.is_error);
        assert!(output_text(&result).contains("Unknown tool: mcp__srv__search"));
        assert!(manager.read().loop_tools().is_empty());
    }

    #[tokio::test]
    async fn should_return_error_when_the_registry_is_gone() {
        // Given: a tool whose manager was dropped (agent teardown)
        let tool = {
            let manager = registry_with_disclosure();
            tool_over(&manager)
        };

        let result =
            execute_tool(&tool, serde_json::json!({ "names": ["mcp__srv__search"] })).await;

        assert!(result.is_error);
        assert!(output_text(&result).contains("not configured"));
    }

    #[tokio::test]
    async fn should_return_an_execution_error_when_names_argument_is_missing() {
        let manager = registry_with_disclosure();
        let tool = tool_over(&manager);

        let execution = tool.resolve_execution(serde_json::json!({})).unwrap();
        let ToolExecution::Error(error) = execution else {
            panic!("expected error execution for missing names");
        };
        assert!(error.message.contains("'names'"));
    }

    #[tokio::test]
    async fn should_return_an_execution_error_when_names_array_is_empty() {
        let manager = registry_with_disclosure();
        let tool = tool_over(&manager);

        let execution = tool
            .resolve_execution(serde_json::json!({ "names": [] }))
            .unwrap();
        let ToolExecution::Error(error) = execution else {
            panic!("expected error execution for empty names");
        };
        assert!(error.message.contains("at least one"));
    }
}
